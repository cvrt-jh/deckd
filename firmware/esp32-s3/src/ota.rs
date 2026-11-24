//! Signed OTA updates over HTTP (threat model A3, A4, A8, A9).
//!
//! `POST /ota` on port 8080 is the only registered handler; every other path
//! or method gets ESP-IDF's 404/405 without side effects. The body is an app
//! image (`espflash save-image`), the header `X-Deckpanel-Signature` its
//! ed25519 signature (128 hex) over the SHA-256 of the whole body.
//!
//! Boot order (A3, A4): [`start`] binds the listener; while the running
//! image is pending verification every upload gets 503 and nothing is
//! written. Once Wi-Fi is connected (the display is up before [`start`] is
//! called) the running image is marked valid, and only then are uploads
//! accepted. An image that never gets that far is rolled back by the
//! bootloader on the next reset (`CONFIG_BOOTLOADER_APP_ROLLBACK_ENABLE`).
//!
//! An upload (A8): `Content-Length` missing, malformed or over the slot
//! size, or a malformed signature header, is refused from the headers alone
//! (no write); a second upload while one runs gets 409. The body streams
//! into the inactive slot while it is hashed; then the signature (A3) and
//! the version (A9, strictly greater, both from `esp_app_desc`) are checked,
//! and only when both pass does `complete()` validate the image and set the
//! boot partition. Any failure aborts the update (no boot change) and
//! answers a fixed message. The server allows 2 sockets, and a socket that
//! receives nothing for 30 s is closed; an accepted body must arrive within
//! 120 s and at 16 KiB/s on average from 10 s on. The gate itself
//! (`receive_image`, host-tested) lives in `deckd_panel_logic::ota`; this
//! module provides its body source and its sink (the inactive slot).
//!
//! The upload runs on its own thread (`ota`) as an ESP-IDF async request,
//! so the server task stays free to answer a parallel upload with 409.

use std::ffi::{c_char, CStr};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context as _, Result};
use deckd_panel_logic::ota::{
    check_upload, receive_image, BodySource, ImageSink, Reject, Upload, UploadHeaders,
};
use esp_idf_svc::ota::{EspOta, EspOtaUpdate};
use esp_idf_svc::sys;

include!(concat!(env!("OUT_DIR"), "/ota_pubkey.rs"));

/// Port of the OTA listener.
pub const PORT: u16 = 8080;
/// Seconds a socket may receive nothing before ESP-IDF gives up on it.
const RECV_TIMEOUT_S: u16 = 30;
/// Open client sockets the server allows.
const MAX_SOCKETS: u16 = 2;
/// Bytes read from the socket per `httpd_req_recv`.
const CHUNK: usize = 4096;
/// Header values longer than this count as invalid.
const HEADER_BUF: usize = 160;
/// Stack of the server task (only the header checks run on it).
const SERVER_STACK: usize = 6144;
/// Stack of the upload thread (ed25519 verify, flash writes).
const WORKER_STACK: usize = 12 * 1024;
/// Stack of the thread that marks the running image valid.
const CONFIRM_STACK: usize = 6144;
/// Time between the 200 answer and the reboot.
const REBOOT_DELAY: Duration = Duration::from_secs(1);
/// How often the confirm thread checks for Wi-Fi.
const WIFI_POLL: Duration = Duration::from_millis(500);
/// Feature `pending-hold-test`: how long the image stays pending after the
/// listener is bound and Wi-Fi is up.
const PENDING_HOLD: Duration = Duration::from_secs(30);

/// Set once the running image is marked valid; until then uploads get 503.
static READY: AtomicBool = AtomicBool::new(false);
/// Held from accepted headers until the upload fails, or for good once it
/// succeeded (the panel reboots).
static BUSY: AtomicBool = AtomicBool::new(false);
/// Hands accepted uploads to the `ota` thread.
static JOBS: OnceLock<SyncSender<Job>> = OnceLock::new();

/// An accepted upload: the async copy of the request and its checked
/// headers.
struct Job {
    req: *mut sys::httpd_req_t,
    upload: Upload,
}

// SAFETY: `req` is an async request copy (`httpd_req_async_handler_begin`).
// Nothing but the job's single owner touches it until
// `httpd_req_async_handler_complete` frees it in `finish`.
unsafe impl Send for Job {}

/// Log version, git sha, running slot and its OTA state.
pub fn log_boot() {
    let version = running_version().unwrap_or_else(|| "unknown".to_owned());
    // SAFETY: plain query; returns a pointer into the static partition table
    // or null.
    let part = unsafe { sys::esp_ota_get_running_partition() };
    if part.is_null() {
        log::info!(
            "deckd-panel {version} ({}), running partition unknown",
            env!("DECKPANEL_GIT_SHA")
        );
        return;
    }
    // SAFETY: non-null, points into the static partition table; the label
    // is NUL-terminated (ESP-IDF guarantee).
    let label = unsafe { CStr::from_ptr((*part).label.as_ptr()) }.to_string_lossy();
    let mut state: sys::esp_ota_img_states_t = 0;
    // SAFETY: `part` is a valid app partition, `state` a valid out pointer.
    let err = unsafe { sys::esp_ota_get_state_partition(part, &raw mut state) };
    let state = if err == sys::ESP_OK {
        state_name(state)
    } else {
        "no otadata entry"
    };
    log::info!(
        "deckd-panel {version} ({}), slot {label}, state {state}",
        env!("DECKPANEL_GIT_SHA")
    );
}

fn state_name(state: sys::esp_ota_img_states_t) -> &'static str {
    match state {
        sys::esp_ota_img_states_t_ESP_OTA_IMG_NEW => "new",
        sys::esp_ota_img_states_t_ESP_OTA_IMG_PENDING_VERIFY => "pending verify",
        sys::esp_ota_img_states_t_ESP_OTA_IMG_VALID => "valid",
        sys::esp_ota_img_states_t_ESP_OTA_IMG_INVALID => "invalid",
        sys::esp_ota_img_states_t_ESP_OTA_IMG_ABORTED => "aborted",
        sys::esp_ota_img_states_t_ESP_OTA_IMG_UNDEFINED => "undefined",
        _ => "unknown",
    }
}

/// The running image's `esp_app_desc` version, or `None` when it is not
/// UTF-8 or not NUL-terminated.
fn running_version() -> Option<String> {
    // SAFETY: returns a pointer to the static descriptor of the running app.
    let desc = unsafe { sys::esp_app_get_description() };
    if desc.is_null() {
        return None;
    }
    // SAFETY: non-null pointer to a static `esp_app_desc_t`.
    let field = unsafe { (*desc).version };
    let bytes: Vec<u8> = field
        .iter()
        .map(|c| u8::from_ne_bytes(c.to_ne_bytes()))
        .collect();
    let text = CStr::from_bytes_until_nul(&bytes).ok()?.to_str().ok()?;
    Some(text.to_owned())
}

/// Bind the listener on [`PORT`] with `POST /ota` as its only handler,
/// start the upload thread, and the thread that marks the running image
/// valid once `wifi_up` is set. Call after the display is up and Wi-Fi is
/// started.
///
/// # Errors
/// Fails when a thread cannot be spawned or the server cannot start or
/// register its handler; the image then stays pending (rolled back on the
/// next reset).
pub fn start(wifi_up: Arc<AtomicBool>) -> Result<()> {
    let (tx, rx) = mpsc::sync_channel(1);
    JOBS.set(tx).map_err(|_| anyhow!("started twice"))?;
    thread::Builder::new()
        .name("ota".into())
        .stack_size(WORKER_STACK)
        .spawn(move || worker(&rx))
        .context("start ota thread")?;

    let config = sys::httpd_config_t {
        task_priority: 5,
        stack_size: SERVER_STACK,
        core_id: i32::MAX, // tskNO_AFFINITY
        task_caps: sys::MALLOC_CAP_INTERNAL | sys::MALLOC_CAP_8BIT,
        server_port: PORT,
        ctrl_port: u16::try_from(sys::ESP_HTTPD_DEF_CTRL_PORT).context("ctrl port")?,
        max_open_sockets: MAX_SOCKETS,
        max_uri_handlers: 1,
        max_resp_headers: 4,
        backlog_conn: 2,
        // With both sockets taken, a new connection closes the least
        // recently used one, so idle connections cannot lock the listener
        // out. ESP-IDF skips sessions that run an async request (the upload
        // on the `ota` thread; httpd_sess.c, HTTPD_TASK_FIND_LOWEST_LRU).
        lru_purge_enable: true,
        recv_wait_timeout: RECV_TIMEOUT_S,
        send_wait_timeout: 5,
        ..Default::default()
    };
    let mut server: sys::httpd_handle_t = ptr::null_mut();
    // SAFETY: valid config and out pointer; the server runs for the life of
    // the firmware and is never stopped.
    sys::esp!(unsafe { sys::httpd_start(&raw mut server, &raw const config) })
        .context("start http server")?;
    let uri = sys::httpd_uri_t {
        uri: c"/ota".as_ptr(),
        method: sys::http_method_HTTP_POST,
        handler: Some(handle_post),
        user_ctx: ptr::null_mut(),
    };
    // SAFETY: `server` was just started; ESP-IDF copies the URI string.
    sys::esp!(unsafe { sys::httpd_register_uri_handler(server, &raw const uri) })
        .context("register POST /ota")?;
    log::info!("ota: listening on port {PORT} (POST /ota)");

    thread::Builder::new()
        .name("ota-confirm".into())
        .stack_size(CONFIRM_STACK)
        .spawn(move || confirm(&wifi_up))
        .context("start ota-confirm thread")?;
    Ok(())
}

/// Wait for Wi-Fi, then mark the running image valid and open uploads.
fn confirm(wifi_up: &AtomicBool) {
    while !wifi_up.load(Ordering::Acquire) {
        thread::sleep(WIFI_POLL);
    }
    if cfg!(feature = "pending-hold-test") {
        log::warn!(
            "ota: pending-hold-test: image stays pending for {} s",
            PENDING_HOLD.as_secs()
        );
        thread::sleep(PENDING_HOLD);
    }
    match EspOta::new().and_then(|mut ota| ota.mark_running_slot_valid()) {
        Ok(()) => {
            READY.store(true, Ordering::Release);
            log::info!("ota: running image marked valid, uploads open");
        }
        Err(err) => log::error!("ota: mark valid failed: {err}, uploads stay closed"),
    }
}

/// `POST /ota` on the server task: gate, header checks, then hand the
/// request to the `ota` thread as an async request.
unsafe extern "C" fn handle_post(req: *mut sys::httpd_req_t) -> sys::esp_err_t {
    if let Err(reject) = accept(req) {
        log::warn!(
            "ota: refused: {} {}",
            reject.status(),
            reject.body().trim_end()
        );
        // SAFETY: `req` is the live request of this handler call.
        unsafe { respond(req, reject.status_line(), reject.body()) };
        // A failing handler makes ESP-IDF close the socket at once instead
        // of reading the rest of the body on the server task (a slow client
        // could hold it for long).
        return sys::ESP_FAIL;
    }
    sys::ESP_OK
}

fn accept(req: *mut sys::httpd_req_t) -> Result<(), Reject> {
    if !READY.load(Ordering::Acquire) {
        return Err(Reject::Pending);
    }
    if BUSY
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return Err(Reject::Busy);
    }
    let result = begin(req);
    if result.is_err() {
        BUSY.store(false, Ordering::Release);
    }
    result
}

/// Check the headers and pass the request to the `ota` thread. On `Ok` the
/// thread (or this function, if the hand-over failed) has answered.
fn begin(req: *mut sys::httpd_req_t) -> Result<(), Reject> {
    let mut len_buf = [0u8; HEADER_BUF];
    let mut sig_buf = [0u8; HEADER_BUF];
    let mut te_buf = [0u8; HEADER_BUF];
    let headers = UploadHeaders {
        content_length: header(req, c"Content-Length", &mut len_buf),
        transfer_encoding: header(req, c"Transfer-Encoding", &mut te_buf).is_some(),
        signature: header(req, c"X-Deckpanel-Signature", &mut sig_buf),
    };
    let upload = check_upload(&headers, slot_size()?)?;
    // SAFETY: `req` is the live request of this handler call.
    if unsafe { (*req).content_len } != upload.len {
        return Err(Reject::Length);
    }
    log::info!("ota: upload of {} bytes started", upload.len);
    let mut copy: *mut sys::httpd_req_t = ptr::null_mut();
    // SAFETY: `req` is live; on success `copy` is a heap copy we own until
    // `httpd_req_async_handler_complete`.
    sys::esp!(unsafe { sys::httpd_req_async_handler_begin(req, &raw mut copy) })
        .map_err(|_| Reject::Internal)?;
    let job = Job { req: copy, upload };
    let Some(jobs) = JOBS.get() else {
        // SAFETY: the copy is ours and not handed over.
        unsafe { finish(job.req, Err(Reject::Internal)) };
        BUSY.store(false, Ordering::Release);
        return Ok(());
    };
    if let Err(TrySendError::Full(job) | TrySendError::Disconnected(job)) = jobs.try_send(job) {
        // SAFETY: the send failed, so the copy is still ours.
        unsafe { finish(job.req, Err(Reject::Internal)) };
        BUSY.store(false, Ordering::Release);
    }
    Ok(())
}

/// A request header: `None` when absent, `Some("")` when longer than
/// [`HEADER_BUF`] or not UTF-8 (which every check rejects).
fn header<'b>(req: *mut sys::httpd_req_t, name: &CStr, buf: &'b mut [u8]) -> Option<&'b str> {
    // SAFETY: `req` is the live request of this handler call, `name` is
    // NUL-terminated, `buf` is writable for its length.
    let err = unsafe {
        sys::httpd_req_get_hdr_value_str(
            req,
            name.as_ptr(),
            buf.as_mut_ptr().cast::<c_char>(),
            buf.len(),
        )
    };
    if err == sys::ESP_ERR_NOT_FOUND {
        return None;
    }
    if err != sys::ESP_OK {
        return Some("");
    }
    Some(
        CStr::from_bytes_until_nul(buf)
            .ok()
            .and_then(|text| text.to_str().ok())
            .unwrap_or(""),
    )
}

/// Size of the slot the next update goes to.
fn slot_size() -> Result<usize, Reject> {
    // SAFETY: plain query; returns a pointer into the static partition table
    // or null.
    let part = unsafe { sys::esp_ota_get_next_update_partition(ptr::null()) };
    if part.is_null() {
        return Err(Reject::Internal);
    }
    // SAFETY: non-null pointer into the static partition table.
    usize::try_from(unsafe { (*part).size }).map_err(|_| Reject::Internal)
}

/// The `ota` thread: one upload at a time.
fn worker(jobs: &Receiver<Job>) {
    for job in jobs {
        let outcome = receive(job.req, &job.upload);
        let applied = outcome.is_ok();
        match &outcome {
            Ok(version) => log::info!("ota: {version} written and set to boot, rebooting"),
            Err(reject) => log::warn!(
                "ota: update aborted: {} {}",
                reject.status(),
                reject.body().trim_end()
            ),
        }
        // SAFETY: the job's request copy is owned by this thread.
        unsafe { finish(job.req, outcome.map(|_| ())) };
        if applied {
            thread::sleep(REBOOT_DELAY);
            // SAFETY: plain restart; the new boot partition is set.
            unsafe { sys::esp_restart() };
        }
        BUSY.store(false, Ordering::Release);
    }
}

/// Run the gate of `deckd_panel_logic::ota::receive_image` (stream + hash,
/// signature, version, deadline and minimum rate) with the request body as
/// the source and the inactive slot as the sink. Returns the new version.
fn receive(req: *mut sys::httpd_req_t, upload: &Upload) -> Result<String, Reject> {
    let running = running_version().ok_or(Reject::Internal)?;
    let started = Instant::now();
    // SAFETY: plain query; a pointer into the static partition table or
    // null. EspOta writes to the same partition.
    let part = unsafe { sys::esp_ota_get_next_update_partition(ptr::null()) };
    if part.is_null() {
        return Err(Reject::Internal);
    }
    let mut ota = EspOta::new().map_err(|_| Reject::Internal)?;
    let size = usize::try_from(sys::OTA_WITH_SEQUENTIAL_WRITES).map_err(|_| Reject::Internal)?;
    // Sequential writes: each sector is erased as the data reaches it.
    let update = ota
        .initiate_update_with_known_size(size)
        .map_err(|_| Reject::Internal)?;
    let mut buf = vec![0u8; CHUNK];
    receive_image(
        &mut HttpBody(req),
        SlotSink { update, part },
        upload,
        &running,
        &OTA_PUBKEY,
        &|| started.elapsed(),
        &mut buf,
    )
}

/// The body of the async request copy owned by the `ota` thread.
struct HttpBody(*mut sys::httpd_req_t);

impl BodySource for HttpBody {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, Reject> {
        // SAFETY: the request copy is owned by the `ota` thread for the whole
        // upload; `buf` is writable for its length.
        let got =
            unsafe { sys::httpd_req_recv(self.0, buf.as_mut_ptr().cast::<c_char>(), buf.len()) };
        if got == sys::HTTPD_SOCK_ERR_TIMEOUT {
            return Err(Reject::Timeout);
        }
        usize::try_from(got).map_err(|_| Reject::Image)
    }
}

/// The update of the inactive slot (`part`, the partition `update` writes).
struct SlotSink<'a> {
    update: EspOtaUpdate<'a>,
    part: *const sys::esp_partition_t,
}

impl ImageSink for SlotSink<'_> {
    fn write(&mut self, chunk: &[u8]) -> Result<(), Reject> {
        self.update.write(chunk).map_err(|_| Reject::Image)
    }

    /// Abort, then erase the image header, so a half-written or rejected
    /// image can never be booted (not even as the bootloader's fallback).
    fn abort(self) {
        if let Err(err) = self.update.abort() {
            log::warn!("ota: abort: {err}");
        }
        erase_head(self.part);
    }

    /// `esp_ota_end` checks the image (magic, segments, appended SHA-256),
    /// then the boot partition is set. If that fails the header is erased.
    fn complete(self) -> Result<(), Reject> {
        let part = self.part;
        self.update.complete().map_err(|_| {
            erase_head(part);
            Reject::Image
        })
    }
}

/// Bytes erased at the start of an aborted slot: one flash sector, which
/// holds the image header (magic 0xE9).
const ERASE_HEAD: usize = 4096;

/// Erase the first sector of `part` and log the first word read back
/// (`0xffffffff` when erased).
fn erase_head(part: *const sys::esp_partition_t) {
    // SAFETY: `part` is the non-null update partition from the static
    // partition table; no update is open on it any more.
    let erased = sys::esp!(unsafe { sys::esp_partition_erase_range(part, 0, ERASE_HEAD) });
    if let Err(err) = erased {
        log::error!("ota: erase of the aborted image failed: {err}");
        return;
    }
    let mut word = [0u8; 4];
    // SAFETY: as above; `word` is writable for 4 bytes.
    let read = sys::esp!(unsafe {
        sys::esp_partition_read(part, 0, word.as_mut_ptr().cast(), word.len())
    });
    match read {
        Ok(()) => log::info!(
            "ota: aborted image erased, slot head now {:#010x}",
            u32::from_le_bytes(word)
        ),
        Err(err) => log::warn!("ota: aborted image erased, read back failed: {err}"),
    }
}

/// Answer an async request, close its socket and free it.
///
/// # Safety
/// `req` is an async request copy owned by the caller; it is freed here and
/// must not be used afterwards.
unsafe fn finish(req: *mut sys::httpd_req_t, outcome: Result<(), Reject>) {
    // SAFETY: caller contract.
    unsafe {
        match outcome {
            Ok(()) => respond(req, c"200 OK", "ota: update applied, rebooting\n"),
            Err(reject) => respond(req, reject.status_line(), reject.body()),
        }
        // Uploads never keep the connection: leftover bytes of a failed
        // body must not be parsed as a new request. The close is queued
        // while the request still owns the socket, so it cannot hit a new
        // connection that reuses the fd after the complete.
        let fd = sys::httpd_req_to_sockfd(req);
        if fd >= 0 {
            if let Err(err) = sys::esp!(sys::httpd_sess_trigger_close((*req).handle, fd)) {
                log::warn!("ota: close socket: {err}");
            }
        }
        if let Err(err) = sys::esp!(sys::httpd_req_async_handler_complete(req)) {
            log::warn!("ota: complete async request: {err}");
        }
    }
}

/// Send a complete plain-text response with `Connection: close`.
///
/// # Safety
/// `req` is a live request: the current handler's, or an async copy the
/// caller owns.
unsafe fn respond(req: *mut sys::httpd_req_t, status: &'static CStr, body: &'static str) {
    let Ok(len) = isize::try_from(body.len()) else {
        return;
    };
    // SAFETY: caller contract; status, type and header strings are static
    // and NUL-terminated, `body` is valid for `len` bytes.
    let sent = unsafe {
        sys::httpd_resp_set_status(req, status.as_ptr());
        sys::httpd_resp_set_type(req, c"text/plain".as_ptr());
        sys::httpd_resp_set_hdr(req, c"Connection".as_ptr(), c"close".as_ptr());
        sys::httpd_resp_send(req, body.as_ptr().cast::<c_char>(), len)
    };
    if let Err(err) = sys::esp!(sent) {
        log::warn!("ota: send response: {err}");
    }
}
