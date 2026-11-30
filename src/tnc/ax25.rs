//! AX.25 L2 helpers (no FCS — the TNC adds CRC).
//!
//! Encoding and decoding use the [`ax25`] crate. The KISS and BayCom drivers
//! call this only while they are the open radio. WA8DED keeps connected
//! AX.25 inside the TNC, but APRS and other UI frames on the monitor decode
//! here too, without starting the KISS driver.
//!
//! Monitor / unproto → **UI** frames. The path is the beacon address (`CQ`, or
//! `APMI03 WIDE1-1 WIDE2-2`). Source is the active mycall.
//! Connected channels → **SABM** / **UA** / **I** / **RR** / **REJ** / **DISC** / **DM**.

use ax25::frame::{
    Address, Ax25Frame as LibFrame, CommandResponse, Disconnect, DisconnectedMode, FrameContent,
    Information, ProtocolIdentifier, ReceiveReady, Reject, RouteEntry, SetAsynchronousBalancedMode,
    UnnumberedAcknowledge, UnnumberedInformation,
};

/// AX.25 PID: no layer 3 (`0xF0`).
pub const PID_NO_L3: u8 = 0xF0;

/// Parsed control field / frame class (stable GUI-facing enum).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ax25FrameType {
    Ui,
    Sabm,
    Ua,
    Disc,
    Dm,
    Rr,
    Rnr,
    Rej,
    Frmr,
    Info,
    Other,
}

/// One decoded AX.25 frame (addresses + control class + info).
#[derive(Debug, Clone)]
pub struct Ax25Frame {
    pub dest: String,
    pub src: String,
    pub via: Vec<String>,
    /// Parallel to [`Self::via`]. True after that digipeater has repeated the frame (H bit).
    pub repeated: Vec<bool>,
    pub kind: Ax25FrameType,
    /// N(S) for I frames.
    pub ns: u8,
    /// N(R) for I / S frames.
    pub nr: u8,
    /// P/F bit from the control field.
    pub poll: bool,
    /// AX.25 v2 command (vs response) from address C-bits.
    pub command: bool,
    pub info: Vec<u8>,
}

/// Classic GP / axlisten P/F mark: cmd+P `+`, cmd `^`, resp+F `-`, resp `v`.
pub fn pf_mark(command: bool, poll: bool) -> char {
    match (command, poll) {
        (true, true) => '+',
        (true, false) => '^',
        (false, true) => '-',
        (false, false) => 'v',
    }
}

/// GP DOS / axlisten header: `fm SRC to DEST [via …] ctl …`.
///
/// I/S order is N(R) then N(S) (`I00^`, `RR1v`). I/UI append `pid F0`.
pub fn monitor_ctl_line(
    src: &str,
    dest: &str,
    via: &[String],
    kind: Ax25FrameType,
    ns: u8,
    nr: u8,
    poll: bool,
    command: bool,
) -> String {
    let via = if via.is_empty() {
        String::new()
    } else {
        format!(" via {}", via.join(","))
    };
    let m = pf_mark(command, poll);
    let ctl = match kind {
        Ax25FrameType::Ui => format!("UI{m} pid F0"),
        Ax25FrameType::Sabm => format!("SABM{m}"),
        Ax25FrameType::Ua => format!("UA{m}"),
        Ax25FrameType::Disc => format!("DISC{m}"),
        Ax25FrameType::Dm => format!("DM{m}"),
        Ax25FrameType::Rr => format!("RR{nr}{m}"),
        Ax25FrameType::Rnr => format!("RNR{nr}{m}"),
        Ax25FrameType::Rej => format!("REJ{nr}{m}"),
        Ax25FrameType::Frmr => format!("FRMR{m}"),
        Ax25FrameType::Info => format!("I{nr}{ns}{m} pid F0"),
        Ax25FrameType::Other => format!("???{m}"),
    };
    format!("fm {src} to {dest}{via} ctl {ctl}")
}

/// Radio column when one UI frame left on every modem, including iNET.
/// Four columns, so `CON* 14:30` lines up with `Lora 14:30` and `cb   14:30`.
const ALL_RADIOS_MARK: &str = "CON*";

/// `fm CALL…`, `fm2 CALL…`, a radio name such as `Lora CALL…`, or `CON* `
/// when the packet left on every radio. Older logs used `*    `.
/// The head includes the separator space.
///
/// Digits glued to `fm` are the KISS port. Port 0 is written `fm` plus one
/// extra space, so `fm  HH:MM` lines up with `fm1 HH:MM`. That pad stays in
/// the head. A following `HH:MM` is the clock, not a port number.
///
/// A custom modem name is 1–4 letters or digits, padded out to four columns
/// plus one space (`Lora `, `cb   `), and only when the rest of the line is
/// a monitor header (`CALL to DEST … ctl …`).
pub fn split_monitor_fm(line: &str) -> Option<(&str, &str)> {
    split_fm_port_tag(line).or_else(|| split_alias_tag(line))
}

fn split_fm_port_tag(line: &str) -> Option<(&str, &str)> {
    let rest = line.trim_start();
    let b = rest.as_bytes();
    if b.len() < 3 || !b[..2].eq_ignore_ascii_case(b"fm") {
        return None;
    }
    let mut i = 2;
    let mut port_digits = false;
    if b.get(2).is_some_and(|c| c.is_ascii_digit()) {
        port_digits = true;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
    }
    if b.get(i) != Some(&b' ') {
        return None;
    }
    i += 1;
    if !port_digits && b.get(i) == Some(&b' ') {
        i += 1;
    }
    let head_end = line.len() - rest.len() + i;
    Some((&line[..head_end], &line[head_end..]))
}

/// `Lora 14:30 SRC to DEST ctl …`, `cb   SRC to DEST ctl …`, or `CON* 14:30 …`.
/// A leading `*` is the older every-radio mark (`*    14:30 …`).
fn split_alias_tag(line: &str) -> Option<(&str, &str)> {
    let rest = line.trim_start();
    let b = rest.as_bytes();
    if b.is_empty() {
        return None;
    }
    let all = b.len() >= 4 && b.starts_with(ALL_RADIOS_MARK.as_bytes());
    let star = !all && b[0] == b'*';
    if !all && !star && !b[0].is_ascii_alphanumeric() {
        return None;
    }
    if !all && !star && b.len() >= 2 && b[..2].eq_ignore_ascii_case(b"fm") {
        return None;
    }
    let mut i = 0;
    if all {
        i = 4;
    } else if star {
        i = 1;
    } else {
        while i < b.len() && i < 4 && b[i].is_ascii_alphanumeric() {
            i += 1;
        }
        if i == 0 || b.get(i).is_some_and(|c| c.is_ascii_alphanumeric()) {
            return None;
        }
    }
    let spaces = 4 - i + 1;
    if b.len() < i + spaces || !b[i..i + spaces].iter().all(|c| *c == b' ') {
        return None;
    }
    let tail = &rest[i + spaces..];
    if !alias_tail_is_header(tail) {
        return None;
    }
    let head_end = line.len() - rest.len() + i + spaces;
    Some((&line[..head_end], &line[head_end..]))
}

fn alias_tail_is_header(tail: &str) -> bool {
    let mut tokens = tail.split_whitespace();
    let Some(first) = tokens.next() else {
        return false;
    };
    let call = if is_hhmm(first) {
        let Some(call) = tokens.next() else {
            return false;
        };
        call
    } else {
        first
    };
    if call.len() > 9 || !call.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        return false;
    }
    tokens
        .next()
        .is_some_and(|word| word.eq_ignore_ascii_case("to"))
        && tail
            .split_whitespace()
            .any(|word| word.eq_ignore_ascii_case("ctl"))
}

/// Port 0 becomes `fm  CALL` (the missing digit is a space). Any other KISS
/// port becomes `fm2 CALL`.
pub fn tag_kiss_port(line: &str, port: u8) -> String {
    let Some((head, tail)) = split_monitor_fm(line) else {
        return line.to_string();
    };
    let word = head.trim();
    if !word.eq_ignore_ascii_case("fm") {
        return line.to_string();
    }
    let lead_len = head.len() - head.trim_start().len();
    let lead = &head[..lead_len];
    let fm = &head[lead_len..lead_len + 2];
    if port == 0 {
        format!("{lead}{fm}  {tail}")
    } else {
        format!("{lead}{fm}{port} {tail}")
    }
}

/// `fm SRC …` → `fm  HH:MM SRC …` when the port digit was left out.
/// A numbered KISS port stays glued to `fm`: `fm2 HH:MM SRC …`.
/// Already-stamped lines are left as-is.
pub fn insert_monitor_time(line: &str, hhmm: &str) -> String {
    let Some((head, tail)) = split_monitor_fm(line) else {
        return line.to_string();
    };
    if tail.split_whitespace().next().is_some_and(is_hhmm) {
        return line.to_string();
    }
    format!("{head}{hhmm} {tail}")
}

/// Show `alias` in place of `fm` / `fmN` on a monitor header.
///
/// `fm` (any case) is the default and the line is returned unchanged, port
/// digit included. Any other name is four columns then a space, so
/// `Lora 14:30` lines up with `70cm 14:30` and `cb   14:30`. The port number
/// stays in the session; this only changes the text on screen.
pub fn apply_monitor_alias(line: &str, alias: &str) -> String {
    let alias = clip_monitor_alias(alias);
    if monitor_alias_is_default(&alias) {
        return line.to_string();
    }
    let Some((head, tail)) = split_monitor_fm(line) else {
        return line.to_string();
    };
    let word = head.trim();
    let digits = word.get(2..).unwrap_or("");
    if word.len() < 2
        || !word.as_bytes()[..2].eq_ignore_ascii_case(b"fm")
        || !digits.bytes().all(|b| b.is_ascii_digit())
    {
        return line.to_string();
    }
    let lead_len = head.len() - head.trim_start().len();
    let lead = &head[..lead_len];
    format!("{lead}{alias:<4} {tail}")
}

/// `CON*` in the radio column: this copy went out on every radio, including iNET.
pub fn mark_monitor_all(line: &str) -> String {
    let Some((head, tail)) = split_monitor_fm(line) else {
        return line.to_string();
    };
    let word = head.trim();
    let digits = word.get(2..).unwrap_or("");
    if word.len() < 2
        || !word.as_bytes()[..2].eq_ignore_ascii_case(b"fm")
        || !digits.bytes().all(|b| b.is_ascii_digit())
    {
        return line.to_string();
    }
    let lead_len = head.len() - head.trim_start().len();
    let lead = &head[..lead_len];
    format!("{lead}{ALL_RADIOS_MARK:<4} {tail}")
}

fn clip_monitor_alias(alias: &str) -> String {
    alias
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(4)
        .collect()
}

fn monitor_alias_is_default(alias: &str) -> bool {
    alias.is_empty() || alias.eq_ignore_ascii_case("fm")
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

impl Ax25Frame {
    /// Every digipeater H bit is set, or there is no via list.
    /// AX.25 delivers the frame to the endpoint only then.
    pub fn path_complete(&self) -> bool {
        self.repeated.iter().all(|done| *done)
    }

    /// Via calls for the monitor. A repeated hop is marked `CALL*`.
    pub fn via_labels(&self) -> Vec<String> {
        self.via
            .iter()
            .enumerate()
            .map(|(i, call)| {
                if self.repeated.get(i).copied().unwrap_or(false) {
                    format!("{call}*")
                } else {
                    call.clone()
                }
            })
            .collect()
    }

    /// Monitor header line for this decoded frame.
    pub fn monitor_line(&self) -> String {
        monitor_ctl_line(
            &self.src,
            &self.dest,
            &self.via_labels(),
            self.kind,
            self.ns,
            self.nr,
            self.poll,
            self.command,
        )
    }
}

/// One indented monitor info row.
///
/// CR, LF, and every other non-printable stay on that row as `<0x0d>` /
/// `<0x1c>` instead of opening a new line. A trailing CR/LF run is the
/// frame end and is not shown. Empty info yields nothing.
pub fn monitor_info_line(text: &str) -> Option<String> {
    let text = text.trim_end_matches(['\r', '\n']);
    if text.is_empty() {
        return None;
    }
    let escaped = escape_monitor_text(text);
    if escaped.is_empty() {
        None
    } else {
        Some(with_info_indent(&escaped))
    }
}

/// Same rows `monitor_info_line` produces. Kept for callers that expect a list.
pub fn monitor_payload_lines(text: &str) -> Vec<String> {
    monitor_info_line(text).into_iter().collect()
}

/// Replace characters that must not hit the text layout.
///
/// ASCII, the DOS pictures, and every other printable character stay,
/// including UTF-8 (`ä`, `€`, emoji). C0 controls (CR/LF/TAB) and DEL
/// become `<0x1c>` so they cannot open a new monitor row.
pub fn escape_monitor_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c.is_control() {
            out.push_str(&monitor_nonprint_token(c as u32));
        } else {
            out.push(c);
        }
    }
    out
}

/// Monitor rows for one hostmode payload.
///
/// An `fm …` header is its own row. The break after that header is the
/// frame structure and is not drawn. Everything after it, including further
/// CR/LF, is one indented info row with non-printables shown as hex.
pub fn monitor_display_lines_from_bytes(raw: &[u8], extended: bool) -> Vec<String> {
    monitor_display_lines(raw, extended, false)
}

/// As above, retaining complete SGR sequences for monitor rendering.
pub fn monitor_display_lines_sgr(raw: &[u8], extended: bool) -> Vec<String> {
    monitor_display_lines(raw, extended, true)
}

fn monitor_display_lines(raw: &[u8], extended: bool, sgr: bool) -> Vec<String> {
    let raw = trim_trailing_crlf(raw);
    if raw.is_empty() {
        return Vec::new();
    }
    if !starts_with_fm(raw) {
        return info_row(raw, extended, sgr).into_iter().collect();
    }
    let Some(header_end) = raw.iter().position(|&b| b == b'\r' || b == b'\n') else {
        return info_header(raw, extended).into_iter().collect();
    };
    let mut lines = Vec::new();
    if let Some(header) = info_header(&raw[..header_end], extended) {
        lines.push(header);
    }
    let mut i = header_end + 1;
    if raw[header_end] == b'\r' && raw.get(i) == Some(&b'\n') {
        i += 1;
    }
    if let Some(info) = info_row(trim_trailing_crlf(&raw[i..]), extended, sgr) {
        lines.push(info);
    }
    lines
}

/// Info field of a KISS frame, before the three-space indent.
///
/// ASCII stays ASCII. A complete UTF-8 character is shown as itself, with
/// the äöü button on or off. A lone high byte uses the CP437 picture, and
/// umlaut-on remaps the seven Latin-1 äöü bytes like the channel pads.
/// C0 controls and DEL become `<0xNN>`.
pub fn bytes_to_monitor_body(raw: &[u8], extended: bool) -> String {
    let mut out = String::new();
    append_monitor_bytes(&mut out, trim_trailing_crlf(raw), extended, false);
    out
}

pub fn bytes_to_monitor_body_sgr(raw: &[u8], extended: bool) -> String {
    let mut out = String::new();
    append_monitor_bytes(&mut out, trim_trailing_crlf(raw), extended, true);
    out
}

fn info_header(raw: &[u8], extended: bool) -> Option<String> {
    let mut out = String::new();
    append_monitor_bytes(&mut out, raw, extended, false);
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

fn info_row(raw: &[u8], extended: bool, sgr: bool) -> Option<String> {
    let mut out = String::new();
    append_monitor_bytes(&mut out, raw, extended, sgr);
    if out.is_empty() {
        None
    } else {
        Some(with_info_indent(&out))
    }
}

fn with_info_indent(text: &str) -> String {
    if text.starts_with("   ") {
        text.to_string()
    } else {
        format!("   {text}")
    }
}

fn starts_with_fm(raw: &[u8]) -> bool {
    raw.len() >= 3 && raw[..3].eq_ignore_ascii_case(b"fm ")
}

fn trim_trailing_crlf(raw: &[u8]) -> &[u8] {
    let mut end = raw.len();
    while end > 0 && matches!(raw[end - 1], b'\n' | b'\r') {
        end -= 1;
    }
    &raw[..end]
}

fn monitor_nonprint_token(code: u32) -> String {
    if code <= 0xFF {
        format!("<0x{code:02x}>")
    } else {
        format!("<U+{code:04X}>")
    }
}

fn push_cp437_byte(out: &mut String, b: u8, umlaut: bool) {
    let glyph = crate::ui::editor::cp437_char(b);
    if umlaut {
        out.push_str(&crate::ui::editor::show_channel_text(
            &glyph.to_string(),
            true,
        ));
    } else {
        out.push(glyph);
    }
}

fn append_monitor_bytes(out: &mut String, raw: &[u8], extended: bool, sgr: bool) {
    let mut i = 0;
    while i < raw.len() {
        let b = raw[i];
        if sgr && b == 0x1b {
            if let Some(len) = crate::ui::ansi::sgr_sequence_len(&raw[i..]) {
                out.push_str(std::str::from_utf8(&raw[i..i + len]).expect("ASCII SGR"));
                i += len;
                continue;
            }
        }
        // C0 + DEL — never a console text glyph on the monitor.
        if b < 0x20 || b == 0x7F {
            out.push_str(&monitor_nonprint_token(u32::from(b)));
            i += 1;
            continue;
        }
        if b < 0x80 {
            out.push(b as char);
            i += 1;
            continue;
        }
        // A finished UTF-8 character, with the äöü button on or off.
        // A lone high byte falls through to the DOS picture below.
        if let Some((ch, len)) = next_utf8(&raw[i..]) {
            if len > 1 && !ch.is_control() {
                out.push(ch);
                i += len;
                continue;
            }
        }
        // Lone high byte → CP437 picture Consolas can draw for GP DOS.
        push_cp437_byte(out, b, extended);
        i += 1;
    }
}

fn next_utf8(raw: &[u8]) -> Option<(char, usize)> {
    crate::ui::editor::leading_utf8(raw)
}

/// Split `CALL` / `CALL-n` → `(BASE, ssid)`.
pub fn parse_call_ssid(call: &str) -> (String, u8) {
    let call = call.trim().to_ascii_uppercase();
    if let Some((base, ssid)) = call.split_once('-') {
        let ssid = ssid.parse::<u8>().unwrap_or(0).min(15);
        let base: String = base
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .take(6)
            .collect();
        (base, ssid)
    } else {
        let base: String = call
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .take(6)
            .collect();
        (base, 0)
    }
}

fn address(call: &str) -> Address {
    let (base, ssid) = parse_call_ssid(call);
    Address::from_parts(base, ssid).unwrap_or_default()
}

fn route_entries(via: &[&str]) -> Vec<RouteEntry> {
    via.iter()
        .map(|v| RouteEntry {
            repeater: address(v),
            has_repeated: false,
        })
        .collect()
}

fn encode(frame: LibFrame) -> Vec<u8> {
    frame.to_bytes()
}

fn command_frame(dest: &str, src: &str, via: &[&str], content: FrameContent) -> Vec<u8> {
    encode(LibFrame {
        source: address(src),
        destination: address(dest),
        route: route_entries(via),
        command_or_response: Some(CommandResponse::Command),
        content,
    })
}

fn response_frame(dest: &str, src: &str, via: &[&str], content: FrameContent) -> Vec<u8> {
    encode(LibFrame {
        source: address(src),
        destination: address(dest),
        route: route_entries(via),
        command_or_response: Some(CommandResponse::Response),
        content,
    })
}

/// Unproto path used by the monitor and the beacon.
///
/// `CQ`, `ALL DB0FN`, `APMI03 WIDE1-1 WIDE2-2`, or `APMI03 via WIDE1-1,WIDE2-2`.
/// The first call is the destination. The rest are digipeaters. Words `to` and
/// `via` are skipped. An empty path is `CQ`.
pub fn parse_unproto(raw: &str) -> (String, Vec<String>) {
    let tokens: Vec<String> = raw
        .split(|c: char| c.is_whitespace() || c == ',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .filter(|s| !s.eq_ignore_ascii_case("to") && !s.eq_ignore_ascii_case("via"))
        .map(|s| s.to_ascii_uppercase())
        .collect();
    if tokens.is_empty() {
        return ("CQ".into(), Vec::new());
    }
    (tokens[0].clone(), tokens[1..].to_vec())
}

/// `to CQ` or `to APMI03 via WIDE1-1,WIDE2-2`.
pub fn unproto_to(dest: &str, vias: &[String]) -> String {
    if vias.is_empty() {
        format!("to {dest}")
    } else {
        format!("to {dest} via {}", vias.join(","))
    }
}

/// Unproto / APRS-style **UI** frame (Monitor and beacon).
pub fn build_ui(dest: &str, src: &str, via: &[&str], info: &[u8]) -> Vec<u8> {
    command_frame(
        dest,
        src,
        via,
        FrameContent::UnnumberedInformation(UnnumberedInformation {
            pid: ProtocolIdentifier::None,
            info: info.to_vec(),
            poll_or_final: false,
        }),
    )
}

/// SABM (connect), poll bit set, no digipeaters.
pub fn build_sabm(dest: &str, src: &str) -> Vec<u8> {
    build_sabm_via(dest, src, &[])
}

/// SABM through `via` (digipeaters, not yet repeated).
pub fn build_sabm_via(dest: &str, src: &str, via: &[&str]) -> Vec<u8> {
    command_frame(
        dest,
        src,
        via,
        FrameContent::SetAsynchronousBalancedMode(SetAsynchronousBalancedMode { poll: true }),
    )
}

/// DISC (disconnect), poll bit set, no digipeaters.
pub fn build_disc(dest: &str, src: &str) -> Vec<u8> {
    build_disc_via(dest, src, &[])
}

/// DISC through the same digipeater path as the link.
pub fn build_disc_via(dest: &str, src: &str, via: &[&str]) -> Vec<u8> {
    command_frame(
        dest,
        src,
        via,
        FrameContent::Disconnect(Disconnect { poll: true }),
    )
}

/// Digipeater path for a reply: reverse of the path the command arrived on.
/// The caller sends that list with every H bit clear, so the return trip is repeated.
pub fn reply_via(incoming: &[String]) -> Vec<String> {
    incoming.iter().rev().cloned().collect()
}

/// `NL0AS,NL1AS`, `NL0AS via NL1AS`, and `NL0AS V NL1AS` → call list.
/// The first call is the destination. The rest are digipeaters, in order.
pub fn split_connect_hops(raw: &str) -> Vec<String> {
    raw.split(|c: char| c == ',' || c.is_whitespace())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .filter(|s| !s.eq_ignore_ascii_case("via") && !s.eq_ignore_ascii_case("v"))
        .map(|s| s.to_ascii_uppercase())
        .collect()
}

/// Information field of a repeated UI beacon. Longer payloads are not repeated.
pub const DIGIPEATER_INFO_MAX: usize = 128;
/// AX.25 frame carried in KISS, without the FCS the TNC adds.
const DIGIPEATER_FRAME_MAX: usize = 256;
/// One callsign in the address field.
const AX25_CALL_BYTES: usize = 7;
/// Control byte plus PID.
const AX25_CTRL_PID: usize = 2;
/// AX.25 allows at most eight digipeaters.
const AX25_VIA_CAP: usize = 8;

/// How many digipeaters fit when the information field is reserved at 128 bytes.
///
/// Destination, source, control, PID, and that payload are taken first. Each
/// remaining 7 bytes is one via. The result is never above the AX.25 cap of eight.
pub fn digipeater_via_max() -> usize {
    let fixed = AX25_CALL_BYTES + AX25_CALL_BYTES + AX25_CTRL_PID + DIGIPEATER_INFO_MAX;
    let from_size = DIGIPEATER_FRAME_MAX.saturating_sub(fixed) / AX25_CALL_BYTES;
    from_size.min(AX25_VIA_CAP)
}

/// Beacon UI to send on the other radios.
///
/// Only an unproto UI frame is repeated. The heard path is kept, then our
/// call is added as the last via with the H bit set. `None` when the payload
/// is over 128 bytes, or adding our hop would pass the via count that still
/// fits beside that payload.
pub fn digipeat_beacon(frame: &Ax25Frame, mycall: &str) -> Option<Vec<u8>> {
    if frame.kind != Ax25FrameType::Ui {
        return None;
    }
    if frame.info.len() > DIGIPEATER_INFO_MAX {
        return None;
    }
    let mycall = mycall.trim();
    if station_base(mycall).is_empty() {
        return None;
    }
    if same_station(&frame.src, mycall) || frame.via.iter().any(|hop| same_station(hop, mycall)) {
        return None;
    }
    // One more hop is us. The budget assumes a 128-byte payload, not this
    // frame's shorter text, so a small beacon cannot grow extra vias.
    if frame.via.len() + 1 > digipeater_via_max() {
        return None;
    }
    let mut hops: Vec<(&str, bool)> = frame
        .via
        .iter()
        .enumerate()
        .map(|(i, call)| {
            (
                call.as_str(),
                frame.repeated.get(i).copied().unwrap_or(false),
            )
        })
        .collect();
    hops.push((mycall, true));
    Some(build_ui_hops(&frame.dest, &frame.src, &hops, &frame.info))
}

fn station_base(call: &str) -> String {
    let call = call.trim().trim_end_matches('*');
    call.split('-')
        .next()
        .unwrap_or(call)
        .trim()
        .to_ascii_uppercase()
}

fn same_station(a: &str, b: &str) -> bool {
    let a = station_base(a);
    let b = station_base(b);
    !a.is_empty() && a == b
}

fn build_ui_hops(dest: &str, src: &str, via: &[(&str, bool)], info: &[u8]) -> Vec<u8> {
    let route = via
        .iter()
        .map(|(call, repeated)| RouteEntry {
            repeater: address(call),
            has_repeated: *repeated,
        })
        .collect();
    encode(LibFrame {
        source: address(src),
        destination: address(dest),
        route,
        command_or_response: Some(CommandResponse::Command),
        content: FrameContent::UnnumberedInformation(UnnumberedInformation {
            pid: ProtocolIdentifier::None,
            info: info.to_vec(),
            poll_or_final: false,
        }),
    })
}

/// If our call is the next digipeater that has not repeated, set that H bit
/// and return the frame to retransmit. Source, destination, and order stay.
/// `None` when it is not our turn.
pub fn repeat_if_ours(payload: &[u8], ours: &[String]) -> Option<Vec<u8>> {
    let mut frame = LibFrame::from_bytes(payload).ok()?;
    let idx = frame.route.iter().position(|hop| !hop.has_repeated)?;
    let call = frame.route[idx].repeater.to_string();
    if !ours.iter().any(|c| c.eq_ignore_ascii_case(&call)) {
        return None;
    }
    frame.route[idx].has_repeated = true;
    Some(frame.to_bytes())
}

/// UA response (connect / disconnect ack).
pub fn build_ua(dest: &str, src: &str, final_: bool) -> Vec<u8> {
    build_ua_via(dest, src, final_, &[])
}

/// UA through the reverse digipeater path of the command.
pub fn build_ua_via(dest: &str, src: &str, final_: bool, via: &[&str]) -> Vec<u8> {
    response_frame(
        dest,
        src,
        via,
        FrameContent::UnnumberedAcknowledge(UnnumberedAcknowledge { final_bit: final_ }),
    )
}

/// DM response (busy / refuse connect / unexpected command while disconnected).
pub fn build_dm(dest: &str, src: &str, final_: bool) -> Vec<u8> {
    build_dm_via(dest, src, final_, &[])
}

/// DM through the reverse digipeater path of the command.
pub fn build_dm_via(dest: &str, src: &str, final_: bool, via: &[&str]) -> Vec<u8> {
    response_frame(
        dest,
        src,
        via,
        FrameContent::DisconnectedMode(DisconnectedMode { final_bit: final_ }),
    )
}

/// REJ response — ask the peer to resend from `nr`.
pub fn build_rej(dest: &str, src: &str, nr: u8, final_: bool) -> Vec<u8> {
    build_rej_via(dest, src, nr, final_, &[])
}

/// REJ through the digipeater path of the link.
pub fn build_rej_via(dest: &str, src: &str, nr: u8, final_: bool, via: &[&str]) -> Vec<u8> {
    response_frame(
        dest,
        src,
        via,
        FrameContent::Reject(Reject {
            receive_sequence: nr & 7,
            poll_or_final: final_,
        }),
    )
}

/// Connected-mode **I** frame, no digipeaters.
pub fn build_i(dest: &str, src: &str, ns: u8, nr: u8, poll: bool, info: &[u8]) -> Vec<u8> {
    build_i_via(dest, src, ns, nr, poll, info, &[])
}

/// Connected-mode **I** frame through `via`.
pub fn build_i_via(
    dest: &str,
    src: &str,
    ns: u8,
    nr: u8,
    poll: bool,
    info: &[u8],
    via: &[&str],
) -> Vec<u8> {
    command_frame(
        dest,
        src,
        via,
        FrameContent::Information(Information {
            pid: ProtocolIdentifier::None,
            info: info.to_vec(),
            receive_sequence: nr & 7,
            send_sequence: ns & 7,
            poll,
        }),
    )
}

/// RR — `as_command` + poll = T3 keepalive; response + final = ack / poll reply.
pub fn build_rr(dest: &str, src: &str, nr: u8, poll_or_final: bool, as_command: bool) -> Vec<u8> {
    build_rr_via(dest, src, nr, poll_or_final, as_command, &[])
}

/// RR through the same digipeater path as the link.
pub fn build_rr_via(
    dest: &str,
    src: &str,
    nr: u8,
    poll_or_final: bool,
    as_command: bool,
    via: &[&str],
) -> Vec<u8> {
    let content = FrameContent::ReceiveReady(ReceiveReady {
        receive_sequence: nr & 7,
        poll_or_final,
    });
    if as_command {
        command_frame(dest, src, via, content)
    } else {
        response_frame(dest, src, via, content)
    }
}

fn classify(content: &FrameContent) -> (Ax25FrameType, u8, u8, bool, Vec<u8>) {
    match content {
        FrameContent::UnnumberedInformation(ui) => {
            (Ax25FrameType::Ui, 0, 0, ui.poll_or_final, ui.info.clone())
        }
        FrameContent::SetAsynchronousBalancedMode(s) => {
            (Ax25FrameType::Sabm, 0, 0, s.poll, Vec::new())
        }
        FrameContent::UnnumberedAcknowledge(ua) => {
            (Ax25FrameType::Ua, 0, 0, ua.final_bit, Vec::new())
        }
        FrameContent::Disconnect(d) => (Ax25FrameType::Disc, 0, 0, d.poll, Vec::new()),
        FrameContent::DisconnectedMode(dm) => (Ax25FrameType::Dm, 0, 0, dm.final_bit, Vec::new()),
        FrameContent::ReceiveReady(rr) => (
            Ax25FrameType::Rr,
            0,
            rr.receive_sequence,
            rr.poll_or_final,
            Vec::new(),
        ),
        FrameContent::ReceiveNotReady(rnr) => (
            Ax25FrameType::Rnr,
            0,
            rnr.receive_sequence,
            rnr.poll_or_final,
            Vec::new(),
        ),
        FrameContent::Reject(rej) => (
            Ax25FrameType::Rej,
            0,
            rej.receive_sequence,
            rej.poll_or_final,
            Vec::new(),
        ),
        FrameContent::FrameReject(fr) => (Ax25FrameType::Frmr, 0, 0, fr.final_bit, Vec::new()),
        FrameContent::Information(i) => (
            Ax25FrameType::Info,
            i.send_sequence,
            i.receive_sequence,
            i.poll,
            i.info.clone(),
        ),
        _ => (Ax25FrameType::Other, 0, 0, false, Vec::new()),
    }
}

/// What to do with an I-frame's N(S) against our V(R). Window is one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecvI {
    /// N(S) is the one we are waiting for.
    Accept,
    /// They repeated the I-frame we already accepted (our ack was lost).
    Duplicate,
    /// Gap. `expected` is V(R); ask them to resend from there.
    Reject { expected: u8, got: u8 },
}

/// `accepted` is true after this link has taken at least one I-frame.
/// Before that, N(S) = 7 is not a duplicate of a frame we never had.
pub fn classify_recv_i(vr: u8, ns: u8, accepted: bool) -> RecvI {
    let vr = vr & 7;
    let ns = ns & 7;
    if ns == vr {
        RecvI::Accept
    } else if accepted && ns == (vr + 7) & 7 {
        RecvI::Duplicate
    } else {
        RecvI::Reject {
            expected: vr,
            got: ns,
        }
    }
}

/// What a REJ's N(R) means against our next V(S). The frame still out is
/// `(vs + 7) % 8`. Any other N(R) is a frame we no longer have.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecvRej {
    /// They want the I-frame that is still outstanding.
    Resend,
    /// N(R) is our next V(S): they already have that frame.
    Ack,
    /// N(R) names a frame this window cannot produce.
    Reset { wanted: u8, outstanding: u8 },
}

pub fn classify_rej(vs_next: u8, rej_nr: u8) -> RecvRej {
    let vs = vs_next & 7;
    let nr = rej_nr & 7;
    let outstanding = (vs + 7) & 7;
    if nr == outstanding {
        RecvRej::Resend
    } else if nr == vs {
        RecvRej::Ack
    } else {
        RecvRej::Reset {
            wanted: nr,
            outstanding,
        }
    }
}

/// Decode a KISS payload (AX.25 without FCS).
pub fn parse_frame(payload: &[u8]) -> Option<Ax25Frame> {
    let f = LibFrame::from_bytes(payload).ok()?;
    let (kind, ns, nr, poll, info) = classify(&f.content);
    let command = !matches!(f.command_or_response, Some(CommandResponse::Response));
    Some(Ax25Frame {
        dest: f.destination.to_string(),
        src: f.source.to_string(),
        via: f.route.iter().map(|r| r.repeater.to_string()).collect(),
        repeated: f.route.iter().map(|r| r.has_repeated).collect(),
        kind,
        ns,
        nr,
        poll,
        command,
        info,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn port_zero_monitor_tag_keeps_a_column_for_the_missing_digit() {
        let line = "fm NL1MSK to NL1AS via NL0MSK ctl RR1v";
        let plain = tag_kiss_port(line, 0);
        let numbered = tag_kiss_port(line, 1);
        let stamped_plain = insert_monitor_time(&plain, "14:30");
        let stamped_numbered = insert_monitor_time(&numbered, "14:30");
        assert_eq!(
            stamped_plain,
            "fm  14:30 NL1MSK to NL1AS via NL0MSK ctl RR1v"
        );
        assert_eq!(
            stamped_numbered,
            "fm1 14:30 NL1MSK to NL1AS via NL0MSK ctl RR1v"
        );
        assert_eq!(stamped_plain.find("14:30"), stamped_numbered.find("14:30"));
        assert_eq!(insert_monitor_time(&stamped_plain, "14:31"), stamped_plain);
    }

    #[test]
    fn monitor_alias_replaces_the_port_and_lines_the_time_up() {
        let line = "fm NL1MSK to NL1AS ctl RR1v";
        let port0 = insert_monitor_time(&tag_kiss_port(line, 0), "14:30");
        let port1 = insert_monitor_time(&tag_kiss_port(line, 1), "14:30");
        assert_eq!(apply_monitor_alias(&port1, "fm"), port1);
        assert_eq!(apply_monitor_alias(&port1, "FM"), port1);
        let lora = apply_monitor_alias(&port1, "Lora");
        let band = apply_monitor_alias(&port0, "70cm");
        let cb = apply_monitor_alias(&port1, "cb");
        assert_eq!(lora, "Lora 14:30 NL1MSK to NL1AS ctl RR1v");
        assert_eq!(band, "70cm 14:30 NL1MSK to NL1AS ctl RR1v");
        assert_eq!(cb, "cb   14:30 NL1MSK to NL1AS ctl RR1v");
        assert_eq!(lora.find("14:30"), band.find("14:30"));
        assert_eq!(lora.find("14:30"), cb.find("14:30"));
        let all = mark_monitor_all(&port1);
        assert_eq!(all, "CON* 14:30 NL1MSK to NL1AS ctl RR1v");
        assert_eq!(all.find("14:30"), lora.find("14:30"));
        assert!(split_monitor_fm(&all).is_some());
        assert!(split_monitor_fm("*    14:30 NL1MSK to NL1AS ctl RR1v").is_some());
        assert!(split_monitor_fm("   * NL0MSK Listening").is_none());
        assert!(split_monitor_fm(&lora).is_some());
        assert!(split_monitor_fm(&cb).is_some());
        assert_eq!(tag_kiss_port(&cb, 3), cb);
        assert_eq!(apply_monitor_alias(&lora, "70cm"), lora);
    }

    fn ui_frame(via: &[&str], info: &[u8]) -> Ax25Frame {
        parse_frame(&build_ui("CQ", "N1YOU", via, info)).expect("ui frame")
    }

    #[test]
    fn digipeater_appends_our_call_as_the_last_via() {
        let heard = ui_frame(&["WIDE1-1"], b"hello beacon");
        let raw = digipeat_beacon(&heard, "NL0MSK").expect("repeat");
        let out = parse_frame(&raw).expect("parsed repeat");
        assert_eq!(out.src, "N1YOU");
        assert_eq!(out.dest, "CQ");
        assert_eq!(out.via, ["WIDE1-1", "NL0MSK"]);
        assert_eq!(out.repeated, [false, true]);
        assert_eq!(out.info, b"hello beacon");
        assert!(digipeat_beacon(&out, "NL0MSK").is_none());
        assert!(digipeat_beacon(&out, "NL0MSK-2").is_none());
    }

    #[test]
    fn digipeater_drops_ui_frames_past_the_payload_and_hop_budget() {
        // 256 - dest - source - control - pid - 128 payload = 112, and 112/7 = 16.
        // AX.25 stops at eight digipeaters, so the repeat stops there.
        assert_eq!(digipeater_via_max(), 8);
        let mut connected = ui_frame(&[], b"not a beacon");
        connected.kind = Ax25FrameType::Info;
        assert!(digipeat_beacon(&connected, "NL0MSK").is_none());
        let ours = parse_frame(&build_ui("CQ", "NL0MSK", &[], b"mine")).unwrap();
        assert!(digipeat_beacon(&ours, "NL0MSK").is_none());
        let long = ui_frame(&[], &vec![b'x'; 129]);
        assert!(digipeat_beacon(&long, "NL0MSK").is_none());
        let hops: Vec<String> = (0..8).map(|n| format!("D{n}IG")).collect();
        let refs: Vec<&str> = hops.iter().map(String::as_str).collect();
        let full = ui_frame(&refs, b"full");
        assert_eq!(full.via.len(), 8);
        assert!(digipeat_beacon(&full, "NL0MSK").is_none());
        let seven: Vec<&str> = refs[..7].to_vec();
        let repeated = digipeat_beacon(&ui_frame(&seven, b"ok"), "NL0MSK").unwrap();
        let out = parse_frame(&repeated).unwrap();
        assert_eq!(out.via.len(), 8);
        assert_eq!(out.via[7], "NL0MSK");
        assert!(out.repeated[7]);
    }
}
