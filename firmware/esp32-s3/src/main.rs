//! deckd panel firmware for the Waveshare ESP32-S3-Touch-LCD-4.
//!
//! Boot order: settings from NVS -> display -> cached config from flash
//! (rendered at once) -> Wi-Fi -> config from HA -> `check_panel_config` ->
//! on success cache and render it, on failure keep the cached one and show
//! a red banner `config: <first error>` over the top key row for 10 s.
//! Without settings the `settings: ...` banner stays up for good.
//! Taps are logged; actions follow in a later step.

mod board;
mod config_store;
mod display;
mod fetch;
mod settings;
mod touch;
mod wifi;

use std::collections::HashMap;
use std::ops::Range;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use deckd_core::layout::{Layout, Rect};
use deckd_core::render::text::render_text;
use deckd_core::render::{render_blank, render_button};
use deckd_core::schema::AppConfig;
use deckd_panel_logic::config::check_panel_config;
use deckd_panel_logic::hw::wrap_text;
use esp_idf_svc::eventloop::EspSystemEventLoop;
use esp_idf_svc::hal::delay::FreeRtos;
use esp_idf_svc::hal::peripherals::Peripherals;
use esp_idf_svc::nvs::{EspCustomNvsPartition, EspDefaultNvsPartition};
use esp_idf_svc::sys;
use tiny_skia::{Color, Pixmap};

use crate::board::{Expander, I2cBus};
use crate::display::{Display, SCREEN};
use crate::settings::Settings;
use crate::touch::Touch;

const LAYOUT: Layout = Layout::Grid4x4;
/// Touch poll interval.
const TOUCH_POLL_MS: u32 = 20;
/// How long an error banner stays up.
const BANNER_DURATION: Duration = Duration::from_secs(10);
/// Banner text: white `jb-bold` on dark red, wrapped to the top key row.
const BANNER_TEXT_COLOR: &str = "#FFFFFF";
const BANNER_FONT: &str = "jb-bold";
const BANNER_FONT_SIZE: f32 = 18.0;
/// About 11 px per character at 18 px: 40 fit 480 px with a margin.
const BANNER_CHARS: usize = 40;
const BANNER_LINES: usize = 4;
/// Rows of the 4x4 grid; the banner is one row high.
const GRID_ROWS: u16 = 4;
/// Keys of the top row, which the banner covers.
const TOP_ROW: Range<u8> = 0..4;

fn main() {
    sys::link_patches();
    esp_idf_svc::log::EspLogger::initialize_default();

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
            Ok(settings)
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
    let mut display = Display::new(expander, pins.gpio42, pins.gpio2, pins.gpio1)?;

    let store = match config_store::take() {
        Ok(store) => Some(store),
        Err(err) => {
            log::error!("config: {err:#}");
            None
        }
    };
    let mut panel = Panel {
        config: None,
        cached: None,
        banner_until: None,
    };
    if let (Ok(settings), Some(store)) = (&settings, &store) {
        panel.load_cached(store, settings);
    }
    draw_keys(&mut display, panel.config.as_ref(), 0..LAYOUT.key_count())?;
    if let Err(msg) = &settings {
        // No settings, no Wi-Fi and no config: the banner is the only thing
        // the panel can show, so it stays up (no `banner_until`).
        if let Err(err) = draw_banner(&mut display, msg) {
            log::error!("display: banner: {err:#}");
        }
    }

    let mut touch = match Touch::new(bus, SCREEN) {
        Ok(touch) => Some(touch),
        Err(err) => {
            log::error!("{err:#}");
            None
        }
    };

    // Keep the driver alive for the whole run; dropping it disconnects.
    let wifi_driver = match &settings {
        Ok(settings) => match wifi::connect(peripherals.modem, sysloop, nvs, &settings.wifi) {
            Ok(driver) => Some(driver),
            Err(err) => {
                log::warn!("wifi: {err:#}");
                panel.show_banner(&mut display, &format!("wifi: {err:#}"));
                None
            }
        },
        Err(_) => None,
    };
    if let (Some(_), Ok(settings)) = (&wifi_driver, &settings) {
        panel.refresh(&mut display, store.as_ref(), settings)?;
    }

    let mut was_down = false;
    loop {
        if let Some(touch) = touch.as_mut() {
            match touch.poll() {
                Ok(Some((x, y))) => {
                    if !was_down {
                        match LAYOUT.key_at(x, y, SCREEN) {
                            Some(key) => log::info!("touch: ({x}, {y}) key {key}"),
                            None => log::info!("touch: ({x}, {y}) no key"),
                        }
                    }
                    was_down = true;
                }
                Ok(None) => was_down = false,
                Err(err) => log::warn!("{err:#}"),
            }
        }
        if panel
            .banner_until
            .is_some_and(|until| Instant::now() >= until)
        {
            panel.banner_until = None;
            draw_keys(&mut display, panel.config.as_ref(), TOP_ROW)?;
        }
        FreeRtos::delay_ms(TOUCH_POLL_MS);
    }
}

/// What the screen shows: the checked config, the bytes it came from (to
/// skip rewriting an unchanged cache) and the error banner deadline.
struct Panel {
    config: Option<AppConfig>,
    cached: Option<Vec<u8>>,
    banner_until: Option<Instant>,
}

impl Panel {
    /// Use the cached config when it still passes the check (the HA URL in
    /// NVS may have changed since it was stored).
    fn load_cached(&mut self, store: &EspCustomNvsPartition, settings: &Settings) {
        match config_store::load_cached(store) {
            Ok(Some(bytes)) => match check_panel_config(&bytes, &settings.ha_url) {
                Ok(config) => {
                    log::info!("config: rendering cached config ({} bytes)", bytes.len());
                    self.config = Some(config);
                    self.cached = Some(bytes);
                }
                Err(errors) => {
                    for error in &errors {
                        log::error!("config: cached config rejected: {error}");
                    }
                }
            },
            Ok(None) => log::info!("config: no cached config"),
            Err(err) => log::error!("config: {err:#}"),
        }
    }

    /// Fetch the config from HA; render and cache it when it passes the
    /// check, otherwise keep the current one and show the first error.
    fn refresh(
        &mut self,
        display: &mut Display,
        store: Option<&EspCustomNvsPartition>,
        settings: &Settings,
    ) -> Result<()> {
        let bytes = match fetch::config(settings) {
            Ok(bytes) => bytes,
            Err(err) => {
                let msg = format!("config: {err:#}");
                log::error!("{msg}");
                self.show_banner(display, &msg);
                return Ok(());
            }
        };
        let config = match check_panel_config(&bytes, &settings.ha_url) {
            Ok(config) => config,
            Err(errors) => {
                for error in &errors {
                    log::error!("config: {error}");
                }
                let first = errors
                    .first()
                    .map_or_else(|| "rejected".to_string(), ToString::to_string);
                self.show_banner(display, &format!("config: {first}"));
                return Ok(());
            }
        };
        log::info!(
            "config: fetched {} bytes, {} pages, home page '{}'",
            bytes.len(),
            config.pages.len(),
            config.deckd.home_page
        );
        if self.cached.as_deref() == Some(bytes.as_slice()) {
            log::info!("config: unchanged, cache kept");
        } else if let Some(store) = store {
            match config_store::store(store, &bytes) {
                Ok(()) => log::info!("config: cached {} bytes", bytes.len()),
                Err(err) => log::error!("config: {err:#}"),
            }
        }
        self.config = Some(config);
        self.cached = Some(bytes);
        self.banner_until = None;
        draw_keys(display, self.config.as_ref(), 0..LAYOUT.key_count())
    }

    /// Draw `text` over the top key row and schedule the redraw.
    fn show_banner(&mut self, display: &mut Display, text: &str) {
        match draw_banner(display, text) {
            Ok(()) => self.banner_until = Some(Instant::now() + BANNER_DURATION),
            Err(err) => log::error!("display: banner: {err:#}"),
        }
    }
}

/// Render keys `keys` of the config's home page; keys without a button, or
/// all keys without a config, are black.
fn draw_keys(display: &mut Display, config: Option<&AppConfig>, keys: Range<u8>) -> Result<()> {
    let states: HashMap<String, String> = HashMap::new();
    let page = config.and_then(|c| c.pages.get(&c.deckd.home_page));
    for index in keys {
        let rect = LAYOUT
            .key_rect(index, SCREEN)
            .with_context(|| format!("no rect for key {index}"))?;
        // Keys render at their on-screen size (120 px cell minus the gap).
        let key_px = u32::from(rect.w);
        let button = page.and_then(|p| p.buttons.iter().find(|b| b.key == index));
        let pixmap = match (config, button) {
            (Some(config), Some(button)) => {
                render_button(button, &config.deckd.defaults, &states, key_px, None)
            }
            _ => render_blank(key_px),
        }
        .with_context(|| format!("render key {index}"))?;
        display
            .draw_key(rect, pixmap.data())
            .with_context(|| format!("draw key {index}"))?;
    }
    Ok(())
}

/// A dark red bar over the whole top key row with `text` wrapped in it.
fn draw_banner(display: &mut Display, text: &str) -> Result<()> {
    let rect = Rect {
        x: 0,
        y: 0,
        w: SCREEN.w,
        h: SCREEN.h / GRID_ROWS,
    };
    let mut pixmap =
        Pixmap::new(u32::from(rect.w), u32::from(rect.h)).context("banner: allocate pixmap")?;
    pixmap.fill(Color::from_rgba8(0xB7, 0x1C, 0x1C, 0xFF));
    let lines = wrap_text(text, BANNER_CHARS, BANNER_LINES).join("\n");
    render_text(
        &mut pixmap,
        &lines,
        BANNER_TEXT_COLOR,
        BANNER_FONT_SIZE,
        BANNER_FONT,
    )
    .context("banner: render text")?;
    display.draw_key(rect, pixmap.data())
}

/// Log the PSRAM the heap sees. The 480x480 RGB framebuffer lives there.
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
