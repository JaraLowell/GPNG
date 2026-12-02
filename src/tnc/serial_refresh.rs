//! Serial KISS COM ports are closed and brought up again after 12 quiet hours.
//! A live AX.25 circuit postpones that by one hour, three times.
//! The next check then resets the port anyway. TCP KISS is not scheduled.

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use crate::config::{HostProtocol, TncConfig, TncLink};

use super::LinkPhase;

const QUIET_FOR: Duration = Duration::from_secs(12 * 60 * 60);
const BUSY_WAIT: Duration = Duration::from_secs(60 * 60);
const BUSY_WAITS: u8 = 3;

/// One serial KISS modem. `ports` empty means every circuit on that COM port.
struct Refresh {
    index: u8,
    ports: BTreeSet<u8>,
    label: String,
    open: bool,
    next: Option<Instant>,
    waits: u8,
}

pub(super) struct Job {
    pub port: u8,
    pub ports: BTreeSet<u8>,
    pub forced: bool,
}

#[derive(Default)]
pub(super) struct Due {
    pub lines: Vec<String>,
    pub jobs: Vec<Job>,
}

pub(super) struct Plan {
    links: Vec<Refresh>,
}

impl Plan {
    pub(super) fn from_config(config: &TncConfig) -> Self {
        let mut links = Vec::new();
        match config.protocol_kind() {
            HostProtocol::Kiss if !config.kiss_use_tcp() => {
                links.push(Refresh::new(0, BTreeSet::new()));
            }
            HostProtocol::Tfpcx => {
                if let Ok(validated) = config.validated_links() {
                    for (index, link) in validated.iter().enumerate() {
                        if serial_kiss(link) {
                            links.push(Refresh::new(
                                index as u8,
                                link.ports.iter().copied().collect(),
                            ));
                        }
                    }
                }
            }
            _ => {}
        }
        Self { links }
    }

    /// Arm on open. A dropped port waits until the driver opens it again.
    pub(super) fn note(&mut self, index: u8, label: &str, phase: LinkPhase, now: Instant) {
        let Some(link) = self.links.iter_mut().find(|link| link.index == index) else {
            return;
        };
        if !label.is_empty() {
            link.label = label.to_string();
        }
        match phase {
            LinkPhase::Open => {
                link.open = true;
                link.waits = 0;
                link.next = Some(now + QUIET_FOR);
            }
            LinkPhase::Pending | LinkPhase::Retry | LinkPhase::Closed | LinkPhase::Off => {
                link.open = false;
                link.waits = 0;
                link.next = None;
            }
        }
    }

    pub(super) fn poll(&mut self, now: Instant, busy: impl Fn(&BTreeSet<u8>) -> bool) -> Due {
        let mut due = Due::default();
        for link in &mut self.links {
            let Some(at) = link.next else {
                continue;
            };
            if !link.open || now < at {
                continue;
            }
            let occupied = busy(&link.ports);
            if !occupied || link.waits >= BUSY_WAITS {
                let forced = occupied;
                link.waits = 0;
                link.next = Some(now + QUIET_FOR);
                due.lines.push(if forced {
                    link.say("serial refresh, still connected after 3 waits")
                } else {
                    link.say("serial refresh, idle")
                });
                due.jobs.push(Job {
                    port: link.ports.iter().copied().next().unwrap_or(0),
                    ports: link.ports.clone(),
                    forced,
                });
            } else {
                link.waits += 1;
                link.next = Some(now + BUSY_WAIT);
                due.lines.push(link.say(&format!(
                    "serial refresh in 1h, still connected ({} of {BUSY_WAITS})",
                    link.waits
                )));
            }
        }
        due
    }
}

impl Refresh {
    fn new(index: u8, ports: BTreeSet<u8>) -> Self {
        Self {
            index,
            ports,
            label: String::new(),
            open: false,
            next: None,
            waits: 0,
        }
    }

    fn say(&self, rest: &str) -> String {
        let name = if self.label.is_empty() {
            "serial"
        } else {
            self.label.as_str()
        };
        format!("{name}: {rest}")
    }
}

fn serial_kiss(link: &TncLink) -> bool {
    link.is_kiss() && !link.uses_tcp()
}

