//! WA8DED TNC2 / NORD><LINK TheFirmware, normal JHOST1 polling mode.
//! TNC3 extensions are outside this driver's compatibility target.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use tokio::sync::mpsc;

use crate::config::{SerialConfig, TncConfig};

use super::super::hostmode::{
    exchange, expand_command, parse_free_buffer, parse_link_status, HostCode, HostIo, InboundFrame,
};
use super::super::reconnect::{self, Attempt};
use super::super::serial::SerialLink;
use super::super::wa8ded_ini::{self, resolve_wa8ded_ini};
use super::super::{BufferReport, ChannelBuffers, LinkPhase, TncCommand, TncError, TncEvent};

const CHANNELS: u8 = 10;

pub fn run(
    serial: SerialConfig,
    config: TncConfig,
    events: mpsc::Sender<TncEvent>,
    mut commands: mpsc::Receiver<TncCommand>,
) -> Result<(), TncError> {
    let label = crate::tnc::modem_name(&serial, &config);
    let mut failures = 0u8;
    loop {
        match run_once(
            &serial,
            &config,
            &events,
            &mut commands,
            &label,
            &mut failures,
        ) {
            Attempt::Stop => return Ok(()),
            Attempt::Parked => {
                if !reconnect::wait_power_on(&mut commands) {
                    return Ok(());
                }
            }
            Attempt::Again(err) if reconnect::wire_rejected(&err) => {
                if !reconnect::hold_rejected(&events, &mut commands, &label, &err.to_string()) {
                    return Ok(());
                }
            }
            Attempt::Again(err) => {
                if !reconnect::fail_link(&events, &mut commands, &label, &mut failures, &err) {
                    return Ok(());
                }
            }
        }
    }
}

fn run_once(
    serial: &SerialConfig,
    config: &TncConfig,
    events: &mpsc::Sender<TncEvent>,
    commands: &mut mpsc::Receiver<TncCommand>,
    label: &str,
    failures: &mut u8,
) -> Attempt {
    let mut link = match SerialLink::open(serial) {
        Ok(link) => link,
        Err(err) => return Attempt::Again(err),
    };
    link.watch(events.clone());
    let _ = events.blocking_send(TncEvent::Status(format!(
        "Opening WA8DED TNC2 on {label} ({} baud)",
        link.baud
    )));
    let mut parked = false;
    let result = run_hostmode(
        &mut link,
        config,
        events,
        commands,
        serial.poll_interval_ms(),
        label,
        failures,
        &mut parked,
    );
    link.prepare_close();
    match result {
        Ok(()) if parked => Attempt::Parked,
        Ok(()) => Attempt::Stop,
        Err(err) => Attempt::Again(err),
    }
}

fn run_hostmode(
    link: &mut impl HostIo,
    config: &TncConfig,
    events: &mpsc::Sender<TncEvent>,
    commands: &mut mpsc::Receiver<TncCommand>,
    poll_ms: u64,
    label: &str,
    failures: &mut u8,
    parked: &mut bool,
) -> Result<(), TncError> {
    let mut stream = Vec::new();
    enter_hostmode(link, &mut stream, events, label)?;
    run_open(link, &mut stream, config, events)?;
    *failures = 0;
    let _ = events.blocking_send(TncEvent::Modem {
        index: 0,
        label: label.to_string(),
        phase: LinkPhase::Open,
    });
    let mut poller = Poller::default();
    let mut status = 0;
    let mut next_status = Instant::now();
    let interval = Duration::from_millis(poll_ms.max(10));
    let mut next_poll = Instant::now();
    loop {
        match commands.try_recv() {
            Ok(TncCommand::Shutdown) | Err(mpsc::error::TryRecvError::Disconnected) => {
                run_close(link, &mut stream, config, events)?;
                let _ = events.blocking_send(TncEvent::LinkDown("shutdown".into()));
                return Ok(());
            }
            Ok(TncCommand::ModemPower { on: false, .. }) => {
                let _ = run_close(link, &mut stream, config, events);
                *parked = true;
                let _ = events.blocking_send(TncEvent::Modem {
                    index: 0,
                    label: label.to_string(),
                    phase: LinkPhase::Off,
                });
                let _ = events.blocking_send(TncEvent::Status(format!("{label} off")));
                return Ok(());
            }
            Ok(TncCommand::ModemPower { on: true, .. }) => {}
            Ok(TncCommand::HostFrame { channel, mut data }) => {
                // Hostmode commands are the text between <ESC> and <CR>; a trailing
                // CR would be parsed as part of the argument (INVALID CALLSIGN).
                while matches!(data.last(), Some(b'\r' | b'\n')) {
                    data.pop();
                }
                if data.is_empty() {
                    continue;
                }
                let mut reply = exchange(link, &mut stream, channel, true, &data, Some(events))?;
                let command = String::from_utf8_lossy(&data);
                if crate::tnc::mycall_command(&command).is_some() || data.starts_with(b"Y ") {
                    require_success(&reply, &command)?;
                }
                present_mycall(&data, &mut reply);
                emit(events, reply);
            }
            Ok(TncCommand::HostData { channel, data }) => {
                let reply = exchange(link, &mut stream, channel, false, &data, Some(events))?;
                emit(events, reply);
            }
            Ok(TncCommand::TerminalLine(line)) => {
                let command = line.trim().trim_start_matches('\x1b');
                let mut reply =
                    exchange(link, &mut stream, 0, true, command.as_bytes(), Some(events))?;
                present_mycall(command.as_bytes(), &mut reply);
                emit(events, reply);
            }
            Ok(TncCommand::QueryTiming) => timing(link, &mut stream, config, events)?,
            Ok(TncCommand::Reinitialize) => {
                for channel in 1..=CHANNELS {
                    let reply = exchange(link, &mut stream, channel, true, b"D", Some(events))?;
                    require_success(&reply, "disconnect for reinitialization")?;
                }
                run_open(link, &mut stream, config, events)?;
                poller = Poller::default();
            }
            Ok(TncCommand::RefreshSerial { .. }) => {}
            Ok(TncCommand::KissParam { .. }) => {
                let _ = events.blocking_send(TncEvent::Warning(
                    "KISS parameters are not supported by WA8DED TNC2".into(),
                ));
            }
            Ok(TncCommand::AxloraControl { .. }) => {
                let _ = events.blocking_send(TncEvent::Warning(
                    "AXLoRaTNC control requires a KISS connection".into(),
                ));
            }
            Ok(TncCommand::KissBroadcast { .. }) => {
                let _ = events.blocking_send(TncEvent::Warning(
                    "KISS beacon is not sent on a WA8DED TNC".into(),
                ));
            }
            Ok(TncCommand::Session(_)) => {
                return Err(TncError::Protocol("unadapted session command".into()));
            }
            Ok(TncCommand::PinRadio { .. }) => {}
            Err(mpsc::error::TryRecvError::Empty) => {}
        }
        let now = Instant::now();
        if now >= next_poll {
            poller.poll(link, &mut stream, events)?;
            next_poll = Instant::now() + interval;
        }
        if now >= next_status {
            let (channel, command) = if status == 0 {
                (0, &b"@B"[..])
            } else {
                (status - 1, &b"L"[..])
            };
            let reply = exchange(link, &mut stream, channel, true, command, Some(events))?;
            if reply.code == HostCode::CommandReply {
                let report = if status == 0 {
                    parse_free_buffer(&reply.payload).map(|free| BufferReport {
                        free: Some(free),
                        not_displayed: None,
                        replace_rows: false,
                        rows: Vec::new(),
                    })
                } else {
                    parse_link_status(&reply.payload).map(|p| BufferReport {
                        free: None,
                        not_displayed: (channel == 0).then_some(p.not_disp),
                        replace_rows: false,
                        rows: if channel != 0 && p.full {
                            vec![ChannelBuffers {
                                channel,
                                peer: String::new(),
                                not_disp: p.not_disp,
                                not_sent: p.not_sent,
                                tries: p.tries,
                                unack: p.unack,
                            }]
                        } else {
                            Vec::new()
                        },
                    })
                };
                if let Some(report) = report {
                    let _ = events.blocking_send(TncEvent::Buffers(report));
                } else {
                    let _ = events.blocking_send(TncEvent::Warning(format!(
                        "invalid TNC2 counter reply on ch{channel}: {:?}",
                        String::from_utf8_lossy(&reply.payload)
                    )));
                }
            } else {
                emit(events, reply);
            }
            status = (status + 1) % (CHANNELS + 2);
            next_status = Instant::now() + Duration::from_millis(170);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn drain_terminal(link: &mut impl HostIo, events: &mpsc::Sender<TncEvent>) -> Result<(), TncError> {
    let deadline = Instant::now() + Duration::from_millis(300);
    let mut buf = [0; 256];
    while Instant::now() < deadline {
        let n = link.try_read(&mut buf)?;
        if n > 0 {
            let _ = events.blocking_send(TncEvent::RawRx(buf[..n].to_vec()));
        } else {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    Ok(())
}

fn enter_hostmode(
    link: &mut impl HostIo,
    stream: &mut Vec<u8>,
    events: &mpsc::Sender<TncEvent>,
    port: &str,
) -> Result<(), TncError> {
    link.write_all(b"\x11\x18\x1b")?;
    drain_terminal(link, events)?;
    link.write_all(b"JHOST1\r")?;
    drain_terminal(link, events)?;
    let reply = match exchange(link, stream, 0, true, b"V", Some(events)) {
        Ok(reply) => reply,
        Err(TncError::HostmodeTimeout { .. }) => {
            return Err(TncError::Protocol(format!(
                "{port} did not answer JHOST; check the baud rate"
            )));
        }
        Err(_) => {
            return Err(TncError::Protocol(format!(
                "{port} wrong baud, or no JHOST answer — serial closed"
            )));
        }
    };
    if reply.code != HostCode::CommandReply
        || !super::super::hostmode::plausible_version(&reply.payload)
    {
        return Err(TncError::Protocol(format!(
            "{port} wrong baud, or no JHOST answer — serial closed"
        )));
    }
    let _ = events.blocking_send(TncEvent::Status(format!(
        "WA8DED TNC2 firmware: {}",
        String::from_utf8_lossy(&reply.payload)
    )));
    Ok(())
}

fn require_success(reply: &InboundFrame, command: &str) -> Result<(), TncError> {
    if !matches!(reply.code, HostCode::Ok | HostCode::CommandReply) {
        return Err(TncError::Protocol(format!(
            "{command}: TNC2 response {:?}: {}",
            reply.code,
            String::from_utf8_lossy(&reply.payload)
        )));
    }
    Ok(())
}

/// An accepted `I NL0MSK` is returned as that command, on the channel it set.
///
/// Channel 0 is the TNC default. Channel 1..10 is that link block. The TNC
/// answers a set with an empty success and a query with the call alone.
fn present_mycall(command: &[u8], reply: &mut InboundFrame) {
    let Ok(text) = std::str::from_utf8(command) else {
        return;
    };
    if let Some(line) = crate::tnc::mycall_command(text) {
        if matches!(reply.code, HostCode::Ok | HostCode::CommandReply) {
            reply.code = HostCode::CommandReply;
            reply.payload = line.into_bytes();
        }
        return;
    }
    if crate::tnc::mycall_query(text) && reply.code == HostCode::CommandReply {
        let body = String::from_utf8_lossy(&reply.payload);
        if let Some(line) = crate::tnc::mycall_command(&format!("I {}", body.trim())) {
            reply.payload = line.into_bytes();
        }
    }
}

fn emit(events: &mpsc::Sender<TncEvent>, reply: InboundFrame) {
    let _ = events.blocking_send(TncEvent::HostFrame {
        channel: reply.channel,
        code: reply.code,
        payload: reply.payload,
    });
}

fn command_list(
    link: &mut impl HostIo,
    stream: &mut Vec<u8>,
    commands: &[String],
    events: &mpsc::Sender<TncEvent>,
) -> Result<(), TncError> {
    for command in commands {
        for wire in expand_command(command) {
            let reply = exchange(link, stream, 0, true, wire.as_bytes(), Some(events))?;
            require_success(&reply, &wire)?;
        }
    }
    Ok(())
}

fn run_open(
    link: &mut impl HostIo,
    stream: &mut Vec<u8>,
    config: &TncConfig,
    events: &mpsc::Sender<TncEvent>,
) -> Result<(), TncError> {
    let reply = exchange(link, stream, 0, true, b"Y0", Some(events))?;
    require_success(&reply, "disable incoming connects during initialization")?;
    let path = resolve_wa8ded_ini(&config.wa8ded_ini);
    if !config.wa8ded_ini.is_empty() && path.exists() {
        wa8ded_ini::apply_section(
            link,
            stream,
            &path,
            "open",
            config.wa8ded_line_delay_ms,
            &config.monitor_mode,
            Some(events),
        )?;
    } else {
        let lines: Vec<_> = config
            .init
            .iter()
            .map(|line| wa8ded_ini::expand_placeholders(line, &config.monitor_mode))
            .collect();
        command_list(link, stream, &lines, events)?;
    }
    if !config.runtime_mycall.is_empty() {
        let command = format!("I {}", config.runtime_mycall);
        let mut reply = exchange(link, stream, 0, true, command.as_bytes(), Some(events))?;
        require_success(&reply, &command)?;
        present_mycall(command.as_bytes(), &mut reply);
        emit(events, reply);
    }
    timing(link, stream, config, events)?;
    let reply = exchange(link, stream, 0, true, b"M", Some(events))?;
    require_success(&reply, "M")?;
    emit(events, reply);
    let _ = events.blocking_send(TncEvent::Status("WA8DED TNC2 hostmode ready".into()));
    Ok(())
}

fn timing(
    link: &mut impl HostIo,
    stream: &mut Vec<u8>,
    config: &TncConfig,
    events: &mpsc::Sender<TncEvent>,
) -> Result<(), TncError> {
    let path = resolve_wa8ded_ini(&config.wa8ded_ini);
    let open = if !config.wa8ded_ini.is_empty() && path.exists() {
        wa8ded_ini::read_section(&path, "open")?
            .ok_or_else(|| TncError::Protocol(format!("missing [open] in {}", path.display())))?
    } else {
        config.init.clone()
    };
    let queries = if !config.wa8ded_ini.is_empty() && path.exists() {
        wa8ded_ini::read_section(&path, "status")?
            .unwrap_or_else(|| vec!["F".into(), "@T2".into(), "@T3".into()])
    } else {
        vec!["F".into(), "@T2".into(), "@T3".into()]
    };
    let mut replies = Vec::new();
    for query in queries {
        let reply = exchange(link, stream, 0, true, query.as_bytes(), Some(events))?;
        if reply.code == HostCode::CommandReply {
            replies.push((query, String::from_utf8_lossy(&reply.payload).into_owned()));
        } else {
            let _ = events.blocking_send(TncEvent::Warning(format!(
                "TNC2 timing query {query}: {:?} {}",
                reply.code,
                String::from_utf8_lossy(&reply.payload)
            )));
        }
    }
    let banner = wa8ded_ini::format_timing_banner(&config.runtime_mycall, &replies, &open);
    let _ = events.blocking_send(TncEvent::TimingBanner(banner));
    Ok(())
}

fn run_close(
    link: &mut impl HostIo,
    stream: &mut Vec<u8>,
    config: &TncConfig,
    events: &mpsc::Sender<TncEvent>,
) -> Result<(), TncError> {
    let path = resolve_wa8ded_ini(&config.wa8ded_ini);
    let mut lines = if !config.wa8ded_ini.is_empty() && path.exists() {
        wa8ded_ini::read_section(&path, "close")?
            .ok_or_else(|| TncError::Protocol(format!("missing [close] in {}", path.display())))?
    } else {
        config.deinit.clone()
    };
    if !lines.iter().any(|line| line.eq_ignore_ascii_case("JHOST0")) {
        lines.push("JHOST0".into());
    }
    if lines
        .iter()
        .position(|line| line.eq_ignore_ascii_case("JHOST0"))
        != Some(lines.len() - 1)
    {
        return Err(TncError::Protocol(
            "JHOST0 must be the last close command".into(),
        ));
    }
    let lines: Vec<_> = lines
        .iter()
        .map(|line| wa8ded_ini::expand_placeholders(line, &config.monitor_mode))
        .collect();
    // An earlier line must not skip JHOST0. That command is what leaves hostmode.
    let mut left_hostmode = false;
    let mut failure = None;
    for command in &lines {
        for wire in expand_command(command) {
            let leaving = wire.eq_ignore_ascii_case("JHOST0");
            stream.clear();
            match exchange(link, stream, 0, true, wire.as_bytes(), Some(events)) {
                Ok(reply) => match require_success(&reply, &wire) {
                    Ok(()) if leaving => left_hostmode = true,
                    Ok(()) => {}
                    Err(err) => note_close_failure(events, &wire, err, &mut failure),
                },
                Err(err) => {
                    // The request is written before the wait, so a timeout still
                    // took the TNC out of hostmode.
                    if leaving && err.to_string().contains("timed out") {
                        left_hostmode = true;
                    }
                    note_close_failure(events, &wire, err, &mut failure);
                }
            }
        }
    }
    if left_hostmode {
        Ok(())
    } else {
        Err(failure
            .unwrap_or_else(|| TncError::Protocol("WA8DED close did not send JHOST0".into())))
    }
}

fn note_close_failure(
    events: &mpsc::Sender<TncEvent>,
    command: &str,
    err: TncError,
    failure: &mut Option<TncError>,
) {
    let _ = events.blocking_send(TncEvent::Warning(format!("WA8DED close {command}: {err}")));
    if failure.is_none() {
        *failure = Some(err);
    }
}

#[derive(Default)]
struct Poller {
    extended: Option<bool>,
    pending: VecDeque<u8>,
    channel: u8,
}

impl Poller {
    fn poll(
        &mut self,
        link: &mut impl HostIo,
        stream: &mut Vec<u8>,
        events: &mpsc::Sender<TncEvent>,
    ) -> Result<(), TncError> {
        if self.extended != Some(false) && self.pending.is_empty() {
            let reply = match exchange(link, stream, 255, true, b"G", Some(events)) {
                Ok(reply) => Some(reply),
                Err(TncError::HostmodeTimeout { channel: 255 }) if stream.is_empty() => {
                    self.extended = Some(false);
                    let _ = events.blocking_send(TncEvent::Status(
                        "TNC2 extended poll timed out; falling back to channels 0..10".into(),
                    ));
                    None
                }
                Err(err) => return Err(err),
            };
            if let Some(reply) = reply {
                if reply.code == HostCode::Error {
                    self.extended = Some(false);
                    let _ = events.blocking_send(TncEvent::Status(format!(
                        "TNC2 extended poll unavailable; polling channels 0..10: {}",
                        String::from_utf8_lossy(&reply.payload)
                    )));
                } else {
                    require_success(&reply, "extended G")?;
                    for channel in reply.payload {
                        if !(1..=CHANNELS + 1).contains(&channel) {
                            return Err(TncError::Protocol(format!(
                                "invalid TNC2 extended poll channel byte {channel:#04x}"
                            )));
                        }
                        self.pending.push_back(channel - 1);
                    }
                    self.extended = Some(true);
                }
            }
        }
        let channel = if self.extended == Some(true) {
            let Some(channel) = self.pending.pop_front() else {
                return Ok(());
            };
            channel
        } else {
            let channel = self.channel;
            self.channel = (self.channel + 1) % (CHANNELS + 1);
            channel
        };
        let reply = exchange(link, stream, channel, true, b"G", Some(events))?;
        emit(events, reply);
        Ok(())
    }
}
