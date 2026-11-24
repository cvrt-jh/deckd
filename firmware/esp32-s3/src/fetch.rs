//! Download the panel config from HA's `/local/` folder (threat model A1,
//! A2).
//!
//! `GET {ha origin}/local/deckpanel/{panel_name}.toml` without the HA token
//! (`/local/` needs none). Redirects are never followed
//! (`follow_redirects_policy: FollowNone`; esp-idf-svc only follows them
//! itself, ESP-IDF's own auto-redirect runs in `esp_http_client_perform`,
//! which is not used), and any status but 200 is an error. The body is read
//! in chunks and the download stops one byte past `MAX_CONFIG_BYTES`,
//! whatever `Content-Length` says; a body that ends before its
//! `Content-Length` (or an unfinished chunked body) is an error.
//!
//! Time bound, 10 s from the start: connect uses the 10 s socket timeout;
//! before the headers and before every body read the socket timeout is set
//! to the time left (at least 1 s), and no read starts after the deadline.
//! That alone does not bound a server that drips bytes:
//! `esp_http_client_fetch_headers` and `esp_http_client_read` loop until
//! headers or buffer are complete, and the timeout only limits each single
//! wait. So a watchdog thread shuts the socket down (`shutdown(SHUT_RDWR)`)
//! at the deadline, which ends any blocked read; it is joined before the
//! connection (and with it the socket) is dropped. Name resolution is not
//! covered (the HA URL is an IP address).

use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context as _, Result};
use deckd_panel_logic::config::MAX_CONFIG_BYTES;
use deckd_panel_logic::fetch::{config_url, read_capped, read_timeout, CappedReadError};
use esp_idf_svc::handle::RawHandle as _;
use esp_idf_svc::http::client::{Configuration, EspHttpConnection, FollowRedirectsPolicy};
use esp_idf_svc::http::Method;
use esp_idf_svc::sys;

use crate::settings::Settings;

/// Overall deadline of a download.
pub const TIMEOUT: Duration = Duration::from_secs(10);
/// Stack of the watchdog thread (it only waits and calls `shutdown`).
const WATCHDOG_STACK: usize = 4096;

/// Fetch the raw config bytes.
///
/// # Errors
/// `HTTP <status>` for any status but 200, `too large (over 32768 bytes)`,
/// `truncated: <got> of <expected> bytes`, `chunked body incomplete`,
/// `timed out after 10 s`, and connection errors.
pub fn config(settings: &Settings) -> Result<Vec<u8>> {
    let url = config_url(&settings.ha_url, &settings.panel_name).context("config URL")?;
    let mut conn = EspHttpConnection::new(&Configuration {
        timeout: Some(TIMEOUT),
        follow_redirects_policy: FollowRedirectsPolicy::FollowNone,
        ..Default::default()
    })
    .context("create HTTP client")?;
    let start = Instant::now();
    conn.initiate_request(Method::Get, &url, &[])
        .with_context(|| format!("GET {url}"))?;

    // SAFETY: `conn.handle()` is the live client of `conn`, connected by
    // `initiate_request`.
    let socket = unsafe { sys::esp_http_client_get_socket(conn.handle()) };
    if socket < 0 {
        bail!("GET {url}: no socket");
    }
    let shut_rdwr = i32::try_from(sys::SHUT_RDWR).context("SHUT_RDWR out of range")?;
    let (done, done_rx) = mpsc::channel::<()>();
    let deadline = start + TIMEOUT;
    let watchdog = thread::Builder::new()
        .stack_size(WATCHDOG_STACK)
        .spawn(move || {
            let left = deadline.saturating_duration_since(Instant::now());
            match done_rx.recv_timeout(left) {
                Err(RecvTimeoutError::Timeout) => {
                    // SAFETY: the socket is open: `config` joins this thread
                    // before `conn` (which owns the socket) is dropped.
                    // `shutdown` only ends the transfer, it frees nothing.
                    unsafe { sys::lwip_shutdown(socket, shut_rdwr) };
                    true
                }
                Ok(()) | Err(RecvTimeoutError::Disconnected) => false,
            }
        })
        .context("start fetch watchdog")?;

    let result = receive(&mut conn, start);
    // Ends the watchdog's wait (Disconnected), then wait for it, all while
    // `conn` still owns the socket.
    drop(done);
    let fired = watchdog
        .join()
        .map_err(|_| anyhow!("fetch watchdog panicked"))?;
    if fired && result.is_err() {
        bail!("timed out after {} s", TIMEOUT.as_secs());
    }
    result
}

/// Headers, status and body of the open request.
fn receive(conn: &mut EspHttpConnection, start: Instant) -> Result<Vec<u8>> {
    set_timeout_left(conn, start)?;
    conn.initiate_response().context("read response headers")?;
    let status = conn.status();
    if status != 200 {
        bail!("HTTP {status}");
    }
    // SAFETY: `conn.handle()` is the live client of `conn`; both calls only
    // read response state.
    let content_length =
        u64::try_from(unsafe { sys::esp_http_client_get_content_length(conn.handle()) }).ok();
    // SAFETY: as above.
    let chunked = unsafe { sys::esp_http_client_is_chunked_response(conn.handle()) };
    let body = read_capped(
        |buf: &mut [u8]| {
            set_timeout_left(conn, start)?;
            conn.read(buf).map_err(|e| anyhow!("read body: {e}"))
        },
        content_length,
    );
    let body = match body {
        Ok(body) => body,
        Err(CappedReadError::TooLarge) => bail!("too large (over {MAX_CONFIG_BYTES} bytes)"),
        Err(CappedReadError::LengthMismatch { got, expected }) => {
            bail!("truncated: {got} of {expected} bytes")
        }
        Err(CappedReadError::Read(err)) => return Err(err),
    };
    // ESP-IDF also counts a body without Content-Length (until close) as
    // chunked; its end is then the server's FIN.
    // SAFETY: as above.
    if chunked && !unsafe { sys::esp_http_client_is_complete_data_received(conn.handle()) } {
        bail!("chunked body incomplete");
    }
    Ok(body)
}

/// Set the socket timeout to the time left until `start + TIMEOUT` (at
/// least 1 s), or fail once that point has passed.
fn set_timeout_left(conn: &EspHttpConnection, start: Instant) -> Result<()> {
    let Some(left) = read_timeout(start.elapsed(), TIMEOUT) else {
        bail!("timed out after {} s", TIMEOUT.as_secs());
    };
    let ms = i32::try_from(left.as_millis()).context("timeout out of range")?;
    // SAFETY: `conn.handle()` is the live client of `conn`.
    sys::esp!(unsafe { sys::esp_http_client_set_timeout_ms(conn.handle(), ms) })
        .context("set HTTP timeout")?;
    Ok(())
}
