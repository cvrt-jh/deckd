//! Wi-Fi station from the credentials in [`Settings`](crate::settings).
//! Nothing here ever logs the PSK.

use anyhow::{anyhow, Context as _, Result};
use deckd_panel_logic::hw::format_mac;
use esp_idf_svc::eventloop::EspSystemEventLoop;
use esp_idf_svc::hal::modem::Modem;
use esp_idf_svc::nvs::EspDefaultNvsPartition;
use esp_idf_svc::wifi::{AuthMethod, BlockingWifi, ClientConfiguration, Configuration, EspWifi};

use crate::settings::Credentials;

/// Connect to the network and wait for an IP address.
///
/// Returns the driver; dropping it disconnects.
///
/// # Errors
/// Fails on any driver or connection error.
pub fn connect(
    modem: Modem<'static>,
    sysloop: EspSystemEventLoop,
    nvs: EspDefaultNvsPartition,
    creds: &Credentials,
) -> Result<EspWifi<'static>> {
    let mut wifi = EspWifi::new(modem, sysloop.clone(), Some(nvs)).context("create driver")?;
    let config = Configuration::Client(ClientConfiguration {
        ssid: creds
            .ssid
            .as_str()
            .try_into()
            .map_err(|_| anyhow!("SSID longer than 32 bytes"))?,
        password: creds
            .psk
            .as_str()
            .try_into()
            .map_err(|_| anyhow!("PSK longer than 64 bytes"))?,
        auth_method: if creds.psk.is_empty() {
            AuthMethod::None
        } else {
            AuthMethod::WPA2Personal
        },
        ..Default::default()
    });
    {
        let mut blocking = BlockingWifi::wrap(&mut wifi, sysloop).context("wrap driver")?;
        blocking
            .set_configuration(&config)
            .context("set configuration")?;
        blocking.start().context("start")?;
        log::info!("wifi: connecting to {}", creds.ssid);
        blocking.connect().context("connect")?;
        blocking.wait_netif_up().context("wait for IP")?;
    }
    let netif = wifi.sta_netif();
    let ip = netif.get_ip_info().context("read IP info")?.ip;
    let mac = netif.get_mac().context("read MAC")?;
    log::info!("wifi: connected, ip {ip}, mac {}", format_mac(mac));
    Ok(wifi)
}
