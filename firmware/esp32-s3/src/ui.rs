//! UI thread (the main task, 20 ms loop): display, touch gestures, idle
//! dimming, pages, the entity state cache and the config (cached, fetched,
//! reloaded by a long press).
//!
//! Other threads talk to it through [`UiEvent`]s; it hands http actions to
//! the action worker and config changes to the HA thread. Keys are redrawn
//! only when what they show changed: their page, the config, the visible
//! states of the entities they use, and for key 3 the status dot (8 px,
//! top-right corner of key 3: green while HA is connected, red otherwise),
//! and for a key whose `blink_entity` is on (a door rings) its look, which
//! flips every 500 ms; a ring also keeps the backlight full.
//! Each batch of redrawn keys (and each banner) is drawn into the display's
//! back buffer and shown in one frame ([`Display::present`]).

use std::collections::BTreeSet;
use std::ops::Range;
use std::sync::mpsc::{Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{ensure, Context as _, Result};
use deckd_core::layout::{Layout, Rect};
use deckd_core::page::PageStack;
use deckd_core::render::canvas::parse_hex_color;
use deckd_core::render::{render_blank_into, render_button_look_into, Look};
use deckd_core::schema::{ActionConfig, AppConfig};
use deckd_panel_logic::banner::{
    reloading_banner, result_banner, BannerSpec, BannerStyle, FetchOutcome, FetchSource,
};
use deckd_panel_logic::blink::{key_look, BlinkEvent, Blinker};
use deckd_panel_logic::config::{check_panel_config, referenced_entities};
use deckd_panel_logic::hw::wrap_text;
use deckd_panel_logic::input::{Gesture, Idle, PressTracker, TouchOutcome};
use deckd_panel_logic::state::{is_toggle_entity, key_inputs, StateCache};
use esp_idf_svc::hal::delay::FreeRtos;
use esp_idf_svc::nvs::EspCustomNvsPartition;
use tiny_skia::{Color, FillRule, Paint, PathBuilder, Pixmap, Transform};

use crate::actions::{Actions, Job};
use crate::display::{Display, SCREEN};
use crate::ha_ws::Command;
use crate::heapwatch;
use crate::settings::Settings;
use crate::stack::StackWatch;
use crate::touch::Touch;
use crate::{config_store, fetch};

const LAYOUT: Layout = Layout::Grid4x4;
/// Loop interval (touch poll).
const LOOP_MS: u32 = 20;
/// Backlight while the panel is in use.
const FULL_PCT: u8 = 100;
/// Banner text: `jb-bold`, wrapped to the top key row (colors and durations
/// per style are in `deckd_panel_logic::banner`).
const BANNER_FONT: &str = "jb-bold";
const BANNER_FONT_SIZE: f32 = 18.0;
/// About 11 px per character at 18 px: 40 fit 480 px with a margin.
const BANNER_CHARS: usize = 40;
const BANNER_LINES: usize = 4;
/// Rows of the 4x4 grid; the banner is one row high.
const GRID_ROWS: u16 = 4;
/// Keys of the top row, which the banner covers.
const TOP_ROW: Range<u8> = 0..4;
/// Home page id while no config is loaded (deckd's default).
const DEFAULT_HOME: &str = "home";
/// The key that carries the HA status dot (top right).
const STATUS_KEY: u8 = 3;
/// Status dot diameter and its distance from the key's top and right edge.
const DOT_DIAMETER: f32 = 8.0;
const DOT_MARGIN: f32 = 4.0;
const DOT_GREEN: (u8, u8, u8) = (0x2E, 0xB8, 0x4A);
const DOT_RED: (u8, u8, u8) = (0xE5, 0x39, 0x35);
/// A redraw of at least this many keys (a row) logs its timing.
const LOG_PAGE_KEYS: usize = 4;

/// Messages to the UI thread.
pub enum UiEvent {
    /// Wi-Fi connected (again).
    WifiUp,
    /// A Wi-Fi connect attempt failed; shown in the banner.
    WifiError(String),
    /// The HA WebSocket is up (authenticated and subscribed) or down.
    HaConnected(bool),
    /// State pushes of referenced entities.
    Entities(Vec<(String, Option<String>)>),
}

/// The network side, present when the panel has settings.
struct Links {
    ha: Option<Sender<Command>>,
    actions: Option<Actions>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Banner {
    Hidden,
    Until(Instant, BannerStyle),
    /// Settings are missing: the banner is all the panel can show.
    Permanent,
}

/// The finger as the UI last saw it.
#[derive(Default)]
struct PressState {
    /// A finger was down at the last sample.
    down: bool,
    /// The current (or last) press began by waking the panel.
    woke: bool,
}

/// What a key showed when it was last drawn.
#[derive(PartialEq, Eq)]
struct KeyView {
    generation: u32,
    page: String,
    inputs: Vec<Option<String>>,
    /// Normal or "on" look; flips every 500 ms while the key's
    /// `blink_entity` is on, so only blinking keys are redrawn then.
    look: Look,
    dot: Option<bool>,
}

/// The UI state; [`Ui::run`] never returns.
pub struct Ui {
    display: Display,
    touch: Option<Touch>,
    store: Option<EspCustomNvsPartition>,
    settings: Option<Arc<Settings>>,
    links: Option<Links>,
    events: Receiver<UiEvent>,
    config: Option<AppConfig>,
    /// The bytes `config` came from, to skip rewriting an unchanged cache.
    cached: Option<Vec<u8>>,
    /// Bumped on every config change, so every key is redrawn.
    generation: u32,
    pages: PageStack,
    states: StateCache,
    tracker: PressTracker,
    idle: Idle,
    press: PressState,
    backlight: u8,
    banner: Banner,
    drawn: Vec<Option<KeyView>>,
    dirty: bool,
    /// The config was fetched after the first Wi-Fi connect.
    fetched: bool,
    boot: Instant,
    /// Every key renders into this one pixmap (allocated once: the PSRAM
    /// heap has no room for per-render allocations, see `heapwatch`).
    key_pixmap: Pixmap,
    /// Ring state across loop iterations (blink phase, backlight wake).
    blinker: Blinker,
}

impl Ui {
    /// Allocate the key pixmap, load the cached config (when it still
    /// passes the check against the HA URL in `settings`) and draw it.
    ///
    /// # Errors
    /// Fails if the layout has no key rect for the screen.
    pub fn new(
        display: Display,
        touch: Option<Touch>,
        store: Option<EspCustomNvsPartition>,
        settings: Option<Arc<Settings>>,
        events: Receiver<UiEvent>,
    ) -> Result<Self> {
        let boot = Instant::now();
        let key = LAYOUT
            .key_rect(0, SCREEN)
            .context("ui: no key rect for the screen")?;
        let key_pixmap =
            Pixmap::new(u32::from(key.w), u32::from(key.h)).context("ui: key pixmap size")?;
        let mut ui = Self {
            key_pixmap,
            display,
            touch,
            store,
            settings,
            links: None,
            events,
            config: None,
            cached: None,
            generation: 0,
            pages: PageStack::new(DEFAULT_HOME),
            states: StateCache::new(BTreeSet::new()),
            tracker: PressTracker::new(),
            idle: Idle::new(0),
            press: PressState::default(),
            backlight: FULL_PCT,
            banner: Banner::Hidden,
            drawn: (0..LAYOUT.key_count()).map(|_| None).collect(),
            dirty: true,
            fetched: false,
            boot,
            blinker: Blinker::default(),
        };
        ui.load_cached();
        let now = ui.now_ms();
        ui.sync_keys(now);
        Ok(ui)
    }

    /// Entities the current config references (for the HA thread's first
    /// subscription).
    pub fn referenced(&self) -> BTreeSet<String> {
        self.config
            .as_ref()
            .map(referenced_entities)
            .unwrap_or_default()
    }

    /// Hand over the HA command channel and the action worker.
    pub fn connect(&mut self, ha: Option<Sender<Command>>, actions: Option<Actions>) {
        if self.settings.is_some() {
            self.links = Some(Links { ha, actions });
            // The status dot (red until HA is up) appears with the links.
            self.dirty = true;
        }
    }

    /// The loop: events, touch, holds, backlight, banner, keys; every 20 ms.
    pub fn run(&mut self) -> ! {
        let mut stack = StackWatch::new("ui");
        loop {
            stack.tick();
            self.handle_events();
            self.handle_touch();
            let now = self.now_ms();
            if self.states.tick(now) {
                self.dirty = true;
            }
            self.update_blink(now);
            self.update_backlight(now);
            self.expire_banner();
            if self.dirty {
                // The same `now` as `update_blink`: keys are drawn in the
                // phase the blinker recorded, so no half-cycle is skipped.
                self.sync_keys(now);
            }
            FreeRtos::delay_ms(LOOP_MS);
        }
    }

    fn now_ms(&self) -> u64 {
        u64::try_from(self.boot.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    fn handle_events(&mut self) {
        while let Ok(event) = self.events.try_recv() {
            match event {
                UiEvent::WifiUp => {
                    if !self.fetched {
                        self.fetched = true;
                        self.refresh(FetchSource::Boot);
                    }
                }
                UiEvent::WifiError(msg) => self.show_banner(&BannerSpec::error(&msg)),
                UiEvent::HaConnected(up) => {
                    if self.states.connected() != up {
                        log::info!("ui: status dot {}", if up { "green" } else { "red" });
                        self.states.set_connected(up);
                        self.dirty = true;
                    }
                }
                UiEvent::Entities(entities) => {
                    let now = self.now_ms();
                    for (id, state) in &entities {
                        if self.states.apply(id, state.as_deref(), now) {
                            self.dirty = true;
                        }
                    }
                }
            }
        }
    }

    fn handle_touch(&mut self) {
        let Some(touch) = self.touch.as_mut() else {
            return;
        };
        let sample = touch.poll_logged();
        let now = self.now_ms();
        if let (Some((x, y)), false) = (sample, self.press.down) {
            // Once per press, at its start: a press that wakes the panel
            // does nothing else, not even on release or as a long press.
            self.press.woke = self.idle.on_touch(now) == TouchOutcome::Wake;
            match LAYOUT.key_at(x, y, SCREEN) {
                Some(key) => log::info!("touch: ({x}, {y}) key {key}"),
                None => log::info!("touch: ({x}, {y}) no key"),
            }
            if self.press.woke {
                log::info!("ui: wake, this press is ignored");
            }
            // The tracker is unarmed only until its first release, so this
            // logs at most once per boot.
            if !self.tracker.armed() {
                log::info!("touch: press held since boot ignored");
            }
        }
        self.press.down = sample.is_some();
        match self.tracker.update(sample, now) {
            Some(gesture) if self.press.woke => {
                log::info!("ui: {gesture:?} of the wake press ignored");
            }
            Some(Gesture::Tap(key)) => self.tap(key, now),
            Some(Gesture::LongPress) => self.reload(),
            None => {}
        }
    }

    fn tap(&mut self, key: u8, now: u64) {
        let Some(config) = self.config.as_ref() else {
            log::info!("ui: key {key} tapped, no config");
            return;
        };
        let page = self.pages.current().to_string();
        let Some(button) = self.pages.button_for_key(config, key) else {
            log::info!("ui: page '{page}' key {key} tapped, no button");
            return;
        };
        log::info!("ui: page '{page}' key {key} tapped");
        match &button.on_press {
            Some(ActionConfig::Navigate { page: target }) => {
                if config.pages.contains_key(target) {
                    self.pages.navigate_to(target);
                    self.dirty = true;
                } else {
                    log::warn!("ui: page '{target}' does not exist");
                }
            }
            Some(ActionConfig::Back) => {
                if self.pages.back() {
                    self.dirty = true;
                }
            }
            Some(ActionConfig::Home) => {
                self.pages.home();
                self.dirty = true;
            }
            Some(action @ ActionConfig::Http { .. }) => {
                let queued =
                    if let Some(actions) = self.links.as_ref().and_then(|l| l.actions.as_ref()) {
                        actions.submit(Job {
                            label: format!("page '{page}' key {key}"),
                            action: action.clone(),
                        })
                    } else {
                        log::warn!("action: page '{page}' key {key}: no action worker");
                        false
                    };
                // Only a queued action flips the key, and only for on/off
                // entities; anything else waits for HA's push.
                if let Some(entity) = button.state_entity.as_deref() {
                    if queued && is_toggle_entity(entity) {
                        self.states.press(entity, now);
                        self.dirty = true;
                    }
                }
            }
            // `check_panel_config` rejects shell actions.
            Some(ActionConfig::Shell { .. }) => {
                log::warn!("ui: page '{page}' key {key}: shell actions are not supported");
            }
            None => {}
        }
    }

    fn reload(&mut self) {
        if self.settings.is_none() {
            log::warn!("ui: long press, but no settings to fetch a config with");
            return;
        }
        log::info!("ui: long press, reloading the config");
        let window = heapwatch::Window::start();
        // The fetch blocks for up to 10 s: say so first.
        self.show_banner(&reloading_banner());
        self.refresh(FetchSource::LongPress);
        // The page redraw belongs to the reload too (the loop would do it
        // on its next turn). The fetch took time: take the blink state at
        // the same clock reading the keys are drawn with.
        let now = self.now_ms();
        self.update_blink(now);
        self.sync_keys(now);
        window.finish("reload");
    }

    /// Ring state (`Blinker`: only while HA is connected; it keeps the
    /// backlight full while ringing). A start, flip or end marks the keys
    /// dirty; `sync_keys` then redraws only the keys whose look changed.
    fn update_blink(&mut self, now: u64) {
        let event = self
            .blinker
            .update(self.config.as_ref(), &self.states, &mut self.idle, now);
        match event {
            BlinkEvent::Started => {
                log::info!("ui: door ringing, backlight full, keys blink");
                self.dirty = true;
            }
            BlinkEvent::Ended => {
                log::info!("ui: ringing ended");
                self.dirty = true;
            }
            BlinkEvent::Flipped => self.dirty = true,
            BlinkEvent::Quiet | BlinkEvent::Steady => {}
        }
    }

    fn update_backlight(&mut self, now: u64) {
        let target = self.idle.brightness(now, FULL_PCT);
        if target != self.backlight {
            log::info!("ui: backlight {target} %");
            self.display.set_brightness(target);
            self.backlight = target;
        }
    }

    /// Use the cached config when it still passes the check (the HA URL in
    /// NVS may have changed since it was stored).
    fn load_cached(&mut self) {
        let (Some(settings), Some(store)) = (self.settings.clone(), self.store.as_ref()) else {
            return;
        };
        match config_store::load_cached(store) {
            Ok(Some(bytes)) => match check_panel_config(&bytes, &settings.ha_url) {
                Ok(config) => {
                    log::info!("config: rendering cached config ({} bytes)", bytes.len());
                    self.apply_config(config, bytes);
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

    /// Fetch and apply the config, then show the banner for the outcome:
    /// the first error, or for a long press `reloaded` / `up to date`.
    fn refresh(&mut self, source: FetchSource) {
        if self.settings.is_none() {
            return;
        }
        let outcome = self.fetch_and_apply();
        if !matches!(outcome, FetchOutcome::Failed(_)) {
            // A fetch that worked clears an earlier error banner.
            self.hide_banner();
        }
        if let Some(spec) = result_banner(source, &outcome) {
            self.show_banner(&spec);
        }
    }

    /// Fetch the config from HA; a changed config that passes the check is
    /// cached and applied, otherwise the current one stays.
    fn fetch_and_apply(&mut self) -> FetchOutcome {
        let Some(settings) = self.settings.clone() else {
            return FetchOutcome::Failed("config: no settings".to_string());
        };
        let bytes = match fetch::config(&settings) {
            Ok(bytes) => bytes,
            Err(err) => {
                let msg = format!("config: {err:#}");
                log::error!("{msg}");
                return FetchOutcome::Failed(msg);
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
                return FetchOutcome::Failed(format!("config: {first}"));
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
            return FetchOutcome::Unchanged;
        }
        if let Some(store) = &self.store {
            match config_store::store(store, &bytes) {
                Ok(()) => log::info!("config: cached {} bytes", bytes.len()),
                Err(err) => log::error!("config: {err:#}"),
            }
        }
        self.apply_config(config, bytes);
        FetchOutcome::Changed
    }

    /// Switch to `config`: new referenced set (state cache and HA
    /// subscription), page stack reset to its home page, every key redrawn.
    fn apply_config(&mut self, config: AppConfig, bytes: Vec<u8>) {
        let referenced = referenced_entities(&config);
        self.states.set_referenced(referenced.clone());
        if let Some(ha) = self.links.as_ref().and_then(|l| l.ha.as_ref()) {
            if ha.send(Command::Referenced(referenced)).is_err() {
                log::error!("ui: HA thread stopped, subscription not renewed");
            }
        }
        self.pages = PageStack::new(&config.deckd.home_page);
        self.config = Some(config);
        self.cached = Some(bytes);
        self.generation = self.generation.wrapping_add(1);
        self.dirty = true;
    }

    /// Show `spec` over the top key row for its style's duration. A
    /// permanent banner stays, and an info never replaces an error.
    pub fn show_banner(&mut self, spec: &BannerSpec) {
        let current = match self.banner {
            Banner::Permanent => return,
            Banner::Until(_, style) => Some(style),
            Banner::Hidden => None,
        };
        if !spec.style.may_replace(current) {
            return;
        }
        match draw_banner(&mut self.display, spec) {
            Ok(()) => {
                let duration = Duration::from_millis(spec.duration_ms());
                self.banner = Banner::Until(Instant::now() + duration, spec.style);
            }
            Err(err) => log::error!("display: banner: {err:#}"),
        }
    }

    /// Show `text` as an error over the top key row for good (no settings).
    pub fn show_permanent_banner(&mut self, text: &str) {
        match draw_banner(&mut self.display, &BannerSpec::error(text)) {
            Ok(()) => self.banner = Banner::Permanent,
            Err(err) => log::error!("display: banner: {err:#}"),
        }
    }

    fn hide_banner(&mut self) {
        if matches!(self.banner, Banner::Until(..)) {
            self.banner = Banner::Hidden;
            self.invalidate(TOP_ROW);
        }
    }

    fn expire_banner(&mut self) {
        if let Banner::Until(until, _) = self.banner {
            if Instant::now() >= until {
                self.hide_banner();
            }
        }
    }

    /// Force a redraw of `keys`.
    fn invalidate(&mut self, keys: Range<u8>) {
        for key in keys {
            if let Some(slot) = self.drawn.get_mut(usize::from(key)) {
                *slot = None;
            }
        }
        self.dirty = true;
    }

    /// Redraw every key whose view changed, off-screen, then show them all
    /// in one frame; keys under the banner wait. `now` is the caller's
    /// clock reading (one per pass, so all blinking keys share a phase).
    fn sync_keys(&mut self, now: u64) {
        self.dirty = false;
        let start = Instant::now();
        let mut drawn = 0usize;
        for key in 0..LAYOUT.key_count() {
            if self.banner != Banner::Hidden && TOP_ROW.contains(&key) {
                continue;
            }
            let view = self.key_view(key, now);
            let Some(slot) = self.drawn.get(usize::from(key)) else {
                continue;
            };
            if slot.as_ref() == Some(&view) {
                continue;
            }
            if let Err(err) = self.draw_key(key, view.look, view.dot) {
                log::error!("display: key {key}: {err:#}");
            }
            drawn += 1;
            // Also after an error: a broken key is not retried every 20 ms.
            if let Some(slot) = self.drawn.get_mut(usize::from(key)) {
                *slot = Some(view);
            }
        }
        if drawn == 0 {
            return;
        }
        let rendered = start.elapsed();
        if let Err(err) = self.display.present() {
            log::error!("display: present: {err:#}");
        }
        if drawn >= LOG_PAGE_KEYS {
            // Before off-screen drawing the keys appeared one by one over
            // the whole render time; now all at the next frame start.
            log::info!(
                "ui: page '{}': {drawn} keys rendered off-screen in {} ms, shown at once \
                 (present {} ms)",
                self.pages.current(),
                rendered.as_millis(),
                start.elapsed().saturating_sub(rendered).as_millis()
            );
        }
    }

    fn key_view(&self, key: u8, now: u64) -> KeyView {
        let button = self
            .config
            .as_ref()
            .and_then(|config| self.pages.button_for_key(config, key));
        let inputs = button
            .map(|button| key_inputs(button, self.states.states()))
            .unwrap_or_default();
        let look = button.map_or(Look::State, |button| key_look(button, &self.states, now));
        KeyView {
            generation: self.generation,
            page: self.pages.current().to_string(),
            inputs,
            look,
            dot: (key == STATUS_KEY && self.links.is_some()).then(|| self.states.connected()),
        }
    }

    /// Render key `key` of the current page with `look` (black without a
    /// button) and, with `dot`, the status dot on it.
    fn draw_key(&mut self, key: u8, look: Look, dot: Option<bool>) -> Result<()> {
        let rect = LAYOUT
            .key_rect(key, SCREEN)
            .with_context(|| format!("no rect for key {key}"))?;
        // Keys render at their on-screen size (120 px cell minus the gap),
        // all into the one preallocated pixmap.
        let pixmap = &mut self.key_pixmap;
        ensure!(
            (pixmap.width(), pixmap.height()) == (u32::from(rect.w), u32::from(rect.h)),
            "key {key} is {}x{}, the key pixmap {}x{}",
            rect.w,
            rect.h,
            pixmap.width(),
            pixmap.height()
        );
        let button = self
            .config
            .as_ref()
            .and_then(|config| self.pages.button_for_key(config, key));
        match (self.config.as_ref(), button) {
            (Some(config), Some(button)) => render_button_look_into(
                pixmap,
                button,
                &config.deckd.defaults,
                self.states.states(),
                None,
                look,
            )
            .context("render")?,
            _ => render_blank_into(pixmap),
        }
        if let Some(connected) = dot {
            paint_dot(pixmap, rect, connected)?;
        }
        self.display.draw_key(rect, pixmap.data()).context("draw")
    }
}

/// The 8 px status dot in the top-right corner of a key pixmap.
fn paint_dot(pixmap: &mut Pixmap, rect: Rect, connected: bool) -> Result<()> {
    let radius = DOT_DIAMETER / 2.0;
    let cx = f32::from(rect.w) - DOT_MARGIN - radius;
    let cy = DOT_MARGIN + radius;
    let circle = PathBuilder::from_circle(cx, cy, radius).context("status dot path")?;
    let (r, g, b) = if connected { DOT_GREEN } else { DOT_RED };
    let mut paint = Paint::default();
    paint.set_color(Color::from_rgba8(r, g, b, 0xFF));
    paint.anti_alias = true;
    pixmap.fill_path(
        &circle,
        &paint,
        FillRule::Winding,
        Transform::identity(),
        None,
    );
    Ok(())
}

/// A bar over the whole top key row (colored per style) with the text
/// wrapped in it, drawn straight into the framebuffer (no pixmap).
fn draw_banner(display: &mut Display, spec: &BannerSpec) -> Result<()> {
    let rect = Rect {
        x: 0,
        y: 0,
        w: SCREEN.w,
        h: SCREEN.h / GRID_ROWS,
    };
    let fg = parse_hex_color(spec.style.text_color())
        .context("banner: text color")?
        .to_color_u8();
    let lines = wrap_text(&spec.text, BANNER_CHARS, BANNER_LINES).join("\n");
    display
        .draw_text(
            rect,
            spec.style.background(),
            (fg.red(), fg.green(), fg.blue()),
            &lines,
            BANNER_FONT_SIZE,
            BANNER_FONT,
        )
        .context("banner")?;
    display.present()
}
