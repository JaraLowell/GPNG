//! UI-frame subscriptions for the Subscription window.
//!
//! A room is a destination (`CQ`, `BEACON`, an APRS tocall). Only AX.25 **UI**
//! frames whose destination matches are kept. APRS and packet UI both qualify.
//! Connected I / S / U frames do not.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use super::padlog;

/// Rooms kept in the window. Extra adds are refused.
pub const MAX_ROOMS: usize = 32;

/// APRS `WIDEx-y` path for our Subscription send. `2` goes out as `WIDE2-2`.
/// `x` is the hops requested and `y` starts equal to `x`. `0` leaves the path empty.
pub fn wide_path(max_hops: u32) -> Vec<String> {
    if max_hops == 0 {
        return Vec::new();
    }
    let hops = max_hops.min(8);
    vec![format!("WIDE{hops}-{hops}")]
}

/// Destination token: 1..=6 callsign characters, optional `-0`…`-15`.
pub fn normalize_dest(raw: &str) -> Option<String> {
    let token = raw
        .trim()
        .split_whitespace()
        .next()
        .unwrap_or("")
        .trim_matches(|c: char| !(c.is_ascii_alphanumeric() || c == '-'));
    if token.is_empty() {
        return None;
    }
    let up = token.to_ascii_uppercase();
    let (base, ssid) = match up.split_once('-') {
        Some((base, ssid)) => (base, Some(ssid)),
        None => (up.as_str(), None),
    };
    if base.is_empty() || base.len() > 6 || !base.chars().all(|c| c.is_ascii_alphanumeric()) {
        return None;
    }
    if let Some(ssid) = ssid {
        let n: u8 = ssid.parse().ok()?;
        if n > 15 {
            return None;
        }
        if n == 0 {
            return Some(base.to_string());
        }
        return Some(format!("{base}-{n}"));
    }
    Some(base.to_string())
}

/// True when this UI destination is the subscribed room.
/// Both sides are uppercased first, so `global` and `GLOBAL` are the same room.
pub fn dest_matches(frame_dest: &str, room: &str) -> bool {
    match (normalize_dest(frame_dest), normalize_dest(room)) {
        (Some(a), Some(b)) => a == b,
        _ => false,
    }
}

/// Destination after `to` on a monitor header. The line is uppercased first,
/// so `to global` matches the room `GLOBAL`.
pub fn dest_in_line(line: &str) -> Option<String> {
    let up = line.to_ascii_uppercase();
    let to_at = up.find(" TO ")?;
    let after = up[to_at + 4..].trim_start();
    let end = [" VIA ", " CTL "]
        .iter()
        .filter_map(|mark| after.find(mark))
        .min()
        .unwrap_or(after.len());
    normalize_dest(after[..end].split_whitespace().next().unwrap_or(""))
}

/// Monitor header whose control field is UI (`ctl UI`, `ctl UI^`).
pub fn header_is_ui(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    let Some(at) = lower.find(" ctl ") else {
        return false;
    };
    lower[at + 5..].trim_start().starts_with("ui")
}

/// First line of a subscription message: `{Dec 22nd} {time} {from}`.
pub fn message_header(date: &str, time: &str, from: &str) -> String {
    format!("{date} {time} {from}")
}

/// Month abbreviation, day, and ordinal (`Dec 22nd`).
pub fn date_stamp(month: u32, day: u32) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let month = MONTHS
        .get(month.saturating_sub(1) as usize)
        .copied()
        .unwrap_or("Jan");
    format!("{month} {day}{}", ordinal(day))
}

fn ordinal(day: u32) -> &'static str {
    match day % 100 {
        11 | 12 | 13 => "th",
        _ => match day % 10 {
            1 => "st",
            2 => "nd",
            3 => "rd",
            _ => "th",
        },
    }
}

/// True for a stored `{date} {time} {from}` row, including the older `{time} {from}` form.
pub fn is_message_header(line: &str) -> bool {
    let mut parts = line.split_whitespace();
    let Some(first) = parts.next() else {
        return false;
    };
    if is_hhmm(first) {
        return parts.next().is_some();
    }
    let months = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    if !months.iter().any(|m| first.eq_ignore_ascii_case(m)) {
        return false;
    }
    let Some(day) = parts.next() else {
        return false;
    };
    let day_digits: String = day.chars().take_while(|c| c.is_ascii_digit()).collect();
    if day_digits.is_empty() {
        return false;
    }
    parts.next().is_some_and(is_hhmm) && parts.next().is_some()
}

fn is_hhmm(token: &str) -> bool {
    let Some((h, m)) = token.split_once(':') else {
        return false;
    };
    h.len() == 2
        && m.len() == 2
        && h.bytes().all(|b| b.is_ascii_digit())
        && m.bytes().all(|b| b.is_ascii_digit())
}

/// Callsign on a stored `{date} {time} {from}` row.
pub fn header_from(line: &str) -> Option<String> {
    if !is_message_header(line) {
        return None;
    }
    line.split_whitespace()
        .last()
        .map(|call| call.to_ascii_uppercase())
}

/// True when this room log already holds `{from, payload}`, however many
/// other messages sit between that copy and now.
pub fn log_has_message<'a>(
    lines: impl IntoIterator<Item = &'a str>,
    from: &str,
    payload: &str,
) -> bool {
    let from = from.trim().to_ascii_uppercase();
    let want = payload_key(
        &payload_rows(payload)
            .into_iter()
            .map(|row| crate::tnc::ax25::escape_monitor_text(&row))
            .collect::<Vec<_>>()
            .join("\n"),
    );
    let mut current: Option<String> = None;
    let mut rows: Vec<String> = Vec::new();
    let same = |who: &Option<String>, rows: &[String]| {
        who.as_deref() == Some(from.as_str()) && payload_key(&rows.join("\n")) == want
    };
    for line in lines {
        if let Some(who) = header_from(line) {
            if same(&current, &rows) {
                return true;
            }
            current = Some(who);
            rows.clear();
        } else if current.is_some() {
            rows.push(line.to_string());
        }
    }
    same(&current, &rows)
}

/// Payload rows under that header. Monitor indent is stripped.
pub fn payload_rows(payload: &str) -> Vec<String> {
    let text = payload.replace("\r\n", "\n").replace('\r', "\n");
    let mut rows: Vec<String> = text
        .split('\n')
        .map(|line| line.trim_start().to_string())
        .collect();
    while rows.last().is_some_and(|line| line.is_empty()) {
        rows.pop();
    }
    if rows.is_empty() {
        rows.push(String::new());
    }
    rows
}

/// Payload text used to recognise a repeat. Line ends do not count.
pub fn payload_key(payload: &str) -> String {
    payload
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .trim_end_matches('\n')
        .to_string()
}

pub fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Seen messages and repeats still waiting to go out.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RepeatStore {
    #[serde(default)]
    pub seen: Vec<SeenEntry>,
    #[serde(default)]
    pub repeats: Vec<RepeatEntry>,
    /// UI frames already relayed once. The WIDE count is not part of the key.
    #[serde(default)]
    pub relayed: Vec<SeenEntry>,
}

/// How long a relayed `{from, dest, payload}` stays blocked.
pub const RELAY_SECS: u64 = 120;

/// Chat lines kept waiting for a repeat. A new line drops the oldest.
/// Five is enough for a short exchange and keeps a LoRa or CB channel
/// from sending a long backlog at the next interval.
pub const REPEAT_QUEUE: usize = 5;

/// How long a UI frame we already sent stays in memory.
/// A copy heard on radio with the same from and payload is not sent again,
/// even when our call is not in that path. iNET stations can put it back on air.
pub const SENT_UI_SECS: u64 = 60;

/// UI frames this station already transmitted. Kept in memory only.
#[derive(Debug, Default)]
pub struct SentUiCache {
    entries: Vec<(String, String, u64)>,
}

impl SentUiCache {
    fn prune(&mut self, now: u64) {
        self.entries
            .retain(|(_, _, at)| now.saturating_sub(*at) < SENT_UI_SECS);
    }

    /// True when we already sent this `{from, payload}` inside the window.
    pub fn already_sent(&mut self, from: &str, payload: &str, now: u64) -> bool {
        self.prune(now);
        let from = from.trim().to_ascii_uppercase();
        let payload = payload_key(payload);
        self.entries
            .iter()
            .any(|(have_from, have_payload, _)| have_from == &from && have_payload == &payload)
    }

    /// Remember a UI frame we just sent.
    pub fn note_sent(&mut self, from: &str, payload: &str, now: u64) {
        if self.already_sent(from, payload, now) {
            return;
        }
        self.entries
            .push((from.trim().to_ascii_uppercase(), payload_key(payload), now));
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SeenEntry {
    pub from: String,
    pub dest: String,
    pub payload: String,
    pub at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RepeatEntry {
    pub dest: String,
    pub payload: String,
    /// Sends still to go. The first send already left.
    pub left: u32,
    pub due: u64,
}

impl RepeatStore {
    pub fn path(log_dir: &Path) -> PathBuf {
        padlog::pads_dir(log_dir).join("sub-state.toml")
    }

    pub fn load(log_dir: &Path) -> Self {
        let Ok(text) = fs::read_to_string(Self::path(log_dir)) else {
            return Self::default();
        };
        toml::from_str(&text).unwrap_or_default()
    }

    pub fn save(&self, log_dir: &Path) {
        let path = Self::path(log_dir);
        if let Some(parent) = path.parent() {
            if crate::paths::ensure_dir(parent).is_err() {
                return;
            }
        }
        let Ok(text) = toml::to_string(self) else {
            return;
        };
        let tmp = path.with_extension("tmp");
        if fs::write(&tmp, text).is_err() {
            return;
        }
        if fs::rename(&tmp, &path).is_err() {
            let _ = fs::remove_file(&tmp);
            let _ = fs::write(&path, toml::to_string(self).unwrap_or_default());
        }
    }

    pub fn prune(&mut self, now: u64, seen_secs: u64) {
        self.seen
            .retain(|entry| now.saturating_sub(entry.at) < seen_secs.max(1));
        self.relayed
            .retain(|entry| now.saturating_sub(entry.at) < RELAY_SECS);
        self.repeats.retain(|entry| entry.left > 0);
        self.trim_repeats();
    }

    fn trim_repeats(&mut self) {
        if self.repeats.len() > REPEAT_QUEUE {
            let drop = self.repeats.len() - REPEAT_QUEUE;
            self.repeats.drain(..drop);
        }
    }

    /// True when this `{from, dest, payload}` was already relayed, whatever the WIDE count.
    /// A copy whose hop is one lower is the same frame coming back.
    pub fn already_relayed(&mut self, from: &str, dest: &str, payload: &str, now: u64) -> bool {
        self.relayed
            .retain(|entry| now.saturating_sub(entry.at) < RELAY_SECS);
        let from = from.trim().to_ascii_uppercase();
        let dest = normalize_dest(dest).unwrap_or_else(|| dest.trim().to_ascii_uppercase());
        let payload = payload_key(payload);
        self.relayed
            .iter()
            .any(|entry| entry.from == from && entry.dest == dest && entry.payload == payload)
    }

    pub fn note_relayed(&mut self, from: &str, dest: &str, payload: &str, now: u64) {
        if self.already_relayed(from, dest, payload, now) {
            return;
        }
        self.relayed.push(SeenEntry {
            from: from.trim().to_ascii_uppercase(),
            dest: normalize_dest(dest).unwrap_or_else(|| dest.trim().to_ascii_uppercase()),
            payload: payload_key(payload),
            at: now,
        });
    }

    /// True when this `{from, dest, payload}` was already shown inside the window.
    /// The first copy is recorded. A later repeat returns true and is not shown.
    pub fn note_seen(
        &mut self,
        from: &str,
        dest: &str,
        payload: &str,
        now: u64,
        seen_secs: u64,
    ) -> bool {
        self.prune(now, seen_secs);
        let from = from.trim().to_ascii_uppercase();
        let dest = normalize_dest(dest).unwrap_or_else(|| dest.trim().to_ascii_uppercase());
        let payload = payload_key(payload);
        if self
            .seen
            .iter()
            .any(|entry| entry.from == from && entry.dest == dest && entry.payload == payload)
        {
            return true;
        }
        self.seen.push(SeenEntry {
            from,
            dest,
            payload,
            at: now,
        });
        false
    }

    /// Queue the remaining sends after the first one already went out.
    pub fn queue_repeats(
        &mut self,
        dest: &str,
        payload: &str,
        repeats: u32,
        interval_minutes: u32,
        now: u64,
    ) {
        let left = repeats.saturating_sub(1);
        if left == 0 {
            return;
        }
        let dest = normalize_dest(dest).unwrap_or_else(|| dest.trim().to_ascii_uppercase());
        let payload = payload_key(payload);
        if self
            .repeats
            .iter()
            .any(|entry| entry.dest == dest && entry.payload == payload)
        {
            return;
        }
        let gap = u64::from(interval_minutes.clamp(1, 15)) * 60;
        self.repeats.push(RepeatEntry {
            dest,
            payload,
            left,
            due: now.saturating_add(gap),
        });
        self.trim_repeats();
    }

    pub fn drop_dest(&mut self, dest: &str) {
        let Some(dest) = normalize_dest(dest) else {
            return;
        };
        self.repeats.retain(|entry| entry.dest != dest);
    }
}

pub fn log_path(log_dir: &Path, dest: &str) -> PathBuf {
    let dest = normalize_dest(dest).unwrap_or_else(|| dest.trim().to_ascii_uppercase());
    let safe: String = dest
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    padlog::pads_dir(log_dir).join(format!("sub-{safe}.txt"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subscription_path_is_the_configured_wide_hop() {
        assert_eq!(wide_path(2), vec!["WIDE2-2"]);
        assert_eq!(wide_path(1), vec!["WIDE1-1"]);
        assert_eq!(wide_path(8), vec!["WIDE8-8"]);
        assert!(wide_path(0).is_empty());
        assert_eq!(wide_path(9), vec!["WIDE8-8"]);
    }

    #[test]
    fn dest_is_the_ui_to_call() {
        assert_eq!(normalize_dest("global").as_deref(), Some("GLOBAL"));
        assert_eq!(normalize_dest(" cq ").as_deref(), Some("CQ"));
        assert_eq!(normalize_dest("CQ-0").as_deref(), Some("CQ"));
        assert_eq!(normalize_dest("APZ001").as_deref(), Some("APZ001"));
        assert_eq!(
            normalize_dest("beacon via wide1-1").as_deref(),
            Some("BEACON")
        );
        assert!(normalize_dest("").is_none());
        assert!(normalize_dest("TOO-LONG-CALL").is_none());
    }

    #[test]
    fn only_the_same_destination_matches() {
        assert!(dest_matches("global", "GLOBAL"));
        assert!(dest_matches("CQ", "cq"));
        assert!(dest_matches("APRS", "APRS"));
        assert!(dest_matches("NEWS", "NEWS"));
        assert!(!dest_matches("CQ", "BEACON"));
        assert!(!dest_matches("APZ001", "APRS"));
        assert!(!dest_matches("WIDE1-1", "NEWS"));
    }

    #[test]
    fn a_monitor_line_is_uppercased_before_the_room_check() {
        assert_eq!(
            dest_in_line("fm dl1abc to global via wide1-2 ctl UI").as_deref(),
            Some("GLOBAL")
        );
        assert!(dest_matches(
            &dest_in_line("1:fm pe1aaa to Global ctl UI^").unwrap(),
            "global"
        ));
        assert!(dest_in_line("fm dl1abc to CQ ctl I").is_some());
    }

    #[test]
    fn path_vias_do_not_replace_the_destination() {
        assert_eq!(
            normalize_dest("NEWS via WIDE1-1,WIDE2-1").as_deref(),
            Some("NEWS")
        );
        assert!(dest_matches("NEWS", "NEWS"));
    }

    #[test]
    fn ui_headers_are_recognised() {
        assert!(header_is_ui("fm 12:01 DL1ABC to CQ ctl UI pid F0"));
        assert!(header_is_ui("fm DL1ABC to APZ001 ctl UI^ pid F0"));
        assert!(!header_is_ui("fm DL1ABC to DB0BOX ctl I11 pid F0"));
        assert!(!header_is_ui("fm DL1ABC to CQ ctl SABM"));
    }

    #[test]
    fn message_is_time_from_then_payload() {
        assert_eq!(date_stamp(12, 22), "Dec 22nd");
        assert_eq!(
            message_header("Dec 22nd", "12:01", "DL1ABC"),
            "Dec 22nd 12:01 DL1ABC"
        );
        assert!(is_message_header("Dec 22nd 12:01 DL1ABC"));
        assert!(is_message_header("12:01 DL1ABC"));
        assert!(!is_message_header("hello CQ"));
        assert_eq!(
            payload_rows("   hello\r\n   there\r\n"),
            vec!["hello".to_string(), "there".to_string()]
        );
    }

    #[test]
    fn a_repeat_already_in_the_log_is_ignored_after_other_lines() {
        let lines = [
            "Dec 22nd 12:00 DL1ABC",
            "hello",
            "Dec 22nd 12:01 PE1AAA",
            "one",
            "Dec 22nd 12:02 PE1AAA",
            "two",
            "Dec 22nd 12:03 PA0XYZ",
            "three",
            "Dec 22nd 12:04 PB0AAA",
            "four",
        ];
        assert!(log_has_message(lines, "dl1abc", "hello\r"));
        assert!(!log_has_message(lines, "DL1ABC", "other"));
        assert!(!log_has_message(lines, "PE1AAA", "hello"));
    }

    #[test]
    fn a_repeat_with_the_same_from_dest_and_payload_is_ignored() {
        let mut store = RepeatStore::default();
        assert!(!store.note_seen("dl1abc", "cq", "hello\r\n", 100, 1800));
        assert!(store.note_seen("DL1ABC", "CQ", "hello", 160, 1800));
        assert!(!store.note_seen("DL1ABC", "CQ", "other", 160, 1800));
        assert!(!store.note_seen("DL1ABC", "NEWS", "hello", 160, 1800));
        assert!(!store.note_seen("DL1ABC", "CQ", "hello", 100 + 1800, 1800));
    }

    #[test]
    fn repeats_are_queued_after_the_first_send() {
        let mut store = RepeatStore::default();
        store.queue_repeats("CQ", "hello", 3, 10, 1_000);
        assert_eq!(store.repeats.len(), 1);
        assert_eq!(store.repeats[0].left, 2);
        assert_eq!(store.repeats[0].due, 1_000 + 600);
        store.queue_repeats("cq", "hello\n", 3, 10, 1_000);
        assert_eq!(store.repeats.len(), 1);
        store.queue_repeats("CQ", "once", 1, 10, 1_000);
        assert_eq!(store.repeats.len(), 1);
    }

    #[test]
    fn the_repeat_queue_keeps_only_the_last_five_lines() {
        let mut store = RepeatStore::default();
        for n in 1..=6 {
            store.queue_repeats("CQ", &format!("line {n}"), 3, 10, 1_000);
        }
        assert_eq!(store.repeats.len(), REPEAT_QUEUE);
        assert_eq!(store.repeats[0].payload, "line 2");
        assert_eq!(store.repeats[4].payload, "line 6");
    }

    #[test]
    fn a_sent_ui_frame_is_not_sent_again_for_one_minute() {
        let mut cache = SentUiCache::default();
        assert!(!cache.already_sent("DL1ABC", "hello", 10));
        cache.note_sent("dl1abc", "hello\r", 10);
        assert!(cache.already_sent("DL1ABC", "hello", 20));
        assert!(!cache.already_sent("DL1ABC", "other", 20));
        assert!(!cache.already_sent("PE1AAA", "hello", 20));
        assert!(!cache.already_sent("DL1ABC", "hello", 10 + SENT_UI_SECS));
    }

    #[test]
    fn a_relayed_frame_is_not_repeated_when_the_wide_count_drops() {
        let mut store = RepeatStore::default();
        assert!(!store.already_relayed("DL1ABC", "CQ", "hello", 10));
        store.note_relayed("dl1abc", "cq", "hello\r", 10);
        assert!(store.already_relayed("DL1ABC", "CQ", "hello", 20));
        assert!(!store.already_relayed("DL1ABC", "CQ", "hello", 10 + RELAY_SECS));
    }

    #[test]
    fn repeat_store_survives_a_reload() {
        let dir = std::env::temp_dir().join(format!("gpng-sub-state-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut store = RepeatStore::default();
        store.note_seen("DL1ABC", "CQ", "hello", 50, 1800);
        store.queue_repeats("CQ", "hello", 3, 10, 50);
        store.note_relayed("DL1ABC", "CQ", "hello", 50);
        store.save(&dir);
        let loaded = RepeatStore::load(&dir);
        assert_eq!(loaded.seen, store.seen);
        assert_eq!(loaded.repeats, store.repeats);
        assert_eq!(loaded.relayed, store.relayed);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
