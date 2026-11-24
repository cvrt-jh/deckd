//! Config schema: the TOML structure of a deckd config file.

use serde::Deserialize;
use std::collections::HashMap;

use crate::layout::Layout;

/// Root configuration.
#[derive(Debug, Clone, Deserialize)]
pub struct AppConfig {
    pub deckd: DeckdConfig,
    #[serde(default)]
    pub pages: HashMap<String, PageConfig>,
}

/// Global daemon settings.
#[derive(Debug, Clone, Deserialize)]
pub struct DeckdConfig {
    /// Display brightness 0-100.
    #[serde(default = "default_brightness")]
    pub brightness: u8,

    /// Milliseconds between reconnect attempts.
    #[serde(default = "default_reconnect_interval")]
    pub reconnect_interval_ms: u64,

    /// The page to show on startup.
    #[serde(default = "default_home_page")]
    pub home_page: String,

    /// Default style for buttons.
    #[serde(default)]
    pub defaults: ButtonDefaults,

    /// Key grid of the device: "3x5" (default) or "4x4".
    #[serde(default)]
    pub layout: Layout,
}

/// Default styling applied to all buttons unless overridden.
#[derive(Debug, Clone, Deserialize)]
pub struct ButtonDefaults {
    /// Hex color, e.g. "#1a1a2e".
    #[serde(default = "default_background")]
    pub background: String,

    /// Hex color for text.
    #[serde(default = "default_text_color")]
    pub text_color: String,

    /// Font size in pixels.
    #[serde(default = "default_font_size")]
    pub font_size: f32,

    /// Font name, a `JetBrains` Mono Nerd weight ("jb-regular", "jb-bold", ...).
    #[serde(default = "default_font")]
    pub font: String,

    /// Width in pixels of an outline in the key's text color, drawn while the
    /// key shows no active fill. 0 (default) draws none.
    #[serde(default)]
    pub border_width: u32,
}

impl Default for ButtonDefaults {
    fn default() -> Self {
        Self {
            background: default_background(),
            text_color: default_text_color(),
            font_size: default_font_size(),
            font: default_font(),
            border_width: 0,
        }
    }
}

/// A page of buttons.
#[derive(Debug, Clone, Deserialize)]
pub struct PageConfig {
    /// Display name.
    #[serde(default)]
    pub name: String,

    /// Buttons on this page.
    #[serde(default)]
    pub buttons: Vec<ButtonConfig>,
}

/// A single button definition.
#[derive(Debug, Clone, Deserialize)]
pub struct ButtonConfig {
    /// Key index, `0..layout.key_count()` (0-14 on the default 3x5 grid).
    pub key: u8,

    /// Text label rendered on the button.
    #[serde(default)]
    pub label: Option<String>,

    /// Path to a PNG icon (relative to config dir or absolute).
    #[serde(default)]
    pub icon: Option<String>,

    /// Background color override (hex).
    #[serde(default)]
    pub background: Option<String>,

    /// Text color override (hex).
    #[serde(default)]
    pub text_color: Option<String>,

    /// Font size override.
    #[serde(default)]
    pub font_size: Option<f32>,

    /// Font name override ("jb-bold", "jb-extrabold", ...).
    #[serde(default)]
    pub font: Option<String>,

    /// Action to execute on press.
    #[serde(default)]
    pub on_press: Option<ActionConfig>,

    /// HA entity ID to track for stateful rendering.
    #[serde(default)]
    pub state_entity: Option<String>,

    /// Background color when entity state is "on".
    #[serde(default)]
    pub on_background: Option<String>,

    /// Text color when entity state is "on".
    #[serde(default)]
    pub on_text_color: Option<String>,

    /// HA entity ID that makes the key blink while its state is "on" (a
    /// door that rings): the key alternates every 500 ms between its normal
    /// look and its "on" look (`on_background` / `on_text_color`). Only the
    /// touch panel firmware acts on it; the Stream Deck daemon ignores it.
    #[serde(default)]
    pub blink_entity: Option<String>,

    /// HA entity ID whose live value is substituted into `label`.
    ///
    /// The label may contain a `{value}` placeholder, which is replaced by the
    /// entity's current state (rounded per `precision`). A label with no
    /// placeholder is rendered unchanged.
    #[serde(default)]
    pub label_entity: Option<String>,

    /// Decimal places for a numeric `label_entity` value. Defaults to 0.
    /// Non-numeric states (e.g. "unavailable") are passed through as-is.
    #[serde(default)]
    pub precision: Option<u8>,

    /// Text rendered in place of `{value}` when the value is unknown
    /// (entity missing, unavailable, or never successfully fetched).
    #[serde(default)]
    pub unknown_text: Option<String>,

    /// Numeric thresholds that override `text_color`, evaluated against the
    /// `label_entity` value. The last band whose `min` is <= the value wins,
    /// so bands should be listed in ascending order.
    #[serde(default)]
    pub thresholds: Vec<ThresholdConfig>,

    /// Entities counted to produce the `{count}` placeholder, used for folder
    /// buttons that summarize how many devices inside are currently on.
    ///
    /// `{count}` renders the number of these entities whose state is "on";
    /// `{total}` renders how many are listed.
    #[serde(default)]
    pub count_entities: Vec<String>,

    /// Text color applied when `{count}` is greater than zero, so a folder can
    /// light up while anything inside it is active.
    #[serde(default)]
    pub active_text_color: Option<String>,

    /// Background color applied when `{count}` is greater than zero.
    #[serde(default)]
    pub active_background: Option<String>,
}

/// A color band applied when a numeric value reaches `min`.
#[derive(Debug, Clone, Deserialize)]
pub struct ThresholdConfig {
    /// Inclusive lower bound for this band.
    pub min: f64,

    /// Text color to use when this band is active (hex).
    pub color: String,
}

/// An action to execute.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum ActionConfig {
    Http {
        #[serde(default = "default_http_method")]
        method: String,
        url: String,
        #[serde(default)]
        headers: HashMap<String, String>,
        #[serde(default)]
        body: Option<String>,
    },
    Shell {
        command: String,
    },
    Navigate {
        page: String,
    },
    Back,
    Home,
}

// --- Defaults ---

const fn default_brightness() -> u8 {
    80
}

const fn default_reconnect_interval() -> u64 {
    2000
}

fn default_home_page() -> String {
    "home".into()
}

fn default_background() -> String {
    "#1a1a2e".into()
}

fn default_text_color() -> String {
    "#e0e0e0".into()
}

const fn default_font_size() -> f32 {
    14.0
}

fn default_font() -> String {
    "jb-regular".into()
}

fn default_http_method() -> String {
    "GET".into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_minimal_config() {
        let toml_str = r#"
[deckd]
brightness = 90

[pages.home]
name = "Home"
"#;
        let config: AppConfig = toml::from_str(toml_str).unwrap();
        assert_eq!(config.deckd.brightness, 90);
        assert!(config.pages.contains_key("home"));
    }

    #[test]
    fn parse_full_config() {
        let toml_str = r##"
[deckd]
brightness = 80
reconnect_interval_ms = 2000

[deckd.defaults]
background = "#1a1a2e"
text_color = "#e0e0e0"
font_size = 14

[pages.home]
name = "Home"

[[pages.home.buttons]]
key = 0
label = "Deploy"
icon = "rocket.png"
on_press = { action = "http", method = "POST", url = "https://n8n.local/webhook/deploy" }

[[pages.home.buttons]]
key = 1
label = "Lights"
on_press = { action = "navigate", page = "lights" }

[[pages.home.buttons]]
key = 14
label = "Reboot"
background = "#c0392b"
on_press = { action = "shell", command = "sudo reboot" }
"##;
        let config: AppConfig = toml::from_str(toml_str).unwrap();
        assert_eq!(config.deckd.brightness, 80);
        let home = &config.pages["home"];
        assert_eq!(home.buttons.len(), 3);
        assert_eq!(home.buttons[0].key, 0);
        assert!(matches!(
            home.buttons[0].on_press,
            Some(ActionConfig::Http { .. })
        ));
        assert!(matches!(
            home.buttons[1].on_press,
            Some(ActionConfig::Navigate { .. })
        ));
        assert!(matches!(
            home.buttons[2].on_press,
            Some(ActionConfig::Shell { .. })
        ));
    }

    #[test]
    fn parse_back_and_home_actions() {
        let toml_str = r#"
[deckd]

[pages.sub]
name = "Sub"

[[pages.sub.buttons]]
key = 0
label = "Back"
on_press = { action = "back" }

[[pages.sub.buttons]]
key = 1
label = "Home"
on_press = { action = "home" }
"#;
        let config: AppConfig = toml::from_str(toml_str).unwrap();
        let sub = &config.pages["sub"];
        assert!(matches!(sub.buttons[0].on_press, Some(ActionConfig::Back)));
        assert!(matches!(sub.buttons[1].on_press, Some(ActionConfig::Home)));
    }
}
