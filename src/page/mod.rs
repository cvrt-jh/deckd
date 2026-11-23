use crate::config::schema::{AppConfig, ButtonConfig, PageConfig};
use deckd_core::page::PageStack;
use tracing::{debug, info};

/// Manages the page stack and provides button lookups.
///
/// Thin wrapper over `deckd_core::page::PageStack` that adds logging.
pub struct PageManager {
    stack: PageStack,
}

impl PageManager {
    #[must_use]
    pub fn new(home_page: &str) -> Self {
        Self {
            stack: PageStack::new(home_page),
        }
    }

    /// Get the current page ID.
    #[must_use]
    pub fn current_page(&self) -> &str {
        self.stack.current()
    }

    /// Navigate to a page by ID, pushing onto the stack.
    pub fn navigate_to(&mut self, page_id: &str) {
        info!("navigate: {} → {page_id}", self.current_page());
        self.stack.navigate_to(page_id);
    }

    /// Go back one page. Returns true if the page changed.
    pub fn go_back(&mut self) -> bool {
        let from = self.current_page().to_string();
        if !self.stack.back() {
            debug!("already at home page, cannot go back");
            return false;
        }
        info!("navigate back: {from} → {}", self.current_page());
        true
    }

    /// Reset to home page.
    pub fn go_home(&mut self) {
        info!("navigate home");
        self.stack.home();
    }

    /// Look up the current page config.
    #[must_use]
    pub fn current_page_config<'a>(&self, config: &'a AppConfig) -> Option<&'a PageConfig> {
        config.pages.get(self.current_page())
    }

    /// Look up a button config by key index on the current page.
    #[must_use]
    pub fn button_for_key<'a>(&self, config: &'a AppConfig, key: u8) -> Option<&'a ButtonConfig> {
        self.stack.button_for_key(config, key)
    }

    /// Update home page (e.g., after config reload).
    pub fn set_home_page(&mut self, home: &str) {
        self.stack.set_home(home);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The wrapper delegates to the core stack; the stack logic itself is
    /// tested in `deckd-core`.
    #[test]
    fn wrapper_delegates_navigation() {
        let mut pm = PageManager::new("home");
        pm.navigate_to("lights");
        assert_eq!(pm.current_page(), "lights");
        assert!(pm.go_back());
        assert_eq!(pm.current_page(), "home");
        assert!(!pm.go_back());
        pm.navigate_to("scenes");
        pm.go_home();
        assert_eq!(pm.current_page(), "home");
    }
}
