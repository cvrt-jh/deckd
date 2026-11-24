//! Which banner a config fetch shows: text, style and duration per outcome.
//! The firmware draws it; the decision lives here so it is tested on the
//! host.

/// How long an error banner stays up.
pub const ERROR_MS: u64 = 10_000;
/// How long an info banner stays up.
pub const INFO_MS: u64 = 2_000;

/// Info text while the fetch of a long-press reload runs.
const RELOADING: &str = "config: reloading ...";
const RELOADED: &str = "config: reloaded";
const UP_TO_DATE: &str = "config: up to date";

/// Look of a banner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BannerStyle {
    /// Something failed: white on dark red.
    Error,
    /// A confirmation: white on dark grey.
    Info,
}

impl BannerStyle {
    /// Background as `(r, g, b)`.
    #[must_use]
    pub fn background(self) -> (u8, u8, u8) {
        match self {
            Self::Error => (0xB7, 0x1C, 0x1C),
            Self::Info => (0x2A, 0x2A, 0x2A),
        }
    }

    /// Text color as `#RRGGBB`.
    #[must_use]
    pub fn text_color(self) -> &'static str {
        "#FFFFFF"
    }

    /// How long a banner of this style stays up.
    #[must_use]
    pub fn duration_ms(self) -> u64 {
        match self {
            Self::Error => ERROR_MS,
            Self::Info => INFO_MS,
        }
    }

    /// Whether a banner of this style may replace one of style `current`
    /// (`None`: nothing shown). An error is never replaced by an info.
    #[must_use]
    pub fn may_replace(self, current: Option<Self>) -> bool {
        !(self == Self::Info && current == Some(Self::Error))
    }
}

/// What a banner shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BannerSpec {
    pub text: String,
    pub style: BannerStyle,
}

impl BannerSpec {
    /// An error banner with `text`.
    #[must_use]
    pub fn error(text: &str) -> Self {
        Self {
            text: text.to_string(),
            style: BannerStyle::Error,
        }
    }

    /// An info banner with `text`.
    #[must_use]
    pub fn info(text: &str) -> Self {
        Self {
            text: text.to_string(),
            style: BannerStyle::Info,
        }
    }

    /// How long this banner stays up.
    #[must_use]
    pub fn duration_ms(&self) -> u64 {
        self.style.duration_ms()
    }
}

/// What triggered a config fetch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FetchSource {
    /// The first Wi-Fi connect after boot.
    Boot,
    /// A long press.
    LongPress,
}

/// How a config fetch ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchOutcome {
    /// A new valid config was applied.
    Changed,
    /// The fetched config equals the one in use.
    Unchanged,
    /// The fetch or the check failed; the text is the banner text.
    Failed(String),
}

/// The banner for the end of a fetch: errors always, confirmations only
/// for a long press (the boot fetch stays silent when it works).
#[must_use]
pub fn result_banner(source: FetchSource, outcome: &FetchOutcome) -> Option<BannerSpec> {
    match (source, outcome) {
        (_, FetchOutcome::Failed(text)) => Some(BannerSpec::error(text)),
        (FetchSource::Boot, _) => None,
        (FetchSource::LongPress, FetchOutcome::Changed) => Some(BannerSpec::info(RELOADED)),
        (FetchSource::LongPress, FetchOutcome::Unchanged) => Some(BannerSpec::info(UP_TO_DATE)),
    }
}

/// The banner shown the moment a long press is recognised, before the fetch.
#[must_use]
pub fn reloading_banner() -> BannerSpec {
    BannerSpec::info(RELOADING)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_press_changed_shows_reloaded_for_2_s() {
        let banner = result_banner(FetchSource::LongPress, &FetchOutcome::Changed).unwrap();
        assert_eq!(banner.text, "config: reloaded");
        assert_eq!(banner.style, BannerStyle::Info);
        assert_eq!(banner.duration_ms(), 2000);
    }

    #[test]
    fn long_press_unchanged_shows_up_to_date_for_2_s() {
        let banner = result_banner(FetchSource::LongPress, &FetchOutcome::Unchanged).unwrap();
        assert_eq!(banner.text, "config: up to date");
        assert_eq!(banner.style, BannerStyle::Info);
        assert_eq!(banner.duration_ms(), 2000);
    }

    #[test]
    fn failure_shows_its_text_as_error_for_10_s_from_either_source() {
        for source in [FetchSource::Boot, FetchSource::LongPress] {
            let banner =
                result_banner(source, &FetchOutcome::Failed("config: HTTP 404".into())).unwrap();
            assert_eq!(banner.text, "config: HTTP 404");
            assert_eq!(banner.style, BannerStyle::Error);
            assert_eq!(banner.duration_ms(), 10_000);
        }
    }

    #[test]
    fn boot_fetch_shows_no_info_banner() {
        assert_eq!(
            result_banner(FetchSource::Boot, &FetchOutcome::Changed),
            None
        );
        assert_eq!(
            result_banner(FetchSource::Boot, &FetchOutcome::Unchanged),
            None
        );
    }

    #[test]
    fn reloading_banner_is_info() {
        let banner = reloading_banner();
        assert_eq!(banner.text, "config: reloading ...");
        assert_eq!(banner.style, BannerStyle::Info);
    }

    #[test]
    fn colors_match_the_spec() {
        assert_eq!(BannerStyle::Info.background(), (0x2A, 0x2A, 0x2A));
        assert_eq!(BannerStyle::Error.background(), (0xB7, 0x1C, 0x1C));
        assert_eq!(BannerStyle::Info.text_color(), "#FFFFFF");
        assert_eq!(BannerStyle::Error.text_color(), "#FFFFFF");
    }

    #[test]
    fn an_error_is_never_replaced_by_an_info() {
        assert!(!BannerStyle::Info.may_replace(Some(BannerStyle::Error)));
        assert!(BannerStyle::Info.may_replace(Some(BannerStyle::Info)));
        assert!(BannerStyle::Info.may_replace(None));
        assert!(BannerStyle::Error.may_replace(Some(BannerStyle::Info)));
        assert!(BannerStyle::Error.may_replace(Some(BannerStyle::Error)));
        assert!(BannerStyle::Error.may_replace(None));
    }
}
