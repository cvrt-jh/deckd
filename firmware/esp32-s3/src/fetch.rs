//! Download the panel config from HA's `/local/` folder (threat model A1,
//! A2).
//!
//! `GET {ha origin}/local/deckpanel/{panel_name}.toml` without the HA token
//! (`/local/` needs none). Redirects are never followed
//! (`follow_redirects_policy: FollowNone`; esp-idf-svc only follows them
//! itself, ESP-IDF's own auto-redirect runs in `esp_http_client_perform`,
//! which is not used), and any status but 200 is an error. The body is read
//! in chunks and the download stops one byte past `MAX_CONFIG_BYTES`,
//! whatever `Content-Length` says. The whole download has a 10 s deadline.

use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context as _, Result};
use deckd_panel_logic::config::MAX_CONFIG_BYTES;
use deckd_panel_logic::fetch::{config_url, read_capped, CappedReadError};
use esp_idf_svc::http::client::{Configuration, EspHttpConnection, FollowRedirectsPolicy};
use esp_idf_svc::http::Method;

use crate::settings::Settings;

/// Deadline for connect, headers and body together.
pub const TIMEOUT: Duration = Duration::from_secs(10);

/// Fetch the raw config bytes.
///
/// # Errors
/// `HTTP <status>` for any status but 200, `too large (over 32768 bytes)`,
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
    conn.initiate_response()
        .with_context(|| format!("GET {url}"))?;
    let status = conn.status();
    if status != 200 {
        bail!("HTTP {status}");
    }
    let body = read_capped(|buf: &mut [u8]| {
        if start.elapsed() > TIMEOUT {
            return Err(anyhow!("timed out after {} s", TIMEOUT.as_secs()));
        }
        conn.read(buf).map_err(|e| anyhow!("read body: {e}"))
    });
    match body {
        Ok(body) => Ok(body),
        Err(CappedReadError::TooLarge) => bail!("too large (over {MAX_CONFIG_BYTES} bytes)"),
        Err(CappedReadError::Read(err)) => Err(err),
    }
}
