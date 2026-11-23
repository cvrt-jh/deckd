//! Entity state cache with optimistic hold (threat model A10).
//!
//! A press flips the shown state at once and holds the flip for [`HOLD_MS`]
//! while HA catches up. Pushes for entities the config does not reference are
//! ignored, so a hostile HA endpoint cannot grow the cache.

use std::collections::{BTreeSet, HashMap};

/// How long an optimistic flip stays visible without confirmation.
pub const HOLD_MS: u64 = 3000;

/// A flip shown until HA confirms it or the hold ends.
struct Pending {
    value: String,
    until_ms: u64,
}

/// Last known state of each referenced entity, plus pending flips.
pub struct StateCache {
    referenced: BTreeSet<String>,
    /// Last state HA reported.
    confirmed: HashMap<String, String>,
    /// Flips from [`StateCache::press`] that are still held.
    pending: HashMap<String, Pending>,
    /// What the panel shows: the pending flip if any, else the confirmed state.
    visible: HashMap<String, String>,
    connected: bool,
}

impl StateCache {
    /// An empty cache that accepts only the `referenced` entity ids.
    #[must_use]
    pub fn new(referenced: BTreeSet<String>) -> Self {
        Self {
            referenced,
            confirmed: HashMap::new(),
            pending: HashMap::new(),
            visible: HashMap::new(),
            connected: false,
        }
    }

    /// Replace the referenced set (config reload); states of entities no
    /// longer referenced are dropped.
    pub fn set_referenced(&mut self, referenced: BTreeSet<String>) {
        self.referenced = referenced;
        let keep = &self.referenced;
        self.confirmed.retain(|id, _| keep.contains(id));
        self.pending.retain(|id, _| keep.contains(id));
        self.visible.retain(|id, _| keep.contains(id));
    }

    /// Apply a state push from HA. `None` (entity removed) keeps the last
    /// known value. Returns whether the visible state changed.
    pub fn apply(&mut self, entity: &str, state: Option<&str>, now_ms: u64) -> bool {
        if !self.referenced.contains(entity) {
            return false;
        }
        let Some(state) = state else {
            return false;
        };
        self.confirmed.insert(entity.to_string(), state.to_string());
        if let Some(pending) = self.pending.get(entity) {
            let expired = now_ms >= pending.until_ms;
            if !expired && pending.value != state {
                // Contradicting push during the hold: keep showing the flip.
                return false;
            }
            self.pending.remove(entity);
        }
        self.show(entity, Some(state.to_string()))
    }

    /// Optimistically flip `entity` (`on` <-> `off`, anything else -> `on`)
    /// and hold the flip until `now_ms + HOLD_MS`. Returns the new value.
    pub fn press(&mut self, entity: &str, now_ms: u64) -> String {
        let next = match self.visible.get(entity).map(String::as_str) {
            Some("on") => "off",
            _ => "on",
        };
        if self.referenced.contains(entity) {
            self.pending.insert(
                entity.to_string(),
                Pending {
                    value: next.to_string(),
                    until_ms: now_ms.saturating_add(HOLD_MS),
                },
            );
            self.show(entity, Some(next.to_string()));
        }
        next.to_string()
    }

    /// End expired holds and show the confirmed value. Returns whether
    /// anything visible changed.
    pub fn tick(&mut self, now_ms: u64) -> bool {
        let expired: Vec<String> = self
            .pending
            .iter()
            .filter(|(_, p)| now_ms >= p.until_ms)
            .map(|(id, _)| id.clone())
            .collect();
        let mut changed = false;
        for id in expired {
            self.pending.remove(&id);
            let confirmed = self.confirmed.get(&id).cloned();
            changed |= self.show(&id, confirmed);
        }
        changed
    }

    /// Visible state per entity id.
    #[must_use]
    pub fn states(&self) -> &HashMap<String, String> {
        &self.visible
    }

    /// Record whether the HA WebSocket is up. States are kept either way.
    pub fn set_connected(&mut self, up: bool) {
        self.connected = up;
    }

    /// Whether the HA WebSocket is up.
    #[must_use]
    pub fn connected(&self) -> bool {
        self.connected
    }

    /// Set the visible value; returns whether it changed.
    fn show(&mut self, entity: &str, value: Option<String>) -> bool {
        match value {
            Some(value) => {
                if self.visible.get(entity) == Some(&value) {
                    false
                } else {
                    self.visible.insert(entity.to_string(), value);
                    true
                }
            }
            None => self.visible.remove(entity).is_some(),
        }
    }
}
