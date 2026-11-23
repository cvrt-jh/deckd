//! OTA image signature and version check (threat model A3, A9).
//!
//! An image is applied only when an ed25519 signature over the SHA-256 of the
//! whole image file verifies against the compiled-in public key, and its
//! version is strictly greater than the running one.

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
