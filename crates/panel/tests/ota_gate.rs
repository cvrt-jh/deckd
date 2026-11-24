//! The OTA receive gate (threat model A3, A8, A9): nothing is committed
//! unless the signature over exactly the written bytes and the version
//! pass, every failure aborts, and slow uploads are cut off.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use deckd_panel_logic::ota::{
    check_progress, receive_image, BodySource, ImageHasher, ImageSink, Reject, Upload, MIN_RATE,
    RATE_GRACE, UPLOAD_DEADLINE,
};
use ed25519_dalek::{Signer, SigningKey};

/// Test-only seeds, unrelated to the real signing key.
const SEED: [u8; 32] = [0x42; 32];
const OTHER_SEED: [u8; 32] = [0x17; 32];
const RUNNING: &str = "0.2.0";

/// An app image with `version` in its descriptor, `len` bytes long.
fn image(version: &str, len: usize) -> Vec<u8> {
    let mut img: Vec<u8> = (0..len)
        .map(|i| u8::try_from(i % 251).expect("below 256"))
        .collect();
    img[0] = 0xE9;
    img[32..36].copy_from_slice(&0xABCD_5432u32.to_le_bytes());
    img[48..80].fill(0);
    img[48..48 + version.len()].copy_from_slice(version.as_bytes());
    img
}

fn sign(seed: &[u8; 32], bytes: &[u8]) -> [u8; 64] {
    let mut h = ImageHasher::new();
    h.update(bytes);
    SigningKey::from_bytes(seed).sign(&h.finish()).to_bytes()
}

fn pubkey() -> [u8; 32] {
    SigningKey::from_bytes(&SEED).verifying_key().to_bytes()
}

#[derive(Default)]
struct Log {
    written: Vec<u8>,
    aborts: u32,
    completes: u32,
}

/// Records everything; `fail_write_at` makes the write that crosses that
/// offset fail, `fail_complete` makes `complete` fail.
struct MockSink {
    log: Rc<RefCell<Log>>,
    fail_write_at: Option<usize>,
    fail_complete: bool,
}

impl MockSink {
    fn new(log: &Rc<RefCell<Log>>) -> Self {
        Self {
            log: log.clone(),
            fail_write_at: None,
            fail_complete: false,
        }
    }
}

impl ImageSink for MockSink {
    fn write(&mut self, chunk: &[u8]) -> Result<(), Reject> {
        let mut log = self.log.borrow_mut();
        if let Some(at) = self.fail_write_at {
            if log.written.len() + chunk.len() > at {
                return Err(Reject::Image);
            }
        }
        log.written.extend_from_slice(chunk);
        Ok(())
    }

    fn abort(self) {
        self.log.borrow_mut().aborts += 1;
    }

    fn complete(self) -> Result<(), Reject> {
        if self.fail_complete {
            return Err(Reject::Image);
        }
        self.log.borrow_mut().completes += 1;
        Ok(())
    }
}

/// Serves `data` in chunks of the given sizes (cycled), advancing a fake
/// clock by `per_read` per read; `end` is what comes after the data.
struct MockBody {
    data: Vec<u8>,
    pos: usize,
    chunks: Vec<usize>,
    reads: usize,
    clock: Rc<Cell<Duration>>,
    per_read: Duration,
    end: Result<usize, Reject>,
}

impl MockBody {
    fn new(data: Vec<u8>, clock: &Rc<Cell<Duration>>) -> Self {
        Self {
            data,
            pos: 0,
            chunks: vec![4096],
            reads: 0,
            clock: clock.clone(),
            per_read: Duration::from_millis(1),
            end: Ok(0),
        }
    }
}

impl BodySource for MockBody {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, Reject> {
        self.clock.set(self.clock.get() + self.per_read);
        if self.pos >= self.data.len() {
            return self.end;
        }
        let size = self.chunks[self.reads % self.chunks.len()];
        self.reads += 1;
        let n = size.min(buf.len()).min(self.data.len() - self.pos);
        buf[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

struct Run {
    result: Result<String, Reject>,
    log: Rc<RefCell<Log>>,
}

fn drive(body: &mut MockBody, sink: MockSink, upload: &Upload, log: Rc<RefCell<Log>>) -> Run {
    let clock = body.clock.clone();
    let elapsed = move || clock.get();
    let mut buf = vec![0u8; 4096];
    let result = receive_image(body, sink, upload, RUNNING, &pubkey(), &elapsed, &mut buf);
    Run { result, log }
}

/// A run with the given image, signature and body length.
fn run_simple(img: &[u8], sig: [u8; 64], len: usize) -> Run {
    let log = Rc::new(RefCell::new(Log::default()));
    let clock = Rc::new(Cell::new(Duration::ZERO));
    let mut body = MockBody::new(img.to_vec(), &clock);
    drive(
        &mut body,
        MockSink::new(&log),
        &Upload {
            len,
            signature: sig,
        },
        log,
    )
}

fn assert_aborted(run: &Run, expected: Reject) {
    assert_eq!(run.result, Err(expected));
    let log = run.log.borrow();
    assert_eq!(log.aborts, 1, "aborted exactly once for {expected:?}");
    assert_eq!(log.completes, 0, "never committed for {expected:?}");
}

#[test]
fn valid_newer_image_committed() {
    let img = image("0.2.1", 50_000);
    let run = run_simple(&img, sign(&SEED, &img), img.len());
    assert_eq!(run.result, Ok("0.2.1".to_owned()));
    let log = run.log.borrow();
    assert_eq!((log.completes, log.aborts), (1, 0));
}

#[test]
fn tampered_image_never_committed() {
    let img = image("0.2.1", 50_000);
    let sig = sign(&SEED, &img);
    for at in [0, 40, 49, 4095, 4096, 49_999] {
        let mut bad = img.clone();
        bad[at] ^= 0x01;
        let run = run_simple(&bad, sig, bad.len());
        assert_aborted(&run, Reject::Signature);
    }
    // Signed with another key.
    let run = run_simple(&img, sign(&OTHER_SEED, &img), img.len());
    assert_aborted(&run, Reject::Signature);
}

#[test]
fn older_version_never_committed() {
    for version in ["0.1.9", "0.2.0", "0.0.1"] {
        let img = image(version, 50_000);
        let run = run_simple(&img, sign(&SEED, &img), img.len());
        assert_aborted(&run, Reject::Version);
    }
    // Validly signed but no readable descriptor version.
    let mut img = image("0.2.1", 50_000);
    img[32] ^= 0xFF;
    let run = run_simple(&img, sign(&SEED, &img), img.len());
    assert_aborted(&run, Reject::Version);
}

#[test]
fn hashed_bytes_equal_written_bytes() {
    let img = image("0.2.1", 30_001);
    // Odd chunk sizes: the head straddles reads and the last read is short.
    for chunks in [vec![1], vec![7, 4096, 13], vec![79, 80, 81], vec![4096]] {
        let log = Rc::new(RefCell::new(Log::default()));
        let clock = Rc::new(Cell::new(Duration::ZERO));
        let mut body = MockBody::new(img.clone(), &clock);
        body.chunks = chunks.clone();
        body.per_read = Duration::ZERO;
        let run = drive(
            &mut body,
            MockSink::new(&log),
            &Upload {
                len: img.len(),
                signature: sign(&SEED, &img),
            },
            log,
        );
        // The signature is over `img`; it verified, so the hashed bytes are
        // `img`, and so are the written ones.
        assert_eq!(run.result, Ok("0.2.1".to_owned()), "{chunks:?}");
        assert_eq!(run.log.borrow().written, img, "{chunks:?}");
    }
    // Bytes past Content-Length are neither hashed nor written.
    let mut longer = img.clone();
    longer.extend_from_slice(&[0xAA; 100]);
    let run = run_simple(&longer, sign(&SEED, &img), img.len());
    assert_eq!(run.result, Ok("0.2.1".to_owned()));
    assert_eq!(run.log.borrow().written, img);
}

#[test]
fn abort_called_on_every_failure() {
    let img = image("0.2.1", 50_000);
    let sig = sign(&SEED, &img);

    // Body ends early (client closed).
    let run = run_simple(&img[..10_000], sig, img.len());
    assert_aborted(&run, Reject::Image);

    // Receive timeout mid-body.
    let log = Rc::new(RefCell::new(Log::default()));
    let clock = Rc::new(Cell::new(Duration::ZERO));
    let mut body = MockBody::new(img[..10_000].to_vec(), &clock);
    body.end = Err(Reject::Timeout);
    let up = Upload {
        len: img.len(),
        signature: sig,
    };
    assert_aborted(
        &drive(&mut body, MockSink::new(&log), &up, log.clone()),
        Reject::Timeout,
    );

    // Flash write fails.
    let log = Rc::new(RefCell::new(Log::default()));
    let mut body = MockBody::new(img.clone(), &clock);
    let mut sink = MockSink::new(&log);
    sink.fail_write_at = Some(20_000);
    assert_aborted(&drive(&mut body, sink, &up, log.clone()), Reject::Image);

    // Too slow.
    let log = Rc::new(RefCell::new(Log::default()));
    let clock = Rc::new(Cell::new(Duration::ZERO));
    let mut body = MockBody::new(img.clone(), &clock);
    body.chunks = vec![100];
    body.per_read = Duration::from_secs(1);
    assert_aborted(
        &drive(&mut body, MockSink::new(&log), &up, log.clone()),
        Reject::Slow,
    );

    // Signature and version (see the tests above).
    assert_aborted(&run_simple(&img, [0u8; 64], img.len()), Reject::Signature);
    let old = image("0.1.0", 50_000);
    assert_aborted(
        &run_simple(&old, sign(&SEED, &old), old.len()),
        Reject::Version,
    );

    // `complete` itself fails: the sink cleans up, no abort on top of it.
    let log = Rc::new(RefCell::new(Log::default()));
    let clock = Rc::new(Cell::new(Duration::ZERO));
    let mut body = MockBody::new(img.clone(), &clock);
    let mut sink = MockSink::new(&log);
    sink.fail_complete = true;
    let run = drive(&mut body, sink, &up, log);
    assert_eq!(run.result, Err(Reject::Image));
    assert_eq!(run.log.borrow().aborts, 0);
    assert_eq!(run.log.borrow().completes, 0);
}

#[test]
fn deadline_cuts_off_a_steady_but_long_upload() {
    // 4 KiB per 200 ms = 20 KiB/s, above MIN_RATE; 3 MB would take 146 s.
    let img = image("0.2.1", 3_000_000);
    let log = Rc::new(RefCell::new(Log::default()));
    let clock = Rc::new(Cell::new(Duration::ZERO));
    let mut body = MockBody::new(img.clone(), &clock);
    body.per_read = Duration::from_millis(200);
    let up = Upload {
        len: img.len(),
        signature: sign(&SEED, &img),
    };
    assert_aborted(
        &drive(&mut body, MockSink::new(&log), &up, log.clone()),
        Reject::Slow,
    );
    let stopped = clock.get();
    assert!(
        stopped > UPLOAD_DEADLINE && stopped <= UPLOAD_DEADLINE + Duration::from_millis(200),
        "stopped at {stopped:?}"
    );
}

#[test]
fn drip_cut_off_after_the_grace_period() {
    // 100 bytes per second: cut off at the first check past RATE_GRACE.
    let img = image("0.2.1", 50_000);
    let log = Rc::new(RefCell::new(Log::default()));
    let clock = Rc::new(Cell::new(Duration::ZERO));
    let mut body = MockBody::new(img.clone(), &clock);
    body.chunks = vec![100];
    body.per_read = Duration::from_secs(1);
    let up = Upload {
        len: img.len(),
        signature: sign(&SEED, &img),
    };
    assert_aborted(
        &drive(&mut body, MockSink::new(&log), &up, log.clone()),
        Reject::Slow,
    );
    assert_eq!(clock.get(), RATE_GRACE);
}

#[test]
fn progress_limits() {
    // Within the grace period anything goes.
    assert_eq!(check_progress(Duration::from_secs(9), 0), Ok(()));
    // At the grace period the average must be MIN_RATE.
    let at_grace = usize::try_from(MIN_RATE * RATE_GRACE.as_secs()).expect("fits");
    assert_eq!(check_progress(RATE_GRACE, at_grace), Ok(()));
    assert_eq!(check_progress(RATE_GRACE, at_grace - 1), Err(Reject::Slow));
    // A fast upload passes until the deadline, not after.
    assert_eq!(check_progress(UPLOAD_DEADLINE, 8_000_000), Ok(()));
    assert_eq!(
        check_progress(UPLOAD_DEADLINE + Duration::from_millis(1), 8_000_000),
        Err(Reject::Slow)
    );
    // The real image (7.23 MB in 48 s) passes with room to spare.
    assert_eq!(check_progress(Duration::from_secs(48), 7_231_360), Ok(()));
    assert_eq!(Reject::Slow.status(), 408);
}
