//! AX.25 L2 helpers (no FCS — the TNC adds CRC).
//!
//! Encoding and decoding use the [`ax25`] crate. The KISS and BayCom drivers
//! call this only while they are the open radio. WA8DED keeps connected
//! AX.25 inside the TNC, but APRS and other UI frames on the monitor decode
//! here too, without starting the KISS driver.
//!
//! Monitor / unproto → **UI** frames. The path is the beacon address (`CQ`, or
//! `APMI03 WIDE1-1 WIDE2-2`). Source is the active mycall.
//! Connected channels → **SABM** / **UA** / **I** / **RR** / **RNR** / **REJ** /
//! **FRMR** / **DISC** / **DM**. SREJ / XID / TEST / SABME (mod-128) are not in
//! the `ax25` 0.4 crate surface we use, so they stay out of scope here.

use ax25::frame::{
    Address, Ax25Frame as LibFrame, CommandResponse, Disconnect, DisconnectedMode, FrameContent,
    FrameReject, Information, ProtocolIdentifier, ReceiveNotReady, ReceiveReady, Reject,
    RouteEntry, SetAsynchronousBalancedMode, UnnumberedAcknowledge, UnnumberedInformation,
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
    /// Protocol ID for I/UI (`0xF0` = no L3). Other frame kinds keep [`PID_NO_L3`].
    pub pid: u8,
    /// Raw control octet (first byte after the address field), when parseable.
    pub control: u8,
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
/// I/S order is N(R) then N(S) (`I00^`, `RR1v`). I/UI append the real `pid XX`.
pub fn monitor_ctl_line(
    src: &str,
    dest: &str,
    via: &[String],
    kind: Ax25FrameType,
    ns: u8,
    nr: u8,
    poll: bool,
    command: bool,
    pid: u8,
) -> String {
    let via = if via.is_empty() {
        String::new()
    } else {
        format!(" via {}", via.join(","))
    };
    let m = pf_mark(command, poll);
    let pid_txt = format!("pid {pid:02X}");
    let ctl = match kind {
        Ax25FrameType::Ui => format!("UI{m} {pid_txt}"),
        Ax25FrameType::Sabm => format!("SABM{m}"),
        Ax25FrameType::Ua => format!("UA{m}"),
        Ax25FrameType::Disc => format!("DISC{m}"),
        Ax25FrameType::Dm => format!("DM{m}"),
        Ax25FrameType::Rr => format!("RR{nr}{m}"),
        Ax25FrameType::Rnr => format!("RNR{nr}{m}"),
        Ax25FrameType::Rej => format!("REJ{nr}{m}"),
        Ax25FrameType::Frmr => format!("FRMR{m}"),
        Ax25FrameType::Info => format!("I{nr}{ns}{m} {pid_txt}"),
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

    /// The first digipeater still to repeat, or the final destination.
    pub fn next_hop(&self) -> &str {
        self.via
            .iter()
            .enumerate()
            .find(|(index, _)| !self.repeated.get(*index).copied().unwrap_or(false))
            .map_or(self.dest.as_str(), |(_, call)| call.as_str())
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
            self.pid,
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

/// Indented monitor rows, with CRLF, CR, and LF treated as line breaks.
pub fn monitor_payload_lines(text: &str) -> Vec<String> {
    let text = text.trim_end_matches(['\r', '\n']);
    if text.is_empty() {
        return Vec::new();
    }
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    normalized
        .split('\n')
        .map(|line| with_info_indent(&escape_monitor_text(line)))
        .collect()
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
/// frame structure and is not drawn. CR/LF in the information field separate
/// indented rows; other non-printables are shown as hex.
pub fn monitor_display_lines_from_bytes(raw: &[u8], extended: bool) -> Vec<String> {
    monitor_display_lines(raw, extended, false)
}

/// As above, retaining complete SGR sequences and information-field line breaks
/// in one string so the monitor renderer can retain colour across rows.
pub fn monitor_display_lines_sgr(raw: &[u8], extended: bool) -> Vec<String> {
    monitor_display_lines(raw, extended, true)
}

fn monitor_display_lines(raw: &[u8], extended: bool, sgr: bool) -> Vec<String> {
    let raw = trim_trailing_crlf(raw);
    if raw.is_empty() {
        return Vec::new();
    }
    if !starts_with_fm(raw) {
        return info_rows(raw, extended, sgr);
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
    lines.extend(info_rows(trim_trailing_crlf(&raw[i..]), extended, sgr));
    lines
}

/// Info field of a KISS frame, before the three-space indent.
///
/// ASCII stays ASCII. A complete UTF-8 character is shown as itself, with
/// the äöü button on or off. A lone high byte uses the CP437 picture, and
/// umlaut-on remaps the seven Latin-1 äöü bytes like the channel pads.
/// CR and LF become line breaks; other C0 controls and DEL become `<0xNN>`.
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

fn info_rows(raw: &[u8], extended: bool, sgr: bool) -> Vec<String> {
    let mut out = String::new();
    append_monitor_bytes(&mut out, raw, extended, sgr);
    if out.is_empty() {
        Vec::new()
    } else if sgr {
        vec![with_info_indent(&out)]
    } else {
        monitor_payload_lines(&out)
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
        if b == b'\r' || b == b'\n' {
            out.push('\n');
            i += 1;
            if b == b'\r' && raw.get(i) == Some(&b'\n') {
                i += 1;
            }
            continue;
        }
        // Other C0 + DEL — never a console text glyph on the monitor.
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

/// Strict `CALL` / `CALL-n` → `(BASE, ssid)`. Rejects empty, len>6, SSID>15.
/// `CALL-0` becomes `(CALL, 0)`. Same rules as [`crate::config::normalize_mycall`]
/// plus the `-0` strip used by session `canonical_call`.
pub fn parse_call_ssid(call: &str) -> Result<(String, u8), String> {
    let call = crate::config::normalize_mycall(call)?;
    let call = call.strip_suffix("-0").unwrap_or(&call);
    match call.split_once('-') {
        Some((base, ssid)) => {
            let ssid: u8 = ssid
                .parse()
                .map_err(|_| format!("invalid SSID in '{call}'"))?;
            Ok((base.to_string(), ssid))
        }
        None => Ok((call.to_string(), 0)),
    }
}

fn address(call: &str) -> Result<Address, String> {
    let (base, ssid) = parse_call_ssid(call)?;
    Address::from_parts(base, ssid).map_err(|e| e.to_string())
}

fn encode(frame: LibFrame) -> Vec<u8> {
    frame.to_bytes()
}

fn command_frame(dest: &str, src: &str, via: &[&str], content: FrameContent) -> Vec<u8> {
    command_frame_hops(
        dest,
        src,
        &via.iter().map(|hop| (*hop, false)).collect::<Vec<_>>(),
        true,
        content,
    )
}

fn response_frame(dest: &str, src: &str, via: &[&str], content: FrameContent) -> Vec<u8> {
    command_frame_hops(
        dest,
        src,
        &via.iter().map(|hop| (*hop, false)).collect::<Vec<_>>(),
        false,
        content,
    )
}

fn command_frame_hops(
    dest: &str,
    src: &str,
    via: &[(&str, bool)],
    command: bool,
    content: FrameContent,
) -> Vec<u8> {
    let Ok(source) = address(src) else {
        return Vec::new();
    };
    let Ok(destination) = address(dest) else {
        return Vec::new();
    };
    let mut route = Vec::with_capacity(via.len());
    for (call, repeated) in via {
        let Ok(repeater) = address(call) else {
            return Vec::new();
        };
        route.push(RouteEntry {
            repeater,
            has_repeated: *repeated,
        });
    }
    encode(LibFrame {
        source,
        destination,
        route,
        command_or_response: Some(if command {
            CommandResponse::Command
        } else {
            CommandResponse::Response
        }),
        content,
    })
}

fn path_tokens<'a>(raw: &'a str, skip: &[&str]) -> Vec<&'a str> {
    raw.split(|c: char| c.is_whitespace() || c == ',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .filter(|s| !skip.iter().any(|word| s.eq_ignore_ascii_case(word)))
        .collect()
}

/// Unproto path used by the monitor and the beacon.
///
/// `CQ`, `ALL DB0FN`, `APMI03 WIDE1-1 WIDE2-2`, or `APMI03 via WIDE1-1,WIDE2-2`.
/// The first call is the destination. The rest are digipeaters. Words `to` and
/// `via` are skipped. An empty path is `CQ`.
pub fn parse_unproto(raw: &str) -> (String, Vec<String>) {
    let tokens: Vec<String> = path_tokens(raw, &["to", "via"])
        .into_iter()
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

/// SABM that has already passed every digipeater (all H bits set).
///
/// Use this for endpoint tests: AX.25 only delivers to the destination after
/// the path is complete.
pub fn build_sabm_via_complete(dest: &str, src: &str, via: &[&str]) -> Vec<u8> {
    command_frame_hops(
        dest,
        src,
        &via.iter().map(|hop| (*hop, true)).collect::<Vec<_>>(),
        true,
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
    path_tokens(raw, &["via", "v"])
        .into_iter()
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
pub fn digipeat_beacon(payload: &[u8], mycall: &str) -> Option<Vec<u8>> {
    let frame = parse_frame(payload)?;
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
    // A WIDE frame is repeated by the WIDE relay, which counts the hop down
    // and inserts our call. The transparent digipeater leaves those frames alone.
    if has_wide_hop(&frame) {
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
    let encoded = build_ui_hops(&frame.dest, &frame.src, &hops, &frame.info);
    let end = (2 + frame.via.len()) * AX25_CALL_BYTES;
    let hop = encoded.get(end..end + AX25_CALL_BYTES)?;
    let mut raw = Vec::with_capacity(payload.len() + AX25_CALL_BYTES);
    raw.extend_from_slice(payload.get(..end)?);
    *raw.last_mut()? &= !1;
    raw.extend_from_slice(hop);
    raw.extend_from_slice(payload.get(end..)?);
    Some(raw)
}

fn station_base(call: &str) -> String {
    crate::cipher::base_call(call.trim().trim_end_matches('*'))
}

fn same_station(a: &str, b: &str) -> bool {
    let a = station_base(a);
    let b = station_base(b);
    !a.is_empty() && a == b
}

fn build_ui_hops(dest: &str, src: &str, via: &[(&str, bool)], info: &[u8]) -> Vec<u8> {
    let Ok(source) = address(src) else {
        return Vec::new();
    };
    let Ok(destination) = address(dest) else {
        return Vec::new();
    };
    let mut route = Vec::with_capacity(via.len());
    for (call, repeated) in via {
        let Ok(repeater) = address(call) else {
            return Vec::new();
        };
        route.push(RouteEntry {
            repeater,
            has_repeated: *repeated,
        });
    }
    encode(LibFrame {
        source,
        destination,
        route,
        command_or_response: Some(CommandResponse::Command),
        content: FrameContent::UnnumberedInformation(UnnumberedInformation {
            pid: ProtocolIdentifier::None,
            info: info.to_vec(),
            poll_or_final: false,
        }),
    })
}

/// True for `WIDE1` … `WIDE8`, with or without a hop count. The H-bit star is ignored.
pub fn wide_call(call: &str) -> bool {
    wide_name(call).is_some()
}

/// `WIDEx` hop request, `1..=8`. The H-bit star is ignored.
fn wide_name(call: &str) -> Option<u8> {
    let call = call.trim().trim_end_matches('*');
    let base = call.split('-').next().unwrap_or(call).to_ascii_uppercase();
    let n = base.strip_prefix("WIDE")?.parse::<u8>().ok()?;
    (1..=8).contains(&n).then_some(n)
}

/// True when the path contains a `WIDEx` hop, repeated or not.
/// Those frames follow the WIDE rules. The transparent digipeater repeats the others.
pub fn has_wide_hop(frame: &Ax25Frame) -> bool {
    frame.via.iter().any(|hop| wide_call(hop))
}

/// True while a `WIDEx` hop has not repeated yet.
pub fn pending_wide_hop(frame: &Ax25Frame) -> bool {
    frame
        .via
        .iter()
        .enumerate()
        .any(|(i, hop)| !frame.repeated.get(i).copied().unwrap_or(false) && wide_call(hop))
}

/// `WIDEx-y`: `x` is the hops requested, `y` is the hops still left.
/// The H-bit star is ignored. Other aliases are `None`.
pub fn wide_alias(call: &str) -> Option<(u8, u8)> {
    let call = call.trim().trim_end_matches('*');
    let (base, ssid) = call.split_once('-')?;
    let n = wide_name(base)?;
    let ssid = ssid.parse::<u8>().ok()?;
    Some((n, ssid))
}

/// Repeat a UI frame whose next hop is `WIDEx-y`.
///
/// `x` stays, `y` comes down by one, and our call is inserted in front,
/// with the H bit set. `WIDE2-2` becomes `MYCALL*,WIDE2-1`. `WIDE2-1`
/// becomes `MYCALL*,WIDE2*`. The same count-down applies through `WIDE8-8`.
/// Any `WIDEn-x` with hops left is repeated, including a request wider
/// than our own send path. `y` of 0, and a hop that has already repeated,
/// are left alone. If the path already has eight addresses, the last
/// remaining hop replaces that WIDE alias with our call. `max_hops == 0`
/// turns the relay off. `None` when this frame is not ours to repeat.
pub fn digipeat_wide(frame: &Ax25Frame, mycall: &str, max_hops: u8) -> Option<Vec<u8>> {
    if frame.kind != Ax25FrameType::Ui || max_hops == 0 {
        return None;
    }
    let mycall = mycall.trim();
    if station_base(mycall).is_empty() {
        return None;
    }
    if same_station(&frame.src, mycall) || frame.via.iter().any(|hop| same_station(hop, mycall)) {
        return None;
    }
    let idx = frame
        .via
        .iter()
        .enumerate()
        .find(|(i, _)| !frame.repeated.get(*i).copied().unwrap_or(false))
        .map(|(i, _)| i)?;
    let (n, ssid) = wide_alias(&frame.via[idx])?;
    if ssid == 0 || ssid > n || n > 8 {
        return None;
    }
    let next = ssid - 1;
    let mut hops: Vec<(String, bool)> = frame
        .via
        .iter()
        .enumerate()
        .map(|(i, call)| {
            (
                call.trim_end_matches('*').to_string(),
                frame.repeated.get(i).copied().unwrap_or(false),
            )
        })
        .collect();
    if frame.via.len() + 1 > AX25_VIA_CAP {
        // The path is already full. The last remaining hop can still be
        // taken by replacing that WIDE alias with our call.
        if next != 0 {
            return None;
        }
        hops[idx] = (mycall.to_string(), true);
    } else {
        let counted = format!("WIDE{n}-{next}");
        hops[idx] = (counted, next == 0);
        hops.insert(idx, (mycall.to_string(), true));
    }
    let hop_refs: Vec<(&str, bool)> = hops
        .iter()
        .map(|(call, done)| (call.as_str(), *done))
        .collect();
    let raw = build_ui_hops(&frame.dest, &frame.src, &hop_refs, &frame.info);
    if raw.is_empty() {
        None
    } else {
        Some(raw)
    }
}

/// If our call is the next digipeater that has not repeated, set that H bit
/// and return the frame to retransmit. Source, destination, and order stay.
/// `None` when it is not our turn.
pub fn repeat_if_ours(payload: &[u8], ours: &[String]) -> Option<Vec<u8>> {
    let mut frame = decode_frame(payload)?;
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

/// UA that has already passed every digipeater (all H bits set).
pub fn build_ua_via_complete(dest: &str, src: &str, final_: bool, via: &[&str]) -> Vec<u8> {
    command_frame_hops(
        dest,
        src,
        &via.iter().map(|hop| (*hop, true)).collect::<Vec<_>>(),
        false,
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
    build_i_via_pid(dest, src, ns, nr, poll, info, via, PID_NO_L3)
}

/// Connected-mode **I** frame with an explicit PID.
pub fn build_i_via_pid(
    dest: &str,
    src: &str,
    ns: u8,
    nr: u8,
    poll: bool,
    info: &[u8],
    via: &[&str],
    pid: u8,
) -> Vec<u8> {
    command_frame(
        dest,
        src,
        via,
        FrameContent::Information(Information {
            pid: protocol_id(pid),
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

/// RNR — local receive busy. Same command/response rules as RR.
pub fn build_rnr(dest: &str, src: &str, nr: u8, poll_or_final: bool, as_command: bool) -> Vec<u8> {
    build_rnr_via(dest, src, nr, poll_or_final, as_command, &[])
}

/// RNR through the same digipeater path as the link.
pub fn build_rnr_via(
    dest: &str,
    src: &str,
    nr: u8,
    poll_or_final: bool,
    as_command: bool,
    via: &[&str],
) -> Vec<u8> {
    let content = FrameContent::ReceiveNotReady(ReceiveNotReady {
        receive_sequence: nr & 7,
        poll_or_final,
    });
    if as_command {
        command_frame(dest, src, via, content)
    } else {
        response_frame(dest, src, via, content)
    }
}

/// FRMR response — peer sent an illegal / unexpected control field.
///
/// Flag bits match the AX.25 names: `w` invalid control, `x` U/S with info,
/// `y` info too long, `z` invalid N(R).
pub fn build_frmr(
    dest: &str,
    src: &str,
    final_: bool,
    rejected_control: u8,
    w: bool,
    x: bool,
    y: bool,
    z: bool,
    vr: u8,
    vs: u8,
    rejected_was_command: bool,
) -> Vec<u8> {
    build_frmr_via(
        dest,
        src,
        final_,
        rejected_control,
        w,
        x,
        y,
        z,
        vr,
        vs,
        rejected_was_command,
        &[],
    )
}

/// FRMR through the digipeater path of the link.
pub fn build_frmr_via(
    dest: &str,
    src: &str,
    final_: bool,
    rejected_control: u8,
    w: bool,
    x: bool,
    y: bool,
    z: bool,
    vr: u8,
    vs: u8,
    rejected_was_command: bool,
    via: &[&str],
) -> Vec<u8> {
    response_frame(
        dest,
        src,
        via,
        FrameContent::FrameReject(FrameReject {
            final_bit: final_,
            rejected_control_field_raw: rejected_control,
            z,
            y,
            x,
            w,
            receive_sequence: vr & 7,
            send_sequence: vs & 7,
            command_response: if rejected_was_command {
                CommandResponse::Command
            } else {
                CommandResponse::Response
            },
        }),
    )
}

/// Control octet after the address field, if the frame is long enough.
pub fn control_byte(payload: &[u8]) -> Option<u8> {
    let end = payload.iter().position(|&b| b & 0x01 == 0x01)?;
    payload.get(end + 1).copied()
}

fn protocol_id(pid: u8) -> ProtocolIdentifier {
    match pid {
        0x01 => ProtocolIdentifier::X25Plp,
        0x06 => ProtocolIdentifier::CompressedTcpIp,
        0x07 => ProtocolIdentifier::UncompressedTcpIp,
        0x08 => ProtocolIdentifier::SegmentationFragment,
        0xC3 => ProtocolIdentifier::TexnetDatagram,
        0xC4 => ProtocolIdentifier::LinkQuality,
        0xCA => ProtocolIdentifier::Appletalk,
        0xCB => ProtocolIdentifier::AppletalkArp,
        0xCC => ProtocolIdentifier::ArpaIp,
        0xCD => ProtocolIdentifier::ArpaAddress,
        0xCE => ProtocolIdentifier::Flexnet,
        0xCF => ProtocolIdentifier::NetRom,
        0xF0 => ProtocolIdentifier::None,
        0xFF => ProtocolIdentifier::Escape,
        pid if pid & 0b0011_0000 == 0b0001_0000 || pid & 0b0011_0000 == 0b0010_0000 => {
            ProtocolIdentifier::Layer3Impl
        }
        pid => ProtocolIdentifier::Unknown(pid),
    }
}

fn pid_byte(pid: &ProtocolIdentifier) -> u8 {
    match *pid {
        ProtocolIdentifier::Layer3Impl => 0b0001_0000,
        ProtocolIdentifier::X25Plp => 0x01,
        ProtocolIdentifier::CompressedTcpIp => 0x06,
        ProtocolIdentifier::UncompressedTcpIp => 0x07,
        ProtocolIdentifier::SegmentationFragment => 0x08,
        ProtocolIdentifier::TexnetDatagram => 0xC3,
        ProtocolIdentifier::LinkQuality => 0xC4,
        ProtocolIdentifier::Appletalk => 0xCA,
        ProtocolIdentifier::AppletalkArp => 0xCB,
        ProtocolIdentifier::ArpaIp => 0xCC,
        ProtocolIdentifier::ArpaAddress => 0xCD,
        ProtocolIdentifier::Flexnet => 0xCE,
        ProtocolIdentifier::NetRom => 0xCF,
        ProtocolIdentifier::None => 0xF0,
        ProtocolIdentifier::Escape => 0xFF,
        ProtocolIdentifier::Unknown(pid) => pid,
    }
}

/// `(kind, ns, nr, poll, pid, info)`
fn classify(content: &FrameContent) -> (Ax25FrameType, u8, u8, bool, u8, Vec<u8>) {
    match content {
        FrameContent::UnnumberedInformation(ui) => (
            Ax25FrameType::Ui,
            0,
            0,
            ui.poll_or_final,
            pid_byte(&ui.pid),
            ui.info.clone(),
        ),
        FrameContent::SetAsynchronousBalancedMode(s) => {
            (Ax25FrameType::Sabm, 0, 0, s.poll, PID_NO_L3, Vec::new())
        }
        FrameContent::UnnumberedAcknowledge(ua) => {
            (Ax25FrameType::Ua, 0, 0, ua.final_bit, PID_NO_L3, Vec::new())
        }
        FrameContent::Disconnect(d) => (Ax25FrameType::Disc, 0, 0, d.poll, PID_NO_L3, Vec::new()),
        FrameContent::DisconnectedMode(dm) => {
            (Ax25FrameType::Dm, 0, 0, dm.final_bit, PID_NO_L3, Vec::new())
        }
        FrameContent::ReceiveReady(rr) => (
            Ax25FrameType::Rr,
            0,
            rr.receive_sequence,
            rr.poll_or_final,
            PID_NO_L3,
            Vec::new(),
        ),
        FrameContent::ReceiveNotReady(rnr) => (
            Ax25FrameType::Rnr,
            0,
            rnr.receive_sequence,
            rnr.poll_or_final,
            PID_NO_L3,
            Vec::new(),
        ),
        FrameContent::Reject(rej) => (
            Ax25FrameType::Rej,
            0,
            rej.receive_sequence,
            rej.poll_or_final,
            PID_NO_L3,
            Vec::new(),
        ),
        FrameContent::FrameReject(fr) => (
            Ax25FrameType::Frmr,
            0,
            0,
            fr.final_bit,
            PID_NO_L3,
            Vec::new(),
        ),
        FrameContent::Information(i) => (
            Ax25FrameType::Info,
            i.send_sequence,
            i.receive_sequence,
            i.poll,
            pid_byte(&i.pid),
            i.info.clone(),
        ),
        _ => (Ax25FrameType::Other, 0, 0, false, PID_NO_L3, Vec::new()),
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
    let f = decode_frame(payload)?;
    let (kind, ns, nr, poll, pid, info) = classify(&f.content);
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
        pid,
        control: control_byte(payload).unwrap_or(0),
        info,
    })
}

fn decode_frame(payload: &[u8]) -> Option<LibFrame> {
    let frame = LibFrame::from_bytes(payload).ok()?;
    if frame.route.len() > AX25_VIA_CAP
        || std::iter::once(&frame.destination)
            .chain(std::iter::once(&frame.source))
            .chain(frame.route.iter().map(|hop| &hop.repeater))
            .any(|address| crate::config::normalize_mycall(&address.to_string()).is_err())
    {
        return None;
    }
    Some(frame)
}

#[cfg(test)]
mod monitor_linebreak_tests {
    use super::*;

    #[test]
    fn monitor_linebreaks_keep_frame_bytes_and_escape_other_controls() {
        let payload = "first\r\nsecond\n\nthird\rfourth ë\x07\r\n".as_bytes();
        let raw = build_ui("APRS", "NL0MSK", &[], payload);
        let frame = parse_frame(&raw).expect("UI frame");
        assert_eq!(frame.info, payload);
        let body = bytes_to_monitor_body(&frame.info, false);
        assert_eq!(body, "first\nsecond\n\nthird\nfourth ë<0x07>");
        assert_eq!(
            monitor_payload_lines(&body),
            [
                "   first",
                "   second",
                "   ",
                "   third",
                "   fourth ë<0x07>"
            ]
        );
    }

    #[test]
    fn hostmode_monitor_linebreaks_keep_header_and_ansi() {
        let raw = b"fm CALL to APRS\r\n\x1b[31mfirst\r\nsecond\x07\r\n";
        assert_eq!(
            monitor_display_lines_from_bytes(raw, false),
            ["fm CALL to APRS", "   <0x1b>[31mfirst", "   second<0x07>"]
        );
        assert_eq!(
            monitor_display_lines_sgr(raw, false),
            ["fm CALL to APRS", "   \x1b[31mfirst\nsecond<0x07>"]
        );
    }
}

#[cfg(test)]
mod address_validation_tests {
    use super::*;

    #[test]
    fn malformed_addresses_are_not_parsed_or_repeated() {
        let mut frame = build_ui("APRS", "NL0MSK", &["WIDE1-1"], b"test");
        frame[7..13].fill(b' ' << 1);
        assert!(parse_frame(&frame).is_none());
        assert!(repeat_if_ours(&frame, &["WIDE1-1".into()]).is_none());
    }

    #[test]
    fn excessive_digipeater_paths_are_rejected() {
        let frame = build_ui("APRS", "NL0MSK", &["WIDE1-1"; 9], b"test");
        assert!(parse_frame(&frame).is_none());
        assert!(repeat_if_ours(&frame, &["WIDE1-1".into()]).is_none());
    }

    #[test]
    fn i_frame_pid_is_preserved_on_monitor_line() {
        let raw = build_i_via_pid("NL0MSK", "NL1AS", 0, 0, false, b"ip", &[], 0xCC);
        let frame = parse_frame(&raw).expect("I frame");
        assert_eq!(frame.kind, Ax25FrameType::Info);
        assert_eq!(frame.pid, 0xCC);
        assert!(frame.monitor_line().contains("pid CC"));
    }

    #[test]
    fn rnr_and_frmr_round_trip() {
        let rnr = build_rnr("NL0MSK", "NL1AS", 3, true, false);
        let parsed = parse_frame(&rnr).expect("RNR");
        assert_eq!(parsed.kind, Ax25FrameType::Rnr);
        assert_eq!(parsed.nr, 3);
        assert!(parsed.poll);
        assert!(!parsed.command);

        let frmr = build_frmr(
            "NL0MSK", "NL1AS", true, 0x41, false, false, true, false, 1, 2, true,
        );
        let parsed = parse_frame(&frmr).expect("FRMR");
        assert_eq!(parsed.kind, Ax25FrameType::Frmr);
        assert!(parsed.poll);
        assert!(!parsed.command);
    }

    #[test]
    fn wide_hop_counts_down_and_inserts_our_call() {
        let raw = build_ui("CQ", "DL1ABC", &["WIDE2-2"], b"hello");
        let frame = parse_frame(&raw).expect("UI");
        let out = digipeat_wide(&frame, "PA0XYZ", 2).expect("repeat");
        let heard = parse_frame(&out).expect("relayed");
        assert_eq!(heard.src, "DL1ABC");
        assert_eq!(heard.dest, "CQ");
        assert_eq!(heard.via, vec!["PA0XYZ", "WIDE2-1"]);
        assert_eq!(heard.repeated, vec![true, false]);
        assert_eq!(heard.info, b"hello");

        let last = digipeat_wide(&heard, "PB0AAA", 2).expect("last hop");
        let done = parse_frame(&last).expect("done");
        assert_eq!(done.via, vec!["PA0XYZ", "PB0AAA", "WIDE2"]);
        assert_eq!(done.repeated, vec![true, true, true]);
    }

    #[test]
    fn wide_hop_counts_the_requested_hops_down() {
        let raw = build_ui("CQ", "DL1ABC", &["WIDE2-2"], b"hello");
        let frame = parse_frame(&raw).expect("UI");
        assert!(digipeat_wide(&frame, "PA0XYZ", 0).is_none());
        assert!(digipeat_wide(&frame, "PA0XYZ", 1).is_some());
        assert!(digipeat_wide(&frame, "PA0XYZ", 2).is_some());
        assert!(digipeat_wide(&frame, "DL1ABC", 2).is_none());
        let out = digipeat_wide(&frame, "PA0XYZ", 2).expect("first hop");
        let heard = parse_frame(&out).expect("our call is now in the path");
        assert_eq!(heard.via, vec!["PA0XYZ", "WIDE2-1"]);
        assert!(digipeat_wide(&heard, "PA0XYZ", 2).is_none());
        let spent = build_ui("CQ", "DL1ABC", &["WIDE2-0"], b"hello");
        let spent = parse_frame(&spent).expect("UI");
        assert!(digipeat_wide(&spent, "PA0XYZ", 2).is_none());

        for n in 3..=8 {
            let start = format!("WIDE{n}-{n}");
            let raw = build_ui("CQ", "DL1ABC", &[start.as_str()], b"hello");
            let mut frame = parse_frame(&raw).expect("UI");
            // Our own send path can be shorter. A wider request is still counted down.
            assert!(digipeat_wide(&frame, "PA0XYZ", 1).is_some(), "{start}");
            for left in (1..=n).rev() {
                let relay = format!("N{left}CALL");
                let out = digipeat_wide(&frame, &relay, 1)
                    .unwrap_or_else(|| panic!("WIDE{n} with {left} left, via {:?}", frame.via));
                frame = parse_frame(&out).expect("relayed");
                if left == 1 && n == 8 {
                    // Seven earlier inserts already filled the eight via slots.
                    assert_eq!(frame.via.last().map(String::as_str), Some(relay.as_str()));
                    assert_eq!(frame.repeated.last(), Some(&true));
                } else if left == 1 {
                    assert_eq!(frame.via.last(), Some(&format!("WIDE{n}")));
                    assert_eq!(frame.repeated.last(), Some(&true));
                } else {
                    assert_eq!(frame.via.last(), Some(&format!("WIDE{n}-{}", left - 1)));
                    assert_eq!(frame.repeated.last(), Some(&false));
                }
                assert!(digipeat_wide(&frame, "PB0AAA", 1).is_none() || left > 1);
            }
            assert!(digipeat_wide(&frame, "PB0AAA", 1).is_none());
        }
    }

    #[test]
    fn transparent_digipeat_leaves_wide_frames_and_our_own_path() {
        let wide = build_ui("CQ", "DL1ABC", &["WIDE2-2"], b"hello");
        let frame = parse_frame(&wide).expect("UI");
        assert!(has_wide_hop(&frame));
        assert!(digipeat_beacon(&wide, "PA0XYZ").is_none());

        let plain = build_ui("CQ", "DL1ABC", &[], b"hello");
        let relayed = digipeat_beacon(&plain, "PA0XYZ").expect("no WIDE hop");
        let heard = parse_frame(&relayed).expect("relayed");
        assert_eq!(heard.via, vec!["PA0XYZ"]);
        assert_eq!(heard.repeated, vec![true]);
        assert!(digipeat_beacon(&relayed, "PA0XYZ").is_none());

        let named = build_ui("CQ", "DL1ABC", &["PA0XYZ"], b"hello");
        assert!(digipeat_beacon(&named, "PA0XYZ").is_none());

        let done = digipeat_wide(&frame, "PA0XYZ", 2).expect("count down");
        let heard_wide = parse_frame(&done).expect("our call is now in the path");
        assert!(digipeat_wide(&heard_wide, "PA0XYZ", 2).is_none());
        let again = digipeat_wide(&heard_wide, "PB0AAA", 2).expect("last hop");
        let finished = parse_frame(&again).expect("finished");
        assert!(has_wide_hop(&finished));
        assert!(!pending_wide_hop(&finished));
        assert!(digipeat_beacon(&again, "PD0CCC").is_none());
    }
}
