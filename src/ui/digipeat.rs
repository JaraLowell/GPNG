use std::collections::VecDeque;
use std::time::{Duration, Instant};

use crate::config::Config;
use crate::tnc::ax25::{self, Ax25Frame};

#[derive(Default)]
pub(super) struct Digipeater {
    seen: VecDeque<(u8, Vec<u8>, Instant)>,
}

pub(super) struct Forward {
    pub frame: Vec<u8>,
    pub targets: Vec<u8>,
}

impl Digipeater {
    pub fn plan(
        &mut self,
        cfg: &Config,
        frame: &Ax25Frame,
        payload: &[u8],
        source: u8,
        inet_up: bool,
        ours: &[String],
        now: Instant,
    ) -> Option<Forward> {
        let own = |call: &str| {
            let base = crate::cipher::base_call(call.trim().trim_end_matches('*'));
            !base.is_empty()
                && ours
                    .iter()
                    .any(|our| crate::cipher::base_call(our.trim().trim_end_matches('*')) == base)
        };
        if own(&frame.src) || frame.via.iter().any(|hop| own(hop)) {
            return None;
        }
        let targets = cfg.digipeat_targets(source, inet_up);
        if targets.is_empty() {
            return None;
        }
        let raw = ax25::digipeat_beacon(payload, cfg.primary_mycall())?;
        self.seen
            .retain(|(_, _, at)| now.saturating_duration_since(*at) < Duration::from_secs(20));
        // A later copy from another radio must not echo onto the original input.
        self.remember(source, &raw, now);
        let targets: Vec<_> = targets
            .into_iter()
            .filter(|target| {
                !self
                    .seen
                    .iter()
                    .any(|(port, seen, _)| port == target && *seen == raw)
            })
            .collect();
        if targets.is_empty() {
            return None;
        }
        Some(Forward {
            frame: raw,
            targets,
        })
    }

    pub fn remember(&mut self, port: u8, frame: &[u8], now: Instant) {
        if self
            .seen
            .iter()
            .any(|(target, seen, _)| *target == port && seen == frame)
        {
            return;
        }
        self.seen.push_back((port, frame.to_vec(), now));
        while self.seen.len() > 256 {
            self.seen.pop_front();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::TncLink;
    use crate::tnc::mqtt::MQTT_PORT;

    #[test]
    fn route_selection_deduplicates_per_output_and_rejects_own_frames() {
        let mut cfg = Config::default();
        cfg.station.mycall[0] = "N0CALL".into();
        cfg.tnc.protocol = "tfpcx".into();
        cfg.tnc.links = vec![
            TncLink {
                protocol: "kiss".into(),
                ports: vec![0, 1],
                transport: "tcp".into(),
                ..TncLink::default()
            },
            TncLink {
                protocol: "kiss".into(),
                ports: vec![2],
                transport: "tcp".into(),
                ..TncLink::default()
            },
        ];
        cfg.session.digipeater = true;
        cfg.set_digipeat_route(0, 1, true);
        cfg.set_digipeat_route(0, MQTT_PORT, false);
        cfg.set_digipeat_route(1, MQTT_PORT, true);
        let mut raw = ax25::build_ui("CQ", "N0PEER", &[], b"hello");
        raw[14] |= 0x10;
        raw[15] = 0x22;
        let frame = ax25::parse_frame(&raw).unwrap();
        let ours = vec!["N0CALL".to_string(), "N0OTH".to_string()];
        let now = Instant::now();
        let mut repeater = Digipeater::default();
        let first = repeater
            .plan(&cfg, &frame, &raw, 0, true, &ours, now)
            .unwrap();
        assert_eq!(first.targets, vec![1, 2]);
        let forwarded = ax25::parse_frame(&first.frame).unwrap();
        assert_eq!(forwarded.src, "N0PEER");
        assert_eq!(forwarded.via, vec!["N0CALL"]);
        assert_eq!(forwarded.repeated, vec![true]);
        assert_eq!(&first.frame[..13], &raw[..13]);
        assert_eq!(first.frame[13], raw[13] & !1);
        assert_eq!(&first.frame[21..], &raw[14..]);
        repeater.remember(1, &first.frame, now);
        repeater.remember(2, &first.frame, now);

        assert!(repeater
            .plan(&cfg, &frame, &raw, 0, true, &ours, now)
            .is_none());
        let other_input = repeater
            .plan(&cfg, &frame, &raw, 1, true, &ours, now)
            .unwrap();
        assert_eq!(other_input.targets, vec![MQTT_PORT]);
        assert!(repeater
            .plan(&cfg, &forwarded, &first.frame, 2, true, &ours, now)
            .is_none());
        let own_raw = ax25::build_ui("CQ", "N0OTH-1", &[], b"hello");
        let own = ax25::parse_frame(&own_raw).unwrap();
        assert!(repeater
            .plan(&cfg, &own, &own_raw, 0, true, &ours, now)
            .is_none());
        let large_raw = ax25::build_ui("CQ", "N0PEER", &[], &[b'x'; 129]);
        let large = ax25::parse_frame(&large_raw).unwrap();
        assert!(repeater
            .plan(&cfg, &large, &large_raw, 0, true, &ours, now)
            .is_none());
        let binary_raw = ax25::build_ui("CQ", "N0PEER", &[], &[0xff]);
        let binary = ax25::parse_frame(&binary_raw).unwrap();
        let first_binary = repeater
            .plan(&cfg, &binary, &binary_raw, 0, true, &ours, now)
            .unwrap();
        repeater.remember(1, &first_binary.frame, now);
        let other_raw = ax25::build_ui("CQ", "N0PEER", &[], &[0xfe]);
        let other = ax25::parse_frame(&other_raw).unwrap();
        assert!(repeater
            .plan(&cfg, &other, &other_raw, 0, true, &ours, now)
            .unwrap()
            .targets
            .contains(&1));
        assert!(repeater
            .plan(
                &cfg,
                &frame,
                &raw,
                0,
                true,
                &ours,
                now + Duration::from_secs(20)
            )
            .is_some());
        cfg.session.digipeater = false;
        assert!(repeater
            .plan(&cfg, &frame, &raw, 0, true, &ours, now)
            .is_none());
    }
}
