//! Config download helpers (threat model A1, A2): the URL the panel fetches
//! its config from, and a body reader that stops at the size cap.
//!
//! The firmware's HTTP client feeds [`read_capped`] through a closure, so the
//! cap is enforced here on the bytes actually received, never on the
//! server's `Content-Length`.

use crate::config::{HaOrigin, PanelError, MAX_CONFIG_BYTES};

/// Largest chunk [`read_capped`] asks the reader for at once.
pub const READ_CHUNK: usize = 1024;

/// Why [`read_capped`] stopped.
#[derive(Debug, PartialEq, Eq)]
pub enum CappedReadError<E> {
    /// More than the cap arrived; reading stopped at cap + 1 bytes.
    TooLarge,
    /// The reader failed.
    Read(E),
}

/// URL of a panel's config: `{HA origin}/local/deckpanel/{panel_name}.toml`.
///
/// The origin comes from [`HaOrigin`] (scheme, host and port; a path in
/// `ha_url` is dropped, as for `${HA_URL}`). The panel name must look like
/// the one `tools/provision.sh` accepts (lowercase letters, digits and
/// dashes, starting with a letter or digit, at most 31), so it can never add
/// a path segment, query or another host.
///
/// # Errors
/// [`PanelError::HaUrl`] for an unusable HA URL, [`PanelError::PanelName`]
/// for an invalid panel name.
pub fn config_url(ha_url: &str, panel_name: &str) -> Result<String, PanelError> {
    let origin = HaOrigin::parse(ha_url)?;
    if !valid_panel_name(panel_name) {
        return Err(PanelError::PanelName);
    }
    Ok(format!(
        "{}/local/deckpanel/{panel_name}.toml",
        origin.prefix()
    ))
}

/// `^[a-z0-9][a-z0-9-]{0,30}$`, the rule of `tools/provision.sh`.
fn valid_panel_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    let Some(first) = bytes.first() else {
        return false;
    };
    let allowed = |b: &u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    bytes.len() <= 31 && allowed(first) && bytes.iter().all(|b| allowed(b) || *b == b'-')
}

/// Read a body through `read` (like `std::io::Read::read`: fill the buffer,
/// return the count, `0` at the end) and stop as soon as more than
/// [`MAX_CONFIG_BYTES`] arrived.
///
/// See [`read_capped_to`].
///
/// # Errors
/// [`CappedReadError::TooLarge`] past the cap, [`CappedReadError::Read`]
/// when `read` fails.
pub fn read_capped<E>(
    read: impl FnMut(&mut [u8]) -> Result<usize, E>,
) -> Result<Vec<u8>, CappedReadError<E>> {
    read_capped_to(read, MAX_CONFIG_BYTES)
}

/// [`read_capped`] with an explicit cap.
///
/// Each call asks for at most [`READ_CHUNK`] bytes and never for more than
/// one byte past the cap, so the buffer never holds more than `cap + 1`
/// bytes and an endless body costs at most `cap / READ_CHUNK + 2` calls.
///
/// # Errors
/// As [`read_capped`].
pub fn read_capped_to<E>(
    mut read: impl FnMut(&mut [u8]) -> Result<usize, E>,
    cap: usize,
) -> Result<Vec<u8>, CappedReadError<E>> {
    let mut body = Vec::new();
    let mut chunk = [0u8; READ_CHUNK];
    loop {
        // Room up to one byte past the cap: that byte proves the body is
        // too large without reading any further.
        let room = (cap + 1 - body.len()).min(READ_CHUNK);
        let n = read(&mut chunk[..room]).map_err(CappedReadError::Read)?;
        if n == 0 {
            return Ok(body);
        }
        body.extend_from_slice(&chunk[..n.min(room)]);
        if body.len() > cap {
            return Err(CappedReadError::TooLarge);
        }
    }
}
