//! deckd panel firmware for the Waveshare ESP32-S3-Touch-LCD-4.
//!
//! Boot order: settings from NVS -> display -> cached config from flash
//! (rendered at once) -> Wi-Fi supervisor -> OTA listener ([`ota`], marks
//! the image valid once Wi-Fi is connected) -> HA WebSocket thread, action
//! worker -> UI loop. After the first Wi-Fi connect the UI fetches the config
//! from HA and `check_panel_config`s it: on success it is cached and
//! rendered, on failure the cached one stays and a red banner
//! `config: <first error>` covers the top key row for 10 s. A long press
//! reloads the config and confirms it with a grey banner for 2 s
//! (`config: reloading ...`, then `config: reloaded` or `config: up to
//! date`); the boot fetch shows only errors. Without settings the
//! `settings: ...` banner stays up for good and no network thread starts.
//!
//! Threads (all joined by `std::sync::mpsc`):
//! - UI (main task, 32 KiB): display, touch, gestures, idle, pages, state
//!   cache, config fetch ([`ui`]).
//! - `wifi` (8 KiB): connects and reconnects with backoff ([`wifi`]).
//! - `ha` (32 KiB) plus ESP-IDF's WebSocket task (8 KiB): auth,
//!   `subscribe_entities`, state pushes ([`ha_ws`]).
//! - `actions` (8 KiB): http actions of tapped keys ([`actions`]).

mod actions;
mod board;
mod config_store;
mod display;
mod fetch;
mod ha_ws;
mod ota;
mod settings;
mod stack;
mod touch;
mod ui;
mod wifi;

use std::sync::atomic::AtomicBool;
use std::sync::{mpsc, Arc};

use anyhow::{Context as _, Result};
use deckd_panel_logic::banner::BannerSpec;
use esp_idf_svc::eventloop::EspSystemEventLoop;
use esp_idf_svc::hal::delay::FreeRtos;
use esp_idf_svc::hal::peripherals::Peripherals;
use esp_idf_svc::nvs::EspDefaultNvsPartition;
use esp_idf_svc::sys;

use crate::actions::Actions;
use crate::board::{Expander, I2cBus};
use crate::display::{Display, SCREEN};
use crate::touch::Touch;
use crate::ui::Ui;

/// Events waiting for the UI (state pushes, Wi-Fi and HA status). The HA
/// thread blocks when it is full, which in turn makes the WebSocket queue
/// overflow and the session restart: memory stays bounded.
const UI_QUEUE: usize = 32;
/// Free heap (internal plus PSRAM) the firmware keeps after init, with
/// both framebuffers (2 x 460,800 bytes) allocated.
const MIN_FREE_HEAP: usize = 1024 * 1024;

// The app descriptor carries CARGO_PKG_VERSION; OTA compares it with the
// candidate image's (threat model A9).
sys::esp_app_desc!();

fn main() {
    sys::link_patches();
    esp_idf_svc::log::EspLogger::initialize_default();
    ota::log_boot();

    if let Err(err) = run() {
        log::error!("fatal: {err:#}");
    }
    // Park instead of returning or panicking, so a fault never turns into a
    // reboot loop and the log stays readable.
    loop {
        FreeRtos::delay_ms(1000);
    }
}

fn run() -> Result<()> {
    log_psram();

    let peripherals = Peripherals::take().context("take peripherals")?;
    let sysloop = EspSystemEventLoop::take().context("take system event loop")?;
    let nvs = EspDefaultNvsPartition::take().context("take NVS partition")?;
    let pins = peripherals.pins;

    let settings = match settings::load(&nvs) {
        Ok(settings) => {
            log::info!(
                "settings: panel {}, HA {}",
                settings.panel_name,
                settings.ha_url
            );
            Ok(Arc::new(settings))
        }
        Err(err) => {
            log::error!("settings: {err:#}");
            Err(format!("settings: {err:#}"))
        }
    };

    // Control bus: SDA GPIO15, SCL GPIO7 (BSP `BSP_I2C_SDA`/`BSP_I2C_SCL`).
    let bus = I2cBus::new(peripherals.i2c0, pins.gpio15, pins.gpio7)?;
    let expander = Expander::new(bus.clone()).context("expander: CH32V003 at 0x24")?;
    let found: Vec<String> = bus
        .borrow_mut()
        .scan()
        .iter()
        .map(|addr| format!("{addr:#04x}"))
        .collect();
    log::info!("i2c: devices {}", found.join(" "));

    // ST7701S 3-wire SPI: CS GPIO42, SCL GPIO2, SDA GPIO1 (BSP
    // `BSP_LCD_IO_SPI_CS`/`_SCL`/`_SDA`).
    let display = Display::new(expander, pins.gpio42, pins.gpio2, pins.gpio1)?;

    let store = match config_store::take() {
        Ok(store) => Some(store),
        Err(err) => {
            log::error!("config: {err:#}");
            None
        }
    };
    let touch = match Touch::new(bus, SCREEN) {
        Ok(touch) => Some(touch),
        Err(err) => {
            log::error!("{err:#}");
            None
        }
    };

    let (ui_tx, ui_rx) = mpsc::sync_channel(UI_QUEUE);
    let mut ui = Ui::new(
        display,
        touch,
        store,
        settings.as_ref().ok().cloned(),
        ui_rx,
    );
    match settings {
        Err(msg) => ui.show_permanent_banner(&msg),
        Ok(settings) => {
            if cfg!(feature = "rollback-test") {
                // Test image: never reaches Wi-Fi, so it is never marked
                // valid and the bootloader rolls it back on the next reset.
                log::warn!("ota: rollback-test: parked before Wi-Fi");
                loop {
                    FreeRtos::delay_ms(1000);
                }
            }
            let wifi_up = Arc::new(AtomicBool::new(false));
            if let Err(err) = wifi::start(
                peripherals.modem,
                sysloop,
                nvs,
                settings.clone(),
                wifi_up.clone(),
                ui_tx.clone(),
            ) {
                log::error!("wifi: {err:#}");
                ui.show_banner(&BannerSpec::error(&format!("wifi: {err:#}")));
            }
            // After the display and the Wi-Fi driver: binds the listener,
            // marks the image valid once Wi-Fi is connected.
            if let Err(err) = ota::start(wifi_up.clone()) {
                log::error!("ota: {err:#}");
            }
            let ha = match ha_ws::start(settings.clone(), ui.referenced(), wifi_up, ui_tx) {
                Ok(ha) => Some(ha),
                Err(err) => {
                    log::error!("ha: {err:#}");
                    None
                }
            };
            let actions = match Actions::start(settings) {
                Ok(actions) => Some(actions),
                Err(err) => {
                    log::error!("action: {err:#}");
                    None
                }
            };
            ui.connect(ha, actions);
        }
    }
    log_heap_after_init();
    ui.run()
}

/// Log the PSRAM the heap sees. The two 480x480 RGB framebuffers live there.
fn log_psram() {
    // SAFETY: plain query of the heap allocator.
    let total = unsafe { sys::heap_caps_get_total_size(sys::MALLOC_CAP_SPIRAM) };
    // SAFETY: as above.
    let free = unsafe { sys::heap_caps_get_free_size(sys::MALLOC_CAP_SPIRAM) };
    if total == 0 {
        log::error!("psram: none found (heap_caps MALLOC_CAP_SPIRAM total 0)");
    } else {
        log::info!("psram: {total} bytes in heap, {free} free");
    }
}

/// Log the free heap once everything is up; warn below [`MIN_FREE_HEAP`].
fn log_heap_after_init() {
    // SAFETY: plain queries of the heap allocator.
    let (free, internal, psram, psram_block) = unsafe {
        (
            sys::heap_caps_get_free_size(sys::MALLOC_CAP_8BIT),
            sys::heap_caps_get_free_size(sys::MALLOC_CAP_INTERNAL),
            sys::heap_caps_get_free_size(sys::MALLOC_CAP_SPIRAM),
            sys::heap_caps_get_largest_free_block(sys::MALLOC_CAP_SPIRAM),
        )
    };
    log::info!(
        "heap after init: {free} bytes free (internal {internal}, PSRAM {psram}), \
         largest PSRAM block {psram_block}"
    );
    if free < MIN_FREE_HEAP {
        log::warn!("heap after init: under {MIN_FREE_HEAP} bytes free");
    }
}
