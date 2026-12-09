use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Owner {
    Radio,
    Host,
    Inet,
}

#[derive(Clone, Copy)]
pub(super) struct Accepted {
    pub owner: Owner,
    pub port: u8,
    pub channel: u8,
    pub at: Instant,
}

pub(super) struct State {
    window: Duration,
    /// Keyed by `(port, source, dest)` so the same pair on another radio is not suppressed.
    accepted: BTreeMap<(u8, String, String), Accepted>,
}

impl State {
    pub fn has_capacity(&self) -> bool {
        self.window.is_zero() || self.accepted.len() < 1024
    }

    pub fn find(&mut self, port: u8, source: &str, dest: &str, now: Instant) -> Option<Accepted> {
        self.accepted
            .retain(|_, entry| now.saturating_duration_since(entry.at) < self.window);
        self.accepted
            .get(&(port, source.to_string(), dest.to_string()))
            .copied()
    }

    pub fn record(&mut self, port: u8, source: &str, dest: &str, accepted: Accepted) {
        if !self.window.is_zero() {
            self.accepted
                .insert((port, source.to_string(), dest.to_string()), accepted);
        }
    }

    pub fn release(&mut self, owner: Owner, port: u8, channel: u8) {
        self.accepted.retain(|_, entry| {
            entry.owner != owner || entry.port != port || entry.channel != channel
        });
    }
}

#[derive(Clone)]
pub(crate) struct SabmDedup(Arc<Mutex<State>>);

impl SabmDedup {
    pub fn new(window: Duration) -> Self {
        Self(Arc::new(Mutex::new(State {
            window,
            accepted: BTreeMap::new(),
        })))
    }

    pub(super) fn lock(&self) -> Result<MutexGuard<'_, State>, &'static str> {
        self.0
            .lock()
            .map_err(|_| "SABM deduplication lock poisoned")
    }
}

impl Default for SabmDedup {
    fn default() -> Self {
        Self::new(Duration::ZERO)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn config_defaults_and_override() {
        let legacy: crate::config::TncConfig = toml::from_str("").unwrap();
        assert_eq!(legacy.sabm_dedup_ms, 2000);
        let configured: crate::config::TncConfig = toml::from_str("sabm_dedup_ms = 25").unwrap();
        assert_eq!(configured.sabm_dedup_ms, 25);
        let disabled: crate::config::TncConfig = toml::from_str("sabm_dedup_ms = 0").unwrap();
        assert_eq!(disabled.sabm_dedup_ms, 0);
    }
}
