//! Pure hardware helpers: touch orientation, color packing, backlight PWM
//! and MAC formatting.

use deckd_core::layout::Size;

/// Orientation of raw GT911 coordinates relative to the screen.
///
/// The Waveshare BSP configures the touch with `swap_xy = 0, mirror_x = 0,
/// mirror_y = 0` and the display without rotation. If the corner-tap check
/// shows swapped or mirrored axes, flip these three constants (and only
/// these).
pub const TOUCH_SWAP_XY: bool = false;
/// Mirror the X axis after the optional swap.
pub const TOUCH_MIRROR_X: bool = false;
/// Mirror the Y axis after the optional swap.
pub const TOUCH_MIRROR_Y: bool = false;

/// Hardware helper errors.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum HwError {
    /// A brightness above 100 percent.
    #[error("brightness {0} % is out of range (0-100)")]
    PercentOutOfRange(u8),
    /// The computed PWM value does not fit a byte (cannot happen for 0-100).
    #[error("backlight PWM value out of range")]
    PwmOutOfRange,
}

/// Map a raw GT911 point to screen coordinates using the orientation
/// constants, clamped to the screen.
#[must_use]
pub fn to_screen(raw_x: u16, raw_y: u16, screen: Size) -> (u16, u16) {
    let (x, y) = if TOUCH_SWAP_XY {
        (raw_y, raw_x)
    } else {
        (raw_x, raw_y)
    };
    let max_x = screen.w.saturating_sub(1);
    let max_y = screen.h.saturating_sub(1);
    let x = x.min(max_x);
    let y = y.min(max_y);
    let x = if TOUCH_MIRROR_X { max_x - x } else { x };
    let y = if TOUCH_MIRROR_Y { max_y - y } else { y };
    (x, y)
}

/// RGBA8888 channel values to RGB565.
#[must_use]
pub fn rgb565(r: u8, g: u8, b: u8) -> u16 {
    (u16::from(r >> 3) << 11) | (u16::from(g >> 2) << 5) | u16::from(b >> 3)
}

/// CH32V003 PWM register value for a brightness in percent (0-100).
///
/// The PWM is inverted: the BSP's `bsp_display_brightness_set` writes
/// `(100 - pct) * 255 / 100`, so 100 % is PWM 0 and 0 % is PWM 255.
///
/// # Errors
/// [`HwError::PercentOutOfRange`] above 100 %.
pub fn backlight_pwm(pct: u8) -> Result<u8, HwError> {
    if pct > 100 {
        return Err(HwError::PercentOutOfRange(pct));
    }
    let inverted = 100 - u16::from(pct);
    u8::try_from(inverted * 255 / 100).map_err(|_| HwError::PwmOutOfRange)
}

/// `aa:bb:cc:dd:ee:ff`.
#[must_use]
pub fn format_mac(mac: [u8; 6]) -> String {
    mac.iter()
        .map(|b| format!("{b:02x}"))
        .collect::<Vec<_>>()
        .join(":")
}

/// Wrap `text` into at most `max_lines` lines of at most `max_chars`
/// characters for the error banner: breaks at spaces, splits a longer word,
/// and ends a cut-off last line with `...`. `max_chars` below 4 is treated
/// as 4 (room for one character and the ellipsis).
#[must_use]
pub fn wrap_text(text: &str, max_chars: usize, max_lines: usize) -> Vec<String> {
    let max_chars = max_chars.max(4);
    let mut lines: Vec<String> = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        let mut word: Vec<char> = word.chars().collect();
        loop {
            let used = line.chars().count();
            let sep = usize::from(used > 0);
            if used + sep + word.len() <= max_chars {
                if sep == 1 {
                    line.push(' ');
                }
                line.extend(word.iter());
                break;
            }
            if used > 0 {
                lines.push(std::mem::take(&mut line));
                continue;
            }
            // A word longer than a whole line: split it.
            let rest = word.split_off(max_chars);
            lines.push(word.iter().collect());
            word = rest;
        }
    }
    if !line.is_empty() {
        lines.push(line);
    }
    if lines.len() > max_lines {
        lines.truncate(max_lines);
        if let Some(last) = lines.last_mut() {
            let keep: String = last.chars().take(max_chars - 3).collect();
            *last = format!("{keep}...");
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use deckd_core::layout::{Layout, Size};

    const SCREEN: Size = Size { w: 480, h: 480 };

    fn key_at_raw(raw_x: u16, raw_y: u16) -> Option<u8> {
        let (x, y) = to_screen(raw_x, raw_y, SCREEN);
        Layout::Grid4x4.key_at(x, y, SCREEN)
    }

    // Pins the board-verified corner mapping; change it together with the TOUCH_* constants.
    #[test]
    fn to_screen_corners() {
        assert_eq!(key_at_raw(10, 10), Some(0));
        assert_eq!(key_at_raw(470, 10), Some(3));
        assert_eq!(key_at_raw(10, 470), Some(12));
        assert_eq!(key_at_raw(470, 470), Some(15));
    }

    #[test]
    fn to_screen_clamps_out_of_range() {
        assert_eq!(to_screen(u16::MAX, u16::MAX, SCREEN), (479, 479));
        assert_eq!(to_screen(480, 480, SCREEN), (479, 479));
    }

    #[test]
    fn rgb565_primaries() {
        assert_eq!(rgb565(255, 0, 0), 0xF800);
        assert_eq!(rgb565(0, 255, 0), 0x07E0);
        assert_eq!(rgb565(0, 0, 255), 0x001F);
        assert_eq!(rgb565(255, 255, 255), 0xFFFF);
        assert_eq!(rgb565(0, 0, 0), 0);
    }

    #[test]
    fn backlight_pwm_bounds() {
        assert_eq!(backlight_pwm(0), Ok(255));
        assert_eq!(backlight_pwm(100), Ok(0));
        assert_eq!(backlight_pwm(101), Err(HwError::PercentOutOfRange(101)));
    }

    #[test]
    fn format_mac_lowercase_colons() {
        assert_eq!(
            format_mac([0x44, 0xbd, 0x8d, 0xf7, 0x22, 0xbc]),
            "44:bd:8d:f7:22:bc"
        );
    }

    #[test]
    fn wrap_text_breaks_at_spaces() {
        assert_eq!(
            wrap_text("config: HTTP 404 not found here", 12, 4),
            vec!["config: HTTP", "404 not", "found here"]
        );
    }

    #[test]
    fn wrap_text_splits_long_words() {
        assert_eq!(
            wrap_text("abcdefghij xy", 4, 5),
            vec!["abcd", "efgh", "ij", "xy"]
        );
    }

    #[test]
    fn wrap_text_marks_cut_off_text() {
        let lines = wrap_text("one two three four five six", 9, 2);
        assert_eq!(lines, vec!["one two", "three..."]);
        assert!(lines.iter().all(|l| l.chars().count() <= 9));
    }

    #[test]
    fn wrap_text_counts_characters_not_bytes() {
        assert_eq!(wrap_text("äöü äöü", 3, 4), vec!["äöü", "äöü"]);
    }

    #[test]
    fn wrap_text_empty() {
        assert_eq!(wrap_text("   ", 10, 3), Vec::<String>::new());
    }
}
