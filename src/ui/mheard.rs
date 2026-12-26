//! MHeard — stations heard (APRS / AX.25 UI), persisted as JSON in the log folder.
//!
//! The file is `data/LOG/MHEARD.json`. A copy still in `data/` is moved there
//! on the first open. The pane is a sheet: Date, Time, Port (when TFPCX has more than one
//! radio, or iNET is up), From, To, Packets, Last Payload, and Via. Packet counts stay
//! short (`30`, `1.3k`, `26m`). The payload is stored as one line (line
//! breaks become spaces) and kept in full. The sheet clips it to the
//! Last Payload column. Older `MHEARD.json` files omit `packets`,
//! `last_msg`, and `port`; those load as one packet, an empty message,
//! and no port.
//!
//! Each line is one hearing: the same call on one radio, heard direct or
//! through one digipeater path. A later VIA does not replace the direct
//! line, and another radio keeps its own line. The Via column stores the
//! hops that repeated the frame, without the H-bit `*` and without
//! `WIDE` aliases. `//MHeard` prints one row per line.
//!
//! Station names live in `NAMES.GP`, not on this list. `%N` and `//Name`
//! read and write that file.
//!
//! Optional `locator` / `lat` / `lon` come from payload filters (APRS position
//! or a 6-/8-character Maidenhead tag). Longer locators are kept when a later
//! packet only has a shorter tag. Older files omit those fields. When a fix is
//! known, the sheet shows a second line under Last Payload:
//! `GRID  Region  Country  N Km from QTH`.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};

use crate::locator::{self, PositionFix};
use crate::tnc::ax25;

use super::session::Ax25UiFrame;

/// Auto Clean stops at one year.
pub const CLEAN_DAYS_MAX: u32 = 365;
const DAY_MS: i64 = 24 * 60 * 60 * 1000;
/// Classic DOS GP: bare `//MHeard` sends this many newest rows.
const DEFAULT_REMOTE_LINES: usize = 10;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HeardStation {
    /// `yyyy/mm/dd`
    pub date: String,
    /// `hh:mm` (local)
    pub time: String,
    pub call: String,
    pub to: String,
    /// Digipeaters that repeated this hearing, comma-separated, heard order.
    /// Empty when the frame arrived direct. No `*` and no `WIDE` alias.
    #[serde(default)]
    pub via: String,
    /// True when this line was heard with no repeated hop.
    #[serde(default)]
    pub heard_direct: Option<bool>,
    /// Sort key — last heard UTC millis.
    pub heard_ms: i64,
    /// Packets heard on this line.
    ///
    /// Older files omit the field. Missing means one (the station is on the
    /// list, so it was heard at least once).
    #[serde(default = "one_packet")]
    pub packets: u64,
    /// Last information text, one line, kept in full. Line breaks are stored
    /// as spaces. The sheet clips this to the Last Payload column.
    #[serde(default)]
    pub last_msg: String,
    /// Radio port this line was heard on. Absent in older files.
    #[serde(default)]
    pub port: Option<u8>,
    /// Last known Maidenhead locator (6 or 8 characters) from the information field.
    #[serde(default)]
    pub locator: Option<String>,
    /// Latitude when an APRS (or locator-centre) fix is known.
    #[serde(default)]
    pub lat: Option<f64>,
    /// Longitude when an APRS (or locator-centre) fix is known.
    #[serde(default)]
    pub lon: Option<f64>,
    /// Older files kept one last line per radio here. Load splits those into
    /// separate lines and does not write the array back.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub radios: Vec<HeardRadio>,
}

/// One radio's last hear, as older `MHEARD.json` files stored it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HeardRadio {
    pub port: Option<u8>,
    pub date: String,
    pub time: String,
    /// Sort key — last heard on this radio, UTC millis.
    pub heard_ms: i64,
    pub to: String,
    #[serde(default)]
    pub via: String,
    #[serde(default)]
    pub heard_direct: Option<bool>,
    #[serde(default = "one_packet")]
    pub packets: u64,
    #[serde(default)]
    pub last_msg: String,
}

fn one_packet() -> u64 {
    1
}

fn apply_fix(entry: &mut HeardStation, fix: &PositionFix) {
    if !locator::should_replace_locator(entry.locator.as_deref(), fix) {
        return;
    }
    entry.locator = Some(fix.locator.clone());
    entry.lat = Some(fix.lat);
    entry.lon = Some(fix.lon);
}

impl HeardStation {
    pub fn from_ax25(frame: &Ax25UiFrame, when: DateTime<Local>, port: Option<u8>) -> Self {
        let hops = used_via_hops(&frame.via, false);
        Self {
            date: when.format("%Y/%m/%d").to_string(),
            time: when.format("%H:%M").to_string(),
            call: frame.src.clone(),
            to: frame.dest.clone(),
            via: hops.join(","),
            heard_direct: Some(hops.is_empty()),
            heard_ms: when.timestamp_millis(),
            packets: 1,
            last_msg: normalize_last_msg(&frame.info),
            port,
            locator: None,
            lat: None,
            lon: None,
            radios: Vec::new(),
        }
    }

    /// Hops to use when connecting back to this line. The frame arrived
    /// through the stored hops in heard order, so the return path is reversed.
    pub fn connect_via(&self) -> Vec<String> {
        let mut hops: Vec<String> = self
            .via
            .split(',')
            .map(|hop| hop.trim().trim_end_matches('*').trim().to_string())
            .filter(|hop| !hop.is_empty() && !ax25::wide_call(hop))
            .collect();
        hops.reverse();
        hops
    }

    fn same_line(&self, other: &HeardStation) -> bool {
        self.call.eq_ignore_ascii_case(&other.call)
            && self.port == other.port
            && self.via.eq_ignore_ascii_case(&other.via)
    }

    fn refresh_from(&mut self, incoming: &HeardStation) {
        self.date.clone_from(&incoming.date);
        self.time.clone_from(&incoming.time);
        self.heard_ms = incoming.heard_ms;
        self.to.clone_from(&incoming.to);
        self.via.clone_from(&incoming.via);
        self.heard_direct = Some(incoming.via.is_empty());
        self.packets = self.packets.saturating_add(1);
        if !incoming.last_msg.is_empty() {
            self.last_msg.clone_from(&incoming.last_msg);
        }
    }

    /// Shown in the MHeard pane and in `//MHeard`.
    pub fn listed(&self) -> bool {
        !self.call.is_empty() && !self.date.is_empty()
    }

    fn heard_direct(&self) -> bool {
        self.heard_direct.unwrap_or_else(|| self.via.is_empty())
    }

    /// `yyyy/mm/dd hh:mm  CALL_____ > TO_______  COUNT message  via PATH`
    ///
    /// `COUNT` is five columns. `message` is at most 60 characters.
    /// `show_port` inserts a two-column radio port after the time.
    pub fn display_line(&self) -> String {
        self.format_line(false)
    }

    pub fn format_line(&self, show_port: bool) -> String {
        let from = pad_call(&self.call);
        let to = pad_call(&self.to);
        let count = format_packet_count(self.packets);
        let msg = clip_last_msg(&self.last_msg);
        let mut line = format!("{} {}", self.date, self.time);
        if show_port {
            match self.port {
                Some(port) => line.push_str(&format!("  {port:>2}")),
                None => line.push_str("    "),
            }
        }
        line.push_str(&format!("  {from} > {to}  {count}"));
        if !msg.is_empty() {
            line.push(' ');
            line.push_str(&msg);
        }
        if !self.via.is_empty() {
            line.push_str("  via ");
            line.push_str(&self.via);
        }
        line
    }
}

/// Hops that carried the frame. Repeated hops keep their call and lose `*`.
/// `WIDE` aliases are not a station and are left out. A path with no H-bit
/// was requested and not used, so the frame was heard direct. Older saved
/// paths have no markers; those hops stay, minus `WIDE`.
fn used_via_hops(via: &[String], legacy: bool) -> Vec<String> {
    let marked = via.iter().any(|hop| hop.trim().ends_with('*'));
    via.iter()
        .filter(|hop| {
            if legacy && !marked {
                true
            } else {
                hop.trim().ends_with('*')
            }
        })
        .map(|hop| hop.trim().trim_end_matches('*').trim().to_string())
        .filter(|hop| !hop.is_empty() && !ax25::wide_call(hop))
        .collect()
}

fn split_via(via: &str) -> Vec<String> {
    via.split(',')
        .map(str::trim)
        .filter(|hop| !hop.is_empty())
        .map(str::to_string)
        .collect()
}

/// One `//MHeard` line.
struct RemoteHeard<'a> {
    call: &'a str,
    date: &'a str,
    time: &'a str,
    port: Option<u8>,
    packets: u64,
    heard_direct: bool,
    via: Option<&'a str>,
}

#[derive(Debug, Clone)]
pub struct MheardList {
    pub entries: Vec<HeardStation>,
    path: PathBuf,
    dirty: bool,
    /// Most stations kept. The newest stay. Each call may have several lines.
    limit: usize,
}

impl MheardList {
    pub fn load_default() -> Self {
        Self::load_from(default_mheard_path())
    }

    pub fn load_in(log_dir: &std::path::Path) -> Self {
        Self::load_from(crate::paths::adopt_log_file(log_dir, "MHEARD.json"))
    }

    pub fn load_from(path: PathBuf) -> Self {
        let mut list = Self {
            entries: Vec::new(),
            path: path.clone(),
            dirty: false,
            limit: 128,
        };
        if let Ok(raw) = fs::read_to_string(&path) {
            if let Ok(entries) = serde_json::from_str::<Vec<HeardStation>>(&raw) {
                list.entries = entries;
            }
        }
        let migrated = migrate_lines(&mut list.entries);
        // Older lists kept `//Name` rows that had never been heard.
        list.entries.retain(|e| e.listed());
        list.sort_newest_first();
        // Payloads saved before line breaks were flattened get rewritten
        // as one line the next time the file is read.
        if migrated | flatten_payloads(&mut list.entries) {
            list.dirty = true;
            let _ = list.save();
        }
        list
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn sort_newest_first(&mut self) {
        let mut newest: HashMap<String, i64> = HashMap::new();
        for entry in &self.entries {
            let key = entry.call.to_ascii_uppercase();
            let slot = newest.entry(key).or_insert(entry.heard_ms);
            if entry.heard_ms > *slot {
                *slot = entry.heard_ms;
            }
        }
        self.entries.sort_by(|a, b| {
            let a_key = a.call.to_ascii_uppercase();
            let b_key = b.call.to_ascii_uppercase();
            newest
                .get(&b_key)
                .copied()
                .unwrap_or(b.heard_ms)
                .cmp(&newest.get(&a_key).copied().unwrap_or(a.heard_ms))
                .then_with(|| a_key.cmp(&b_key))
                .then_with(|| b.heard_ms.cmp(&a.heard_ms))
                .then_with(|| a.port.cmp(&b.port))
                .then_with(|| a.via.cmp(&b.via))
        });
    }

    /// Insert or refresh one hearing. Direct and VIA stay on separate lines,
    /// and each radio keeps its own line. The call moves to the top.
    /// An empty information field leaves that line's previous message.
    pub fn hear(&mut self, frame: &Ax25UiFrame, port: Option<u8>) {
        let now = Local::now();
        let mut entry = HeardStation::from_ax25(frame, now, port);
        let raw = if frame.info_raw.is_empty() {
            frame.info.as_bytes()
        } else {
            frame.info_raw.as_slice()
        };
        let fix = locator::extract_position(raw, &frame.src, &frame.dest);
        if let Some(pos) = self.entries.iter().position(|e| e.same_line(&entry)) {
            self.entries[pos].refresh_from(&entry);
            if let Some(fix) = fix.as_ref() {
                apply_fix(&mut self.entries[pos], fix);
            }
        } else {
            if let Some(fix) = fix.as_ref() {
                apply_fix(&mut entry, fix);
            }
            self.entries.push(entry);
        }
        if let Some(fix) = fix {
            let call = frame.src.clone();
            for line in &mut self.entries {
                if line.call.eq_ignore_ascii_case(&call) {
                    apply_fix(line, &fix);
                }
            }
        }
        self.share_fix(&frame.src);
        self.sort_newest_first();
        self.trim_stations();
        self.dirty = true;
        let _ = self.save();
    }

    fn share_fix(&mut self, call: &str) {
        let Some(best) = self
            .entries
            .iter()
            .filter(|line| line.call.eq_ignore_ascii_case(call))
            .filter_map(|line| {
                let loc = line.locator.clone()?;
                Some(PositionFix {
                    locator: loc,
                    lat: line.lat?,
                    lon: line.lon?,
                    from_aprs: false,
                })
            })
            .max_by(|left, right| left.locator.len().cmp(&right.locator.len()))
        else {
            return;
        };
        for line in &mut self.entries {
            if line.call.eq_ignore_ascii_case(call) {
                apply_fix(line, &best);
            }
        }
    }

    /// Drop every station and rewrite the file.
    /// Cap the list. Stations past the cap are dropped, newest first.
    pub fn set_limit(&mut self, limit: usize) {
        self.limit = limit.max(1);
        let before = self.entries.len();
        self.trim_stations();
        if self.entries.len() != before {
            self.dirty = true;
            let _ = self.save();
        }
    }

    fn trim_stations(&mut self) {
        let mut keep: Vec<String> = Vec::new();
        for entry in &self.entries {
            if keep
                .iter()
                .any(|call| call.eq_ignore_ascii_case(&entry.call))
            {
                continue;
            }
            if keep.len() >= self.limit.max(1) {
                break;
            }
            keep.push(entry.call.clone());
        }
        self.entries.retain(|entry| {
            keep.iter()
                .any(|call| call.eq_ignore_ascii_case(&entry.call))
        });
    }

    pub fn clear(&mut self) -> Result<(), String> {
        self.entries.clear();
        self.dirty = true;
        self.save()
    }

    /// Drop one line and write the list file. `Ok(false)` when it was not listed.
    pub fn remove_line(&mut self, index: usize) -> Result<bool, String> {
        if index >= self.entries.len() || !self.entries[index].listed() {
            return Ok(false);
        }
        self.entries.remove(index);
        self.dirty = true;
        self.save()?;
        Ok(true)
    }

    /// Drop one station and write the list file. `Ok(false)` when it was not listed.
    pub fn remove_call(&mut self, call: &str) -> Result<bool, String> {
        let before = self.entries.len();
        self.entries
            .retain(|entry| !entry.call.eq_ignore_ascii_case(call));
        if self.entries.len() == before {
            return Ok(false);
        }
        self.dirty = true;
        self.save()?;
        Ok(true)
    }

    /// Remove lines last heard more than `days` ago.
    /// `0` does nothing. Returns how many lines were removed.
    pub fn drop_older_than(&mut self, days: u32, now_ms: i64) -> usize {
        if days == 0 || self.entries.is_empty() {
            return 0;
        }
        let days = days.min(CLEAN_DAYS_MAX) as i64;
        let cutoff = now_ms.saturating_sub(days.saturating_mul(DAY_MS));
        let before = self.entries.len();
        self.entries.retain(|e| e.heard_ms >= cutoff);
        let removed = before - self.entries.len();
        if removed > 0 {
            self.dirty = true;
            let _ = self.save();
        }
        removed
    }

    pub fn save(&mut self) -> Result<(), String> {
        flatten_payloads(&mut self.entries);
        if let Some(parent) = self.path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let raw =
            serde_json::to_string_pretty(&self.entries).map_err(|e| format!("mheard json: {e}"))?;
        fs::write(&self.path, raw).map_err(|e| format!("mheard save: {e}"))?;
        self.dirty = false;
        Ok(())
    }

    /// Stations drawn in the MHeard pane. One call can occupy several lines.
    pub fn listed_len(&self) -> usize {
        let mut calls: Vec<&str> = Vec::new();
        for entry in self.entries.iter().filter(|e| e.listed()) {
            if !calls
                .iter()
                .any(|call| call.eq_ignore_ascii_case(&entry.call))
            {
                calls.push(&entry.call);
            }
        }
        calls.len()
    }

    pub fn lines(&self, show_port: bool) -> Vec<String> {
        self.entries
            .iter()
            .filter(|e| e.listed())
            .map(|e| e.format_line(show_port))
            .collect()
    }

    /// Newest line for `call`, if that station is listed.
    pub fn newest_line(&self, call: &str) -> Option<&HeardStation> {
        self.entries
            .iter()
            .filter(|entry| entry.listed() && entry.call.eq_ignore_ascii_case(call))
            .max_by_key(|entry| entry.heard_ms)
    }

    /// Table for `//MHeard` / `//mh`.
    ///
    /// - no args → newest [`DEFAULT_REMOTE_LINES`] (classic default 10)
    /// - a number → that many newest rows (`//mh 50`, `//mh 5`)
    /// - a callsign → every line for that station
    /// - `port` set → every line heard on that radio, newest on that radio first
    ///
    /// The caller decides that `CB24` or `inet` is a port. This table prints the
    /// label it is given, so `inet` still shows `iNET`.
    ///
    /// `port_label` turns the stored radio port into `0    Serial-link`,
    /// `0    Network-link`, or a modem name such as `Lora Serial-link`.
    /// The name is four columns so the link words start on the same column.
    /// `Network-link` is one character longer than `Serial-link`.
    /// Columns are Callsign, Date, Time (`yyyy/mm/dd hh:mm`), Port, and
    /// packet count (`12`, `1.2K`, `1.0M`, `1.0B`, `1.0T`).
    /// Lines never heard directly carry `*`; relayed rows replace the link
    /// description with `Via CALL`, retaining the port name.
    pub fn remote_table(
        &self,
        args: &str,
        port: Option<u8>,
        mut port_label: impl FnMut(Option<u8>) -> String,
    ) -> String {
        let rows = self.remote_rows(args, port);
        let labels: Vec<String> = rows
            .iter()
            .map(|row| {
                let label = port_label(row.port);
                match row.via {
                    Some(via) => {
                        let name = label
                            .split_once(' ')
                            .map_or(label.as_str(), |(name, _)| name);
                        format!("{name:<4} Via {via}")
                    }
                    None => label,
                }
            })
            .collect();
        let port_w = labels
            .iter()
            .map(|label| label.chars().count())
            .max()
            .unwrap_or(0)
            .max(REMOTE_PORT_W);
        let mut lines = Vec::with_capacity(rows.len() + 2);
        lines.push(format!(
            " {}{}{}{}{}",
            fit_left("Callsign", REMOTE_CALL_W),
            fit_left("Date", REMOTE_DATE_W),
            fit_left("Time", REMOTE_TIME_W),
            fit_left("Port", port_w),
            fit_right("Pck", REMOTE_COUNT_W),
        ));
        let rule = REMOTE_CALL_W + REMOTE_DATE_W + REMOTE_TIME_W + port_w + REMOTE_COUNT_W;
        lines.push(format!(" {}", "-".repeat(rule)));
        for (row, label) in rows.iter().zip(labels) {
            let count = remote_packet_count(row.packets);
            let call = if row.heard_direct {
                row.call.to_string()
            } else {
                format!("{}*", row.call)
            };
            lines.push(format!(
                " {}{}{}{}{}",
                fit_left(&call, REMOTE_CALL_W),
                fit_left(&row.date, REMOTE_DATE_W),
                fit_left(&row.time, REMOTE_TIME_W),
                fit_left(&label, port_w),
                fit_right(&count, REMOTE_COUNT_W),
            ));
        }
        lines.join("\r")
    }

    fn remote_rows(&self, args: &str, port: Option<u8>) -> Vec<RemoteHeard<'_>> {
        let args = args.trim();
        let listed = self.entries.iter().filter(|e| e.listed());
        let mut rows: Vec<RemoteHeard<'_>> = if port.is_some() {
            listed.map(remote_view).collect()
        } else if args.is_empty() {
            listed.take(DEFAULT_REMOTE_LINES).map(remote_view).collect()
        } else if let Ok(n) = args.parse::<usize>() {
            listed.take(n).map(remote_view).collect()
        } else {
            listed
                .filter(|e| e.call.eq_ignore_ascii_case(args))
                .map(remote_view)
                .collect()
        };
        if let Some(port) = port {
            rows.retain(|row| row.port == Some(port));
            rows.sort_by(|a, b| {
                b.date
                    .cmp(a.date)
                    .then_with(|| b.time.cmp(a.time))
                    .then_with(|| a.call.cmp(b.call))
            });
        }
        rows
    }
}

fn remote_view(entry: &HeardStation) -> RemoteHeard<'_> {
    let via = entry
        .via
        .rsplit(',')
        .map(str::trim)
        .find(|hop| !hop.is_empty());
    RemoteHeard {
        call: &entry.call,
        date: &entry.date,
        time: &entry.time,
        port: entry.port,
        packets: entry.packets,
        heard_direct: entry.heard_direct(),
        via: if entry.heard_direct() { None } else { via },
    }
}

/// Split older per-radio records into one line per hearing, and strip
/// H-bit stars and `WIDE` aliases from the stored path.
fn migrate_lines(entries: &mut Vec<HeardStation>) -> bool {
    let mut changed = false;
    let mut lines = Vec::new();
    for mut entry in entries.drain(..) {
        if !entry.radios.is_empty() {
            changed = true;
            let radios = std::mem::take(&mut entry.radios);
            let locator = entry.locator.clone();
            let lat = entry.lat;
            let lon = entry.lon;
            let call = entry.call.clone();
            for radio in radios {
                let mut line = entry.clone();
                line.call = call.clone();
                line.port = radio.port;
                line.date = radio.date;
                line.time = radio.time;
                line.heard_ms = radio.heard_ms;
                line.to = radio.to;
                line.via = radio.via;
                line.heard_direct = radio.heard_direct;
                line.packets = radio.packets;
                line.last_msg = radio.last_msg;
                line.locator = locator.clone();
                line.lat = lat;
                line.lon = lon;
                line.radios.clear();
                lines.extend(split_hearing(line));
            }
        } else {
            let before = (
                entry.via.clone(),
                entry.heard_direct,
                entry.radios.is_empty(),
            );
            let split = split_hearing(entry);
            if split.len() != 1
                || split[0].via != before.0
                || split[0].heard_direct != before.1
                || !before.2
            {
                changed = true;
            }
            lines.extend(split);
        }
    }
    let mut merged: Vec<HeardStation> = Vec::new();
    for line in lines {
        if let Some(prev) = merged.iter_mut().find(|kept| kept.same_line(&line)) {
            changed = true;
            if line.heard_ms >= prev.heard_ms {
                let packets = prev.packets.saturating_add(line.packets);
                *prev = line;
                prev.packets = packets;
            } else {
                prev.packets = prev.packets.saturating_add(line.packets);
            }
        } else {
            merged.push(line);
        }
    }
    *entries = merged;
    changed
}

/// A saved radio line that was heard both direct and via becomes two lines.
/// An overwrite left `heard_direct` true and replaced the empty path with the
/// last relayed hops; both hearings stay selectable after the split.
fn split_hearing(mut line: HeardStation) -> Vec<HeardStation> {
    line.radios.clear();
    let hops = split_via(&line.via);
    let marked = hops.iter().any(|hop| hop.ends_with('*'));
    // Saved lines already dropped the `*`. An unmarked path on a relayed
    // line is that stored hop list, not an unused request.
    let saved_relay = !marked && line.heard_direct != Some(true);
    let legacy = saved_relay || (line.heard_direct.is_none() && !marked);
    let relayed = used_via_hops(&hops, legacy).join(",");
    // A direct hearing can still carry a requested path that nobody repeated.
    let unused_only = line.heard_direct == Some(true) && !hops.is_empty() && !marked;
    let heard_direct = line
        .heard_direct
        .unwrap_or(relayed.is_empty() || unused_only)
        || unused_only
        || relayed.is_empty();

    let mut out = Vec::new();
    if !relayed.is_empty() && !unused_only {
        let mut via_line = line.clone();
        via_line.via = relayed;
        via_line.heard_direct = Some(false);
        out.push(via_line);
    }
    if heard_direct || out.is_empty() {
        line.via.clear();
        line.heard_direct = Some(true);
        out.push(line);
    }
    out
}

/// `//mh cb24` and `//mh inet`. A number is a row count, not a port.
///
/// The comparison ignores case. `shown_name` is the alias when one is set
/// (`CB24`, `iNET`), otherwise `fm` plus the port. `fm1` still matches a
/// port that has an alias. iNET is not `fm99`.
pub fn port_query_matches(port: u8, shown_name: &str, query: &str) -> bool {
    let query = query.trim();
    if query.is_empty() || query.chars().all(|c| c.is_ascii_digit()) {
        return false;
    }
    if shown_name.trim().eq_ignore_ascii_case(query) {
        return true;
    }
    let clipped: String = shown_name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(4)
        .collect();
    if clipped != shown_name.trim() && clipped.eq_ignore_ascii_case(query) {
        return true;
    }
    port != crate::tnc::mqtt::MQTT_PORT && format!("fm{port}").eq_ignore_ascii_case(query)
}

/// `//MHeard` columns. Date is `yyyy/mm/dd` plus one space; time is `hh:mm` plus two.
const REMOTE_CALL_W: usize = 11;
const REMOTE_DATE_W: usize = 11;
const REMOTE_TIME_W: usize = 7;
/// How the station was heard, written after the port or modem name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortLink {
    Serial,
    /// KISS or TFPCX over TCP, or the iNET broker. One character longer than [`Self::Serial`].
    Network,
}

impl PortLink {
    fn label(self) -> &'static str {
        match self {
            Self::Serial => "Serial-link",
            Self::Network => "Network-link",
        }
    }
}

/// `0    Network-link` — four columns for the port or the modem name, then the link.
/// One wider than `0    Serial-link`.
const REMOTE_PORT_W: usize = 17;

/// Port cell for `//MHeard` / `//mh`.
///
/// `fm` (the word alone) keeps the port number. `fm1`, an alias, or `iNET` is written as that name.
/// The name is four columns, so `Serial-link` and `Network-link` start on the same column.
pub fn remote_port_label(port: Option<u8>, alias: Option<&str>, link: PortLink) -> String {
    let Some(port) = port else {
        return "-".into();
    };
    let kind = link.label();
    let name = alias
        .map(str::trim)
        .filter(|alias| !alias.is_empty() && !alias.eq_ignore_ascii_case("fm"))
        .map(|alias| {
            let clipped: String = alias
                .chars()
                .filter(|c| c.is_ascii_alphanumeric())
                .take(4)
                .collect();
            if clipped.is_empty() {
                format!("{port:<4}")
            } else {
                format!("{clipped:<4}")
            }
        })
        .unwrap_or_else(|| format!("{port:<4}"));
    format!("{name} {kind}")
}
/// `999.9T` is the longest count, plus one space so it never touches the port.
const REMOTE_COUNT_W: usize = 7;

fn fit_left(s: &str, width: usize) -> String {
    let mut out: String = s.chars().take(width).collect();
    let n = out.chars().count();
    if n < width {
        out.extend(std::iter::repeat(' ').take(width - n));
    }
    out
}

fn fit_right(s: &str, width: usize) -> String {
    let text: String = s.chars().take(width).collect();
    let n = text.chars().count();
    let mut out = " ".repeat(width.saturating_sub(n));
    out.push_str(&text);
    out
}

/// Fixed 9-character call field so the count and message columns line up.
fn pad_call(s: &str) -> String {
    let mut call: String = s.chars().take(9).collect();
    while call.chars().count() < 9 {
        call.push(' ');
    }
    call
}

/// `//MHeard` count. Below 1000 the number is plain. From there it is one
/// decimal and a unit: `1.0K`, `1.2M`, `1.0B`, `1.0T`. The longest form is
/// `999.9T`; anything larger stays on that ceiling.
fn remote_packet_count(n: u64) -> String {
    if n < 1_000 {
        return n.to_string();
    }
    let units: [(u64, char); 4] = [
        (1_000, 'K'),
        (1_000_000, 'M'),
        (1_000_000_000, 'B'),
        (1_000_000_000_000, 'T'),
    ];
    for (i, &(div, suf)) in units.iter().enumerate() {
        if n < div {
            break;
        }
        let tenths = div_round_tenths(n, div);
        if tenths >= 10_000 {
            match units.get(i + 1) {
                Some(&(next_div, next_suf)) if n < next_div => {
                    let next_tenths = div_round_tenths(n, next_div);
                    return format!("{}.{}{next_suf}", next_tenths / 10, next_tenths % 10);
                }
                Some(_) => continue,
                None => return "999.9T".into(),
            }
        }
        if units.get(i + 1).is_some_and(|&(next_div, _)| n >= next_div) {
            continue;
        }
        return format!("{}.{}{suf}", tenths / 10, tenths % 10);
    }
    "999.9T".into()
}

/// Rounded tenths of `div`: 1_200 and 1_000 → 12 (`1.2`).
fn div_round_tenths(n: u64, div: u64) -> u64 {
    n.saturating_mul(10).saturating_add(div / 2) / div
}

/// Packet count in at most five characters: `30`, `1.3k`, `26m`.
/// The returned field is right-aligned to five columns.
pub fn format_packet_count(n: u64) -> String {
    let body = compact_count(n);
    format!("{body:>5}")
}

fn compact_count(n: u64) -> String {
    if n < 1_000 {
        return n.to_string();
    }
    let (div, suf) = if n < 1_000_000 {
        (1_000, 'k')
    } else if n < 1_000_000_000 {
        (1_000_000, 'm')
    } else if n < 1_000_000_000_000 {
        (1_000_000_000, 'b')
    } else {
        return "999b+".to_string();
    };
    // Rounded tenths of the chosen unit. 1_300 → 13 → `1.3k`. 26_000_000 → `26m`.
    let tenths = n.saturating_mul(10).saturating_add(div / 2) / div;
    if tenths >= 10_000 {
        return match suf {
            'k' => compact_count(1_000_000),
            'm' => compact_count(1_000_000_000),
            _ => "999b+".to_string(),
        };
    }
    let whole = tenths / 10;
    let frac = tenths % 10;
    if frac == 0 || whole >= 100 {
        format!("{whole}{suf}")
    } else {
        format!("{whole}.{frac}{suf}")
    }
}

/// Rewrite any stored payload that still contains a line break.
fn flatten_payloads(entries: &mut [HeardStation]) -> bool {
    let mut changed = false;
    for entry in entries {
        let flat = normalize_last_msg(&entry.last_msg);
        if flat != entry.last_msg {
            entry.last_msg = flat;
            changed = true;
        }
        for radio in &mut entry.radios {
            let flat = normalize_last_msg(&radio.last_msg);
            if flat != radio.last_msg {
                radio.last_msg = flat;
                changed = true;
            }
        }
    }
    changed
}

/// One display line of the information field.
///
/// Enter, other controls, and runs of whitespace become a single space,
/// so the stored payload stays on one table row.
fn normalize_last_msg(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut pending_space = false;
    for c in raw.chars() {
        if c.is_control() || c.is_whitespace() {
            pending_space = true;
            continue;
        }
        if pending_space && !out.is_empty() {
            out.push(' ');
        }
        pending_space = false;
        out.push(c);
    }
    out
}

/// At most 60 characters. Longer text keeps 57 and ends with `...`.
pub fn clip_last_msg(msg: &str) -> String {
    let n = msg.chars().count();
    if n <= 60 {
        msg.to_string()
    } else {
        let head: String = msg.chars().take(57).collect();
        format!("{head}...")
    }
}

pub fn default_mheard_path() -> PathBuf {
    crate::paths::adopt_log_file(&crate::paths::data_dir().join("LOG"), "MHEARD.json")
}

#[cfg(test)]
mod per_radio {
    use super::*;
    use crate::ui::session::Ax25UiFrame;
    use chrono::Local;

    fn frame(src: &str, dest: &str, info: &str) -> Ax25UiFrame {
        Ax25UiFrame {
            dest: dest.into(),
            src: src.into(),
            via: vec![],
            info: info.into(),
            info_raw: info.as_bytes().to_vec(),
        }
    }

    fn temp_list(name: &str) -> (std::path::PathBuf, MheardList) {
        let path =
            std::env::temp_dir().join(format!("gpng-mheard-{name}-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let mut list = MheardList::load_from(path.clone());
        list.clear().unwrap();
        (path, list)
    }

    #[test]
    fn relayed_calls_keep_nearest_used_hop_and_full_callsign() {
        let (path, mut list) = temp_list("via");
        let mut raw = crate::tnc::ax25::build_ui(
            "APRS",
            "NL0PEL-15",
            &["NL1WNB", "NL1AS-15", "UNUSED"],
            b"relayed",
        );
        // Set the H bits of the two digipeaters that already repeated.
        raw[20] |= 0x80;
        raw[27] |= 0x80;
        let packet = crate::ui::session::parse_ax25_ui(&raw).unwrap();
        list.hear(&packet, Some(1));
        list.hear(&frame("NL2ACC", "APRS", "direct"), Some(1));

        let list = MheardList::load_from(path.clone());
        let relayed = list
            .entries
            .iter()
            .find(|entry| entry.call == "NL0PEL-15")
            .unwrap();
        assert_eq!(relayed.via, "NL1WNB,NL1AS-15");
        let again = MheardList::load_from(path.clone());
        assert_eq!(
            again
                .entries
                .iter()
                .find(|entry| entry.call == "NL0PEL-15")
                .unwrap()
                .via,
            "NL1WNB,NL1AS-15"
        );
        assert!(!relayed.via.contains('*'));
        assert_eq!(relayed.connect_via(), vec!["NL1AS-15", "NL1WNB"]);
        let table = list.remote_table("", None, |port| {
            remote_port_label(port, Some("fm1"), PortLink::Serial)
        });
        assert!(table.contains("NL0PEL-15* "), "{table}");
        assert!(table.contains("fm1  Via NL1AS-15"), "{table}");
        assert!(table.contains("fm1  Serial-link"), "{table}");
        assert!(!table.contains("Via UNUSED"), "{table}");
        assert!(!table.contains("NL1AS-15*"), "{table}");
        let widths: Vec<usize> = table.split('\r').map(str::len).collect();
        assert!(widths.iter().all(|width| *width == widths[0]), "{table}");
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn direct_and_via_stay_on_separate_lines() {
        let (path, mut list) = temp_list("split");
        let mut packet = frame("NL1AS", "TOALL", "direct");
        list.hear(&packet, Some(1));
        list.hear(&packet, Some(2));
        list.hear(&packet, Some(3));
        packet.via = vec!["NL0MSK*".into(), "NL6MSK*".into(), "WIDE2*".into()];
        packet.info = "relayed".into();
        list.hear(&packet, Some(3));

        let lines: Vec<_> = list
            .entries
            .iter()
            .filter(|entry| entry.call == "NL1AS")
            .collect();
        assert_eq!(lines.len(), 4, "{:?}", list.entries);
        assert_eq!(lines.iter().filter(|entry| entry.via.is_empty()).count(), 3);
        let relayed = lines.iter().find(|entry| !entry.via.is_empty()).unwrap();
        assert_eq!(relayed.port, Some(3));
        assert_eq!(relayed.via, "NL0MSK,NL6MSK");
        assert_eq!(relayed.connect_via(), vec!["NL6MSK", "NL0MSK"]);
        let mut wide_only = (*relayed).clone();
        wide_only.via = "WIDE1-1".into();
        assert!(wide_only.connect_via().is_empty());

        // A later direct packet on that radio updates the direct line only.
        packet.via.clear();
        packet.info = "direct again".into();
        list.hear(&packet, Some(3));
        let list = MheardList::load_from(path.clone());
        let direct = list
            .entries
            .iter()
            .find(|entry| entry.call == "NL1AS" && entry.port == Some(3) && entry.via.is_empty())
            .unwrap();
        assert_eq!(direct.packets, 2);
        assert_eq!(direct.last_msg, "direct again");
        let relayed = list
            .entries
            .iter()
            .find(|entry| entry.call == "NL1AS" && entry.port == Some(3) && !entry.via.is_empty())
            .unwrap();
        assert_eq!(relayed.packets, 1);
        assert_eq!(relayed.via, "NL0MSK,NL6MSK");
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn wide_aliases_are_not_stored() {
        let (path, mut list) = temp_list("wide");
        let mut packet = frame("NL3FBB", "MAIL", "mailbox");
        packet.via = vec!["WIDE1-1".into()];
        list.hear(&packet, Some(99));
        packet.via = vec!["NL2MVV*".into(), "WIDE1*".into()];
        list.hear(&packet, Some(99));
        let list = MheardList::load_from(path.clone());
        let direct = list
            .entries
            .iter()
            .find(|entry| entry.via.is_empty())
            .unwrap();
        let relayed = list
            .entries
            .iter()
            .find(|entry| !entry.via.is_empty())
            .unwrap();
        assert_eq!(direct.call, "NL3FBB");
        assert!(direct.heard_direct());
        assert_eq!(relayed.via, "NL2MVV");
        assert!(!list.entries.iter().any(|entry| entry.via.contains("WIDE")));
        let table = list.remote_table("NL3FBB", None, |_| "iNET Network-link".into());
        assert!(table.contains("Via NL2MVV"), "{table}");
        assert!(!table.contains("WIDE"), "{table}");
        assert!(!table.contains('*') || table.contains("NL3FBB*"), "{table}");
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn overwritten_radio_line_splits_direct_and_via() {
        let path =
            std::env::temp_dir().join(format!("gpng-mheard-overwrite-{}.json", std::process::id()));
        let raw = r#"[{
            "date":"2026/12/26","time":"00:28","call":"NL1AS","to":"GPNG",
            "via":"NL0MSK*,NL6MSK*,WIDE2*","heard_direct":true,"heard_ms":10,
            "packets":7,"last_msg":"ja dit zie ik nu","port":0,
            "radios":[{
                "port":0,"date":"2026/12/26","time":"00:28","heard_ms":10,
                "to":"GPNG","via":"NL0MSK*,NL6MSK*,WIDE2*","heard_direct":true,
                "packets":7,"last_msg":"ja dit zie ik nu"
            }]
        }]"#;
        std::fs::write(&path, raw).unwrap();
        let list = MheardList::load_from(path.clone());
        assert_eq!(list.entries.len(), 2, "{:?}", list.entries);
        assert!(list.entries.iter().any(|entry| entry.via.is_empty()));
        let relayed = list
            .entries
            .iter()
            .find(|entry| !entry.via.is_empty())
            .unwrap();
        assert_eq!(relayed.via, "NL0MSK,NL6MSK");
        assert!(!relayed.via.contains('*'));
        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(!saved.contains("WIDE"), "{saved}");
        assert!(!saved.contains('*'), "{saved}");
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn legacy_paths_use_last_hop_until_refreshed() {
        let path =
            std::env::temp_dir().join(format!("gpng-mheard-legacy-{}.json", std::process::id()));
        let packet = frame("NL0PEL", "APRS", "legacy");
        let mut legacy =
            serde_json::to_value(HeardStation::from_ax25(&packet, Local::now(), Some(1))).unwrap();
        legacy.as_object_mut().unwrap().remove("heard_direct");
        legacy["via"] = serde_json::json!("NL1WNB,NL1AS");
        std::fs::write(&path, serde_json::to_string(&vec![legacy]).unwrap()).unwrap();
        let mut list = MheardList::load_from(path.clone());
        let table = list.remote_table("", None, |_| "fm   Serial-link".into());
        assert!(table.contains("NL0PEL*"), "{table}");
        assert!(table.contains("fm   Via NL1AS"), "{table}");
        list.hear(&packet, Some(1));
        let table = list.remote_table("NL0PEL", None, |_| "fm   Serial-link".into());
        assert!(table.contains("NL0PEL "), "{table}");
        assert!(table.contains("NL0PEL*"), "{table}");
        assert!(table.contains("fm   Serial-link"), "{table}");
        assert!(table.contains("fm   Via NL1AS"), "{table}");
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn each_radio_keeps_its_last_line() {
        let path = std::env::temp_dir().join(format!("gpng-mheard-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let mut list = MheardList {
            entries: Vec::new(),
            path: path.clone(),
            dirty: false,
            limit: 128,
        };
        let mut older =
            HeardStation::from_ax25(&frame("NL1ACC", "APRS", "old"), Local::now(), Some(1));
        older.date = "2020/01/01".into();
        older.time = "00:00".into();
        older.heard_ms = 1;
        older.packets = 4;
        older.last_msg = "old".into();
        list.entries.push(older);

        list.hear(&frame("NL1ACC", "ID", "on inet"), Some(12));

        assert_eq!(list.entries.len(), 2);
        let inet = list
            .entries
            .iter()
            .find(|entry| entry.port == Some(12))
            .unwrap();
        assert_eq!(inet.to, "ID");
        assert_eq!(inet.packets, 1);
        assert_eq!(inet.last_msg, "on inet");
        let fm = list
            .entries
            .iter()
            .find(|entry| entry.port == Some(1))
            .expect("fm1");
        assert_eq!(fm.packets, 4);
        assert_eq!(fm.date, "2020/01/01");
        assert_eq!(fm.time, "00:00");
        assert_eq!(fm.to, "APRS");
        assert_eq!(fm.last_msg, "old");

        let table = list.remote_table("", None, |port| match port {
            Some(12) => "iNET".into(),
            Some(port) => port.to_string(),
            None => "-".into(),
        });
        let lines: Vec<&str> = table.split('\r').collect();
        assert_eq!(lines.len(), 4, "{table}");
        assert!(lines[2].contains("NL1ACC"), "{table}");
        assert!(lines[3].contains("NL1ACC"), "{table}");
        assert!(table.contains("2020/01/01"), "{table}");
        assert!(table.contains("iNET"), "{table}");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn port_query_ignores_case_and_keeps_fm_for_an_alias() {
        let inet = crate::tnc::mqtt::MQTT_PORT;
        assert!(port_query_matches(inet, "iNET", "inet"));
        assert!(port_query_matches(inet, "iNET", "INET"));
        assert!(port_query_matches(1, "CB24", "cb24"));
        assert!(port_query_matches(1, "CB24", "fm1"));
        assert!(!port_query_matches(inet, "iNET", "fm99"));
        assert!(!port_query_matches(1, "CB24", "12"));
        assert!(!port_query_matches(1, "CB24", ""));
    }

    #[test]
    fn port_filter_lists_that_radio_and_prints_its_own_spelling() {
        let path =
            std::env::temp_dir().join(format!("gpng-mheard-port-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let mut list = MheardList {
            entries: Vec::new(),
            path: path.clone(),
            dirty: false,
            limit: 128,
        };
        list.hear(&frame("NL2ACC", "APRS", "other"), Some(2));
        list.hear(&frame("NL1AS", "APRS", "on cb"), Some(1));
        list.hear(&frame("NL1AS", "ID", "on inet"), Some(12));
        list.hear(&frame("NL3ZZ", "APRS", "also cb"), Some(1));

        let label = |port: Option<u8>| match port {
            Some(12) => "iNET Network-link".into(),
            Some(1) => "CB24 Serial-link".into(),
            Some(port) => format!("{port:<4} Serial-link"),
            None => "-".into(),
        };
        let inet = list.remote_table("inet", Some(12), label);
        assert!(inet.contains("iNET"), "{inet}");
        assert!(!inet.contains("INET"), "{inet}");
        assert!(inet.contains("NL1AS"), "{inet}");
        assert!(!inet.contains("NL2ACC"), "{inet}");
        assert!(!inet.contains("NL3ZZ"), "{inet}");
        assert!(!inet.contains("CB24"), "{inet}");
        let inet_calls = inet.matches("NL1AS").count();
        assert_eq!(inet_calls, 1, "{inet}");

        let cb = list.remote_table("cb24", Some(1), |port| match port {
            Some(1) => "CB24 Serial-link".into(),
            Some(port) => format!("{port:<4} Serial-link"),
            None => "-".into(),
        });
        assert!(cb.contains("CB24"), "{cb}");
        assert!(cb.contains("NL1AS"), "{cb}");
        assert!(cb.contains("NL3ZZ"), "{cb}");
        assert!(!cb.contains("NL2ACC"), "{cb}");
        assert!(!cb.contains("iNET"), "{cb}");
        let _ = std::fs::remove_file(&path);
    }
}
