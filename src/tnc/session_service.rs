//! Adapts the common session API to raw KISS/BayCom or TNC-owned hostmode links.
//!
//! A pure WA8DED link does not build the KISS session machine and does not
//! wake its 20 ms timer. APRS still arrives as monitor frames and is decoded
//! in the UI, so it does not depend on the KISS driver being started.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use tokio::sync::mpsc;

use crate::config::{HostProtocol, TncConfig};

use super::session::{
    canonical_call, command_channel, validate_configs, validate_via, Action, ChannelConfig,
    KissSessions, SessionCommand, SessionEvent, Settings,
};
use super::{HostCode, TncCommand, TncEvent};

pub(super) async fn run(
    config: TncConfig,
    mut commands: mpsc::Receiver<TncCommand>,
    events: mpsc::Sender<TncEvent>,
    driver_commands: mpsc::Sender<TncCommand>,
    mut driver_events: mpsc::Receiver<TncEvent>,
) {
    let modem = Modem::from_config(&config);
    let mut sessions = if modem.runs_kiss() {
        let mut sessions = KissSessions::new(Settings::from_config(&config));
        if modem.is_switch() {
            sessions.listen_on_every_kiss_port();
        }
        Some(sessions)
    } else {
        None
    };
    let mut host = HostSessions::default();
    let mut timer = tokio::time::interval(Duration::from_millis(20));
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut last_buffers = None;
    let mut shutting_down = false;
    let mut refresh = super::serial_refresh::Plan::from_config(&config);
    loop {
        let actions = tokio::select! {
            command = commands.recv(), if !shutting_down => {
                match command {
                    Some(TncCommand::Session(command)) => {
                        apply_session(&modem, &mut sessions, &mut host, &driver_commands, command).await
                    }
                    command => {
                        let command = command.unwrap_or(TncCommand::Shutdown);
                        let close = matches!(command, TncCommand::Shutdown | TncCommand::Reinitialize);
                        shutting_down = matches!(command, TncCommand::Shutdown);
                        let mut actions = Vec::new();
                        if close {
                            let reason = "modem stopped or reinitialized";
                            if modem.runs_kiss() {
                                actions.extend(kiss(&mut sessions).close(reason));
                            }
                            if modem.runs_host() {
                                actions.extend(host.close(reason));
                            }
                        }
                        let restores = if modem.runs_host() { host.restore_after(&command) } else { Vec::new() };
                        let gated = !restores.is_empty();
                        if gated && driver_commands.send(host_frame(0, b"Y 0".to_vec())).await.is_err() { return; }
                        if driver_commands.send(command).await.is_err() { break; }
                        for restore in restores {
                            if driver_commands.send(restore).await.is_err() { return; }
                        }
                        if gated && driver_commands.send(host.incoming_limit()).await.is_err() { return; }
                        actions
                    }
                }
            }
            event = driver_events.recv() => {
                let Some(event) = event else { break; };
                match event {
                    TncEvent::KissTx { port, ref frame } if modem.runs_kiss() => {
                        let sessions = kiss(&mut sessions);
                        if modem.is_switch() {
                            sessions.credit_transmit(frame, Instant::now());
                        } else {
                            sessions.transmitted(port, frame, Instant::now());
                        }
                        if events.send(event).await.is_err() { break; }
                        Vec::new()
                    }
                    TncEvent::HostFrame { channel: port, code: HostCode::Data, ref payload }
                        if modem.kiss_frame(port) =>
                    {
                        let sessions = kiss(&mut sessions);
                        if modem.is_switch() {
                            sessions.adopt_port(port, payload);
                        }
                        let actions = sessions.receive(port, payload, Instant::now());
                        // Monitoring is presentation only; it cannot advance a link.
                        if events.send(event).await.is_err() { break; }
                        actions
                    }
                    TncEvent::HostFrame { channel, code, payload } if channel & 0x80 != 0 => {
                        let (raw, actions) = host.event(TncEvent::HostFrame {
                            channel: channel & 0x7f,
                            code,
                            payload,
                        });
                        if let Some(raw) = raw {
                            if events.send(raw).await.is_err() { break; }
                        }
                        actions
                    }
                    TncEvent::Modem {
                        index,
                        ref label,
                        phase,
                    } => {
                        refresh.note(index, label, phase, Instant::now());
                        if events.send(event).await.is_err() {
                            break;
                        }
                        Vec::new()
                    }
                    TncEvent::LinkDown(ref reason) => {
                        let mut actions = Vec::new();
                        if modem.runs_kiss() {
                            actions.extend(kiss(&mut sessions).close(reason));
                        }
                        if modem.runs_host() {
                            actions.extend(host.close(reason));
                        }
                        if events.send(event).await.is_err() { break; }
                        actions
                    }
                    event if modem.runs_host() && !modem.is_switch() => {
                        let (raw, actions) = host.event(event);
                        if let Some(raw) = raw {
                            if events.send(raw).await.is_err() { break; }
                        }
                        actions
                    }
                    event => {
                        if events.send(event).await.is_err() { break; }
                        Vec::new()
                    }
                }
            }
            _ = timer.tick(), if modem.runs_kiss() && !shutting_down => {
                let now = Instant::now();
                let mut actions = kiss(&mut sessions).tick(now);
                match serial_refresh(
                    kiss(&mut sessions),
                    &mut refresh,
                    now,
                    &events,
                    &driver_commands,
                )
                .await
                {
                    Ok(extra) => actions.extend(extra),
                    Err(()) => return,
                }
                actions
            }
        };
        for action in actions {
            let event = match action {
                Action::HostCommand { channel, data } => {
                    if driver_commands
                        .send(host_frame(channel, data))
                        .await
                        .is_err()
                    {
                        return;
                    }
                    continue;
                }
                Action::Transmit { port, frame } => {
                    if driver_commands
                        .send(TncCommand::HostFrame {
                            channel: port,
                            data: frame,
                        })
                        .await
                        .is_err()
                    {
                        return;
                    }
                    continue;
                }
                Action::Broadcast { ports, frame } => {
                    if driver_commands
                        .send(TncCommand::KissBroadcast { ports, data: frame })
                        .await
                        .is_err()
                    {
                        return;
                    }
                    continue;
                }
                Action::Event(event) => TncEvent::Session(event),
                Action::Warning(message) => TncEvent::Warning(message),
            };
            if events.send(event).await.is_err() {
                return;
            }
        }
        if modem.runs_kiss() {
            let report = kiss(&mut sessions).buffers();
            if last_buffers.as_ref() != Some(&report) {
                last_buffers = Some(report.clone());
                if events.send(TncEvent::Buffers(report)).await.is_err() {
                    break;
                }
            }
        }
    }
}

async fn serial_refresh(
    sessions: &mut KissSessions,
    plan: &mut super::serial_refresh::Plan,
    now: Instant,
    events: &mpsc::Sender<TncEvent>,
    driver_commands: &mpsc::Sender<TncCommand>,
) -> Result<Vec<Action>, ()> {
    let due = plan.poll(now, |ports| sessions.busy_on(ports));
    let mut actions = Vec::new();
    for line in due.lines {
        if events.send(TncEvent::Status(line)).await.is_err() {
            return Err(());
        }
    }
    for job in due.jobs {
        if job.forced {
            actions.extend(sessions.close_on(&job.ports, "disconnected for serial refresh"));
        }
        if driver_commands
            .send(TncCommand::RefreshSerial { port: job.port })
            .await
            .is_err()
        {
            return Err(());
        }
    }
    Ok(actions)
}

enum Modem {
    Kiss,
    Host,
    Switch {
        kiss_ports: BTreeSet<u8>,
        wa8ded: Option<u8>,
    },
}

impl Modem {
    fn from_config(config: &TncConfig) -> Self {
        match config.protocol_kind() {
            HostProtocol::Kiss | HostProtocol::Baycom => Self::Kiss,
            HostProtocol::Tfpcx => {
                let links = config.validated_links().unwrap_or_default();
                Self::Switch {
                    kiss_ports: links
                        .iter()
                        .filter(|link| link.is_kiss())
                        .flat_map(|link| link.ports.iter().copied())
                        .collect(),
                    wa8ded: links
                        .iter()
                        .find(|link| link.is_wa8ded())
                        .and_then(|link| link.ports.first().copied()),
                }
            }
            HostProtocol::Wa8ded => Self::Host,
        }
    }

    /// KISS or BayCom, or a TFPCX switch that actually has a KISS radio.
    /// An all-WA8DED switch does not load the software AX.25 machine.
    fn runs_kiss(&self) -> bool {
        match self {
            Self::Kiss => true,
            Self::Switch { kiss_ports, .. } => !kiss_ports.is_empty(),
            Self::Host => false,
        }
    }

    fn runs_host(&self) -> bool {
        matches!(self, Self::Host | Self::Switch { .. })
    }

    fn is_switch(&self) -> bool {
        matches!(self, Self::Switch { .. })
    }

    fn kiss_frame(&self, port: u8) -> bool {
        match self {
            Self::Kiss => port & 0x80 == 0,
            Self::Switch { kiss_ports, .. } => kiss_ports.contains(&port),
            Self::Host => false,
        }
    }

    fn host_command(&self, host: &HostSessions, command: &SessionCommand) -> bool {
        match self {
            Self::Host => true,
            Self::Kiss => false,
            Self::Switch { wa8ded, .. } => match command {
                SessionCommand::Unproto { port, .. } | SessionCommand::Connect { port, .. } => {
                    *wa8ded == Some(*port)
                }
                SessionCommand::UnprotoBroadcast { .. } => false,
                SessionCommand::Disconnect { channel } | SessionCommand::Send { channel, .. } => {
                    host.configs.contains_key(channel)
                }
                SessionCommand::Configure(_) => false,
            },
        }
    }
}

fn kiss(sessions: &mut Option<KissSessions>) -> &mut KissSessions {
    sessions
        .as_mut()
        .expect("KISS sessions exist only while a KISS radio is loaded")
}

async fn apply_session(
    modem: &Modem,
    sessions: &mut Option<KissSessions>,
    host: &mut HostSessions,
    driver_commands: &mpsc::Sender<TncCommand>,
    command: SessionCommand,
) -> Vec<Action> {
    if let Modem::Switch { wa8ded, .. } = modem {
        if let SessionCommand::Configure(configs) = &command {
            host.allowed_port = wa8ded.unwrap_or(0);
            let (kiss, host_configs): (Vec<_>, Vec<_>) = configs
                .iter()
                .cloned()
                .partition(|config| *wa8ded != Some(config.port));
            let mut actions = if let Some(sessions) = sessions.as_mut() {
                sessions.command(SessionCommand::Configure(kiss), Instant::now())
            } else {
                Vec::new()
            };
            match host.command(SessionCommand::Configure(host_configs)) {
                Ok(raw) => {
                    for command in raw {
                        if driver_commands.send(command).await.is_err() {
                            return actions;
                        }
                    }
                }
                Err(reason) => actions.push(Action::Event(SessionEvent::Error {
                    channel: None,
                    reason,
                })),
            }
            return actions;
        }
    }
    if modem.host_command(host, &command) {
        let channel = command_channel(&command);
        match host.command(command) {
            Ok(raw) => {
                for command in raw {
                    if driver_commands.send(command).await.is_err() {
                        return Vec::new();
                    }
                }
                Vec::new()
            }
            Err(reason) => vec![Action::Event(SessionEvent::Error { channel, reason })],
        }
    } else if let Some(sessions) = sessions.as_mut() {
        sessions.command(command, Instant::now())
    } else {
        vec![Action::Event(SessionEvent::Error {
            channel: command_channel(&command),
            reason: "no KISS radio is loaded".into(),
        })]
    }
}

#[derive(Default)]
struct HostSessions {
    configs: BTreeMap<u8, ChannelConfig>,
    pending: BTreeMap<u8, (String, Vec<String>)>,
    connected: BTreeMap<u8, String>,
    outgoing: BTreeSet<u8>,
    /// Radio port this adapter will accept. Plain WA8DED stays on 0.
    allowed_port: u8,
}

impl HostSessions {
    fn incoming_limit(&self) -> TncCommand {
        host_frame(
            0,
            format!(
                "Y {}",
                self.configs.keys().next_back().copied().unwrap_or(0)
            )
            .into_bytes(),
        )
    }

    fn restore_after(&self, command: &TncCommand) -> Vec<TncCommand> {
        let payload = match command {
            TncCommand::HostFrame { channel: 0, data } => data.as_slice(),
            TncCommand::TerminalLine(line) => line.trim().trim_start_matches('\x1b').as_bytes(),
            _ => return Vec::new(),
        };
        // Global I/F/N/O reset the identities of idle link blocks in TheFirmware.
        if !matches!(
            payload.first().map(u8::to_ascii_uppercase),
            Some(b'I' | b'F' | b'N' | b'O')
        ) || payload[1..].iter().all(u8::is_ascii_whitespace)
        {
            return Vec::new();
        }
        self.configs
            .values()
            .filter(|c| {
                !self.pending.contains_key(&c.channel) && !self.connected.contains_key(&c.channel)
            })
            .map(|c| host_frame(c.channel, format!("I {}", c.local).into_bytes()))
            .collect()
    }

    fn command(&mut self, command: SessionCommand) -> Result<Vec<TncCommand>, String> {
        let mut raw = Vec::new();
        match command {
            SessionCommand::Unproto { .. } | SessionCommand::UnprotoBroadcast { .. } => {
                return Err("structured unproto is currently implemented for KISS only".into())
            }
            SessionCommand::Configure(configs) => {
                let configs = validate_configs(configs)?;
                if configs.values().any(|c| c.port != self.allowed_port) {
                    return Err(
                        "this hostmode adapter has no verified multi-radio port selector".into(),
                    );
                }
                if configs.keys().any(|&ch| ch > 10) {
                    return Err("TNC2 hostmode supports logical channels 1..10".into());
                }
                for ch in self.pending.keys().chain(self.connected.keys()) {
                    if self.configs.get(ch) != configs.get(ch) {
                        return Err(format!("ch{ch}: disconnect before changing its identity"));
                    }
                }
                let changed = self.configs != configs;
                if changed {
                    raw.push(host_frame(0, b"Y 0".to_vec()));
                }
                for c in configs.values() {
                    if self.configs.get(&c.channel) != Some(c) {
                        raw.push(host_frame(c.channel, format!("I {}", c.local).into_bytes()));
                    }
                }
                self.configs = configs;
                if changed {
                    raw.push(self.incoming_limit());
                }
            }
            SessionCommand::Connect {
                channel,
                port,
                local,
                remote,
                via,
            } => {
                let config = self
                    .configs
                    .get(&channel)
                    .ok_or_else(|| format!("ch{channel}: no session configuration"))?;
                if config.port != port || config.local != canonical_call(&local)? {
                    return Err(format!(
                        "ch{channel}: requested endpoint does not match session configuration"
                    ));
                }
                if self.pending.contains_key(&channel) || self.connected.contains_key(&channel) {
                    return Err(format!("ch{channel}: already in use"));
                }
                let remote = canonical_call(&remote)?;
                let via = validate_via(via)?;
                let command = format!("C {remote} {}", via.join(" "))
                    .trim_end()
                    .as_bytes()
                    .to_vec();
                self.pending.insert(channel, (remote, via));
                self.outgoing.insert(channel);
                raw.push(host_frame(channel, command));
            }
            SessionCommand::Disconnect { channel } => {
                raw.push(host_frame(channel, b"D".to_vec()));
            }
            SessionCommand::Send { channel, data, id } => {
                if id.is_some() {
                    return Err(
                        "RF delivery receipts are not yet verified for hostmode file transfers"
                            .into(),
                    );
                }
                if data.is_empty() || data.len() > 256 {
                    return Err("hostmode payload must contain 1..=256 bytes".into());
                }
                if channel != 0 && !self.connected.contains_key(&channel) {
                    return Err(format!("ch{channel}: no established hostmode connection"));
                }
                raw.push(TncCommand::HostData { channel, data });
            }
        }
        Ok(raw)
    }

    fn event(&mut self, event: TncEvent) -> (Option<TncEvent>, Vec<Action>) {
        let TncEvent::HostFrame {
            mut channel,
            code,
            ref payload,
        } = event
        else {
            return (Some(event), Vec::new());
        };
        let text = String::from_utf8_lossy(payload);
        let upper = text.to_ascii_uppercase();
        if code == HostCode::Error {
            self.pending.remove(&channel);
            self.outgoing.remove(&channel);
            return (
                None,
                vec![Action::Event(SessionEvent::Error {
                    channel: (channel != 0).then_some(channel),
                    reason: format!("TNC2 ch{channel}: {}", text.trim()),
                })],
            );
        }
        let status = code == HostCode::LinkStatus;
        if channel == 0 && status {
            channel = tagged_channel(&text).unwrap_or(0);
        }
        if code == HostCode::Data && channel != 0 && !self.configs.contains_key(&channel) {
            return (
                None,
                vec![Action::Warning(format!(
                    "ch{channel}: data received before hostmode channel configuration"
                ))],
            );
        }
        if channel == 0 || !self.configs.contains_key(&channel) {
            return (Some(event), Vec::new());
        }
        if status {
            if [
                "DISCONNECTED",
                "LINK FAIL",
                "BUSY FROM",
                "BUSY FM",
                "FAILURE WITH",
                "RETRY OUT",
                "NO ANSWER",
            ]
            .iter()
            .any(|s| upper.contains(s))
            {
                self.pending.remove(&channel);
                self.connected.remove(&channel);
                self.outgoing.remove(&channel);
                return (
                    None,
                    vec![Action::Event(SessionEvent::Disconnected {
                        channel,
                        reason: text.trim().into(),
                    })],
                );
            }
            if let Some(pos) = upper.find("CONNECTED TO ") {
                let remote = text[pos + "CONNECTED TO ".len()..]
                    .split_whitespace()
                    .next()
                    .unwrap_or("")
                    .trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '-');
                let remote = match canonical_call(remote) {
                    Ok(remote) => remote,
                    Err(err) => {
                        return (
                            None,
                            vec![Action::Warning(format!("hostmode link status: {err}"))],
                        )
                    }
                };
                if self
                    .pending
                    .get(&channel)
                    .is_some_and(|(target, _)| target != &remote)
                {
                    self.pending.remove(&channel);
                    self.outgoing.remove(&channel);
                    return (
                        None,
                        vec![
                            Action::HostCommand {
                                channel,
                                data: b"D".to_vec(),
                            },
                            Action::Event(SessionEvent::Error {
                                channel: Some(channel),
                                reason: format!(
                                    "ch{channel}: TNC connected to an unexpected endpoint {remote}"
                                ),
                            }),
                        ],
                    );
                }
                if self.connected.get(&channel) == Some(&remote) {
                    return (None, Vec::new());
                }
                let via = self
                    .pending
                    .remove(&channel)
                    .map(|(_, via)| via)
                    .unwrap_or_default();
                self.connected.insert(channel, remote.clone());
                let config = &self.configs[&channel];
                return (
                    None,
                    vec![Action::Event(SessionEvent::Connected {
                        channel,
                        port: config.port,
                        local: config.local.clone(),
                        remote,
                        via,
                        outgoing: self.outgoing.contains(&channel),
                    })],
                );
            }
        }
        if code == HostCode::Data {
            let mut actions = Vec::new();
            if let Some(remote) = self.connected.get(&channel) {
                actions.push(Action::Event(SessionEvent::Data {
                    channel,
                    local: self.configs[&channel].local.clone(),
                    remote: remote.clone(),
                    data: payload.clone(),
                }));
                return (None, actions);
            }
            return (
                None,
                vec![Action::Warning(format!(
                    "ch{channel}: data received without a known hostmode connection"
                ))],
            );
        }
        (Some(event), Vec::new())
    }

    fn close(&mut self, reason: &str) -> Vec<Action> {
        let channels: BTreeSet<_> = self
            .connected
            .keys()
            .chain(self.pending.keys())
            .copied()
            .collect();
        self.pending.clear();
        self.connected.clear();
        self.outgoing.clear();
        self.configs.clear();
        channels
            .into_iter()
            .map(|channel| {
                Action::Event(SessionEvent::Disconnected {
                    channel,
                    reason: reason.into(),
                })
            })
            .collect()
    }
}

fn host_frame(channel: u8, data: Vec<u8>) -> TncCommand {
    TncCommand::HostFrame { channel, data }
}

fn tagged_channel(text: &str) -> Option<u8> {
    let text = text.trim_start();
    let (text, end) = if let Some(rest) = text.strip_prefix('(') {
        (rest, ')')
    } else {
        (text, ':')
    };
    let len = text.bytes().take_while(u8::is_ascii_digit).count();
    if len == 0 || text.as_bytes().get(len).copied()? != end as u8 {
        return None;
    }
    text[..len].parse().ok()
}

