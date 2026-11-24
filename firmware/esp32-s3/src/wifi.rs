//! Wi-Fi station from the credentials in [`Settings`](crate::settings),
//! kept up by a supervisor thread. Nothing here ever logs the PSK.
//!
//! Power save is off (`WIFI_PS_NONE`): the modem-sleep default adds up to a
//! DTIM interval of latency to every state push and tap. A failed or lost
//! connection is retried after 1, 2, 4 ... 60 s
//! ([`Backoff`](deckd_panel_logic::net::Backoff)).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::SyncSender;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use anyhow::{anyhow, Context as _, Result};
use deckd_panel_logic::hw::format_mac;
use deckd_panel_logic::net::Backoff;
use esp_idf_svc::eventloop::EspSystemEventLoop;
use esp_idf_svc::hal::modem::Modem;
use esp_idf_svc::nvs::EspDefaultNvsPartition;
use esp_idf_svc::sys;
use esp_idf_svc::wifi::{AuthMethod, BlockingWifi, ClientConfiguration, Configuration, EspWifi};

use crate::settings::{Credentials, Settings};
use crate::stack::StackWatch;
use crate::ui::UiEvent;

/// How often the supervisor checks the link while it is up.
const CHECK_INTERVAL: Duration = Duration::from_secs(1);
/// Stack of the supervisor thread.
const STACK: usize = 8192;

/// Start the driver (power save off) and the supervisor thread, which
/// connects, keeps `up` current and sends [`UiEvent::WifiUp`] after every
/// (re)connect and [`UiEvent::WifiError`] after every failed attempt.
///
/// # Errors
/// Fails when the driver cannot be created, configured or started, or the
/// thread cannot be spawned.
pub fn start(
    modem: Modem<'static>,
    sysloop: EspSystemEventLoop,
    nvs: EspDefaultNvsPartition,
    settings: Arc<Settings>,
    up: Arc<AtomicBool>,
    ui: SyncSender<UiEvent>,
) -> Result<()> {
    let driver = EspWifi::new(modem, sysloop.clone(), Some(nvs)).context("create driver")?;
    let mut wifi = BlockingWifi::wrap(driver, sysloop).context("wrap driver")?;
    wifi.set_configuration(&client_config(&settings.wifi)?)
        .context("set configuration")?;
    wifi.start().context("start")?;
    // SAFETY: plain driver call after `esp_wifi_start`.
    sys::esp!(unsafe { sys::esp_wifi_set_ps(sys::wifi_ps_type_t_WIFI_PS_NONE) })
        .context("power save off")?;
    log::info!("wifi: power save off");
    thread::Builder::new()
        .name("wifi".into())
        .stack_size(STACK)
        .spawn(move || supervise(wifi, &settings, &up, &ui))
        .context("start wifi thread")?;
    Ok(())
}

fn client_config(creds: &Credentials) -> Result<Configuration> {
    Ok(Configuration::Client(ClientConfiguration {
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
    }))
}

fn supervise(
    mut wifi: BlockingWifi<EspWifi<'static>>,
    settings: &Settings,
    up: &AtomicBool,
    ui: &SyncSender<UiEvent>,
) {
    let mut backoff = Backoff::new();
    let mut failed = false;
    let mut stack = StackWatch::new("wifi");
    loop {
        stack.tick();
        if matches!(wifi.is_connected(), Ok(true)) && up.load(Ordering::Acquire) {
            thread::sleep(CHECK_INTERVAL);
            continue;
        }
        if up.swap(false, Ordering::AcqRel) {
            log::warn!("wifi: connection lost");
        }
        if failed {
            // Leave a half-finished attempt before the next one.
            if let Err(err) = wifi.disconnect() {
                log::info!("wifi: disconnect before retry: {err}");
            }
        }
        log::info!("wifi: connecting to {}", settings.wifi.ssid);
        match connect(&mut wifi) {
            Ok(()) => {
                failed = false;
                backoff.reset();
                up.store(true, Ordering::Release);
                send(ui, UiEvent::WifiUp);
            }
            Err(err) => {
                failed = true;
                let delay = backoff.next_delay();
                log::warn!("wifi: {err:#}, retry in {} s", delay.as_secs());
                send(ui, UiEvent::WifiError(format!("wifi: {err:#}")));
                thread::sleep(delay);
            }
        }
    }
}

fn connect(wifi: &mut BlockingWifi<EspWifi<'static>>) -> Result<()> {
    wifi.connect().context("connect")?;
    wifi.wait_netif_up().context("wait for IP")?;
    let netif = wifi.wifi().sta_netif();
    let ip = netif.get_ip_info().context("read IP info")?.ip;
    let mac = netif.get_mac().context("read MAC")?;
    log::info!("wifi: connected, ip {ip}, mac {}", format_mac(mac));
    Ok(())
}

fn send(ui: &SyncSender<UiEvent>, event: UiEvent) {
    if ui.send(event).is_err() {
        log::error!("wifi: UI event channel closed");
    }
}
