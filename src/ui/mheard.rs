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
//! Each radio keeps its own last line (date, time, to, packets, payload, via).
//! The station row shows the newest of those. Further radios sit on the lines
//! under it with that radio's date, time, port, to, packets, payload, and via.
//! The port is where the frame was received; `*` marks a used digipeater.
//! From stays blank. The locator
//! line stays under those. `//MHeard` prints the station once per radio, each
//! time with that radio's date and time.
//!
//! Station names live in `NAMES.GP`, not on this list. `%N` and `//Name`
//! read and write that file.
//!
//! Optional `locator` / `lat` / `lon` come from payload filters (APRS position
//! or a 6-/8-character Maidenhead tag). Longer locators are kept when a later
//! packet only has a shorter tag. Older files omit those fields. When a fix is
//! known, the sheet shows a second line under Last Payload:
//! `GRID  Region  Country  N Km from QTH`.

use std::fs;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};

use crate::locator::{self, PositionFix};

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
    /// Digipeater path, comma-separated; repeated hops retain their `*`.
    #[serde(default)]
    pub via: String,
    /// Ever heard without a repeated hop. None identifies older, unmarked paths.
    #[serde(default)]
    pub heard_direct: Option<bool>,
    /// Sort key — last heard UTC millis.
    pub heard_ms: i64,
    /// Packets heard from this station.
    ///
    /// Older files omit the field. Missing means one (the station is on the
    /// list, so it was heard at least once).
    #[serde(default = "one_packet")]
    pub packets: u64,
    /// Last information text, one line, kept in full. Line breaks are stored
    /// as spaces. The sheet clips this to the Last Payload column.
    #[serde(default)]
    pub last_msg: String,
    /// Radio port this station was last heard on. Absent in older files.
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
    /// Last line heard on each radio. Empty on files saved before per-radio lines.
    /// The fields above stay the newest of these.
    #[serde(default)]
    pub radios: Vec<HeardRadio>,
}

/// One radio's last hear of a station.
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

fn apply_fix(entry: &mut HeardStation, fix: PositionFix) {
    if !locator::should_replace_locator(entry.locator.as_deref(), &fix) {
        return;
    }
    entry.locator = Some(fix.locator);
    entry.lat = Some(fix.lat);
    entry.lon = Some(fix.lon);
}

impl HeardStation {
    pub fn from_ax25(frame: &Ax25UiFrame, when: DateTime<Local>, port: Option<u8>) -> Self {
        Self {
            date: when.format("%Y/%m/%d").to_string(),
            time: when.format("%H:%M").to_string(),
            call: frame.src.clone(),
            to: frame.dest.clone(),
            via: frame.via.join(","),
            heard_direct: Some(!frame.via.iter().any(|hop| hop.trim().ends_with('*'))),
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

    /// Radios other than the newest, in port order. The sheet draws these
    /// under the station row. From stays blank; each line keeps that radio's date and time.
    pub fn other_radios(&self) -> Vec<&HeardRadio> {
        if self.radios.len() < 2 {
            return Vec::new();
        }
        let mut others: Vec<&HeardRadio> = self
            .radios
            .iter()
            .filter(|radio| !(radio.port == self.port && radio.heard_ms == self.heard_ms))
            .collect();
        others.sort_by_key(|radio| radio.port.unwrap_or(u8::MAX));
        others
    }

    /// Keep the previous single line, then record `incoming` on its radio.
    fn remember_radio(&mut self, incoming: &HeardStation) {
        let heard_direct = self.has_heard_direct() || incoming.has_heard_direct();
        if self.radios.is_empty() {
            self.radios.push(HeardRadio::from_station(self));
        }
        self.heard_direct = Some(heard_direct);
        if let Some(radio) = self
            .radios
            .iter_mut()
            .find(|radio| radio.port == incoming.port)
        {
            radio.heard_direct = Some(
                radio.heard_direct.unwrap_or_else(|| radio.via.is_empty())
                    || incoming.has_heard_direct(),
            );
            radio.date.clone_from(&incoming.date);
            radio.time.clone_from(&incoming.time);
            radio.heard_ms = incoming.heard_ms;
            radio.to.clone_from(&incoming.to);
            radio.via.clone_from(&incoming.via);
            radio.packets = radio.packets.saturating_add(1);
            if !incoming.last_msg.is_empty() {
                radio.last_msg.clone_from(&incoming.last_msg);
            }
        } else {
            self.radios.push(HeardRadio::from_station(incoming));
        }
        self.sync_latest(incoming.port);
    }

    /// Station fields follow the newest radio. A tied clock keeps `prefer`.
    fn sync_latest(&mut self, prefer: Option<u8>) {
        let Some(latest) = self
            .radios
            .iter()
            .max_by(|left, right| {
                left.heard_ms.cmp(&right.heard_ms).then_with(|| {
                    (left.port == prefer).cmp(&(right.port == prefer))
                })
            })
            .cloned()
        else {
            return;
        };
        self.date = latest.date;
        self.time = latest.time;
        self.heard_ms = latest.heard_ms;
        self.to = latest.to;
        self.via = latest.via;
        self.port = latest.port;
        self.packets = latest.packets;
        self.last_msg = latest.last_msg;
    }

    fn remote_views(&self) -> Vec<RemoteHeard<'_>> {
        if self.radios.is_empty() {
            return vec![RemoteHeard {
                call: &self.call,
                date: &self.date,
                time: &self.time,
                port: self.port,
                packets: self.packets,
                heard_direct: self.has_heard_direct(),
                via: nearest_via(&self.via, self.heard_direct.is_none()),
            }];
        }
        let mut order: Vec<usize> = (0..self.radios.len()).collect();
        order.sort_by(|&left, &right| {
            let a = &self.radios[left];
            let b = &self.radios[right];
            b.heard_ms.cmp(&a.heard_ms).then_with(|| {
                (b.port == self.port).cmp(&(a.port == self.port))
            })
        });
        order
            .into_iter()
            .map(|index| {
                let radio = &self.radios[index];
                RemoteHeard {
                    call: &self.call,
                    date: &radio.date,
                    time: &radio.time,
                    port: radio.port,
                    packets: radio.packets,
                    heard_direct: radio.heard_direct.unwrap_or_else(|| radio.via.is_empty()),
                    via: nearest_via(&radio.via, radio.heard_direct.is_none()),
                }
            })
            .collect()
    }

    fn has_heard_direct(&self) -> bool {
        self.heard_direct.unwrap_or_else(|| {
            self.via.is_empty()
                || self
                    .radios
                    .iter()
                    .any(|radio| radio.heard_direct.unwrap_or_else(|| radio.via.is_empty()))
        })
    }

    /// Shown in the MHeard pane and in `//MHeard`.
    pub fn listed(&self) -> bool {
        !self.call.is_empty() && !self.date.is_empty()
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

impl HeardRadio {
    fn from_station(station: &HeardStation) -> Self {
        Self {
            port: station.port,
            date: station.date.clone(),
            time: station.time.clone(),
            heard_ms: station.heard_ms,
            to: station.to.clone(),
            via: station.via.clone(),
            heard_direct: station.heard_direct,
            packets: station.packets,
            last_msg: station.last_msg.clone(),
        }
    }
}

/// One `//MHeard` line. A station heard on several radios is one of these per radio.
struct RemoteHeard<'a> {
    call: &'a str,
    date: &'a str,
    time: &'a str,
    port: Option<u8>,
    packets: u64,
    heard_direct: bool,
    via: Option<&'a str>,
}

/// The last repeated hop transmitted the received frame; later hops are unused.
/// Older lists stripped the H-bit markers, so use their last stored hop.
fn nearest_via(path: &str, legacy: bool) -> Option<&str> {
    let hops = || path.split(',').map(str::trim).filter(|hop| !hop.is_empty());
    hops()
        .rev()
        .find_map(|hop| hop.strip_suffix('*'))
        .or_else(|| if legacy { hops().next_back() } else { None })
}

#[derive(Debug, Clone)]
pub struct MheardList {
    pub entries: Vec<HeardStation>,
    path: PathBuf,
    dirty: bool,
    /// Most stations kept. The newest stay.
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
        // Older lists kept `//Name` rows that had never been heard.
        list.entries.retain(|e| e.listed());
        list.sort_newest_first();
        // Payloads saved before line breaks were flattened get rewritten
        // as one line the next time the file is read.
        if flatten_payloads(&mut list.entries) {
            list.dirty = true;
            let _ = list.save();
        }
        list
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn sort_newest_first(&mut self) {
        self.entries.sort_by(|a, b| b.heard_ms.cmp(&a.heard_ms));
    }

    /// Insert or refresh a call. Each radio keeps its own last line and packet
    /// count. The station row follows the newest radio and moves to the top.
    /// An empty information field leaves that radio's previous message.
    pub fn hear(&mut self, frame: &Ax25UiFrame, port: Option<u8>) {
        let now = Local::now();
        let mut entry = HeardStation::from_ax25(frame, now, port);
        let raw = if frame.info_raw.is_empty() {
            frame.info.as_bytes()
        } else {
            frame.info_raw.as_slice()
        };
        let fix = locator::extract_position(raw, &frame.src, &frame.dest);
        if let Some(pos) = self
            .entries
            .iter()
            .position(|e| e.call.eq_ignore_ascii_case(&entry.call))
        {
            {
                let prev = &mut self.entries[pos];
                prev.remember_radio(&entry);
                if let Some(fix) = fix {
                    apply_fix(prev, fix);
                }
            }
            let updated = self.entries.remove(pos);
            self.entries.insert(0, updated);
        } else {
            if let Some(fix) = fix {
                apply_fix(&mut entry, fix);
            }
            entry.radios.push(HeardRadio::from_station(&entry));
            self.entries.insert(0, entry);
            if self.entries.len() > self.limit.max(1) {
                self.entries.truncate(self.limit.max(1));
            }
        }
        self.dirty = true;
        let _ = self.save();
    }

    /// Drop every station and rewrite the file.
    /// Cap the list. Stations past the cap are dropped, newest first.
    pub fn set_limit(&mut self, limit: usize) {
        self.limit = limit.max(1);
        if self.entries.len() > self.limit {
            self.entries.truncate(self.limit);
            self.dirty = true;
            let _ = self.save();
        }
    }

    pub fn clear(&mut self) -> Result<(), String> {
        self.entries.clear();
        self.dirty = true;
        self.save()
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

    /// Remove stations last heard more than `days` ago.
    /// `0` does nothing. Returns how many rows were removed.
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

    /// Rows drawn in the MHeard pane.
    pub fn listed_len(&self) -> usize {
        self.entries.iter().filter(|e| e.listed()).count()
    }

    pub fn lines(&self, show_port: bool) -> Vec<String> {
        self.entries
            .iter()
            .filter(|e| e.listed())
            .map(|e| e.format_line(show_port))
            .collect()
    }

    /// Table for `//MHeard` / `//mh`.
    ///
    /// - no args → newest [`DEFAULT_REMOTE_LINES`] (classic default 10)
    /// - a number → that many newest rows (`//mh 50`, `//mh 5`)
    /// - a callsign → that station once per radio, each with that radio's date and time
    /// - `port` set → every station heard on that radio, newest on that radio first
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
    /// Calls never heard directly carry `*`; relayed rows replace the link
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
            listed.flat_map(HeardStation::remote_views).collect()
        } else if args.is_empty() {
            listed
                .take(DEFAULT_REMOTE_LINES)
                .flat_map(HeardStation::remote_views)
                .collect()
        } else if let Ok(n) = args.parse::<usize>() {
            listed
                .take(n)
                .flat_map(HeardStation::remote_views)
                .collect()
        } else {
            listed
                .filter(|e| e.call.eq_ignore_ascii_case(args))
                .flat_map(HeardStation::remote_views)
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

    #[test]
    fn relayed_calls_keep_nearest_used_hop_and_full_callsign() {
        let path =
            std::env::temp_dir().join(format!("gpng-mheard-via-{}.json", std::process::id()));
        let mut list = MheardList::load_from(path.clone());
        list.clear().unwrap();
        let mut raw = crate::tnc::ax25::build_ui(
            "APRS", "NL0PEL-15", &["NL1WNB", "NL1AS-15", "UNUSED"], b"relayed",
        );
        // Set the H bits of the two digipeaters that already repeated.
        raw[20] |= 0x80;
        raw[27] |= 0x80;
        let packet = crate::ui::session::parse_ax25_ui(&raw).unwrap();
        list.hear(&packet, Some(1));
        list.hear(&frame("NL2ACC", "APRS", "direct"), Some(1));

        let list = MheardList::load_from(path.clone());
        let table = list.remote_table("", None, |port| {
            remote_port_label(port, Some("fm1"), PortLink::Serial)
        });
        assert!(table.contains("NL0PEL-15* "), "{table}");
        assert!(table.contains("fm1  Via NL1AS-15"), "{table}");
        assert!(table.contains("fm1  Serial-link"), "{table}");
        assert!(!table.contains("Via UNUSED"), "{table}");
        let widths: Vec<usize> = table.split('\r').map(str::len).collect();
        assert!(widths.iter().all(|width| *width == widths[0]), "{table}");
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn direct_reception_is_remembered_across_radios_and_restart() {
        let path =
            std::env::temp_dir().join(format!("gpng-mheard-direct-{}.json", std::process::id()));
        let mut list = MheardList::load_from(path.clone());
        list.clear().unwrap();
        let mut packet = frame("NL0PEL", "APRS", "test");
        packet.via = vec!["NL1WNB*".into(), "NL1AS*".into()];
        list.hear(&packet, Some(1));
        assert!(list
            .remote_table("", None, |_| "fm   Serial-link".into())
            .contains("NL0PEL*"));

        // A requested but unused digipeater path is still direct reception.
        packet.via = vec!["NL1WNB".into(), "NL1AS".into()];
        list.hear(&packet, Some(2));
        let mut list = MheardList::load_from(path.clone());
        packet.via = vec!["NL1WNB*".into(), "NL1AS*".into()];
        list.hear(&packet, Some(1));
        let table = list.remote_table("", None, |port| {
            remote_port_label(port, Some("fm"), PortLink::Network)
        });
        let lines: Vec<&str> = table.split('\r').collect();
        assert!(lines[2].starts_with(" NL0PEL*"), "{table}");
        assert!(lines[3].starts_with(" NL0PEL "), "{table}");
        assert!(table.contains("1    Via NL1AS"), "{table}");
        assert!(table.contains("2    Network-link"), "{table}");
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
        let table = list.remote_table("", None, |_| "fm   Serial-link".into());
        assert!(!table.contains("NL0PEL*"), "{table}");
        assert!(table.contains("fm   Serial-link"), "{table}");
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
        let mut older = HeardStation::from_ax25(&frame("NL1ACC", "APRS", "old"), Local::now(), Some(1));
        older.date = "2020/01/01".into();
        older.time = "00:00".into();
        older.heard_ms = 1;
        older.packets = 4;
        older.last_msg = "old".into();
        list.entries.push(older);

        list.hear(&frame("NL1ACC", "ID", "on inet"), Some(12));

        let station = &list.entries[0];
        assert_eq!(station.port, Some(12));
        assert_eq!(station.to, "ID");
        assert_eq!(station.packets, 1);
        assert_eq!(station.last_msg, "on inet");
        let fm = station
            .radios
            .iter()
            .find(|radio| radio.port == Some(1))
            .expect("fm1");
        assert_eq!(fm.packets, 4);
        assert_eq!(fm.date, "2020/01/01");
        assert_eq!(fm.time, "00:00");
        assert_eq!(fm.to, "APRS");
        assert_eq!(fm.last_msg, "old");
        assert_eq!(station.other_radios().len(), 1);
        assert_eq!(station.other_radios()[0].port, Some(1));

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
        let path = std::env::temp_dir().join(format!(
            "gpng-mheard-port-{}.json",
            std::process::id()
        ));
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

        let cb = list.remote_table(
            "cb24",
            Some(1),
            |port| match port {
                Some(1) => "CB24 Serial-link".into(),
                Some(port) => format!("{port:<4} Serial-link"),
                None => "-".into(),
            },
        );
        assert!(cb.contains("CB24"), "{cb}");
        assert!(cb.contains("NL1AS"), "{cb}");
        assert!(cb.contains("NL3ZZ"), "{cb}");
        assert!(!cb.contains("NL2ACC"), "{cb}");
        assert!(!cb.contains("iNET"), "{cb}");
        let _ = std::fs::remove_file(&path);
    }
}
