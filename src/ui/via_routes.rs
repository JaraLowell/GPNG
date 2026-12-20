//! Return ports learned from the two sides of a connected VIA path.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::tnc::ax25::{Ax25Frame, Ax25FrameType};

const IDLE_LIMIT: Duration = Duration::from_secs(24 * 60 * 60);
const MAX_ROUTES: usize = 1024;

#[derive(Hash, PartialEq, Eq)]
struct Key {
    endpoints: [String; 2],
    via: Vec<String>,
}

struct Route {
    ports: [Option<u8>; 2],
    closing: Option<usize>,
    seen: Instant,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Decision {
    Discover,
    Forward(u8),
    WrongPort,
}

#[derive(Default)]
pub(super) struct ViaRoutes {
    routes: HashMap<Key, Route>,
}

impl ViaRoutes {
    pub(super) fn observe(&mut self, frame: &Ax25Frame, input: u8, now: Instant) -> Decision {
        if frame.via.is_empty() || frame.src == frame.dest || frame.kind == Ax25FrameType::Ui {
            return Decision::Discover;
        }
        self.routes
            .retain(|_, route| now.saturating_duration_since(route.seen) < IDLE_LIMIT);
        let reversed = frame.src > frame.dest;
        let side = usize::from(reversed);
        let mut via = frame.via.clone();
        if reversed {
            via.reverse();
        }
        let key = Key {
            endpoints: if reversed {
                [frame.dest.clone(), frame.src.clone()]
            } else {
                [frame.src.clone(), frame.dest.clone()]
            },
            via,
        };
        if !self.routes.contains_key(&key) {
            if frame.kind != Ax25FrameType::Sabm || !frame.command {
                return Decision::Discover;
            }
            if self.routes.len() >= MAX_ROUTES {
                if let Some(oldest) = self.routes.iter().min_by_key(|(_, route)| route.seen) {
                    let oldest = Key {
                        endpoints: oldest.0.endpoints.clone(),
                        via: oldest.0.via.clone(),
                    };
                    self.routes.remove(&oldest);
                }
            }
            self.routes.insert(
                key,
                Route {
                    ports: if side == 0 {
                        [Some(input), None]
                    } else {
                        [None, Some(input)]
                    },
                    closing: None,
                    seen: now,
                },
            );
            return Decision::Discover;
        }

        let route = self.routes.get_mut(&key).expect("route exists");
        if route.ports[side].is_some_and(|port| port != input) {
            return Decision::WrongPort;
        }
        route.ports[side] = Some(input);
        route.seen = now;
        let destination = route.ports[1 - side];
        let finished = frame.kind == Ax25FrameType::Dm
            || (frame.kind == Ax25FrameType::Ua && route.closing == Some(1 - side));
        if frame.kind == Ax25FrameType::Disc {
            route.closing = Some(side);
        }
        if finished {
            self.routes.remove(&key);
        }
        destination.map_or(Decision::Discover, Decision::Forward)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tnc::ax25;
    use crate::tnc::mqtt::MQTT_PORT;

    fn parsed(raw: &[u8]) -> Ax25Frame {
        ax25::parse_frame(raw).unwrap()
    }

    #[test]
    fn reverse_and_subsequent_traffic_follow_the_original_ports() {
        let mut routes = ViaRoutes::default();
        let now = Instant::now();
        let sabm = parsed(&ax25::build_sabm_via("DEST", "ORIGIN", &["DIGI", "NEXT"]));
        let ua = parsed(&ax25::build_ua_via(
            "ORIGIN",
            "DEST",
            true,
            &["NEXT", "DIGI"],
        ));
        assert_eq!(routes.observe(&sabm, 1, now), Decision::Discover);
        assert_eq!(routes.observe(&ua, 2, now), Decision::Forward(1));
        assert_eq!(routes.observe(&sabm, 1, now), Decision::Forward(2));
        assert_eq!(routes.observe(&ua, MQTT_PORT, now), Decision::WrongPort);
        assert_eq!(routes.observe(&ua, 2, now), Decision::Forward(1));
    }

    #[test]
    fn relayed_beacon_and_other_port_copies_do_not_move_a_live_path() {
        let mut routes = ViaRoutes::default();
        let now = Instant::now();
        let sabm = parsed(&ax25::build_sabm_via("DEST", "ORIGIN", &["DIGI"]));
        let ua = parsed(&ax25::build_ua_via("ORIGIN", "DEST", true, &["DIGI"]));
        let beacon = parsed(&ax25::build_ui("CQ", "DEST", &["RELAY"], b"beacon"));
        assert_eq!(routes.observe(&sabm, 1, now), Decision::Discover);
        assert_eq!(routes.observe(&ua, 2, now), Decision::Forward(1));
        assert_eq!(routes.observe(&beacon, 3, now), Decision::Discover);
        assert_eq!(routes.observe(&ua, 3, now), Decision::WrongPort);
        assert_eq!(routes.observe(&sabm, 1, now), Decision::Forward(2));
        assert_eq!(routes.observe(&ua, 2, now), Decision::Forward(1));
    }

    #[test]
    fn inet_can_be_an_original_path_and_unrelated_paths_are_independent() {
        let mut routes = ViaRoutes::default();
        let now = Instant::now();
        let sabm = parsed(&ax25::build_sabm_via("DEST", "ORIGIN", &["DIGI"]));
        let ua = parsed(&ax25::build_ua_via("ORIGIN", "DEST", true, &["DIGI"]));
        let other = parsed(&ax25::build_ua_via("ORIGIN", "DEST", true, &["OTHER"]));
        assert_eq!(routes.observe(&sabm, MQTT_PORT, now), Decision::Discover);
        assert_eq!(routes.observe(&other, 2, now), Decision::Discover);
        assert_eq!(routes.observe(&ua, 2, now), Decision::Forward(MQTT_PORT));
        assert_eq!(routes.observe(&sabm, MQTT_PORT, now), Decision::Forward(2));
    }

    #[test]
    fn disconnect_and_idle_expiry_release_the_path() {
        let mut routes = ViaRoutes::default();
        let now = Instant::now();
        let sabm = parsed(&ax25::build_sabm_via("DEST", "ORIGIN", &["DIGI"]));
        let ua = parsed(&ax25::build_ua_via("ORIGIN", "DEST", true, &["DIGI"]));
        let disc = parsed(&ax25::build_disc_via("DEST", "ORIGIN", &["DIGI"]));
        assert_eq!(routes.observe(&sabm, 1, now), Decision::Discover);
        assert_eq!(routes.observe(&ua, 2, now), Decision::Forward(1));
        assert_eq!(routes.observe(&disc, 1, now), Decision::Forward(2));
        assert_eq!(routes.observe(&ua, 2, now), Decision::Forward(1));
        assert_eq!(routes.observe(&sabm, 3, now), Decision::Discover);
        assert_eq!(routes.observe(&ua, 2, now + IDLE_LIMIT), Decision::Discover);
    }
}
