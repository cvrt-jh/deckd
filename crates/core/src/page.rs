//! Page navigation stack shared by the daemon and the panel firmware.

use crate::schema::{AppConfig, ButtonConfig};

/// Stack of page ids. The last element is the current page.
pub struct PageStack {
    stack: Vec<String>,
    home: String,
}

impl PageStack {
    #[must_use]
    pub fn new(home: &str) -> Self {
        Self {
            stack: vec![home.to_string()],
            home: home.to_string(),
        }
    }

    /// The current page id.
    #[must_use]
    pub fn current(&self) -> &str {
        self.stack.last().map_or(self.home.as_str(), String::as_str)
    }

    /// Push a page onto the stack.
    pub fn navigate_to(&mut self, page: &str) {
        self.stack.push(page.to_string());
    }

    /// Pop one page. Returns true if the page changed (false at the root).
    pub fn back(&mut self) -> bool {
        if self.stack.len() <= 1 {
            return false;
        }
        self.stack.pop();
        true
    }

    /// Reset the stack to the home page.
    pub fn home(&mut self) {
        self.stack.clear();
        self.stack.push(self.home.clone());
    }

    /// Change the home page (e.g. after a config reload); the stack stays.
    pub fn set_home(&mut self, home: &str) {
        self.home = home.to_string();
    }

    /// Look up a button by key index on the current page.
    #[must_use]
    pub fn button_for_key<'a>(&self, cfg: &'a AppConfig, key: u8) -> Option<&'a ButtonConfig> {
        cfg.pages
            .get(self.current())?
            .buttons
            .iter()
            .find(|b| b.key == key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::parse;

    #[test]
    fn navigation_stack() {
        let mut ps = PageStack::new("home");
        assert_eq!(ps.current(), "home");

        ps.navigate_to("lights");
        assert_eq!(ps.current(), "lights");

        ps.navigate_to("scenes");
        assert_eq!(ps.current(), "scenes");

        assert!(ps.back());
        assert_eq!(ps.current(), "lights");

        ps.home();
        assert_eq!(ps.current(), "home");

        assert!(!ps.back());
    }

    #[test]
    fn back_at_home_is_noop() {
        let mut ps = PageStack::new("home");
        assert!(!ps.back());
        assert_eq!(ps.current(), "home");
    }

    #[test]
    fn set_home_keeps_stack() {
        let mut ps = PageStack::new("home");
        ps.navigate_to("a");
        ps.set_home("other");
        assert_eq!(ps.current(), "a");
        ps.home();
        assert_eq!(ps.current(), "other");
    }

    #[test]
    fn button_for_key_on_subpage() {
        let cfg = parse(
            r#"
[deckd]
home_page = "home"

[pages.home]
name = "Home"
[[pages.home.buttons]]
key = 0
label = "H"

[pages.sub]
name = "Sub"
[[pages.sub.buttons]]
key = 1
label = "S"
"#,
        )
        .expect("config parses");
        let mut ps = PageStack::new("home");
        assert_eq!(
            ps.button_for_key(&cfg, 0).and_then(|b| b.label.as_deref()),
            Some("H")
        );
        assert!(ps.button_for_key(&cfg, 1).is_none());
        ps.navigate_to("sub");
        assert_eq!(
            ps.button_for_key(&cfg, 1).and_then(|b| b.label.as_deref()),
            Some("S")
        );
        assert!(ps.button_for_key(&cfg, 0).is_none());
        ps.navigate_to("missing");
        assert!(ps.button_for_key(&cfg, 0).is_none());
    }
}
