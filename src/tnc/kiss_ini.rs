//! KISSINIT-compatible `KISS.INI` loader (DG0FT format).
//!
//! Escapes (from `KISSINIT.doc`):
//! - `\nnn` decimal byte, `\e` ESC, `\k` KISS reset (`C0 FF C0`), `\d` 1s pause
//! - `^X` control character, `\\` literal `\`, trailing `\` suppresses CR

use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio::sync::mpsc;
use tracing::{debug, info, warn};

use super::serial::SerialLink;
use super::{shutdown_requested, TncError, TncEvent};

/// Sleep in short slices so a pending app shutdown aborts KISS.INI promptly.
fn pause(ms: u64) -> Result<(), TncError> {
    let deadline = std::time::Instant::now() + Duration::from_millis(ms);
    loop {
        if shutdown_requested() {
            return Err(TncError::Protocol("kiss init aborted (shutdown)".into()));
        }
        let now = std::time::Instant::now();
        if now >= deadline {
            return Ok(());
        }
        std::thread::sleep((deadline - now).min(Duration::from_millis(20)));
    }
}

/// One radio's command-mode script, the lines that used to be a `KISS.INI` section.
#[derive(Debug, Clone, Copy)]
pub struct KissPreset {
    pub name: &'static str,
    pub script: &'static str,
}

/// Kenwood TM-D710 open script. Used when a modem has no saved script and no file section.
pub const DEFAULT_OPEN: &str = r#"\k\d\d\d\d\
\013\
HB 1200
KISS ON
RESTART"#;

/// Leave KISS. The driver also sends the raw `C0 FF C0` exit if this fails.
pub const DEFAULT_CLOSE: &str = r#"\k\d\d\"#;

/// Starting scripts for the modem card. Each one is edited and saved on its own.
pub const PRESETS: &[KissPreset] = &[
    KissPreset {
        name: "TM-D710",
        script: DEFAULT_OPEN,
    },
    KissPreset {
        name: "AXLoRa",
        script: r#"KISS ON"#,
    },
    KissPreset {
        name: "TS2000",
        script: r#"\d\d\d\d\d
SOFTDCD ON
HBAUD 1200
TXDELAY 20
FRACK 8
KISS ON
RESTART"#,
    },
    KissPreset {
        name: "KAM",
        script: r#"PORT 1
INT KISS
RESET"#,
    },
    KissPreset {
        name: "MFJ",
        script: r#"KISS ON
RESTART"#,
    },
];

#[derive(Debug, Clone)]
enum Action {
    Byte(u8),
    DelayMs(u64),
}

/// Resolve `KISS.INI` from the configured path or `data/`.
pub fn resolve_kiss_ini(configured: &str) -> PathBuf {
    crate::paths::resolve_configured(configured)
}

/// Expand `%M` → `monitor_mode` (classic GP monitor flags, e.g. IUSC).
pub fn expand_placeholders(line: &str, monitor_mode: &str) -> String {
    let mode = if monitor_mode.is_empty() {
        "IUSC"
    } else {
        monitor_mode
    };
    line.replace("%M", mode).replace("%m", mode)
}

/// Load one `[section]` from a KISSINIT file and send it on `link`.
///
/// Emits Monitor-visible TX lines and any UART echo (proves ECHO ON / baud).
pub fn apply_section(
    link: &mut SerialLink,
    path: &Path,
    section: &str,
    char_delay_ms: u64,
    line_delay_ms: u64,
    exit_delay_ms: u64,
    monitor_mode: &str,
    events: Option<&mpsc::Sender<TncEvent>>,
    paclen: Option<u16>,
) -> Result<(), TncError> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| TncError::Protocol(format!("kiss ini {}: {e}", path.display())))?;
    let lines = extract_section(&text, section).ok_or_else(|| {
        TncError::Protocol(format!(
            "kiss ini {}: section [{section}] not found",
            path.display()
        ))
    })?;
    let lines = splice_paclen_command(&lines, paclen);

    info!(
        file = %path.display(),
        section,
        lines = lines.len(),
        "applying KISS.INI"
    );
    send_commands(
        link,
        &lines,
        char_delay_ms,
        line_delay_ms,
        exit_delay_ms,
        monitor_mode,
        events,
    )
}

/// Send a modem's own open or close script. Same escapes as a `KISS.INI` section.
pub fn apply_script(
    link: &mut SerialLink,
    script: &str,
    char_delay_ms: u64,
    line_delay_ms: u64,
    exit_delay_ms: u64,
    monitor_mode: &str,
    events: Option<&mpsc::Sender<TncEvent>>,
    paclen: Option<u16>,
) -> Result<(), TncError> {
    let lines = script_commands(script);
    let lines = splice_paclen_command(&lines, paclen);
    info!(lines = lines.len(), "applying KISS script");
    send_commands(
        link,
        &lines,
        char_delay_ms,
        line_delay_ms,
        exit_delay_ms,
        monitor_mode,
        events,
    )
}

fn send_commands(
    link: &mut SerialLink,
    lines: &[String],
    char_delay_ms: u64,
    line_delay_ms: u64,
    exit_delay_ms: u64,
    monitor_mode: &str,
    events: Option<&mpsc::Sender<TncEvent>>,
) -> Result<(), TncError> {
    for raw in lines {
        let raw = expand_placeholders(raw, monitor_mode);
        let _ = events.and_then(|e| {
            e.blocking_send(TncEvent::Status(format!("kiss TX › {raw}")))
                .ok()
        });
        let (actions, send_cr) = expand_line(&raw);
        for act in actions {
            match act {
                Action::Byte(b) => {
                    link.write_all(&[b])?;
                    if char_delay_ms > 0 {
                        pause(char_delay_ms)?;
                    }
                }
                Action::DelayMs(ms) => {
                    pause(ms)?;
                }
            }
        }
        if send_cr {
            link.write_all(&[b'\r'])?;
            if line_delay_ms > 0 {
                pause(line_delay_ms)?;
            }
        }
        // Collect echo / TNC reply after this line (ECHO ON should mirror text).
        let echo = read_available(link, 200);
        if !echo.is_empty() {
            let preview = String::from_utf8_lossy(&echo);
            let printable: String = preview
                .chars()
                .map(|c| {
                    if c == '\r' {
                        '↵'
                    } else if c == '\n' {
                        '↓'
                    } else if c.is_control() {
                        '.'
                    } else {
                        c
                    }
                })
                .collect();
            let _ = events.and_then(|e| {
                e.blocking_send(TncEvent::Status(format!("kiss RX ‹ {printable}")))
                    .ok()
            });
            let _ = events.and_then(|e| e.blocking_send(TncEvent::RawRx(echo)).ok());
        } else {
            let _ = events.and_then(|e| {
                e.blocking_send(TncEvent::Status(
                    "kiss RX ‹ (no echo — check baud / PACKET12 / ECHO)".into(),
                ))
                .ok()
            });
        }
        debug!(line = %raw, "kiss ini line sent");
    }

    if exit_delay_ms > 0 {
        info!(exit_delay_ms, "kiss ini settle");
        let _ = events.and_then(|e| {
            e.blocking_send(TncEvent::Status(format!(
                "kiss settle {exit_delay_ms} ms after RESTART…"
            )))
            .ok()
        });
        pause(exit_delay_ms)?;
    }
    Ok(())
}

fn read_available(link: &mut SerialLink, wait_ms: u64) -> Vec<u8> {
    let deadline = std::time::Instant::now() + Duration::from_millis(wait_ms);
    let mut out = Vec::new();
    let mut buf = [0u8; 128];
    while std::time::Instant::now() < deadline {
        match link.try_read(&mut buf) {
            Ok(0) => std::thread::sleep(Duration::from_millis(20)),
            Ok(n) => out.extend_from_slice(&buf[..n]),
            Err(_) => break,
        }
    }
    out
}

fn extract_section(text: &str, section: &str) -> Option<Vec<String>> {
    let want = section.trim().to_ascii_lowercase();
    let mut in_section = want.is_empty();
    let mut out = Vec::new();

    for line in text.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with('[') {
            if in_section && !want.is_empty() {
                break; // next section ends us
            }
            let name = trimmed
                .trim_start_matches('[')
                .split(']')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            in_section = want.is_empty() || name == want;
            continue;
        }
        if !in_section {
            continue;
        }
        // Full-line comment
        if trimmed.is_empty() || trimmed.starts_with(';') {
            continue;
        }
        // Strip inline `; comment`
        let code = match trimmed.find(';') {
            Some(i) => trimmed[..i].trim_end(),
            None => trimmed.trim_end(),
        };
        if !code.is_empty() {
            out.push(code.to_string());
        }
    }

    if out.is_empty() && !want.is_empty() {
        // Section missing or empty
        return None;
    }
    if out.is_empty() {
        warn!("kiss ini section empty");
    }
    Some(out)
}

/// Command lines from a saved modem script. Section headers, blanks, and `;` comments drop out.
/// `[DEFAULTS]` and the lines under it stay off the command-mode wire.
pub fn script_commands(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if is_section(trimmed, "defaults") {
            break;
        }
        if trimmed.is_empty() || trimmed.starts_with(';') || trimmed.starts_with('[') {
            continue;
        }
        let code = match trimmed.find(';') {
            Some(i) => trimmed[..i].trim_end(),
            None => trimmed,
        };
        if !code.is_empty() {
            out.push(code.to_string());
        }
    }
    out
}

fn section_script(text: &str, section: &str) -> Option<String> {
    let lines = extract_section(text, section)?;
    if lines.is_empty() {
        None
    } else {
        Some(lines.join("\n"))
    }
}

/// Saved script, otherwise the named section in `KISS.INI`, otherwise `fallback`.
pub fn resolve_script(stored: &str, path: &Path, section: &str, fallback: &str) -> String {
    let stored = stored.trim();
    if !stored.is_empty() {
        return stored.to_string();
    }
    if let Ok(text) = std::fs::read_to_string(path) {
        if let Some(script) = section_script(&text, section) {
            return script;
        }
    }
    fallback.to_string()
}

/// Command text of a modem KISS INI, without a leftover `[DEFAULTS]` block.
pub fn command_ini(text: &str) -> String {
    let mut out = Vec::new();
    for line in text.lines() {
        if is_section(line.trim(), "defaults") {
            break;
        }
        out.push(line);
    }
    out.join("\n").trim().to_string()
}

/// AXLoRa is opened with `KISS ON` and keeps the modem's own timing.
pub fn axlora_ini(text: &str) -> bool {
    command_fingerprint(text).eq_ignore_ascii_case("KISS ON")
}

/// Open script for one modem. A leftover `[DEFAULTS]` block is left out of the commands.
pub fn resolve_open_script(stored: &str, path: &Path, section: &str, fallback: &str) -> String {
    command_ini(&resolve_script(stored, path, section, fallback))
}

/// Copy this modem's open script, close script, DTR pulse, and Defaults switch onto the driver copy.
pub fn prepare_modem(cfg: &mut crate::config::TncConfig, modem: usize) {
    cfg.runtime_kiss_modem = modem;
    let path = resolve_kiss_ini(&cfg.kiss_ini);
    cfg.kiss_open_script = resolve_open_script(
        cfg.kiss_ini_modem(modem),
        &path,
        &cfg.kiss_section,
        DEFAULT_OPEN,
    );
    cfg.kiss_close_script = resolve_script(
        cfg.kiss_close_modem(modem),
        &path,
        &cfg.kiss_close_section,
        DEFAULT_CLOSE,
    );
    cfg.kiss_dtr_pulse = cfg.kiss_dtr_for(modem);
    cfg.kiss_send_defaults = cfg.kiss_defaults_for(modem, axlora_ini(&cfg.kiss_open_script));
}

/// Read the saved KISS modem settings again, then prepare this driver's slot.
///
/// The 12-hour serial refresh and a reconnect use this so Defaults ON/OFF is
/// the switch stored for that modem, including a change saved after the radio opened.
pub fn reload_modem(cfg: &mut crate::config::TncConfig) {
    let slot = cfg.runtime_kiss_modem;
    if let Some(path) = config_toml_path() {
        match crate::config::Config::from_toml_file(&path) {
            Ok(fresh) => copy_kiss_modem_settings(cfg, &fresh.tnc),
            Err(err) => warn!(
                file = %path.display(),
                "kiss modem settings not reloaded: {err}"
            ),
        }
    }
    prepare_modem(cfg, slot);
}

fn config_toml_path() -> Option<PathBuf> {
    for name in ["Config.toml", "config.toml"] {
        if let Some(path) = crate::paths::find_file(name) {
            return Some(path);
        }
    }
    None
}

fn copy_kiss_modem_settings(dst: &mut crate::config::TncConfig, src: &crate::config::TncConfig) {
    dst.kiss_ini = src.kiss_ini.clone();
    dst.kiss_section = src.kiss_section.clone();
    dst.kiss_close_section = src.kiss_close_section.clone();
    dst.kiss_char_delay_ms = src.kiss_char_delay_ms;
    dst.kiss_line_delay_ms = src.kiss_line_delay_ms;
    dst.kiss_exit_delay_ms = src.kiss_exit_delay_ms;
    dst.kiss_dtr_pulse = src.kiss_dtr_pulse;
    dst.kiss_ini_modem_0 = src.kiss_ini_modem_0.clone();
    dst.kiss_ini_modem_1 = src.kiss_ini_modem_1.clone();
    dst.kiss_ini_modem_2 = src.kiss_ini_modem_2.clone();
    dst.kiss_close_modem_0 = src.kiss_close_modem_0.clone();
    dst.kiss_close_modem_1 = src.kiss_close_modem_1.clone();
    dst.kiss_close_modem_2 = src.kiss_close_modem_2.clone();
    dst.kiss_dtr_pulse_modem_0 = src.kiss_dtr_pulse_modem_0;
    dst.kiss_dtr_pulse_modem_1 = src.kiss_dtr_pulse_modem_1;
    dst.kiss_dtr_pulse_modem_2 = src.kiss_dtr_pulse_modem_2;
    dst.kiss_defaults_modem_0 = src.kiss_defaults_modem_0;
    dst.kiss_defaults_modem_1 = src.kiss_defaults_modem_1;
    dst.kiss_defaults_modem_2 = src.kiss_defaults_modem_2;
}

/// One row of `KISS.INI` `[params]`: Esc letter, TAPR command, current arg.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KissParam {
    pub letter: char,
    pub cmd: u8,
    pub value: u8,
    pub name: String,
}

impl KissParam {
    /// Legacy T/P/W mapping when `[params]` is absent. `None` for other cmds.
    pub fn known(cmd: u8, value: u8) -> Option<Self> {
        let (letter, name) = match cmd {
            1 => ('T', "TXDELAY"),
            2 => ('P', "PERSIST"),
            3 => ('W', "SLOTTIME"),
            4 => ('Y', "TXTAIL"),
            5 => ('D', "FULLDUP"),
            _ => return None,
        };
        Some(Self {
            letter,
            cmd,
            value,
            name: name.to_string(),
        })
    }
}

/// TAPR name for a command nibble. Unknown cmds stay `PARAM`.
pub fn cmd_label(cmd: u8) -> &'static str {
    match cmd {
        1 => "TXDELAY",
        2 => "PERSIST",
        3 => "SLOTTIME",
        4 => "TXTAIL",
        5 => "FULLDUP",
        _ => "PARAM",
    }
}

/// `Letter <value>` lines so the timing banner can fill T / P / W.
pub fn open_lines(params: &[KissParam]) -> Vec<String> {
    params
        .iter()
        .map(|p| format!("{} {}", p.letter, p.value))
        .collect()
}

/// What an Esc TNC line means for KISS `[params]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EscKiss {
    /// Not a single letter, or not a letter plus a number (`M IUSC`, `C CQ`).
    Ignore,
    /// A number was there, and it does not fit in the KISS arg byte (or PACLEN).
    BadValue,
    /// `W` with no number — show the stored value. KISS cannot read it back.
    Show(char),
    /// `W 30` / `W30` — send that arg and store it.
    Set { letter: char, value: u8 },
    /// `PACLEN` with no number — show the stored info size.
    ShowPaclen,
    /// `PACLEN 128`. `0` means 256 bytes. `256` is stored as 256 and sent as `PACLEN 0`.
    SetPaclen(u16),
}

/// Parse an Esc TNC line into a `[params]` letter and optional new value.
pub fn parse_esc(line: &str) -> EscKiss {
    let line = line.trim();
    let mut words = line.split_whitespace();
    if words
        .next()
        .is_some_and(|w| w.eq_ignore_ascii_case("PACLEN"))
    {
        return match words.next() {
            None => EscKiss::ShowPaclen,
            Some(arg) if words.next().is_none() => match arg.parse::<u16>() {
                Ok(n) if n <= 256 => EscKiss::SetPaclen(n),
                _ => EscKiss::BadValue,
            },
            Some(_) => EscKiss::Ignore,
        };
    }
    let mut chars = line.chars();
    let Some(first) = chars.next() else {
        return EscKiss::Ignore;
    };
    if !first.is_ascii_alphabetic() {
        return EscKiss::Ignore;
    }
    let letter = first.to_ascii_uppercase();
    let rest = chars.as_str().trim();
    if rest.is_empty() {
        return EscKiss::Show(letter);
    }
    if !rest.bytes().all(|b| b.is_ascii_digit()) {
        return EscKiss::Ignore;
    }
    match rest.parse::<u16>() {
        Ok(n) if n <= 255 => EscKiss::Set {
            letter,
            value: n as u8,
        },
        _ => EscKiss::BadValue,
    }
}

/// `[params]` from `text`. `None` when the section header is absent.
pub fn parse_params_section(text: &str) -> Option<Vec<KissParam>> {
    parse_param_block(text, "params")
}

fn parse_param_block(text: &str, section: &str) -> Option<Vec<KissParam>> {
    let mut in_section = false;
    let mut found = false;
    let mut out = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            if in_section {
                break;
            }
            in_section = is_section(trimmed, section);
            if in_section {
                found = true;
            }
            continue;
        }
        if !in_section || trimmed.is_empty() || trimmed.starts_with(';') {
            continue;
        }
        let code = match trimmed.find(';') {
            Some(i) => trimmed[..i].trim(),
            None => trimmed,
        };
        if paclen_on_line(code).is_some() {
            continue;
        }
        if let Some(param) = parse_param_line(code) {
            out.push(param);
        } else if !code.is_empty() {
            warn!(line = code, section, "kiss parameter line ignored");
        }
    }
    if found {
        Some(out)
    } else {
        None
    }
}

fn is_section(line: &str, section: &str) -> bool {
    let trimmed = line.trim();
    if !trimmed.starts_with('[') {
        return false;
    }
    let name = trimmed
        .trim_start_matches('[')
        .split(']')
        .next()
        .unwrap_or("")
        .trim();
    name.eq_ignore_ascii_case(section)
}

fn command_fingerprint(text: &str) -> String {
    script_commands(text).join("\n")
}

fn parse_param_line(line: &str) -> Option<KissParam> {
    let mut parts = line.split_whitespace();
    let letter_tok = parts.next()?;
    let mut letters = letter_tok.chars();
    let letter = letters.next()?;
    if letters.next().is_some() || !letter.is_ascii_alphabetic() {
        return None;
    }
    let cmd: u8 = parts.next()?.parse().ok()?;
    if !(1..=5).contains(&cmd) {
        return None;
    }
    let value: u8 = parts.next()?.parse().ok()?;
    let name = parts.next().filter(|s| !s.is_empty()).map(str::to_string);
    Some(KissParam {
        letter: letter.to_ascii_uppercase(),
        cmd,
        value,
        name: name.unwrap_or_else(|| cmd_label(cmd).to_string()),
    })
}

/// Info-field size in bytes. A TNC `PACLEN 0` means 256.
pub fn payload_len(paclen: u16) -> u32 {
    if paclen == 0 {
        256
    } else {
        u32::from(paclen.min(256))
    }
}

/// Argument for the command-mode line. 256 bytes is `PACLEN 0` on TNC2 / Kenwood.
pub fn paclen_command_arg(paclen: u16) -> u16 {
    if paclen == 0 || paclen >= 256 {
        0
    } else {
        paclen
    }
}

fn paclen_on_line(line: &str) -> Option<u16> {
    let mut parts = line.split_whitespace();
    let key = parts.next()?;
    if !key.eq_ignore_ascii_case("PACLEN") {
        return None;
    }
    let n: u16 = parts.next()?.parse().ok()?;
    if n > 256 || parts.next().is_some() {
        return None;
    }
    Some(n)
}

/// `PACLEN` from `[params]`. `None` when the section or the line is missing.
pub fn paclen_in_params(text: &str) -> Option<u16> {
    let mut in_section = false;
    let mut found = false;
    let mut value = None;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            if in_section {
                break;
            }
            let name = trimmed
                .trim_start_matches('[')
                .split(']')
                .next()
                .unwrap_or("")
                .trim();
            in_section = name.eq_ignore_ascii_case("params");
            if in_section {
                found = true;
            }
            continue;
        }
        if !in_section || trimmed.is_empty() || trimmed.starts_with(';') {
            continue;
        }
        let code = match trimmed.find(';') {
            Some(i) => trimmed[..i].trim(),
            None => trimmed,
        };
        if let Some(n) = paclen_on_line(code) {
            value = Some(n);
        }
    }
    if found {
        value
    } else {
        None
    }
}

pub fn load_paclen(path: &Path) -> Option<u16> {
    let text = std::fs::read_to_string(path).ok()?;
    paclen_in_params(&text)
}

/// Software AX.25 backends use PACLEN for `[buffers] packet_payload`.
pub fn apply_configured_paclen(cfg: &mut crate::config::Config) {
    if !cfg.tnc.protocol_kind().uses_software_ax25() {
        return;
    }
    let path = resolve_kiss_ini(&cfg.tnc.kiss_ini);
    if let Some(n) = load_paclen(&path) {
        cfg.buffers.packet_payload = payload_len(n);
    }
}

/// Put `PACLEN n` in a command-mode script, just before `KISS ON`.
/// An existing `PACLEN` line is replaced. `None` leaves the script alone.
pub fn splice_paclen_command(lines: &[String], paclen: Option<u16>) -> Vec<String> {
    let Some(n) = paclen else {
        return lines.to_vec();
    };
    let cmd = format!("PACLEN {}", paclen_command_arg(n));
    let mut out = Vec::with_capacity(lines.len() + 1);
    let mut wrote = false;
    for line in lines {
        let key = line.split_whitespace().next().unwrap_or("");
        if key.eq_ignore_ascii_case("PACLEN") {
            if !wrote {
                out.push(cmd.clone());
                wrote = true;
            }
            continue;
        }
        if !wrote && key.eq_ignore_ascii_case("KISS") {
            out.push(cmd.clone());
            wrote = true;
        }
        out.push(line.clone());
    }
    if !wrote {
        out.push(cmd);
    }
    out
}

pub fn store_paclen(path: &Path, value: u16) -> Result<(), String> {
    let text =
        std::fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    let updated = rewrite_paclen(&text, value)?;
    std::fs::write(path, updated).map_err(|e| format!("write {}: {e}", path.display()))
}

pub fn rewrite_paclen(text: &str, value: u16) -> Result<String, String> {
    if value > 256 {
        return Err("PACLEN is a number from 0 to 256".into());
    }
    let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let ends_nl = text.ends_with('\n');
    let mut in_section = false;
    let mut found_section = false;
    let mut replaced = false;
    let mut out: Vec<String> = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            if in_section && !replaced {
                out.push(format!("PACLEN {value}"));
                replaced = true;
            }
            if in_section {
                in_section = false;
            } else {
                let name = trimmed
                    .trim_start_matches('[')
                    .split(']')
                    .next()
                    .unwrap_or("")
                    .trim();
                in_section = name.eq_ignore_ascii_case("params");
                if in_section {
                    found_section = true;
                }
            }
            out.push(line.to_string());
            continue;
        }
        let code = match trimmed.find(';') {
            Some(i) => trimmed[..i].trim(),
            None => trimmed,
        };
        if in_section && !replaced && paclen_on_line(code).is_some() {
            if let Some(rewritten) = replace_second_token(line, &value.to_string()) {
                out.push(rewritten);
                replaced = true;
                continue;
            }
        }
        out.push(line.to_string());
    }
    if in_section && !replaced {
        out.push(format!("PACLEN {value}"));
        replaced = true;
    }
    if !found_section {
        return Err("KISS.INI has no [params] section".into());
    }
    if !replaced {
        return Err("KISS.INI [params] has no PACLEN".into());
    }
    let mut joined = out.join(newline);
    if ends_nl && !joined.ends_with('\n') {
        joined.push_str(newline);
    }
    Ok(joined)
}

fn replace_second_token(line: &str, new: &str) -> Option<String> {
    let comment_at = line.find(';');
    let code_end = comment_at.unwrap_or(line.len());
    let code = &line[..code_end];
    let bytes = code.as_bytes();
    let mut idx = 0;
    let mut token = 0;
    while idx < bytes.len() {
        while idx < bytes.len() && bytes[idx].is_ascii_whitespace() {
            idx += 1;
        }
        if idx >= bytes.len() {
            break;
        }
        let start = idx;
        while idx < bytes.len() && !bytes[idx].is_ascii_whitespace() {
            idx += 1;
        }
        if token == 1 {
            let mut updated = String::new();
            updated.push_str(&line[..start]);
            updated.push_str(new);
            updated.push_str(&line[idx..]);
            return Some(updated);
        }
        token += 1;
    }
    None
}

/// Load `[params]`. `None` if the file or the section is missing.
pub fn load_params(path: &Path) -> Option<Vec<KissParam>> {
    let text = std::fs::read_to_string(path).ok()?;
    parse_params_section(&text)
}

/// Replace the stored arg for `letter` inside `[params]`. The rest of the
/// file, including comments, stays as it was.
pub fn store_param(path: &Path, letter: char, value: u8) -> Result<(), String> {
    let text =
        std::fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    let updated = rewrite_param_value(&text, letter, value)?;
    std::fs::write(path, updated).map_err(|e| format!("write {}: {e}", path.display()))
}

pub fn rewrite_param_value(text: &str, letter: char, value: u8) -> Result<String, String> {
    let letter = letter.to_ascii_uppercase();
    let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let ends_nl = text.ends_with('\n');
    let mut in_section = false;
    let mut found_section = false;
    let mut replaced = false;
    let mut out: Vec<String> = Vec::new();
    for line in text.lines() {
        if !replaced {
            let trimmed = line.trim();
            if trimmed.starts_with('[') {
                if in_section {
                    in_section = false;
                } else {
                    let name = trimmed
                        .trim_start_matches('[')
                        .split(']')
                        .next()
                        .unwrap_or("")
                        .trim();
                    in_section = name.eq_ignore_ascii_case("params");
                    if in_section {
                        found_section = true;
                    }
                }
            } else if in_section && !trimmed.is_empty() && !trimmed.starts_with(';') {
                if let Some(rewritten) = rewrite_param_line(line, letter, value) {
                    out.push(rewritten);
                    replaced = true;
                    continue;
                }
            }
        }
        out.push(line.to_string());
    }
    if !found_section {
        return Err("KISS.INI has no [params] section".into());
    }
    if !replaced {
        return Err(format!("KISS.INI [params] has no Esc {letter}"));
    }
    let mut joined = out.join(newline);
    if ends_nl && !joined.ends_with('\n') {
        joined.push_str(newline);
    }
    Ok(joined)
}

/// Replace the third field when the first field is `letter`. `None` if this
/// line is a different parameter.
fn rewrite_param_line(line: &str, letter: char, value: u8) -> Option<String> {
    let comment_at = line.find(';');
    let code_end = comment_at.unwrap_or(line.len());
    let code = &line[..code_end];
    let bytes = code.as_bytes();
    let mut idx = 0;
    let mut token = 0;
    let mut first: Option<String> = None;
    while idx < bytes.len() {
        while idx < bytes.len() && bytes[idx].is_ascii_whitespace() {
            idx += 1;
        }
        if idx >= bytes.len() {
            break;
        }
        let start = idx;
        while idx < bytes.len() && !bytes[idx].is_ascii_whitespace() {
            idx += 1;
        }
        if token == 0 {
            first = Some(code[start..idx].to_string());
        }
        if token == 2 {
            let got = first.as_deref()?.chars().next()?;
            if first.as_deref()?.chars().nth(1).is_some() || !got.eq_ignore_ascii_case(&letter) {
                return None;
            }
            let mut updated = String::new();
            updated.push_str(&line[..start]);
            updated.push_str(&value.to_string());
            updated.push_str(&line[idx..]);
            return Some(updated);
        }
        token += 1;
    }
    None
}

/// Expand one KISS.INI command line into paced actions + whether to append CR.
fn expand_line(line: &str) -> (Vec<Action>, bool) {
    let mut actions = Vec::new();
    let bytes: Vec<char> = line.chars().collect();
    let mut i = 0;
    let mut suppress_cr = false;

    while i < bytes.len() {
        match bytes[i] {
            '\\' => {
                i += 1;
                if i >= bytes.len() {
                    // Trailing `\` → no CR
                    suppress_cr = true;
                    break;
                }
                let c = bytes[i];
                match c.to_ascii_lowercase() {
                    'e' => actions.push(Action::Byte(0x1b)),
                    'k' => {
                        // KISS reset: FEND 0xFF FEND
                        actions.push(Action::Byte(0xc0));
                        actions.push(Action::Byte(0xff));
                        actions.push(Action::Byte(0xc0));
                    }
                    'd' => actions.push(Action::DelayMs(1000)),
                    '0'..='9' => {
                        let mut n = 0u16;
                        let mut digits = 0;
                        while i < bytes.len() && bytes[i].is_ascii_digit() && digits < 3 {
                            n = n * 10 + (bytes[i] as u8 - b'0') as u16;
                            i += 1;
                            digits += 1;
                        }
                        i -= 1; // loop will +1
                        actions.push(Action::Byte((n.min(255)) as u8));
                    }
                    other => actions.push(Action::Byte(other as u8)),
                }
                i += 1;
            }
            '^' => {
                i += 1;
                if i < bytes.len() {
                    let c = bytes[i].to_ascii_uppercase();
                    if c.is_ascii_uppercase() {
                        actions.push(Action::Byte((c as u8) & 0x1f));
                    }
                    i += 1;
                }
            }
            ch => {
                actions.push(Action::Byte(ch as u8));
                i += 1;
            }
        }
    }

    (actions, !suppress_cr)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn axlora_script_is_kiss_on_only() {
        assert!(axlora_ini("KISS ON\n"));
        assert!(!axlora_ini(DEFAULT_OPEN));
        assert_eq!(script_commands("KISS ON"), vec!["KISS ON".to_string()]);
    }

    #[test]
    fn prepare_modem_keeps_defaults_off_for_axlora() {
        let mut cfg = crate::config::TncConfig::default();
        cfg.kiss_ini = "data/KISS.INI".into();
        cfg.set_kiss_ini_modem(0, "KISS ON".into());
        cfg.set_kiss_defaults_modem(0, false);
        prepare_modem(&mut cfg, 0);
        assert!(!cfg.kiss_send_defaults);
        cfg.set_kiss_defaults_modem(0, true);
        prepare_modem(&mut cfg, 0);
        assert!(cfg.kiss_send_defaults);
    }

    #[test]
    fn leftover_defaults_block_stays_off_the_command_wire() {
        let script = "HB 1200\nKISS ON\nRESTART\n[DEFAULTS]\nT 1 40 TXDELAY\nW 3 20 SLOTTIME\n";
        assert_eq!(
            script_commands(script),
            vec![
                "HB 1200".to_string(),
                "KISS ON".to_string(),
                "RESTART".to_string()
            ]
        );
        assert_eq!(command_ini(script), "HB 1200\nKISS ON\nRESTART");
    }
}
