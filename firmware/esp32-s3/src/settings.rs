//! Device settings from NVS: every NVS read of the firmware lives here.
//!
//! `tools/provision.sh` writes namespace `deckpanel` with `wifi_ssid`,
//! `wifi_psk`, `panel_name`, `ha_url` and `ha_token`. The PSK and the token
//! never reach a log line: [`Settings`] and [`Credentials`] have no `Debug`,
//! `Display` or `Clone` (checked at compile time below, threat model A5),
//! and error messages name the key, never a value.

use std::fmt::{Debug, Display};

use anyhow::{bail, ensure, Context as _, Result};
use deckd_panel_logic::config::{HaOrigin, HaToken};
use esp_idf_svc::nvs::{EspDefaultNvsPartition, EspNvs, NvsDefault};
use static_assertions::assert_not_impl_any;

/// NVS namespace of the device settings.
pub const NVS_NAMESPACE: &str = "deckpanel";
/// NVS key of the Wi-Fi SSID (at most 32 bytes).
pub const KEY_SSID: &str = "wifi_ssid";
/// NVS key of the Wi-Fi PSK (at most 64 bytes).
pub const KEY_PSK: &str = "wifi_psk";
/// NVS key of the panel name, e.g. `jh-desk`.
pub const KEY_PANEL_NAME: &str = "panel_name";
/// NVS key of the HA base URL, e.g. `http://10.0.9.11:8123`.
pub const KEY_HA_URL: &str = "ha_url";
/// NVS key of the panel user's HA long-lived access token.
pub const KEY_HA_TOKEN: &str = "ha_token";

/// Room for the longest value (the HA token, at most 500 bytes per
/// `tools/provision.sh`) plus the NUL terminator NVS stores.
const NVS_STR_BUF: usize = 512;

/// Wi-Fi credentials.
pub struct Credentials {
    /// Network name.
    pub ssid: String,
    /// Passphrase or raw key; empty for an open network.
    pub psk: String,
}

/// Everything the panel reads from NVS at boot.
pub struct Settings {
    /// Panel name, selects the config file on HA.
    pub panel_name: String,
    /// HA base URL; checked to be a plain http(s) origin by [`load`].
    pub ha_url: String,
    /// Token of the panel's HA user.
    pub ha_token: HaToken,
    /// Wi-Fi credentials.
    pub wifi: Credentials,
}

// A5: nothing that holds the PSK or the token can be printed or copied.
assert_not_impl_any!(Settings: Debug, Display, Clone);
assert_not_impl_any!(Credentials: Debug, Display, Clone);

/// Read the settings from the default NVS partition.
///
/// # Errors
/// Names the first missing key (the panel is not provisioned), an HA URL
/// that is not a plain http(s) origin, or an NVS read error.
pub fn load(nvs: &EspDefaultNvsPartition) -> Result<Settings> {
    let store = EspNvs::<NvsDefault>::new(nvs.clone(), NVS_NAMESPACE, false)
        .with_context(|| format!("open NVS namespace {NVS_NAMESPACE} (run tools/provision.sh)"))?;
    let ha_url = required(&store, KEY_HA_URL)?;
    if HaOrigin::parse(&ha_url).is_err() {
        bail!("NVS {NVS_NAMESPACE}/{KEY_HA_URL} is not an http(s) URL with a host");
    }
    let settings = Settings {
        panel_name: required(&store, KEY_PANEL_NAME)?,
        ha_url,
        ha_token: HaToken::new(required(&store, KEY_HA_TOKEN)?),
        wifi: Credentials {
            ssid: required(&store, KEY_SSID)?,
            psk: required(&store, KEY_PSK)?,
        },
    };
    // The token goes into an `Authorization` header and the WebSocket auth
    // message: visible ASCII only, so it can never break a header line.
    ensure!(
        settings
            .ha_token
            .expose()
            .bytes()
            .all(|b| b.is_ascii_graphic()),
        "NVS {NVS_NAMESPACE}/{KEY_HA_TOKEN} holds characters other than visible ASCII"
    );
    Ok(settings)
}

fn required(store: &EspNvs<NvsDefault>, key: &str) -> Result<String> {
    let mut buf = [0u8; NVS_STR_BUF];
    let value = store
        .get_str(key, &mut buf)
        .with_context(|| format!("read NVS {NVS_NAMESPACE}/{key}"))?
        .map(str::to_owned);
    match value {
        Some(value) => Ok(value),
        None => bail!("missing NVS {NVS_NAMESPACE}/{key} (run tools/provision.sh)"),
    }
}
