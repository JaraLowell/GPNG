//! TAPR KISS modem driver — `FEND` / `FESC` framing.
//!
//! **Serial** (`kiss_transport = "serial"`): Kenwood etc. — sends that modem's
//! open script (`kiss_ini_modem_N`), or `KISS.INI` when none is saved yet,
//! DTR pulse, and exit sequence. After 12 quiet hours the session layer asks
//! for a refresh: leave KISS, drop the COM handle, open it again, and rerun
//! the open script. That refresh reads the saved Defaults switch again and
//! sends `[params]` only when it is ON. TCP is left alone.
//!
//! **TCP** (`kiss_transport = "tcp"`): Soundmodem / Direwolf — raw KISS on a
//! socket; no radio command-mode init (peer is already in KISS).
//!
//! After bring-up, a modem whose Defaults switch is ON sends `KISS.INI`
//! `[params]` as TAPR command frames (`FEND | cmd | arg | FEND`). Esc `T` / `P` / `W`
//! updates that section and sends the one frame. Defaults OFF leaves TXDELAY,
//! PERSIST and SLOTTIME to the modem. The session layer uses configured Frack,
//! immediate acknowledgements, T3=300 s, and window=1.
//!
//! AX.25 state, retransmissions and channel counters belong to the session
//! layer. This driver only frames and transports packets on a radio port.

use std::time::Duration;

use tokio::sync::mpsc;
use tracing::{debug, info};

use crate::config::{SerialConfig, TncConfig};

use super::super::hostmode::HostCode;
use super::super::kiss_ini::{self, resolve_kiss_ini, KissParam};
use super::super::serial::SerialLink;
use super::super::tcp::TcpKissLink;
use super::super::wa8ded_ini;
use super::super::{TncCommand, TncError, TncEvent};

const FEND: u8 = 0xC0;
const FESC: u8 = 0xDB;
const TFEND: u8 = 0xDC;
const TFESC: u8 = 0xDD;

enum KissLink {
    Serial(SerialLink),
    Tcp(TcpKissLink),
    /// Holds no OS handle, so a new `open` can take the same COM name.
    Idle,
}

impl KissLink {
    fn open(serial: &SerialConfig, tnc_cfg: &TncConfig) -> Result<Self, TncError> {
        if tnc_cfg.kiss_use_tcp() {
            Ok(Self::Tcp(TcpKissLink::connect(
                &tnc_cfg.kiss_tcp_host,
                tnc_cfg.kiss_tcp_port,
            )?))
        } else {
            Ok(Self::Serial(SerialLink::open(serial)?))
        }
    }

    fn is_tcp(&self) -> bool {
        matches!(self, Self::Tcp(_))
    }

    fn watch(&mut self, events: mpsc::Sender<TncEvent>) {
        match self {
            Self::Serial(s) => s.watch(events),
            Self::Tcp(t) => t.watch(events),
            Self::Idle => {}
        }
    }

    fn label(&self) -> String {
        match self {
            Self::Serial(s) => format!("{} @ {}", s.port_name, s.baud),
            Self::Tcp(t) => t.addr.clone(),
            Self::Idle => "closed".into(),
        }
    }

    fn write_all(&mut self, buf: &[u8]) -> Result<(), TncError> {
        match self {
            Self::Serial(s) => s.write_all(buf),
            Self::Tcp(t) => t.write_all(buf),
            Self::Idle => Err(port_closed()),
        }
    }

    fn try_read(&mut self, buf: &mut [u8]) -> Result<usize, TncError> {
        match self {
            Self::Serial(s) => s.try_read(buf),
            Self::Tcp(t) => t.try_read(buf),
            Self::Idle => Err(port_closed()),
        }
    }

    fn flush_input(&mut self) {
        match self {
            Self::Serial(s) => s.flush_input(),
            Self::Tcp(t) => t.flush_input(),
            Self::Idle => {}
        }
    }

    fn write_terminal(&mut self, line: &str) -> Result<(), TncError> {
        match self {
            Self::Serial(s) => s.write_terminal(line),
            Self::Tcp(t) => {
                let mut buf = line.as_bytes().to_vec();
                if !buf.ends_with(&[b'\r']) {
                    buf.push(b'\r');
                }
                t.write_all(&buf)
            }
            Self::Idle => Err(port_closed()),
        }
    }

    fn leave_kiss_for_commands(&mut self, pulse_dtr: bool) {
        if let Self::Serial(s) = self {
            if pulse_dtr {
                s.pulse_dtr();
            }
            let _ = s.kiss_exit();
            std::thread::sleep(Duration::from_millis(1500));
            s.flush_input();
        }
    }

    fn prepare_close(&mut self) {
        if let Self::Serial(s) = self {
            s.prepare_close();
        }
    }

    fn kiss_exit(&mut self) -> Result<(), TncError> {
        match self {
            Self::Serial(s) => s.kiss_exit(),
            Self::Tcp(_) | Self::Idle => Ok(()),
        }
    }
}

fn port_closed() -> TncError {
    TncError::Protocol("serial port is closed".into())
}

enum Drive {
    Stay,
    Stop,
    /// The COM handle was replaced. Drop any half-read KISS bytes.
    Recycled,
    /// The operator turned the modem off. The COM port is already released.
    Parked,
}

pub fn run(
    serial: SerialConfig,
    mut tnc_cfg: TncConfig,
    events: mpsc::Sender<TncEvent>,
    mut commands: mpsc::Receiver<TncCommand>,
) -> Result<(), TncError> {
    let label = crate::tnc::modem_name(&serial, &tnc_cfg);
    let mut failures = 0u8;
    loop {
        match run_link(
            &serial,
            &mut tnc_cfg,
            &events,
            &mut commands,
            &label,
            &mut failures,
        ) {
            super::super::reconnect::Attempt::Stop => return Ok(()),
            super::super::reconnect::Attempt::Parked => {
                if !super::super::reconnect::wait_power_on(&mut commands) {
                    return Ok(());
                }
            }
            super::super::reconnect::Attempt::Again(err)
                if super::super::reconnect::wire_rejected(&err) =>
            {
                if !super::super::reconnect::hold_rejected(
                    &events,
                    &mut commands,
                    &label,
                    &err.to_string(),
                ) {
                    return Ok(());
                }
            }
            super::super::reconnect::Attempt::Again(err) => {
                if !super::super::reconnect::fail_link(
                    &events,
                    &mut commands,
                    &label,
                    &mut failures,
                    &err,
                ) {
                    return Ok(());
                }
            }
        }
    }
}

fn run_link(
    serial: &SerialConfig,
    tnc_cfg: &mut TncConfig,
    events: &mpsc::Sender<TncEvent>,
    commands: &mut mpsc::Receiver<TncCommand>,
    label: &str,
    failures: &mut u8,
) -> super::super::reconnect::Attempt {
    kiss_ini::reload_modem(tnc_cfg);
    let mut link = match KissLink::open(serial, tnc_cfg) {
        Ok(link) => link,
        Err(err) => return super::super::reconnect::Attempt::Again(err),
    };
    link.watch(events.clone());

    if !link.is_tcp() {
        // Soft-restart recovery: radio may still be in KISS from last run.
        link.leave_kiss_for_commands(tnc_cfg.kiss_dtr_pulse);
        if let Err(err) = run_kiss_init(&mut link, tnc_cfg) {
            let _ = events.blocking_send(TncEvent::Warning(format!("KISS.INI: {err}")));
        }
        link.flush_input();
    }
    // Modem is in KISS now (serial after INI, TCP already). Push [params] when Defaults is ON.
    let timing = load_kiss_params(tnc_cfg);
    if let Err(err) = apply_configured_params(&mut link, tnc_cfg, &timing, events) {
        return super::super::reconnect::Attempt::Again(err);
    }

    let detail = link.label();
    let status = if detail.eq_ignore_ascii_case(label) || detail.starts_with(label) {
        if link.is_tcp() {
            format!("TCP OPEN {detail} — KISS listen")
        } else {
            format!("serial OPEN {detail} — KISS listen")
        }
    } else if link.is_tcp() {
        format!("TCP OPEN {label} ({detail}) — KISS listen")
    } else {
        format!("serial OPEN {label} ({detail}) — KISS listen")
    };
    *failures = 0;
    let _ = events.blocking_send(TncEvent::Modem {
        index: 0,
        label: label.to_string(),
        phase: crate::tnc::LinkPhase::Open,
    });
    let _ = events.blocking_send(TncEvent::Status(status));
    publish_kiss_timing_banner(tnc_cfg, &timing, events);

    let mut rx_buf = [0u8; 512];
    let mut stream = Vec::<u8>::new();
    // TCP has no baud to be wrong. A quiet serial KISS modem sends nothing,
    // so the check starts only when bytes arrive that are not AX.25.
    let mut sense = Sense {
        proved: link.is_tcp(),
        binary: 0,
        text: 0,
    };

    loop {
        while let Ok(cmd) = commands.try_recv() {
            match accept_command(
                &mut link,
                serial,
                tnc_cfg,
                events,
                &mut stream,
                &mut sense,
                cmd,
            ) {
                Ok(Drive::Stop) => return super::super::reconnect::Attempt::Stop,
                Ok(Drive::Parked) => return super::super::reconnect::Attempt::Parked,
                Ok(_) => {}
                Err(err) => return super::super::reconnect::Attempt::Again(err),
            }
        }

        match commands.try_recv() {
            Err(mpsc::error::TryRecvError::Disconnected) => {
                leave_kiss_and_close(&mut link, tnc_cfg, events);
                return super::super::reconnect::Attempt::Stop;
            }
            Ok(cmd) => match accept_command(
                &mut link,
                serial,
                tnc_cfg,
                events,
                &mut stream,
                &mut sense,
                cmd,
            ) {
                Ok(Drive::Stop) => return super::super::reconnect::Attempt::Stop,
                Ok(Drive::Parked) => return super::super::reconnect::Attempt::Parked,
                Ok(_) => {}
                Err(err) => return super::super::reconnect::Attempt::Again(err),
            },
            Err(mpsc::error::TryRecvError::Empty) => {}
        }

        match link.try_read(&mut rx_buf) {
            Ok(0) => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Ok(n) => {
                let chunk = &rx_buf[..n];
                stream.extend_from_slice(chunk);
                if let Some(fail) = drain_kiss_frames(&mut stream, events, &mut sense) {
                    let reason = match fail {
                        WireFail::Baud => format!("{label} wrong baud — serial closed"),
                        WireFail::NotKiss => {
                            format!("{label} is not a KISS modem — serial closed")
                        }
                        WireFail::FrameTooLong => {
                            format!("{label} KISS frame exceeds receive limit — link closed")
                        }
                    };
                    return super::super::reconnect::Attempt::Again(TncError::Protocol(reason));
                }
            }
            Err(err) => return super::super::reconnect::Attempt::Again(err),
        }
    }
}

fn leave_kiss_and_close(link: &mut KissLink, tnc_cfg: &TncConfig, events: &mpsc::Sender<TncEvent>) {
    if link.is_tcp() {
        link.flush_input();
        let _ = events.blocking_send(TncEvent::LinkDown("shutdown".into()));
        return;
    }
    release_serial(link, tnc_cfg);
    let _ = events.blocking_send(TncEvent::LinkDown("shutdown".into()));
}

/// This modem's close script, then drop DTR. Does not tell the UI the link died.
fn release_serial(link: &mut KissLink, tnc_cfg: &TncConfig) {
    let closed = if !tnc_cfg.kiss_close_script.trim().is_empty() {
        apply_close_script(link, tnc_cfg).is_ok()
    } else {
        let path = resolve_kiss_ini(&tnc_cfg.kiss_ini);
        let close_sec = if tnc_cfg.kiss_close_section.is_empty() {
            "close"
        } else {
            tnc_cfg.kiss_close_section.as_str()
        };
        path.exists() && apply_kiss_ini_serial(link, tnc_cfg, &path, close_sec).is_ok()
    };
    if !closed {
        let _ = link.kiss_exit();
    }
    std::thread::sleep(Duration::from_millis(800));
    link.prepare_close();
}

/// Close script, then drop the COM handle. The modem stays down until powered on.
fn park_kiss(
    link: &mut KissLink,
    serial: &SerialConfig,
    tnc_cfg: &TncConfig,
    events: &mpsc::Sender<TncEvent>,
) {
    if !link.is_tcp() {
        release_serial(link, tnc_cfg);
    }
    drop(std::mem::replace(link, KissLink::Idle));
    let label = crate::tnc::modem_name(serial, tnc_cfg);
    let _ = events.blocking_send(TncEvent::Modem {
        index: 0,
        label: label.clone(),
        phase: super::super::LinkPhase::Off,
    });
    let _ = events.blocking_send(TncEvent::Status(format!("{label} off")));
}
fn recycle_serial(
    link: &mut KissLink,
    serial: &SerialConfig,
    tnc_cfg: &mut TncConfig,
    events: &mpsc::Sender<TncEvent>,
) -> Result<(), TncError> {
    info!(port = %serial.port, "refreshing serial KISS");
    kiss_ini::reload_modem(tnc_cfg);
    release_serial(link, tnc_cfg);
    // Drop the old handle before open. Windows will not share the COM name.
    drop(std::mem::replace(link, KissLink::Idle));
    *link = KissLink::open(serial, tnc_cfg)?;
    link.watch(events.clone());
    link.leave_kiss_for_commands(tnc_cfg.kiss_dtr_pulse);
    if let Err(err) = run_kiss_init(link, tnc_cfg) {
        let _ = events.blocking_send(TncEvent::Warning(format!("KISS.INI: {err}")));
    }
    link.flush_input();
    let timing = load_kiss_params(tnc_cfg);
    apply_configured_params(link, tnc_cfg, &timing, events)?;
    let label = crate::tnc::modem_name(serial, tnc_cfg);
    let _ = events.blocking_send(TncEvent::Modem {
        index: 0,
        label: label.clone(),
        phase: super::super::LinkPhase::Open,
    });
    let _ = events.blocking_send(TncEvent::Status(format!(
        "serial OPEN {label} — serial refresh"
    )));
    publish_kiss_timing_banner(tnc_cfg, &timing, events);
    Ok(())
}

fn accept_command(
    link: &mut KissLink,
    serial: &SerialConfig,
    tnc_cfg: &mut TncConfig,
    events: &mpsc::Sender<TncEvent>,
    stream: &mut Vec<u8>,
    sense: &mut Sense,
    cmd: TncCommand,
) -> Result<Drive, TncError> {
    match handle_command(link, serial, tnc_cfg, events, cmd)? {
        Drive::Recycled => {
            stream.clear();
            *sense = Sense {
                proved: link.is_tcp(),
                binary: 0,
                text: 0,
            };
            Ok(Drive::Stay)
        }
        other => Ok(other),
    }
}

fn apply_kiss_ini_serial(
    link: &mut KissLink,
    tnc_cfg: &TncConfig,
    path: &std::path::Path,
    section: &str,
) -> Result<(), TncError> {
    let KissLink::Serial(serial) = link else {
        return Ok(());
    };
    kiss_ini::apply_section(
        serial,
        path,
        section,
        tnc_cfg.kiss_char_delay_ms,
        tnc_cfg.kiss_line_delay_ms,
        500,
        &tnc_cfg.monitor_mode,
        None,
        None,
    )
}

fn apply_close_script(link: &mut KissLink, tnc_cfg: &TncConfig) -> Result<(), TncError> {
    let KissLink::Serial(serial) = link else {
        return Ok(());
    };
    kiss_ini::apply_script(
        serial,
        &tnc_cfg.kiss_close_script,
        tnc_cfg.kiss_char_delay_ms,
        tnc_cfg.kiss_line_delay_ms,
        500,
        &tnc_cfg.monitor_mode,
        None,
        None,
    )
}

fn run_kiss_init(link: &mut KissLink, tnc_cfg: &TncConfig) -> Result<(), TncError> {
    let KissLink::Serial(serial) = link else {
        return Ok(());
    };
    let path = resolve_kiss_ini(&tnc_cfg.kiss_ini);
    let paclen = kiss_ini::load_paclen(&path);
    if !tnc_cfg.kiss_open_script.trim().is_empty() {
        return kiss_ini::apply_script(
            serial,
            &tnc_cfg.kiss_open_script,
            tnc_cfg.kiss_char_delay_ms,
            tnc_cfg.kiss_line_delay_ms,
            tnc_cfg.kiss_exit_delay_ms,
            &tnc_cfg.monitor_mode,
            None,
            paclen,
        );
    }
    kiss_ini::apply_section(
        serial,
        &path,
        &tnc_cfg.kiss_section,
        tnc_cfg.kiss_char_delay_ms,
        tnc_cfg.kiss_line_delay_ms,
        tnc_cfg.kiss_exit_delay_ms,
        &tnc_cfg.monitor_mode,
        None,
        paclen,
    )?;
    Ok(())
}

fn handle_command(
    link: &mut KissLink,
    serial: &SerialConfig,
    tnc_cfg: &mut TncConfig,
    events: &mpsc::Sender<TncEvent>,
    cmd: TncCommand,
) -> Result<Drive, TncError> {
    match cmd {
        TncCommand::AxloraControl { payload, .. } => {
            // Firmware accepts control only on KISS port 0, command 0x0E.
            let frame = encode_kiss(0, 0x0e, &payload)?;
            link.write_all(&frame)?;
            debug!(bytes = frame.len(), "tx axlora control");
        }
        TncCommand::HostFrame { channel, data } => {
            write_kiss_data(link, channel, &data, events)?;
        }
        TncCommand::KissBroadcast { ports, data } => {
            let ports = if ports.is_empty() {
                vec![tnc_cfg.kiss_port]
            } else {
                ports
            };
            for port in ports {
                write_kiss_data(link, port, &data, events)?;
            }
        }
        TncCommand::Session(_) => {
            return Err(TncError::Protocol("unadapted session command".into()))
        }
        TncCommand::PinRadio { .. } => {}
        TncCommand::HostData { .. } => {
            return Err(TncError::Protocol(
                "hostmode data sent to KISS driver".into(),
            ))
        }
        TncCommand::TerminalLine(line) => {
            if let Err(err) = link.write_terminal(&line) {
                if link.is_tcp() {
                    return Err(err);
                }
                let _ = events.blocking_send(TncEvent::Warning(err.to_string()));
            }
        }
        TncCommand::Reinitialize => {
            let label = crate::tnc::modem_name(serial, tnc_cfg);
            let _ = events.blocking_send(TncEvent::Modem {
                index: 0,
                label: label.clone(),
                phase: super::super::LinkPhase::Pending,
            });
            kiss_ini::reload_modem(tnc_cfg);
            if link.is_tcp() {
                *link = KissLink::open(serial, tnc_cfg)?;
                link.watch(events.clone());
                let _ = events
                    .blocking_send(TncEvent::Status(format!("TCP OPEN {label} — KISS listen")));
            } else {
                link.leave_kiss_for_commands(tnc_cfg.kiss_dtr_pulse);
                if let Err(err) = run_kiss_init(link, tnc_cfg) {
                    let _ = events.blocking_send(TncEvent::Warning(format!("KISS.INI: {err}")));
                }
            }
            let timing = load_kiss_params(tnc_cfg);
            apply_configured_params(link, tnc_cfg, &timing, events)?;
            publish_kiss_timing_banner(tnc_cfg, &timing, events);
            let _ = events.blocking_send(TncEvent::Modem {
                index: 0,
                label,
                phase: super::super::LinkPhase::Open,
            });
            return Ok(Drive::Recycled);
        }
        TncCommand::RefreshSerial { .. } => {
            if !link.is_tcp() {
                recycle_serial(link, serial, tnc_cfg, events)?;
                return Ok(Drive::Recycled);
            }
        }
        TncCommand::KissParam { cmd, arg, port: _ } => {
            match write_kiss_command(link, tnc_cfg.kiss_port, cmd, arg) {
                Ok(()) => {}
                Err(err) => {
                    if link.is_tcp() {
                        return Err(err);
                    }
                    let name = kiss_ini::cmd_label(cmd);
                    let _ = events.blocking_send(TncEvent::Warning(format!("kiss {name}: {err}")));
                }
            }
        }
        TncCommand::QueryTiming => {
            let timing = load_kiss_params(tnc_cfg);
            publish_kiss_timing_banner(tnc_cfg, &timing, events);
        }
        TncCommand::Shutdown => {
            leave_kiss_and_close(link, tnc_cfg, events);
            return Ok(Drive::Stop);
        }
        TncCommand::ModemPower { on: false, .. } => {
            park_kiss(link, serial, tnc_cfg, events);
            return Ok(Drive::Parked);
        }
        TncCommand::ModemPower { on: true, .. } => {}
    }
    Ok(Drive::Stay)
}

fn write_kiss_data(
    link: &mut KissLink,
    port: u8,
    payload: &[u8],
    events: &mpsc::Sender<TncEvent>,
) -> Result<(), TncError> {
    let frame = encode_kiss(port, 0, payload)?;
    link.write_all(&frame)?;
    let _ = events.blocking_send(TncEvent::KissTx {
        port,
        frame: payload.to_vec(),
    });
    Ok(())
}

/// TAPR host→TNC parameter frame: `FEND | (port<<4)|cmd | arg | FEND`.
fn write_kiss_command(link: &mut KissLink, port: u8, cmd: u8, arg: u8) -> Result<(), TncError> {
    let frame = encode_kiss(port, cmd, &[arg])?;
    link.write_all(&frame)?;
    debug!(port, cmd, arg, "tx kiss param");
    Ok(())
}

fn encode_kiss(port: u8, command: u8, payload: &[u8]) -> Result<Vec<u8>, TncError> {
    if port > 15 || command > 15 {
        return Err(TncError::Protocol(
            "KISS port and command must be 0..15".into(),
        ));
    }
    let mut frame = vec![FEND];
    for b in std::iter::once((port << 4) | command).chain(payload.iter().copied()) {
        match b {
            FEND => frame.extend_from_slice(&[FESC, TFEND]),
            FESC => frame.extend_from_slice(&[FESC, TFESC]),
            b => frame.push(b),
        }
    }
    frame.push(FEND);
    Ok(frame)
}

/// `[params]` when this modem's Defaults switch is ON. Otherwise send nothing.
fn load_kiss_params(tnc_cfg: &TncConfig) -> Vec<KissParam> {
    if !tnc_cfg.kiss_send_defaults {
        return Vec::new();
    }
    let path = resolve_kiss_ini(&tnc_cfg.kiss_ini);
    kiss_ini::load_params(&path).unwrap_or_default()
}

fn apply_kiss_params(
    link: &mut KissLink,
    port: u8,
    params: &[KissParam],
    events: &mpsc::Sender<TncEvent>,
) -> Result<(), TncError> {
    for param in params {
        match write_kiss_command(link, port, param.cmd, param.value) {
            Ok(()) => {
                let _ = events.blocking_send(TncEvent::Status(format!(
                    "kiss {}={} (Esc {}, FEND cmd {})",
                    param.name, param.value, param.letter, param.cmd
                )));
            }
            Err(err) => {
                if link.is_tcp() {
                    return Err(err);
                }
                let _ =
                    events.blocking_send(TncEvent::Warning(format!("kiss {}: {err}", param.name)));
            }
        }
    }
    Ok(())
}

fn apply_configured_params(
    link: &mut KissLink,
    config: &TncConfig,
    params: &[KissParam],
    events: &mpsc::Sender<TncEvent>,
) -> Result<(), TncError> {
    let ports: std::collections::BTreeSet<_> = std::iter::once(config.kiss_port)
        .chain(config.channel_ports.iter().copied())
        .collect();
    for port in ports {
        apply_kiss_params(link, port, params, events)?;
    }
    Ok(())
}

fn publish_kiss_timing_banner(
    tnc_cfg: &TncConfig,
    params: &[KissParam],
    events: &mpsc::Sender<TncEvent>,
) {
    let call = if tnc_cfg.runtime_mycall.is_empty() {
        "MYCALL"
    } else {
        tnc_cfg.runtime_mycall.as_str()
    };
    let settings = super::super::session::Settings::from_config(tnc_cfg);
    let mut lines = kiss_ini::open_lines(params);
    lines.push("O 1".into());
    let replies = vec![
        ("F".into(), settings.t1.as_secs().to_string()),
        ("@T2".into(), "0".into()),
        ("@T3".into(), settings.t3.as_secs().to_string()),
    ];
    let banner = wa8ded_ini::format_timing_banner(call, &replies, &lines);
    let _ = events.blocking_send(TncEvent::TimingBanner(banner.clone()));
    for line in banner.split('\r').filter(|l| !l.is_empty()) {
        let _ = events.blocking_send(TncEvent::Status(format!("*** {line}")));
    }
}

/// Max unframed text kept while waiting for a line terminator.
const MAX_TEXT_PENDING: usize = 1024;
/// Bound the escaped KISS frame, including its type byte, before decoding.
const MAX_KISS_RAW: usize = 2 * (4096 + 1);
/// Printable command text with no AX.25 frame: the baud is likely right,
/// and whatever is on the port is not speaking KISS.
const TEXT_LIMIT: usize = 48;
/// Bytes that are not text and not an AX.25 frame: the baud is wrong.
const BINARY_LIMIT: usize = 24;

#[derive(Clone, Copy)]
struct Sense {
    /// One valid AX.25 frame has been seen. Later noise stays on the monitor.
    proved: bool,
    binary: usize,
    text: usize,
}

impl Default for Sense {
    fn default() -> Self {
        Self {
            proved: false,
            binary: 0,
            text: 0,
        }
    }
}

enum WireFail {
    Baud,
    NotKiss,
    FrameTooLong,
}

fn readable_text(line: &[u8]) -> bool {
    !line.is_empty()
        && line.iter().filter(|b| (0x20..0x7f).contains(*b)).count() * 4 >= line.len() * 3
        && line.iter().any(|b| b.is_ascii_alphabetic())
}

fn note_text(sense: &mut Sense, line: &[u8]) -> Option<WireFail> {
    if sense.proved || line.is_empty() {
        return None;
    }
    if readable_text(line) {
        sense.text = sense.text.saturating_add(line.len());
        (sense.text >= TEXT_LIMIT).then_some(WireFail::NotKiss)
    } else {
        sense.binary = sense.binary.saturating_add(line.len());
        (sense.binary >= BINARY_LIMIT).then_some(WireFail::Baud)
    }
}

fn note_frame(sense: &mut Sense, payload: &[u8]) -> Option<WireFail> {
    if payload.is_empty() {
        return None;
    }
    if super::super::ax25::parse_frame(payload).is_some() {
        sense.proved = true;
        sense.binary = 0;
        sense.text = 0;
        return None;
    }
    if sense.proved {
        return None;
    }
    sense.binary = sense.binary.saturating_add(payload.len());
    (sense.binary >= BINARY_LIMIT).then_some(WireFail::Baud)
}

fn note_pending(sense: &mut Sense, pending: &[u8]) -> Option<WireFail> {
    if sense.proved || pending.len() < BINARY_LIMIT.max(TEXT_LIMIT) {
        return None;
    }
    if readable_text(pending) {
        sense.text = sense.text.saturating_add(pending.len());
        (sense.text >= TEXT_LIMIT).then_some(WireFail::NotKiss)
    } else {
        sense.binary = sense.binary.saturating_add(pending.len());
        Some(WireFail::Baud)
    }
}

/// Emit CR/LF-terminated plain-text lines as Monitor lines.
/// Returns bytes consumed, and a failure when those lines are not KISS.
fn drain_text_lines(
    buf: &[u8],
    events: &mpsc::Sender<TncEvent>,
    sense: &mut Sense,
) -> (usize, Option<WireFail>) {
    let mut consumed = 0;
    while let Some(pos) = buf[consumed..]
        .iter()
        .position(|&b| b == b'\r' || b == b'\n')
    {
        let line = &buf[consumed..consumed + pos];
        consumed += pos + 1;
        if let Some(fail) = note_text(sense, line) {
            return (consumed, Some(fail));
        }
        if line.iter().any(|b| b.is_ascii_graphic()) {
            let _ = events.blocking_send(TncEvent::HostFrame {
                channel: 0,
                code: HostCode::Monitor,
                payload: line.to_vec(),
            });
        }
    }
    (consumed, None)
}

/// Pull complete KISS frames (`FEND … FEND`) from the stream.
/// `Some` means the bytes are not a KISS modem and the caller closes the port.
fn drain_kiss_frames(
    stream: &mut Vec<u8>,
    events: &mpsc::Sender<TncEvent>,
    sense: &mut Sense,
) -> Option<WireFail> {
    loop {
        if let Some(start) = stream.iter().position(|&b| b == FEND) {
            if start > 0 {
                let mut prefix = stream[..start].to_vec();
                prefix.push(b'\r');
                let (_, fail) = drain_text_lines(&prefix, events, sense);
                stream.drain(..start);
                if fail.is_some() {
                    return fail;
                }
            }
        } else {
            let (used, fail) = drain_text_lines(stream, events, sense);
            stream.drain(..used);
            if fail.is_some() {
                return fail;
            }
            if let Some(fail) = note_pending(sense, stream) {
                stream.clear();
                return Some(fail);
            }
            if stream.len() > MAX_TEXT_PENDING {
                stream.clear();
            }
            return None;
        }
        if stream.len() < 2 {
            return None;
        }
        let Some(end) = stream[1..].iter().position(|&b| b == FEND) else {
            if stream.len() - 1 > MAX_KISS_RAW {
                return Some(WireFail::FrameTooLong);
            }
            return None;
        };
        let end = end + 1;
        if end - 1 > MAX_KISS_RAW {
            return Some(WireFail::FrameTooLong);
        }
        let raw = stream[1..end].to_vec();
        stream.drain(..end);

        if raw.is_empty() {
            continue;
        }
        let (kind, payload) = match unescape_kiss(&raw) {
            Ok(Some(packet)) => packet,
            Ok(None) => continue,
            Err(reason) => {
                if !sense.proved {
                    sense.binary = sense.binary.saturating_add(raw.len());
                    if sense.binary >= BINARY_LIMIT {
                        return Some(WireFail::Baud);
                    }
                }
                let _ = events.blocking_send(TncEvent::Warning(format!(
                    "malformed KISS frame: {reason}; {}B {raw:02X?}",
                    raw.len()
                )));
                continue;
            }
        };
        if kind == 0x0e {
            debug!(bytes = payload.len(), "rx axlora control");
            let _ = events.blocking_send(TncEvent::AxloraControl { port: 0, payload });
            continue;
        }
        if kind & 0x0f != 0 {
            continue;
        }
        if let Some(fail) = note_frame(sense, &payload) {
            return Some(fail);
        }
        let _ = events.blocking_send(TncEvent::HostFrame {
            channel: kind >> 4,
            code: HostCode::Data,
            payload,
        });
    }
}

fn unescape_kiss(raw: &[u8]) -> Result<Option<(u8, Vec<u8>)>, &'static str> {
    let mut out = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        match raw[i] {
            FESC => {
                i += 1;
                match raw.get(i) {
                    Some(&TFEND) => out.push(FEND),
                    Some(&TFESC) => out.push(FESC),
                    _ => return Err("invalid or incomplete escape"),
                }
            }
            b => out.push(b),
        }
        i += 1;
    }
    let (&type_byte, payload) = out.split_first().ok_or("missing type byte")?;
    Ok(Some((type_byte, payload.to_vec())))
}

#[cfg(test)]
mod wire_tests {
    use super::{drain_kiss_frames, encode_kiss, Sense, WireFail, FEND, MAX_KISS_RAW};

    fn sink() -> tokio::sync::mpsc::Sender<crate::tnc::TncEvent> {
        tokio::sync::mpsc::channel(4).0
    }

    #[test]
    fn axlora_control_frames_are_not_delivered_as_ax25() {
        let (events, mut rx) = tokio::sync::mpsc::channel(8);
        let mut sense = Sense::default();
        let payload = b"AXLoRaTNC\x01\x81\xc0\x00\x00\x00";
        let mut stream = encode_kiss(0, 0x0e, payload).unwrap();
        assert!(drain_kiss_frames(&mut stream, &events, &mut sense).is_none());
        assert!(!sense.proved);
        assert!(matches!(
            rx.try_recv(),
            Ok(crate::tnc::TncEvent::AxloraControl { port: 0, payload: data }) if data == payload
        ));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn silence_leaves_the_port_open() {
        let mut stream = Vec::new();
        let mut sense = Sense::default();
        assert!(drain_kiss_frames(&mut stream, &sink(), &mut sense).is_none());
        assert!(!sense.proved);
    }

    #[test]
    fn binary_noise_is_a_wrong_baud() {
        let mut stream = vec![0xA5; 50];
        let mut sense = Sense::default();
        assert!(matches!(
            drain_kiss_frames(&mut stream, &sink(), &mut sense),
            Some(WireFail::Baud)
        ));
    }

    #[test]
    fn command_text_is_not_kiss() {
        let mut stream = b"cmd: cmd: cmd: cmd: cmd: cmd: cmd: cmd: cmd: cmd:\r".to_vec();
        let mut sense = Sense::default();
        assert!(matches!(
            drain_kiss_frames(&mut stream, &sink(), &mut sense),
            Some(WireFail::NotKiss)
        ));
    }

    #[test]
    fn one_ax25_frame_proves_the_modem() {
        let ax = crate::tnc::ax25::build_ui("APRS", "NL0MSK", &[], b"hi");
        let mut stream = vec![FEND, 0x00];
        stream.extend(ax);
        stream.push(FEND);
        stream.extend(std::iter::repeat(0xA5).take(40));
        let mut sense = Sense::default();
        assert!(drain_kiss_frames(&mut stream, &sink(), &mut sense).is_none());
        assert!(sense.proved);
    }

    #[test]
    fn fragmented_serial_frames_are_delivered_with_wire_port_and_escaped_data() {
        let payload = crate::tnc::ax25::build_i("NL0MSK", "NL1AS", 0, 0, false, &[0xc0, 0xdb]);
        let encoded = encode_kiss(1, 0, &payload).unwrap();
        let (events, mut rx) = tokio::sync::mpsc::channel(4);
        let mut stream = Vec::new();
        let mut sense = Sense::default();
        for chunk in encoded.chunks(3) {
            stream.extend_from_slice(chunk);
            assert!(drain_kiss_frames(&mut stream, &events, &mut sense).is_none());
        }
        assert!(sense.proved);
        assert!(matches!(
            rx.try_recv(),
            Ok(crate::tnc::TncEvent::HostFrame {
                channel: 1,
                code: crate::tnc::HostCode::Data,
                payload: data,
            }) if data == payload
        ));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn oversized_kiss_frames_close_the_link_before_decode() {
        for terminated in [false, true] {
            let mut stream = vec![FEND];
            stream.extend(std::iter::repeat(0x41).take(MAX_KISS_RAW + 1));
            if terminated {
                stream.push(FEND);
            }
            assert!(matches!(
                drain_kiss_frames(&mut stream, &sink(), &mut Sense::default()),
                Some(WireFail::FrameTooLong)
            ));
        }
    }

    #[test]
    fn incomplete_frame_at_limit_waits_for_more_data() {
        let mut stream = vec![FEND];
        stream.extend(std::iter::repeat(0x41).take(MAX_KISS_RAW));
        let mut sense = Sense::default();
        assert!(drain_kiss_frames(&mut stream, &sink(), &mut sense).is_none());
        stream.push(0x41);
        assert!(matches!(
            drain_kiss_frames(&mut stream, &sink(), &mut sense),
            Some(WireFail::FrameTooLong)
        ));
    }
}
