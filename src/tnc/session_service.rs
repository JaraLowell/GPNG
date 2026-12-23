//! Adapts the common session API to raw KISS/BayCom or TNC-owned hostmode links.
//!
//! A pure WA8DED link does not build the KISS session machine and does not
//! wake its 20 ms timer. APRS still arrives as monitor frames and is decoded
//! in the UI, so it does not depend on the KISS driver being started.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use tokio::sync::mpsc;

use crate::config::{HostProtocol, TncConfig};

use super::sabm_dedup::{Accepted, Owner, SabmDedup};
use super::session::{
    air_call_for_pair_reserved, canonical_call, command_channel, occupied_ssid, same_endpoint,
    steer, validate_configs, validate_via, Action, ChannelConfig, KissSessions, SessionCommand,
    SessionEvent, Settings, MODEM_CHANNEL_MAX,
};
use super::{HostCode, TncCommand, TncEvent};

pub(super) async fn run(
    config: TncConfig,
    mut commands: mpsc::Receiver<TncCommand>,
    events: mpsc::Sender<TncEvent>,
    driver_commands: mpsc::Sender<TncCommand>,
    mut driver_events: mpsc::Receiver<TncEvent>,
    dedup: SabmDedup,
) {
    let modem = Modem::from_config(&config);
    let mut sessions = if modem.runs_kiss() {
        let mut sessions =
            KissSessions::with_dedup(Settings::from_config(&config), dedup.clone(), Owner::Radio);
        if modem.is_switch() {
            sessions.listen_on_every_kiss_port();
        }
        Some(sessions)
    } else {
        None
    };
    let mut host = HostSessions {
        dedup,
        modem_max: config.modem_max(),
        ..HostSessions::default()
    };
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
                        if let TncCommand::PinRadio {
                            ref local,
                            ref remote,
                            port,
                        } = command
                        {
                            if modem.runs_kiss() {
                                kiss(&mut sessions).pin_radio(local, remote, port);
                            }
                        }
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
                            sessions.credit_transmit(port, frame, Instant::now());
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
                        // The monitor lists this frame on the radio that heard it,
                        // including when the call pair is already linked elsewhere.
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
                        let mut actions = Vec::new();
                        if phase == super::LinkPhase::Off {
                            actions.extend(modem_off_actions(
                                &config,
                                &modem,
                                index,
                                &mut sessions,
                                &mut host,
                            ));
                        }
                        if events.send(event).await.is_err() {
                            break;
                        }
                        actions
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
                Action::Digipeat { port, frame } => TncEvent::Digipeat { port, frame },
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

fn modem_off_actions(
    config: &TncConfig,
    modem: &Modem,
    index: u8,
    sessions: &mut Option<KissSessions>,
    host: &mut HostSessions,
) -> Vec<Action> {
    let reason = "modem off";
    match config.protocol_kind() {
        HostProtocol::Kiss | HostProtocol::Baycom => sessions
            .as_mut()
            .filter(|_| modem.runs_kiss())
            .map(|sessions| sessions.close(reason))
            .unwrap_or_default(),
        HostProtocol::Wa8ded => {
            if modem.runs_host() {
                host.close(reason)
            } else {
                Vec::new()
            }
        }
        HostProtocol::Tfpcx => {
            let Ok(links) = config.validated_links() else {
                return Vec::new();
            };
            let Some(link) = links.get(usize::from(index)) else {
                return Vec::new();
            };
            if link.is_wa8ded() {
                host.close(reason)
            } else if let Some(sessions) = sessions.as_mut().filter(|_| modem.runs_kiss()) {
                let ports: BTreeSet<u8> = link.ports.iter().copied().collect();
                sessions.close_on(&ports, reason)
            } else {
                Vec::new()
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
        match self {
            Self::Host => true,
            Self::Switch { wa8ded, .. } => wa8ded.is_some(),
            Self::Kiss => false,
        }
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
                SessionCommand::Disconnect { channel }
                | SessionCommand::Send { channel, .. }
                | SessionCommand::SetRxBusy { channel, .. } => host.holds(*channel),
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

/// Idle GUI channels are offered to every TFPCX radio. A channel already up
/// on one radio is marked taken on the others. WA8DED is handed its own port
/// number; the modem's hardware channels are mapped afterwards and are not
/// the GUI channel numbers. `elsewhere` on the incoming config means iNET.
fn share_switch_channels(
    wa8ded: u8,
    configs: &[ChannelConfig],
    kiss_holds: &BTreeSet<u8>,
    host_holds: &BTreeSet<u8>,
) -> (Vec<ChannelConfig>, Vec<ChannelConfig>) {
    let mut kiss = Vec::with_capacity(configs.len());
    let mut host = Vec::with_capacity(configs.len());
    for config in configs {
        let mut kiss_cfg = config.clone();
        kiss_cfg.elsewhere = config.elsewhere || host_holds.contains(&config.channel);
        kiss.push(kiss_cfg);
        let mut host_cfg = config.clone();
        host_cfg.port = wa8ded;
        host_cfg.elsewhere = config.elsewhere || kiss_holds.contains(&config.channel);
        host.push(host_cfg);
    }
    (kiss, host)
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
            let kiss_holds = sessions
                .as_ref()
                .map(KissSessions::held_channels)
                .unwrap_or_default();
            let host_holds = host.held_channels();
            // No WA8DED radio: the KISS sessions own every channel. Programming
            // a hostmode modem here makes TFPCX warn once per I/Y command.
            let (kiss, host_configs) = if let Some(wa8ded_port) = *wa8ded {
                host.allowed_port = wa8ded_port;
                share_switch_channels(wa8ded_port, configs, &kiss_holds, &host_holds)
            } else {
                (configs.clone(), Vec::new())
            };
            let mut actions = if let Some(sessions) = sessions.as_mut() {
                sessions.command(SessionCommand::Configure(kiss), Instant::now())
            } else {
                Vec::new()
            };
            if wa8ded.is_none() {
                return actions;
            }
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

struct HostSessions {
    dedup: SabmDedup,
    configs: BTreeMap<u8, ChannelConfig>,
    pending: BTreeMap<u8, (String, Vec<String>)>,
    connected: BTreeMap<u8, String>,
    outgoing: BTreeSet<u8>,
    /// Radio port this adapter will accept. Plain WA8DED stays on 0.
    allowed_port: u8,
    /// GUI channel -> WA8DED channel. The modem's numbers are not the GUI's.
    tnc_of_ui: BTreeMap<u8, u8>,
    /// Callsign last programmed on a WA8DED channel.
    call_on_tnc: BTreeMap<u8, String>,
    /// Modem channels kept on a callsign whose GUI channels are all in use,
    /// so a new call can be answered with "no free channel".
    parked: BTreeSet<u8>,
    /// Last `Y` value sent. `0` means incoming is closed.
    y_limit: u8,
    /// Hardware channels this modem may use (`1..=MODEM_CHANNEL_MAX`).
    modem_max: u8,
}

impl Default for HostSessions {
    fn default() -> Self {
        Self {
            dedup: SabmDedup::default(),
            configs: BTreeMap::new(),
            pending: BTreeMap::new(),
            connected: BTreeMap::new(),
            outgoing: BTreeSet::new(),
            allowed_port: 0,
            tnc_of_ui: BTreeMap::new(),
            call_on_tnc: BTreeMap::new(),
            parked: BTreeSet::new(),
            y_limit: 0,
            modem_max: MODEM_CHANNEL_MAX,
        }
    }
}

impl HostSessions {
    fn ui_of_tnc(&self, tnc: u8) -> Option<u8> {
        self.tnc_of_ui
            .iter()
            .find_map(|(&ui, &hardware)| (hardware == tnc).then_some(ui))
    }

    fn tnc_busy(&self, tnc: u8) -> bool {
        self.parked.contains(&tnc) || self.tnc_of_ui.values().any(|hardware| *hardware == tnc)
    }

    fn tnc_for(&self, ui: u8) -> Option<u8> {
        self.tnc_of_ui.get(&ui).copied()
    }

    fn live(&self, ui: u8) -> bool {
        self.holds(ui)
    }

    fn holds(&self, ui: u8) -> bool {
        self.connected.contains_key(&ui) || self.pending.contains_key(&ui)
    }

    fn held_channels(&self) -> BTreeSet<u8> {
        self.connected
            .keys()
            .chain(self.pending.keys())
            .copied()
            .collect()
    }

    /// Modem channel for a GUI channel. Live circuits keep theirs; a free GUI
    /// channel takes the lowest free modem channel, which may not be the same number.
    fn claim_tnc(&mut self, ui: u8) -> Result<u8, String> {
        if let Some(tnc) = self.tnc_of_ui.get(&ui).copied() {
            return Ok(tnc);
        }
        if let Some(tnc) = (1..=self.modem_max).find(|channel| !self.tnc_busy(*channel)) {
            self.tnc_of_ui.insert(ui, tnc);
            return Ok(tnc);
        }
        let tnc = self
            .parked
            .iter()
            .copied()
            .next()
            .ok_or_else(|| "no free TNC channel".to_string())?;
        self.parked.remove(&tnc);
        self.tnc_of_ui.insert(ui, tnc);
        Ok(tnc)
    }

    fn program(&mut self, tnc: u8, local: &str, raw: &mut Vec<TncCommand>) {
        if self.call_on_tnc.get(&tnc).map(String::as_str) != Some(local) {
            raw.push(host_frame(tnc, format!("I {local}").into_bytes()));
        }
        self.call_on_tnc.insert(tnc, local.to_string());
    }

    /// Point each GUI channel this radio may answer at a modem channel, and
    /// program that modem channel with the GUI channel's callsign. A callsign
    /// whose GUI channels are all in use keeps one modem channel so the TNC
    /// can still answer, and that circuit is refused.
    fn align(&mut self) -> Vec<TncCommand> {
        let idle: Vec<u8> = self
            .tnc_of_ui
            .keys()
            .copied()
            .filter(|ui| !self.live(*ui))
            .collect();
        for ui in idle {
            self.tnc_of_ui.remove(&ui);
        }
        self.parked.clear();
        let wanted: Vec<(u8, String)> = self
            .configs
            .values()
            .filter(|config| !config.elsewhere && !self.live(config.channel))
            .map(|config| (config.channel, config.local.clone()))
            .collect();
        let mut raw = Vec::new();
        for (ui, local) in wanted {
            let Some(tnc) = (1..=self.modem_max).find(|channel| !self.tnc_busy(*channel)) else {
                break;
            };
            self.tnc_of_ui.insert(ui, tnc);
            self.program(tnc, &local, &mut raw);
        }
        let covered: BTreeSet<String> = self
            .tnc_of_ui
            .iter()
            .filter_map(|(&ui, &tnc)| {
                self.call_on_tnc
                    .get(&tnc)
                    .cloned()
                    .or_else(|| self.configs.get(&ui).map(|config| config.local.clone()))
            })
            .collect();
        let mut calls: Vec<String> = self
            .configs
            .values()
            .map(|config| config.local.clone())
            .collect();
        calls.sort();
        calls.dedup();
        for call in calls {
            if covered.contains(&call) {
                continue;
            }
            let Some(tnc) = (1..=self.modem_max).find(|channel| !self.tnc_busy(*channel)) else {
                break;
            };
            self.parked.insert(tnc);
            self.program(tnc, &call, &mut raw);
        }
        raw
    }

    /// GUI channel for a modem channel. A live circuit keeps its GUI channel.
    /// A new inbound always takes the lowest free GUI slot with that callsign.
    fn place(&mut self, tnc: u8) -> Option<u8> {
        let call = self.call_on_tnc.get(&tnc).cloned()?;
        if let Some(ui) = self.ui_of_tnc(tnc) {
            if self.live(ui) {
                return Some(ui);
            }
            // Idle pre-maps are soft parking only — drop them so steer can
            // pick the first free GUI slot (often a lower number than this TNC).
            self.tnc_of_ui.remove(&ui);
        }
        let ui = self.steer_ui(&call)?;
        let stale: Vec<u8> = self
            .tnc_of_ui
            .iter()
            .filter(|(&ui, &hardware)| hardware == tnc && !self.live(ui))
            .map(|(&ui, _)| ui)
            .collect();
        for ui in stale {
            self.tnc_of_ui.remove(&ui);
        }
        // This GUI may have been soft-mapped to another idle TNC channel.
        if let Some(old) = self.tnc_of_ui.get(&ui).copied() {
            if old != tnc && !self.live(ui) {
                self.tnc_of_ui.remove(&ui);
            }
        }
        self.parked.remove(&tnc);
        self.tnc_of_ui.insert(ui, tnc);
        Some(ui)
    }

    /// Terminal channel that answers as `local`, skipping live channels only.
    fn steer_ui(&self, local: &str) -> Option<u8> {
        let busy: Vec<u8> = self
            .connected
            .keys()
            .chain(self.pending.keys())
            .copied()
            .collect();
        steer(
            self.configs.values(),
            |channel| busy.contains(&channel),
            local,
        )
        .map(|config| config.channel)
    }

    /// Reclaim a hardware channel that has no live GUI owner (ghost lock).
    fn reclaim_tnc(&mut self, tnc: u8) -> Vec<TncCommand> {
        self.parked.remove(&tnc);
        let stale: Vec<u8> = self
            .tnc_of_ui
            .iter()
            .filter(|(&ui, &hardware)| hardware == tnc && !self.live(ui))
            .map(|(&ui, _)| ui)
            .collect();
        for ui in stale {
            self.tnc_of_ui.remove(&ui);
        }
        let mut raw = self.align();
        let limit = self
            .tnc_of_ui
            .values()
            .copied()
            .chain(self.parked.iter().copied())
            .max()
            .unwrap_or(0);
        if self.y_limit != limit {
            raw.push(host_frame(0, format!("Y {limit}").into_bytes()));
            self.y_limit = limit;
        }
        raw
    }

    /// Live `(our call, their call)` pairs on this hostmode radio only.
    fn pair_circuits(&self, except: u8) -> Vec<(String, String)> {
        let mut circuits = Vec::new();
        for (&channel, remote) in self.connected.iter().chain(
            self.pending
                .iter()
                .map(|(channel, (remote, _))| (channel, remote)),
        ) {
            if channel == except {
                continue;
            }
            let Some(local) = self
                .configs
                .get(&channel)
                .map(|config| config.local.clone())
            else {
                continue;
            };
            circuits.push((local, remote.clone()));
        }
        circuits
    }

    /// Dedicated channel SSIDs for `pool` (e.g. user-named `MYCALL-1` / `-10`).
    fn reserved_ssids(&self, pool: &str) -> Vec<u8> {
        self.configs
            .values()
            .filter(|config| !config.elsewhere)
            .filter_map(|config| {
                if config.local.eq_ignore_ascii_case(pool) {
                    return None;
                }
                occupied_ssid(&config.local, pool)
            })
            .collect()
    }

    fn incoming_limit(&self) -> TncCommand {
        host_frame(0, format!("Y {}", self.y_limit).into_bytes())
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
                !c.elsewhere
                    && !self.pending.contains_key(&c.channel)
                    && !self.connected.contains_key(&c.channel)
                    && self.tnc_of_ui.contains_key(&c.channel)
            })
            .filter_map(|c| {
                self.tnc_for(c.channel)
                    .map(|tnc| host_frame(tnc, format!("I {}", c.local).into_bytes()))
            })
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
                // GUI may be 1..=16; hardware stays within modem_max via align/Y.
                for ch in self.pending.keys().chain(self.connected.keys()) {
                    match (self.configs.get(ch), configs.get(ch)) {
                        (Some(old), Some(new)) if same_endpoint(old, new) => {}
                        _ => {
                            return Err(format!("ch{ch}: disconnect before changing its identity"));
                        }
                    }
                }
                let changed = self.configs.len() != configs.len()
                    || self.configs.iter().any(|(channel, old)| {
                        configs
                            .get(channel)
                            .is_none_or(|new| !same_endpoint(old, new))
                    });
                if changed {
                    raw.push(host_frame(0, b"Y 0".to_vec()));
                    self.y_limit = 0;
                }
                self.configs = configs;
                raw.extend(self.align());
                let limit = self
                    .tnc_of_ui
                    .values()
                    .copied()
                    .chain(self.parked.iter().copied())
                    .max()
                    .unwrap_or(0);
                if self.y_limit != limit {
                    raw.push(host_frame(0, format!("Y {limit}").into_bytes()));
                    self.y_limit = limit;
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
                if config.elsewhere
                    || self.pending.contains_key(&channel)
                    || self.connected.contains_key(&channel)
                {
                    return Err(format!("ch{channel}: already in use"));
                }
                let remote = canonical_call(&remote)?;
                let via = validate_via(via)?;
                let programmed = config.local.clone();
                let command = format!("C {remote} {}", via.join(" "))
                    .trim_end()
                    .as_bytes()
                    .to_vec();
                let tnc = self.claim_tnc(channel)?;
                if self.call_on_tnc.get(&tnc) != Some(&programmed) {
                    raw.push(host_frame(tnc, format!("I {programmed}").into_bytes()));
                    self.call_on_tnc.insert(tnc, programmed);
                }
                self.pending.insert(channel, (remote, via));
                self.outgoing.insert(channel);
                raw.push(host_frame(tnc, command));
            }
            SessionCommand::Disconnect { channel } => {
                let tnc = self
                    .tnc_for(channel)
                    .ok_or_else(|| format!("ch{channel}: no modem channel"))?;
                raw.push(host_frame(tnc, b"D".to_vec()));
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
                let tnc = if channel == 0 {
                    0
                } else {
                    self.tnc_for(channel)
                        .ok_or_else(|| format!("ch{channel}: no modem channel"))?
                };
                raw.push(TncCommand::HostData { channel: tnc, data });
            }
            SessionCommand::SetRxBusy { .. } => {
                // WA8DED TNC owns AX.25 flow control; hostmode has no RNR remap.
            }
        }
        Ok(raw)
    }

    fn event(&mut self, event: TncEvent) -> (Option<TncEvent>, Vec<Action>) {
        let TncEvent::HostFrame {
            mut channel,
            code,
            payload,
        } = event
        else {
            return (Some(event), Vec::new());
        };
        let text = String::from_utf8_lossy(&payload).into_owned();
        let upper = text.to_ascii_uppercase();
        if code == HostCode::Error {
            let Some(ui) = self.ui_of_tnc(channel) else {
                return (
                    None,
                    vec![Action::Warning(format!(
                        "WA8DED channel {channel}: {}",
                        text.trim()
                    ))],
                );
            };
            self.pending.remove(&ui);
            self.outgoing.remove(&ui);
            self.tnc_of_ui.remove(&ui);
            return (
                None,
                vec![Action::Event(SessionEvent::Error {
                    channel: (ui != 0).then_some(ui),
                    reason: format!("TNC2 ch{ui}: {}", text.trim()),
                })],
            );
        }
        let status = code == HostCode::LinkStatus;
        if channel == 0 && status {
            channel = tagged_channel(&text).unwrap_or(0);
        }
        let tnc = channel;
        let connecting = status && upper.contains("CONNECTED TO ");
        let ending = status
            && [
                "DISCONNECTED",
                "LINK FAIL",
                "BUSY FROM",
                "BUSY FM",
                "FAILURE WITH",
                "RETRY OUT",
                "NO ANSWER",
            ]
            .iter()
            .any(|s| upper.contains(s));
        if let Some(ui) = self.ui_of_tnc(tnc) {
            channel = ui;
        } else if !connecting {
            // Channel 0 is the modem's command and monitor channel.
            if tnc == 0 {
                return (
                    Some(TncEvent::HostFrame {
                        channel: 0,
                        code,
                        payload,
                    }),
                    Vec::new(),
                );
            }
            if code == HostCode::Data {
                return (
                    None,
                    vec![Action::Warning(format!(
                        "WA8DED channel {tnc}: data with no GUI channel"
                    ))],
                );
            }
            // Unmapped link-status still reaches the monitor, and ending
            // statuses reclaim a ghost-locked modem channel.
            let mut actions = Vec::new();
            if ending && tnc >= 1 && tnc <= self.modem_max {
                for cmd in self.reclaim_tnc(tnc) {
                    if let TncCommand::HostFrame { channel, data } = cmd {
                        actions.push(Action::HostCommand { channel, data });
                    }
                }
            }
            return (
                Some(TncEvent::HostFrame {
                    channel: tnc,
                    code,
                    payload,
                }),
                actions,
            );
        }
        if !connecting && (channel == 0 || !self.configs.contains_key(&channel)) {
            return (
                Some(TncEvent::HostFrame {
                    channel,
                    code,
                    payload,
                }),
                Vec::new(),
            );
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
                let ours = self.connected.contains_key(&channel)
                    || self.pending.contains_key(&channel)
                    || self.tnc_of_ui.contains_key(&channel);
                self.pending.remove(&channel);
                self.connected.remove(&channel);
                self.outgoing.remove(&channel);
                self.tnc_of_ui.remove(&channel);
                if !ours {
                    return (
                        Some(TncEvent::HostFrame {
                            channel,
                            code,
                            payload,
                        }),
                        Vec::new(),
                    );
                }
                let port = self
                    .configs
                    .get(&channel)
                    .map(|config| config.port)
                    .unwrap_or(self.allowed_port);
                return (
                    None,
                    vec![Action::Event(SessionEvent::Disconnected {
                        channel,
                        port,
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
                match self.place(tnc) {
                    Some(ui) => channel = ui,
                    None => {
                        let who = self
                            .call_on_tnc
                            .get(&tnc)
                            .map(String::as_str)
                            .unwrap_or("that callsign");
                        return (
                            None,
                            vec![
                                Action::HostCommand {
                                    channel: tnc,
                                    data: b"D".to_vec(),
                                },
                                Action::Warning(format!("no free channel for {who}")),
                            ],
                        );
                    }
                }
                if !self.configs.contains_key(&channel) {
                    self.tnc_of_ui.remove(&channel);
                    return (
                        None,
                        vec![Action::HostCommand {
                            channel: tnc,
                            data: b"D".to_vec(),
                        }],
                    );
                }
                if self
                    .pending
                    .get(&channel)
                    .is_some_and(|(target, _)| target != &remote)
                {
                    self.pending.remove(&channel);
                    self.outgoing.remove(&channel);
                    self.tnc_of_ui.remove(&channel);
                    return (
                        None,
                        vec![
                            Action::HostCommand {
                                channel: tnc,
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
                let fresh =
                    !self.pending.contains_key(&channel) && !self.connected.contains_key(&channel);
                if fresh {
                    let pool = self
                        .call_on_tnc
                        .get(&tnc)
                        .cloned()
                        .unwrap_or_else(|| self.configs[&channel].local.clone());
                    let dedup = self.dedup.clone();
                    let mut dedup = match dedup.lock() {
                        Ok(guard) => guard,
                        Err(reason) => {
                            self.tnc_of_ui.remove(&channel);
                            return (
                                None,
                                vec![
                                    Action::HostCommand {
                                        channel: tnc,
                                        data: b"D".to_vec(),
                                    },
                                    Action::Warning(reason.into()),
                                ],
                            );
                        }
                    };
                    let now = Instant::now();
                    let host_port = self.configs[&channel].port;
                    if let Some(accepted) = dedup.find(host_port, &remote, &pool, now) {
                        // Another live GUI already has this peer: modem opened a
                        // second circuit — SSID-bump below. Otherwise refuse.
                        let second_qso = self.connected.get(&accepted.channel) == Some(&remote)
                            || self
                                .pending
                                .get(&accepted.channel)
                                .is_some_and(|(peer, _)| peer == &remote);
                        if !second_qso {
                            self.tnc_of_ui.remove(&channel);
                            return (
                                None,
                                vec![
                                    Action::HostCommand {
                                        channel: tnc,
                                        data: b"D".to_vec(),
                                    },
                                    Action::Warning(format!(
                                        "duplicate incoming connection from {remote} on hostmode port"
                                    )),
                                ],
                            );
                        }
                    }
                    if !dedup.has_capacity() {
                        self.tnc_of_ui.remove(&channel);
                        return (
                            None,
                            vec![
                                Action::HostCommand {
                                    channel: tnc,
                                    data: b"D".to_vec(),
                                },
                                Action::Warning("SABM deduplication table is full".into()),
                            ],
                        );
                    }
                    let circuits = self.pair_circuits(channel);
                    let reserved = self.reserved_ssids(&pool);
                    let refs: Vec<(&str, &str)> = circuits
                        .iter()
                        .map(|(ours, theirs)| (ours.as_str(), theirs.as_str()))
                        .collect();
                    let Some(local) = air_call_for_pair_reserved(&pool, &remote, &refs, &reserved)
                    else {
                        self.tnc_of_ui.retain(|_, hardware| *hardware != tnc);
                        return (
                            None,
                            vec![
                                Action::HostCommand {
                                    channel: tnc,
                                    data: b"D".to_vec(),
                                },
                                Action::Warning(format!("no free channel for {pool}")),
                            ],
                        );
                    };
                    if local != pool {
                        if let Some(config) = self.configs.get_mut(&channel) {
                            config.local = local;
                        }
                    }
                    dedup.record(
                        host_port,
                        &remote,
                        &pool,
                        Accepted {
                            owner: Owner::Host,
                            port: host_port,
                            channel,
                            at: now,
                        },
                    );
                }
                let via = self
                    .pending
                    .remove(&channel)
                    .map(|(_, via)| via)
                    .unwrap_or_default();
                self.connected.insert(channel, remote.clone());
                let config = &self.configs[&channel];
                let local = config.local.clone();
                return (
                    None,
                    vec![Action::Event(SessionEvent::Connected {
                        channel,
                        port: config.port,
                        local,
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
        (
            Some(TncEvent::HostFrame {
                channel,
                code,
                payload,
            }),
            Vec::new(),
        )
    }

    fn close(&mut self, reason: &str) -> Vec<Action> {
        let channels: Vec<(u8, u8)> = self
            .connected
            .keys()
            .chain(self.pending.keys())
            .copied()
            .map(|channel| {
                let port = self
                    .configs
                    .get(&channel)
                    .map(|config| config.port)
                    .unwrap_or(self.allowed_port);
                (channel, port)
            })
            .collect();
        self.pending.clear();
        self.connected.clear();
        self.outgoing.clear();
        self.tnc_of_ui.clear();
        self.call_on_tnc.clear();
        self.parked.clear();
        self.configs.clear();
        self.y_limit = 0;
        channels
            .into_iter()
            .map(|(channel, port)| {
                Action::Event(SessionEvent::Disconnected {
                    channel,
                    port,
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

#[cfg(test)]
mod channel_map {
    use std::collections::BTreeMap;
    use std::time::Instant;

    use super::super::ax25;
    use super::{
        share_switch_channels, Action, ChannelConfig, HostCode, HostSessions, KissSessions, Modem,
        SessionCommand, SessionEvent, Settings, TncEvent,
    };
    use crate::config::{TncConfig, TncLink};

    const KISS: u8 = 1;
    const BAYCOM: u8 = 2;
    const WA8DED: u8 = 3;
    const INET: u8 = crate::tnc::mqtt::MQTT_PORT;

    #[tokio::test]
    async fn single_kiss_and_tfpcx_accept_direct_connect_and_data() {
        for switch in [false, true] {
            for outgoing in [false, true] {
                let port = if switch { 7 } else { 0 };
                let mut cfg = TncConfig::default();
                cfg.protocol = if switch { "tfpcx" } else { "kiss" }.into();
                if switch {
                    cfg.links = vec![crate::config::TncLink {
                        protocol: "kiss".into(),
                        ports: vec![3, 7],
                        serial_port: "COM1".into(),
                        ..Default::default()
                    }];
                    cfg.validated_links().unwrap();
                }
                let (commands, command_rx) = tokio::sync::mpsc::channel(32);
                let (events, mut event_rx) = tokio::sync::mpsc::channel(32);
                let (driver_commands, mut driver_rx) = tokio::sync::mpsc::channel(32);
                let (driver_events, driver_event_rx) = tokio::sync::mpsc::channel(32);
                let task = tokio::spawn(super::run(
                    cfg,
                    command_rx,
                    events,
                    driver_commands,
                    driver_event_rx,
                    super::SabmDedup::default(),
                ));
                commands
                    .send(super::TncCommand::Session(SessionCommand::Configure(vec![
                        ChannelConfig {
                            channel: 1,
                            port,
                            local: "NL0MSK".into(),
                            elsewhere: false,
                            peer: None,
                        },
                    ])))
                    .await
                    .unwrap();
                commands.send(super::TncCommand::QueryTiming).await.unwrap();
                assert!(matches!(
                    driver_rx.recv().await,
                    Some(super::TncCommand::QueryTiming)
                ));

                if outgoing {
                    commands
                        .send(super::TncCommand::Session(SessionCommand::Connect {
                            channel: 1,
                            port,
                            local: "NL0MSK".into(),
                            remote: "NL1AS".into(),
                            via: Vec::new(),
                        }))
                        .await
                        .unwrap();
                    let sent = driver_rx.recv().await.unwrap();
                    assert!(
                        matches!(sent, super::TncCommand::HostFrame { channel, ref data }
                        if channel == port && ax25::parse_frame(data).unwrap().kind == ax25::Ax25FrameType::Sabm)
                    );
                }
                let handshake = if outgoing {
                    ax25::build_ua("NL0MSK", "NL1AS", true)
                } else {
                    ax25::build_sabm("NL0MSK", "NL1AS")
                };
                driver_events
                    .send(TncEvent::HostFrame {
                        channel: port,
                        code: HostCode::Data,
                        payload: handshake,
                    })
                    .await
                    .unwrap();
                tokio::time::timeout(std::time::Duration::from_secs(2), async {
                    loop {
                        if matches!(event_rx.recv().await, Some(TncEvent::Session(SessionEvent::Connected {
                            channel: 1, port: received, ..
                        })) if received == port) {
                            break;
                        }
                    }
                })
                .await
                .unwrap_or_else(|_| panic!("direct handshake failed: switch={switch}, outgoing={outgoing}"));
                if !outgoing {
                    let sent = driver_rx.recv().await.unwrap();
                    assert!(
                        matches!(sent, super::TncCommand::HostFrame { channel, ref data }
                        if channel == port && ax25::parse_frame(data).unwrap().kind == ax25::Ax25FrameType::Ua)
                    );
                }
                driver_events
                    .send(TncEvent::HostFrame {
                        channel: port,
                        code: HostCode::Data,
                        payload: ax25::build_i("NL0MSK", "NL1AS", 0, 0, false, b"hello"),
                    })
                    .await
                    .unwrap();
                tokio::time::timeout(std::time::Duration::from_secs(2), async {
                    loop {
                        if matches!(event_rx.recv().await, Some(TncEvent::Session(SessionEvent::Data {
                            channel: 1, ref data, ..
                        })) if data == b"hello") {
                            break;
                        }
                    }
                })
                .await
                .unwrap_or_else(|_| panic!("incoming data failed: switch={switch}, outgoing={outgoing}"));
                drop(commands);
                drop(driver_events);
                task.await.unwrap();
            }
        }
    }

    #[tokio::test]
    async fn via_frame_waits_for_transport_routing_instead_of_immediate_radio_tx() {
        let mut cfg = TncConfig::default();
        cfg.protocol = "kiss".into();
        let (commands, command_rx) = tokio::sync::mpsc::channel(16);
        let (events, mut event_rx) = tokio::sync::mpsc::channel(16);
        let (driver_commands, mut driver_rx) = tokio::sync::mpsc::channel(16);
        let (driver_events, driver_event_rx) = tokio::sync::mpsc::channel(16);
        let task = tokio::spawn(super::run(
            cfg,
            command_rx,
            events,
            driver_commands,
            driver_event_rx,
            super::SabmDedup::default(),
        ));
        commands
            .send(super::TncCommand::Session(SessionCommand::Configure(vec![
                ChannelConfig {
                    channel: 1,
                    port: 0,
                    local: "NL0MSK".into(),
                    elsewhere: false,
                    peer: None,
                },
            ])))
            .await
            .unwrap();
        commands.send(super::TncCommand::QueryTiming).await.unwrap();
        assert!(matches!(
            driver_rx.recv().await,
            Some(super::TncCommand::QueryTiming)
        ));

        let raw = ax25::build_sabm_via("BEER", "NL6MSK", &["NL0MSK", "NL1AS"]);
        driver_events
            .send(TncEvent::HostFrame {
                channel: 0,
                code: HostCode::Data,
                payload: raw,
            })
            .await
            .unwrap();
        let routed = tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                match event_rx.recv().await {
                    Some(TncEvent::Digipeat { port, frame }) => break (port, frame),
                    Some(_) => {}
                    None => panic!("session service stopped before routing"),
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(routed.0, 0);
        assert_eq!(ax25::parse_frame(&routed.1).unwrap().next_hop(), "NL1AS");
        assert!(
            driver_rx.try_recv().is_err(),
            "must not send a radio copy before routing"
        );
        commands.send(super::TncCommand::Shutdown).await.unwrap();
        assert!(matches!(
            driver_rx.recv().await,
            Some(super::TncCommand::Shutdown)
        ));
        drop(driver_events);
        task.await.unwrap();
    }

    #[test]
    fn hostmode_and_kiss_each_accept_same_pair_on_own_radio() {
        let mut desk = Desk::new();
        let dedup = super::SabmDedup::new(std::time::Duration::from_secs(2));
        desk.kiss =
            KissSessions::with_dedup(Settings::default(), dedup.clone(), super::Owner::Radio);
        desk.kiss.listen_on_every_kiss_port();
        desk.host.dedup = dedup;
        desk.configure();
        let accepted =
            desk.kiss
                .receive(KISS, &ax25::build_sabm("NL0MSK", "NL1AS"), Instant::now());
        let kiss_event = connected(&accepted);
        expect_link(&kiss_event, 1, KISS, "NL0MSK", "NL1AS");
        desk.note(&kiss_event);
        let (modem, host) = desk.host_in("NL1AS", "NL0MSK");
        expect_link(&host, 2, WA8DED, "NL0MSK", "NL1AS");
        assert_ne!(modem, 2, "hardware channel is remapped under the GUI slot");
    }

    #[test]
    fn hostmode_and_inet_each_accept_same_pair_on_own_path() {
        let mut desk = Desk::new();
        let dedup = super::SabmDedup::new(std::time::Duration::from_secs(2));
        desk.inet =
            KissSessions::with_dedup(Settings::default(), dedup.clone(), super::Owner::Inet);
        desk.host.dedup = dedup;
        desk.configure();
        let modem = desk.modem_for("NL0MSK");
        let (_, accepted) = desk.host.event(TncEvent::HostFrame {
            channel: modem,
            code: HostCode::LinkStatus,
            payload: b"CONNECTED TO NL1AS".to_vec(),
        });
        let host_event = connected(&accepted);
        expect_link(&host_event, 1, WA8DED, "NL0MSK", "NL1AS");
        desk.note(&host_event);
        let inet = desk.inet_in("NL1AS", "NL0MSK");
        expect_link(&inet, 2, INET, "NL0MSK", "NL1AS");
    }

    #[test]
    fn wa8ded_inbound_takes_first_free_gui_slot() {
        let mut desk = Desk::new();
        desk.configure();
        // Soft-map parks GUI2↔TNC2. Firmware answering on hardware 2 must still
        // open the first free GUI slot (1), not sticky-map to GUI 2.
        assert_eq!(desk.host.tnc_of_ui.get(&2), Some(&2));
        let (_, actions) = desk.host.event(TncEvent::HostFrame {
            channel: 2,
            code: HostCode::LinkStatus,
            payload: b"CONNECTED TO NL1ACC".to_vec(),
        });
        let event = connected(&actions);
        expect_link(&event, 1, WA8DED, "NL0MSK", "NL1ACC");
        assert_eq!(desk.host.tnc_of_ui.get(&1), Some(&2));
    }

    struct Desk {
        kiss: KissSessions,
        host: HostSessions,
        inet: KissSessions,
        up: BTreeMap<u8, u8>,
        local: BTreeMap<u8, String>,
        peer: BTreeMap<u8, String>,
        pool: BTreeMap<u8, String>,
    }

    impl Desk {
        fn new() -> Self {
            let mut pool = BTreeMap::new();
            for channel in 1..=9 {
                pool.insert(channel, "NL0MSK".to_string());
            }
            pool.insert(10, "NL0MSK-10".to_string());
            let mut kiss = KissSessions::new(Settings::default());
            kiss.listen_on_every_kiss_port();
            let desk = Self {
                kiss,
                host: HostSessions::default(),
                inet: KissSessions::new(Settings::default()),
                up: BTreeMap::new(),
                local: pool.clone(),
                peer: BTreeMap::new(),
                pool,
            };
            let mut desk = desk;
            desk.configure();
            desk
        }

        fn configure(&mut self) {
            let radio: Vec<ChannelConfig> = (1..=10)
                .map(|channel| ChannelConfig {
                    channel,
                    port: self
                        .up
                        .get(&channel)
                        .copied()
                        .filter(|port| *port != INET)
                        .unwrap_or(KISS),
                    local: self.local[&channel].clone(),
                    elsewhere: self.up.get(&channel) == Some(&INET),
                    peer: self.peer.get(&channel).cloned(),
                })
                .collect();
            let kiss_holds = self.kiss.held_channels();
            let host_holds = self.host.held_channels();
            let (kiss, host) = share_switch_channels(WA8DED, &radio, &kiss_holds, &host_holds);
            let actions = self
                .kiss
                .command(SessionCommand::Configure(kiss), Instant::now());
            assert!(
                !actions
                    .iter()
                    .any(|action| matches!(action, Action::Event(SessionEvent::Error { .. }))),
                "kiss configure: {actions:?}"
            );
            self.host.allowed_port = WA8DED;
            self.host
                .command(SessionCommand::Configure(host))
                .expect("wa8ded configure");
            let inet: Vec<ChannelConfig> = (1..=10)
                .map(|channel| ChannelConfig {
                    channel,
                    port: INET,
                    local: self.local[&channel].clone(),
                    elsewhere: self.up.get(&channel).is_some_and(|port| *port != INET),
                    peer: self.peer.get(&channel).cloned(),
                })
                .collect();
            let actions = self
                .inet
                .command(SessionCommand::Configure(inet), Instant::now());
            assert!(
                !actions
                    .iter()
                    .any(|action| matches!(action, Action::Event(SessionEvent::Error { .. }))),
                "inet configure: {actions:?}"
            );
        }

        fn note(&mut self, event: &SessionEvent) {
            let SessionEvent::Connected {
                channel,
                port,
                local,
                remote,
                ..
            } = event
            else {
                panic!("expected connect, got {event:?}");
            };
            self.up.insert(*channel, *port);
            self.local.insert(*channel, local.clone());
            self.peer.insert(*channel, remote.clone());
            self.configure();
        }

        fn kiss_in(&mut self, port: u8, from: &str, to: &str) -> SessionEvent {
            let actions = self
                .kiss
                .receive(port, &ax25::build_sabm(to, from), Instant::now());
            let event = connected(&actions);
            self.note(&event);
            event
        }

        fn inet_in(&mut self, from: &str, to: &str) -> SessionEvent {
            let actions = self
                .inet
                .receive(INET, &ax25::build_sabm(to, from), Instant::now());
            let event = connected(&actions);
            self.note(&event);
            event
        }

        fn kiss_refused(&mut self, port: u8, from: &str, to: &str) {
            let before = self.kiss.held_channels();
            let actions = self
                .kiss
                .receive(port, &ax25::build_sabm(to, from), Instant::now());
            let frame = tx_frame(&actions).expect("a reply frame");
            assert_eq!(frame.kind, ax25::Ax25FrameType::Dm);
            assert!(
                !actions
                    .iter()
                    .any(|action| matches!(action, Action::Event(SessionEvent::Connected { .. }))),
                "a full call must not open another channel: {actions:?}"
            );
            assert_eq!(self.kiss.held_channels(), before);
        }

        /// Hardware channel the TNC would accept this call on: the lowest
        /// modem channel programmed with it that is not already in a circuit.
        fn modem_for(&self, call: &str) -> u8 {
            let busy: Vec<u8> = self
                .host
                .held_channels()
                .iter()
                .filter_map(|gui| self.host.tnc_of_ui.get(gui).copied())
                .collect();
            self.host
                .call_on_tnc
                .iter()
                .find(|(modem, programmed)| {
                    programmed.eq_ignore_ascii_case(call)
                        && !busy.contains(modem)
                        && (self.host.tnc_of_ui.values().any(|mapped| mapped == *modem)
                            || self.host.parked.contains(modem))
                })
                .map(|(modem, _)| *modem)
                .unwrap_or_else(|| panic!("no modem channel for {call}; map {}", self.map_text()))
        }

        fn host_in(&mut self, from: &str, to: &str) -> (u8, SessionEvent) {
            let modem = self.modem_for(to);
            let (passthrough, actions) = self.host.event(TncEvent::HostFrame {
                channel: modem,
                code: HostCode::LinkStatus,
                payload: format!("CONNECTED TO {from}").into_bytes(),
            });
            assert!(passthrough.is_none());
            let event = connected(&actions);
            self.note(&event);
            (modem, event)
        }

        fn map_text(&self) -> String {
            self.host
                .tnc_of_ui
                .iter()
                .map(|(&gui, &modem)| {
                    let call = self
                        .host
                        .call_on_tnc
                        .get(&modem)
                        .map(String::as_str)
                        .unwrap_or("?");
                    format!("{gui}->{modem} {call}")
                })
                .collect::<Vec<_>>()
                .join(", ")
        }
    }

    fn connected(actions: &[Action]) -> SessionEvent {
        let mut found = actions.iter().filter_map(|action| match action {
            Action::Event(event @ SessionEvent::Connected { .. }) => Some(event.clone()),
            _ => None,
        });
        let event = found.next().expect("connected event");
        assert!(found.next().is_none(), "one connect at a time");
        event
    }

    fn tx_frame(actions: &[Action]) -> Option<ax25::Ax25Frame> {
        actions.iter().find_map(|action| match action {
            Action::Transmit { frame, .. } => ax25::parse_frame(frame),
            _ => None,
        })
    }

    fn expect_link(event: &SessionEvent, channel: u8, port: u8, local: &str, remote: &str) {
        match event {
            SessionEvent::Connected {
                channel: got_channel,
                port: got_port,
                local: got_local,
                remote: got_remote,
                outgoing,
                ..
            } => {
                assert_eq!(*got_channel, channel, "gui channel");
                assert_eq!(*got_port, port, "port");
                assert_eq!(got_local, local, "on-air call");
                assert_eq!(got_remote, remote, "peer");
                assert!(!*outgoing);
            }
            other => panic!("expected connect, got {other:?}"),
        }
    }

    #[test]
    fn ten_gui_channels_follow_the_call_on_every_modem() {
        let mut desk = Desk::new();
        // Idle WA8DED hardware matches the GUI only while nothing else is up.
        // Channel 10 is the BBS, so the TNC is told CALL-10 there.
        for channel in 1..=9 {
            assert_eq!(desk.host.tnc_of_ui.get(&channel), Some(&channel));
            assert_eq!(
                desk.host.call_on_tnc.get(&channel).map(String::as_str),
                Some("NL0MSK")
            );
        }
        assert_eq!(desk.host.tnc_of_ui.get(&10), Some(&10));
        assert_eq!(
            desk.host.call_on_tnc.get(&10).map(String::as_str),
            Some("NL0MSK-10")
        );

        let inet = desk.inet_in("NL1ACC", "NL0MSK");
        expect_link(&inet, 1, INET, "NL0MSK", "NL1ACC");
        // GUI 1 is iNET. The TNC must not keep hardware channel 1 as GUI 1.
        assert_eq!(desk.host.tnc_of_ui.get(&1), None);
        assert_eq!(desk.host.tnc_of_ui.get(&2), Some(&1));
        assert_eq!(desk.host.tnc_of_ui.get(&10), Some(&9));
        assert_eq!(
            desk.host.call_on_tnc.get(&9).map(String::as_str),
            Some("NL0MSK-10")
        );

        let kiss = desk.kiss_in(KISS, "NL2ACC", "NL0MSK");
        expect_link(&kiss, 2, KISS, "NL0MSK", "NL2ACC");
        let bay = desk.kiss_in(BAYCOM, "NL3ACC", "NL0MSK");
        expect_link(&bay, 3, BAYCOM, "NL0MSK", "NL3ACC");
        let confirm = ax25::build_rr("NL0MSK", "NL2ACC", 0, true, true);
        desk.kiss.receive(KISS, &confirm, Instant::now());
        // Handshake done on KISS: same peer SABM again is a new QSO as -1.
        let again = desk.kiss_in(KISS, "NL2ACC", "NL0MSK");
        expect_link(&again, 4, KISS, "NL0MSK-1", "NL2ACC");
        // Same station on another radio: own SID space, base call again.
        let other = desk.kiss_in(BAYCOM, "NL2ACC", "NL0MSK");
        expect_link(&other, 5, BAYCOM, "NL0MSK", "NL2ACC");

        let (modem, wa) = desk.host_in("NL4ACC", "NL0MSK");
        expect_link(&wa, 6, WA8DED, "NL0MSK", "NL4ACC");
        assert_ne!(modem, 6, "wa8ded hardware channel is not the gui channel");
        assert_eq!(modem, 1);
        let (modem, wa_again) = desk.host_in("NL4ACC", "NL0MSK");
        expect_link(&wa_again, 7, WA8DED, "NL0MSK-1", "NL4ACC");
        assert_ne!(modem, 7);
        let (modem, bbs) = desk.host_in("NL5BBS", "NL0MSK-10");
        expect_link(&bbs, 10, WA8DED, "NL0MSK-10", "NL5BBS");
        assert_ne!(
            modem, 10,
            "bbs stays gui channel 10, on a lower tnc channel"
        );
        assert_eq!(desk.pool[&10], "NL0MSK-10");

        let confirm = ax25::build_rr("NL0MSK", "NL1ACC", 0, true, true);
        desk.inet.receive(INET, &confirm, Instant::now());
        // Handshake done on iNET: same peer again is a new QSO as -1.
        let inet_again = desk.inet_in("NL1ACC", "NL0MSK");
        expect_link(&inet_again, 8, INET, "NL0MSK-1", "NL1ACC");
        let last = desk.kiss_in(KISS, "NL8ACC", "NL0MSK");
        expect_link(&last, 9, KISS, "NL0MSK", "NL8ACC");
        // Every NL0MSK channel is up. Channel 10 is the BBS and is not a substitute.
        desk.kiss_refused(KISS, "NL7ACC", "NL0MSK");
        assert_eq!(desk.up[&10], WA8DED);
        assert_eq!(desk.local[&10], "NL0MSK-10");
        assert_eq!(desk.up.len(), 10);
    }

    #[test]
    fn incoming_pair_keeps_base_call_across_inet_kiss_and_hostmode() {
        let mut desk = Desk::new();
        let inet = desk.inet_in("NL1ACC", "NL0MSK");
        expect_link(&inet, 1, INET, "NL0MSK", "NL1ACC");

        // Each radio/path has its own SID space — base call again.
        let kiss = desk.kiss_in(KISS, "NL1ACC", "NL0MSK");
        expect_link(&kiss, 2, KISS, "NL0MSK", "NL1ACC");

        let (hardware, host) = desk.host_in("NL1ACC", "NL0MSK");
        expect_link(&host, 3, WA8DED, "NL0MSK", "NL1ACC");
        assert_eq!(
            desk.host.call_on_tnc.get(&hardware).map(String::as_str),
            Some("NL0MSK")
        );

        let another = desk.kiss_in(BAYCOM, "NL1ACC", "NL0MSK");
        expect_link(&another, 4, BAYCOM, "NL0MSK", "NL1ACC");
    }

    #[test]
    fn wa8ded_refuses_a_call_whose_gui_channels_are_on_other_radios() {
        let mut desk = Desk::new();
        for n in 1..=9 {
            let event = desk.kiss_in(KISS, &format!("N{n}ABC"), "NL0MSK");
            expect_link(&event, n, KISS, "NL0MSK", &format!("N{n}ABC"));
        }
        let parked = desk.modem_for("NL0MSK");
        assert!(
            desk.host.parked.contains(&parked),
            "map {}",
            desk.map_text()
        );
        let (passthrough, actions) = desk.host.event(TncEvent::HostFrame {
            channel: parked,
            code: HostCode::LinkStatus,
            payload: b"CONNECTED TO NL9ZZZ".to_vec(),
        });
        assert!(passthrough.is_none());
        assert!(
            actions.iter().any(|action| matches!(
                action,
                Action::HostCommand { channel, data }
                    if *channel == parked && data.as_slice() == b"D"
            )),
            "tnc should be told to refuse: {actions:?}"
        );
        assert!(
            actions.iter().any(|action| matches!(
                action,
                Action::Warning(text) if text.contains("no free channel")
            )),
            "{actions:?}"
        );
        let (modem, bbs) = desk.host_in("NL5BBS", "NL0MSK-10");
        expect_link(&bbs, 10, WA8DED, "NL0MSK-10", "NL5BBS");
        assert_ne!(modem, 10);
        for n in 1..=9 {
            assert_eq!(desk.up[&n], KISS, "channel {n} stays on kiss");
        }
    }

    #[test]
    fn three_kiss_links_do_not_open_a_wa8ded_modem() {
        let mut cfg = TncConfig::default();
        cfg.protocol = "tfpcx".into();
        cfg.links = (0..3)
            .map(|port| TncLink {
                protocol: "kiss".into(),
                ports: vec![port],
                transport: "tcp".into(),
                tcp_host: "127.0.0.1".into(),
                tcp_port: 8100,
                ..TncLink::default()
            })
            .collect();
        let modem = Modem::from_config(&cfg);
        assert!(modem.runs_kiss());
        assert!(!modem.runs_host());
    }
}
