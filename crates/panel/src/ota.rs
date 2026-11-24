//! OTA image signature and version check (threat model A3, A9).
//!
//! An image is applied only when an ed25519 signature over the SHA-256 of the
//! whole image file verifies against the compiled-in public key, and its
//! version is strictly greater than the running one.

use std::time::Duration;

use ed25519_dalek::{Signature, VerifyingKey};
use sha2::{Digest, Sha256};

use crate::config::PanelError;

/// Streaming SHA-256 over the received image bytes.
pub struct ImageHasher(Sha256);

impl ImageHasher {
    /// A hasher with no input yet.
    #[must_use]
    pub fn new() -> Self {
        Self(Sha256::new())
    }

    /// Feed the next chunk of the image.
    pub fn update(&mut self, bytes: &[u8]) {
        self.0.update(bytes);
    }

    /// The 32-byte digest of everything fed so far.
    #[must_use]
    pub fn finish(self) -> [u8; 32] {
        self.0.finalize().into()
    }
}

impl Default for ImageHasher {
    fn default() -> Self {
        Self::new()
    }
}

/// Verify the ed25519 signature `sig` over the 32-byte image `digest` with
/// `pubkey` (strict verification: weak keys and malleable signatures are
/// rejected).
///
/// # Errors
///
/// [`PanelError::Signature`] when the key is invalid or the signature does
/// not verify.
pub fn verify(digest: &[u8; 32], sig: &[u8; 64], pubkey: &[u8; 32]) -> Result<(), PanelError> {
    let key = VerifyingKey::from_bytes(pubkey).map_err(|_| PanelError::Signature)?;
    let sig = Signature::from_bytes(sig);
    key.verify_strict(digest, &sig)
        .map_err(|_| PanelError::Signature)
}

/// Whether `candidate` may replace `running`: both must be `X.Y.Z` (three
/// non-empty decimal parts, no prefix, pre-release or build suffix) and
/// `candidate` must be strictly greater. Anything unparseable fails closed.
/// A same-version reinstall goes over USB.
#[must_use]
pub fn accept_version(running: &str, candidate: &str) -> bool {
    match (parse_version(running), parse_version(candidate)) {
        (Some(running), Some(candidate)) => candidate > running,
        _ => false,
    }
}

fn parse_version(text: &str) -> Option<(u64, u64, u64)> {
    let mut parts = text.split('.').map(|part| {
        if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
            None
        } else {
            part.parse::<u64>().ok()
        }
    });
    let major = parts.next()??;
    let minor = parts.next()??;
    let patch = parts.next()??;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

/// Offset of `esp_app_desc_t` in an app image file: the 24-byte image header
/// plus the 8-byte header of the first segment (ESP-IDF puts the descriptor
/// first in the first segment, `.rodata_desc`).
pub const APP_DESC_OFFSET: usize = 32;
/// First byte of an ESP app image (`ESP_IMAGE_HEADER_MAGIC`).
const IMAGE_MAGIC: u8 = 0xE9;
/// `ESP_APP_DESC_MAGIC_WORD`, little endian at the start of the descriptor.
const APP_DESC_MAGIC: u32 = 0xABCD_5432;
/// `version` follows `magic_word`, `secure_version` and `reserv1[2]`.
const VERSION_OFFSET: usize = APP_DESC_OFFSET + 16;
/// `char version[32]`, NUL-terminated.
const VERSION_LEN: usize = 32;
/// Bytes of the image start that hold everything [`image_version`] reads.
pub const IMAGE_HEAD_LEN: usize = VERSION_OFFSET + VERSION_LEN;

/// The `version` of the app descriptor in the first bytes of an app image
/// file, or `None` when the bytes are too short, either magic is wrong, the
/// field has no NUL terminator, is empty, or is not UTF-8 (fail closed).
#[must_use]
pub fn image_version(head: &[u8]) -> Option<&str> {
    if head.len() < IMAGE_HEAD_LEN || head.first() != Some(&IMAGE_MAGIC) {
        return None;
    }
    let magic: [u8; 4] = head
        .get(APP_DESC_OFFSET..APP_DESC_OFFSET + 4)?
        .try_into()
        .ok()?;
    if u32::from_le_bytes(magic) != APP_DESC_MAGIC {
        return None;
    }
    let field = head.get(VERSION_OFFSET..VERSION_OFFSET + VERSION_LEN)?;
    let end = field.iter().position(|&b| b == 0)?;
    let version = std::str::from_utf8(field.get(..end)?).ok()?;
    (!version.is_empty()).then_some(version)
}

/// Keeps the first [`IMAGE_HEAD_LEN`] bytes of a streamed image, whatever
/// the chunk sizes.
pub struct ImageHead {
    buf: [u8; IMAGE_HEAD_LEN],
    len: usize,
}

impl ImageHead {
    /// An empty head.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            buf: [0; IMAGE_HEAD_LEN],
            len: 0,
        }
    }

    /// Take what is still missing of the head from the next chunk.
    pub fn feed(&mut self, chunk: &[u8]) {
        let Some(free) = self.buf.get_mut(self.len..) else {
            return;
        };
        let take = free.len().min(chunk.len());
        if let (Some(dst), Some(src)) = (free.get_mut(..take), chunk.get(..take)) {
            dst.copy_from_slice(src);
            self.len += take;
        }
    }

    /// [`image_version`] of the bytes kept so far.
    #[must_use]
    pub fn version(&self) -> Option<&str> {
        image_version(self.buf.get(..self.len)?)
    }
}

impl Default for ImageHead {
    fn default() -> Self {
        Self::new()
    }
}

/// Why `POST /ota` was refused. Each reason has a fixed status and body; no
/// request data ever goes into a response or the log (threat model A5, A8).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reject {
    /// The running image is not marked valid yet.
    Pending,
    /// Another update is in progress (or done and rebooting).
    Busy,
    /// `Content-Length` missing, not a plain decimal, smaller than an image
    /// head, or the body is chunked.
    Length,
    /// `Content-Length` larger than the OTA slot.
    TooLarge,
    /// `X-Deckpanel-Signature` missing or not 128 hex characters.
    SignatureHeader,
    /// The signature does not verify over the received image.
    Signature,
    /// The image's version is not strictly greater than the running one, or
    /// unreadable.
    Version,
    /// ESP-IDF refused the image (bad magic, checksum or SHA-256), or the
    /// body ended early.
    Image,
    /// No byte arrived for the receive timeout.
    Timeout,
    /// The body broke [`UPLOAD_DEADLINE`] or [`MIN_RATE`].
    Slow,
    /// Flash or server error on the panel.
    Internal,
}

impl Reject {
    /// HTTP status code.
    #[must_use]
    pub const fn status(self) -> u16 {
        match self {
            Self::Pending => 503,
            Self::Busy => 409,
            Self::TooLarge => 413,
            Self::Timeout | Self::Slow => 408,
            Self::Internal => 500,
            Self::Length
            | Self::SignatureHeader
            | Self::Signature
            | Self::Version
            | Self::Image => 400,
        }
    }

    /// Status line for `httpd_resp_set_status`.
    #[must_use]
    pub const fn status_line(self) -> &'static std::ffi::CStr {
        match self {
            Self::Pending => c"503 Service Unavailable",
            Self::Busy => c"409 Conflict",
            Self::TooLarge => c"413 Payload Too Large",
            Self::Timeout | Self::Slow => c"408 Request Timeout",
            Self::Internal => c"500 Internal Server Error",
            Self::Length
            | Self::SignatureHeader
            | Self::Signature
            | Self::Version
            | Self::Image => c"400 Bad Request",
        }
    }

    /// Fixed response body.
    #[must_use]
    pub const fn body(self) -> &'static str {
        match self {
            Self::Pending => "ota: running image not verified yet\n",
            Self::Busy => "ota: update in progress\n",
            Self::Length => "ota: Content-Length missing or invalid\n",
            Self::TooLarge => "ota: image larger than the OTA slot\n",
            Self::SignatureHeader => "ota: X-Deckpanel-Signature missing or invalid\n",
            Self::Signature => "ota: signature invalid\n",
            Self::Version => "ota: version not newer than the running one\n",
            Self::Image => "ota: image invalid\n",
            Self::Timeout => "ota: receive timeout\n",
            Self::Slow => "ota: upload too slow\n",
            Self::Internal => "ota: internal error\n",
        }
    }
}

/// The headers of a `POST /ota` that [`check_upload`] looks at.
pub struct UploadHeaders<'a> {
    /// `Content-Length`, if present.
    pub content_length: Option<&'a str>,
    /// Whether a `Transfer-Encoding` header is present.
    pub transfer_encoding: bool,
    /// `X-Deckpanel-Signature`, if present.
    pub signature: Option<&'a str>,
}

/// An upload that passed [`check_upload`]: read exactly `len` bytes.
#[derive(Debug, PartialEq, Eq)]
pub struct Upload {
    /// Body length from `Content-Length`.
    pub len: usize,
    /// The ed25519 signature from `X-Deckpanel-Signature`.
    pub signature: [u8; 64],
}

/// Decide from the headers alone, before anything is written, whether an
/// upload may start (threat model A8): `Content-Length` must be a plain
/// decimal from [`IMAGE_HEAD_LEN`] up to `slot_size`, no
/// `Transfer-Encoding`, and a signature of 128 hex characters.
///
/// # Errors
///
/// [`Reject::Length`], [`Reject::TooLarge`] or [`Reject::SignatureHeader`].
pub fn check_upload(headers: &UploadHeaders<'_>, slot_size: usize) -> Result<Upload, Reject> {
    if headers.transfer_encoding {
        return Err(Reject::Length);
    }
    let text = headers.content_length.ok_or(Reject::Length)?.trim();
    if text.is_empty() || text.len() > 19 || !text.bytes().all(|b| b.is_ascii_digit()) {
        return Err(Reject::Length);
    }
    let len: u64 = text.parse().map_err(|_| Reject::Length)?;
    let slot = u64::try_from(slot_size).map_err(|_| Reject::Internal)?;
    if len > slot {
        return Err(Reject::TooLarge);
    }
    let len = usize::try_from(len).map_err(|_| Reject::TooLarge)?;
    if len < IMAGE_HEAD_LEN {
        return Err(Reject::Length);
    }
    let signature = parse_signature(headers.signature.ok_or(Reject::SignatureHeader)?)
        .ok_or(Reject::SignatureHeader)?;
    Ok(Upload { len, signature })
}

/// Where the received image goes (the inactive OTA slot on the panel).
/// Exactly one of [`ImageSink::abort`] and [`ImageSink::complete`] is
/// called, and `complete` only after the signature and the version passed.
pub trait ImageSink {
    /// Write the next chunk.
    ///
    /// # Errors
    /// The rejection to answer (the upload is then aborted).
    fn write(&mut self, chunk: &[u8]) -> Result<(), Reject>;

    /// Drop the update; the boot partition stays as it is.
    fn abort(self);

    /// Finish the image and make it the boot image.
    ///
    /// # Errors
    /// The rejection to answer; the sink cleans up after itself.
    fn complete(self) -> Result<(), Reject>;
}

/// The request body of an accepted upload.
pub trait BodySource {
    /// Read up to `buf.len()` bytes; `Ok(0)` means the client closed.
    ///
    /// # Errors
    /// [`Reject::Timeout`] when nothing arrived for the receive timeout, or
    /// any other rejection for a socket error.
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, Reject>;
}

/// The whole body must arrive within this time (threat model A8).
pub const UPLOAD_DEADLINE: Duration = Duration::from_secs(120);
/// After this time the body must have arrived at [`MIN_RATE`] on average.
pub const RATE_GRACE: Duration = Duration::from_secs(10);
/// Minimum average rate in bytes per second, from [`RATE_GRACE`] on.
pub const MIN_RATE: u64 = 16 * 1024;

/// Whether an upload that received `received` bytes after `elapsed` may go
/// on: within [`UPLOAD_DEADLINE`], and from [`RATE_GRACE`] on at
/// [`MIN_RATE`] on average.
///
/// # Errors
/// [`Reject::Slow`] when either limit is broken.
pub fn check_progress(elapsed: Duration, received: usize) -> Result<(), Reject> {
    if elapsed > UPLOAD_DEADLINE {
        return Err(Reject::Slow);
    }
    if elapsed >= RATE_GRACE {
        let received = u128::try_from(received).map_err(|_| Reject::Internal)?;
        // received / elapsed_s >= MIN_RATE, without division.
        if received * 1000 < u128::from(MIN_RATE) * elapsed.as_millis() {
            return Err(Reject::Slow);
        }
    }
    Ok(())
}

/// Receive an accepted upload: stream exactly `upload.len` body bytes into
/// `sink` while hashing them, then verify the signature against `pubkey`
/// (A3), then the image's version against `running` (A9), and only when
/// both pass `complete` the sink. Every failure aborts the sink. `elapsed`
/// is the time since the upload started ([`check_progress`] after every
/// read). Returns the new version.
///
/// # Errors
/// The rejection to answer.
pub fn receive_image<B: BodySource, S: ImageSink>(
    body: &mut B,
    mut sink: S,
    upload: &Upload,
    running: &str,
    pubkey: &[u8; 32],
    elapsed: &dyn Fn() -> Duration,
    buf: &mut [u8],
) -> Result<String, Reject> {
    match gate(body, &mut sink, upload, running, pubkey, elapsed, buf) {
        Ok(version) => {
            sink.complete()?;
            Ok(version)
        }
        Err(reject) => {
            sink.abort();
            Err(reject)
        }
    }
}

fn gate<B: BodySource, S: ImageSink>(
    body: &mut B,
    sink: &mut S,
    upload: &Upload,
    running: &str,
    pubkey: &[u8; 32],
    elapsed: &dyn Fn() -> Duration,
    buf: &mut [u8],
) -> Result<String, Reject> {
    if buf.is_empty() {
        return Err(Reject::Internal);
    }
    let mut hasher = ImageHasher::new();
    let mut head = ImageHead::new();
    let mut received = 0usize;
    while received < upload.len {
        let want = (upload.len - received).min(buf.len());
        let chunk = buf.get_mut(..want).ok_or(Reject::Internal)?;
        let got = body.read(chunk)?;
        if got == 0 {
            return Err(Reject::Image);
        }
        let data = chunk.get(..got).ok_or(Reject::Internal)?;
        hasher.update(data);
        head.feed(data);
        sink.write(data)?;
        received += got;
        check_progress(elapsed(), received)?;
    }
    verify(&hasher.finish(), &upload.signature, pubkey).map_err(|_| Reject::Signature)?;
    let candidate = head.version().ok_or(Reject::Version)?;
    if !accept_version(running, candidate) {
        return Err(Reject::Version);
    }
    Ok(candidate.to_owned())
}

fn parse_signature(hex: &str) -> Option<[u8; 64]> {
    let (pairs, rest) = hex.trim().as_bytes().as_chunks::<2>();
    if pairs.len() != 64 || !rest.is_empty() {
        return None;
    }
    let mut sig = [0u8; 64];
    for (out, [hi, lo]) in sig.iter_mut().zip(pairs) {
        *out = (nibble(*hi)? << 4) | nibble(*lo)?;
    }
    Some(sig)
}

fn nibble(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}
