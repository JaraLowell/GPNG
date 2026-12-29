//! TFPCX switch. Up to three KISS or WA8DED modems, each started with the
//! existing driver. Port numbers are rewritten here. The drivers are not modified.
//!
//! A KISS link's hardware ports are 0, 1, … in the order the operator chose.
//! WA8DED stays a single logical port and still receives ordinary hostmode commands.
//!
//! A frame that has to leave on more than one modem is handed to the first
//! modem immediately. Each further modem waits out that transmission, so two
//! transmitters are not keyed together on one supply. The wait is the
//! 1200 bit/s on-air time plus key-up, and at least half a second. Receiving
//! keeps running while a later modem is waiting.

use std::thread;
use std::time::{Duration, Instant};

use tokio::sync::mpsc;

use crate::config::{SerialConfig, TncConfig, TncLink};

use super::super::ax25;
use super::super::hostmode::HostCode;
use super::super::known_hosts::{self, KnownHosts, Route};
use super::super::{TncCommand, TncError, TncEvent};

struct Plugin {
    wa8ded: bool,
    /// Logical ports in hardware order. Wire port 0 is `ports[0]`.
    ports: Vec<u8>,
    commands: mpsc::Sender<TncCommand>,
}

pub fn run(
    serial: SerialConfig,
    tnc_cfg: TncConfig,
    events: mpsc::Sender<TncEvent>,
    mut commands: mpsc::Receiver<TncCommand>,
) -> Result<(), TncError> {
    let links = tnc_cfg.validated_links().map_err(TncError::Protocol)?;
    let hosts_path = if tnc_cfg.runtime_log_dir.as_os_str().is_empty() {
        known_hosts::default_path()
    } else {
        known_hosts::path_in(&tnc_cfg.runtime_log_dir)
    };
    let mut hosts = KnownHosts::load(hosts_path, &tnc_cfg.runtime_own_calls);
    for call in &tnc_cfg.runtime_own_calls {
        hosts.own(call);
    }

    let mut plugins = Vec::new();
    let mut incoming = Vec::new();
    for (index, link) in links.iter().enumerate() {
        let (event_tx, event_rx) = mpsc::channel(256);
        let (cmd_tx, cmd_rx) = mpsc::channel(64);
        let slot = index + 1;
        let child_events = event_tx.clone();
        let child_serial = child_serial(&serial, link);
        let modem = tnc_cfg
            .links
            .iter()
            .enumerate()
            .filter(|(_, item)| item.is_enabled())
            .nth(index)
            .map(|(slot, _)| slot)
            .unwrap_or(index);
        let child_tnc = child_tnc(&tnc_cfg, link, modem);
        let wa8ded = link.is_wa8ded();
        let join = thread::Builder::new()
            .name(format!("tfpcx-link-{slot}"))
            .spawn(move || {
                let result = if wa8ded {
                    super::wa8ded::run(child_serial, child_tnc, child_events.clone(), cmd_rx)
                } else {
                    super::kiss::run(child_serial, child_tnc, child_events.clone(), cmd_rx)
                };
                if let Err(err) = result {
                    let _ = child_events
                        .blocking_send(TncEvent::Warning(format!("link {slot}: {err}")));
                }
            })
            .map_err(|err| {
                let _ = hosts.save();
                TncError::Protocol(format!("link {slot}: {err}"))
            })?;
        // Detach. Shutdown is a command on the child's channel.
        drop(join);
        let _ = events.blocking_send(TncEvent::Status(link_status(&tnc_cfg, slot, link)));
        plugins.push(Plugin {
            wa8ded,
            ports: link.ports.clone(),
            commands: cmd_tx,
        });
        incoming.push(event_rx);
    }

    let kiss_ports: Vec<u8> = plugins
        .iter()
        .filter(|plugin| !plugin.wa8ded)
        .flat_map(|plugin| plugin.ports.iter().copied())
        .collect();

    let result = supervise(
        &tnc_cfg,
        &plugins,
        &kiss_ports,
        &mut hosts,
        &events,
        &mut commands,
        &mut incoming,
    );
    let _ = hosts.save();
    result
}

fn supervise(
    tnc: &TncConfig,
    plugins: &[Plugin],
    kiss_ports: &[u8],
    hosts: &mut KnownHosts,
    events: &mpsc::Sender<TncEvent>,
    commands: &mut mpsc::Receiver<TncCommand>,
    incoming: &mut [mpsc::Receiver<TncEvent>],
) -> Result<(), TncError> {
    let mut stagger = Stagger::new();
    loop {
        loop {
            match commands.try_recv() {
                Ok(cmd) => {
                    if dispatch(tnc, plugins, kiss_ports, hosts, events, &mut stagger, cmd)? {
                        stagger.held.clear();
                        return Ok(());
                    }
                }
                Err(mpsc::error::TryRecvError::Disconnected) => {
                    stagger.held.clear();
                    let _ = shutdown(plugins);
                    return Ok(());
                }
                Err(mpsc::error::TryRecvError::Empty) => break,
            }
        }

        release_held(tnc, plugins, events, &mut stagger.held)?;

        for (index, rx) in incoming.iter_mut().enumerate() {
            while let Ok(event) = rx.try_recv() {
                lift(index, &plugins[index], hosts, events, event);
            }
        }
        thread::sleep(stagger_nap(&stagger.held));
    }
}

fn dispatch(
    tnc: &TncConfig,
    plugins: &[Plugin],
    kiss_ports: &[u8],
    hosts: &mut KnownHosts,
    events: &mpsc::Sender<TncEvent>,
    stagger: &mut Stagger,
    cmd: TncCommand,
) -> Result<bool, TncError> {
    match cmd {
        TncCommand::AxloraControl { port, payload } => {
            if let Some(plugin) = plugins
                .iter()
                .find(|plugin| !plugin.wa8ded && plugin.ports.first() == Some(&port))
            {
                let _ = plugin
                    .commands
                    .blocking_send(TncCommand::AxloraControl { port: 0, payload });
            } else {
                let _ = events.blocking_send(TncEvent::Warning(format!(
                    "AXLoRaTNC control needs KISS radio port {port}"
                )));
            }
        }
        TncCommand::Shutdown => {
            shutdown(plugins)?;
            let _ = events.blocking_send(TncEvent::LinkDown("shutdown".into()));
            return Ok(true);
        }
        TncCommand::Reinitialize | TncCommand::QueryTiming => {
            for plugin in plugins {
                let _ = plugin.commands.blocking_send(cmd.clone());
            }
        }
        TncCommand::RefreshSerial { port } => {
            if let Some(plugin) = plugins
                .iter()
                .find(|plugin| !plugin.wa8ded && plugin.ports.contains(&port))
            {
                let _ = plugin
                    .commands
                    .blocking_send(TncCommand::RefreshSerial { port });
            }
        }
        TncCommand::TerminalLine(line) => {
            let targets: Vec<_> = plugins.iter().filter(|plugin| plugin.wa8ded).collect();
            let targets: Vec<_> = if targets.is_empty() {
                plugins.iter().collect()
            } else {
                targets
            };
            for plugin in targets {
                let _ = plugin
                    .commands
                    .blocking_send(TncCommand::TerminalLine(line.clone()));
            }
        }
        TncCommand::KissParam { cmd, arg, port } => {
            for plugin in plugins.iter().filter(|plugin| {
                !plugin.wa8ded
                    && port
                        .map(|port| plugin.ports.contains(&port))
                        .unwrap_or(true)
            }) {
                let _ = plugin.commands.blocking_send(TncCommand::KissParam {
                    cmd,
                    arg,
                    port: None,
                });
            }
        }
        TncCommand::HostData { channel, data } => {
            send_wa8ded(plugins, events, TncCommand::HostData { channel, data })?;
        }
        TncCommand::HostFrame { channel, data } if host_command(&data) => {
            send_wa8ded(plugins, events, TncCommand::HostFrame { channel, data })?;
        }
        TncCommand::HostFrame { channel, data } => {
            send_kiss(
                tnc, plugins, kiss_ports, hosts, events, stagger, channel, &data,
            )?;
        }
        TncCommand::KissBroadcast { ports, data } => {
            send_broadcast(tnc, plugins, events, stagger, &ports, &data)?;
        }
        TncCommand::PinRadio {
            local,
            remote,
            port,
        } => {
            hosts.pin(&local, &remote, port);
        }
        TncCommand::ModemPower { index, on } => {
            if let Some(plugin) = plugins.get(usize::from(index)) {
                let _ = plugin
                    .commands
                    .blocking_send(TncCommand::ModemPower { index: 0, on });
            }
        }
        TncCommand::Session(_) => {
            return Err(TncError::Protocol("unadapted session command".into()));
        }
    }
    Ok(false)
}

fn send_wa8ded(
    plugins: &[Plugin],
    events: &mpsc::Sender<TncEvent>,
    cmd: TncCommand,
) -> Result<(), TncError> {
    let Some(plugin) = plugins.iter().find(|plugin| plugin.wa8ded) else {
        let _ = events.blocking_send(TncEvent::Warning(
            "TFPCX has no WA8DED link for that command".into(),
        ));
        return Ok(());
    };
    plugin
        .commands
        .blocking_send(cmd)
        .map_err(|_| TncError::Protocol("WA8DED link stopped".into()))
}

fn send_kiss(
    tnc: &TncConfig,
    plugins: &[Plugin],
    kiss_ports: &[u8],
    hosts: &mut KnownHosts,
    events: &mpsc::Sender<TncEvent>,
    stagger: &mut Stagger,
    channel: u8,
    data: &[u8],
) -> Result<(), TncError> {
    let Some(frame) = ax25::parse_frame(data) else {
        return send_on_logical(tnc, plugins, events, channel, data.to_vec());
    };
    // Our own circuit's frames stay on the radio the session named. Digipeated
    // forwards (any H bit already set) must not: the inbound port is the wrong
    // outbound radio when the next hop lives on another TFPCX modem
    // (Lora → via us → 70cm, then UA/I back the other way).
    if stays_on_circuit(frame.kind) && !digipeater_forward(&frame) {
        return send_on_logical(tnc, plugins, events, channel, data.to_vec());
    }
    // The connect window named this radio. It wins over the port we last
    // heard the station on, so a direct connect can leave on another radio.
    // Digipeated forwards still follow the heard table below.
    if !digipeater_forward(&frame) {
        if let Some(port) = hosts.pinned_port(&frame.src, &frame.dest) {
            if kiss_ports.contains(&port) {
                return send_on_logical(tnc, plugins, events, port, data.to_vec());
            }
        }
    }
    if hosts.is_own(&frame.dest) && frame.via.is_empty() {
        return send_on_logical(tnc, plugins, events, channel, data.to_vec());
    }
    // Next uncleared via, or dest once every digi has repeated. That station's
    // last-heard KISS port is the outbound radio.
    let route = hosts.route(&frame.dest, &frame.via, &frame.repeated, kiss_ports);
    let ports = match route {
        Route::Other(port) => {
            let name = crate::tnc::radio_name(tnc, port);
            let _ = events.blocking_send(TncEvent::Warning(format!(
                "{} is known on {name}",
                frame.dest
            )));
            return Ok(());
        }
        Route::Kiss(ports) if ports.is_empty() => {
            let _ = events.blocking_send(TncEvent::Warning(
                "TFPCX has no KISS port for that frame".into(),
            ));
            return Ok(());
        }
        Route::Kiss(ports) => ports,
    };
    // A reply to a forwarded probe identifies the destination's radio, not
    // the radios of the digipeaters already traversed.
    if ports.len() > 1 && !digipeater_forward(&frame) {
        hosts.note_probe(&frame.dest, &frame.via);
    }
    let groups = ports_by_modem(plugins, &ports);
    fan_out_groups(tnc, plugins, events, stagger, groups, data)
}

/// Connected-mode frames, including the initial SABM; UI remains routable.
fn stays_on_circuit(kind: ax25::Ax25FrameType) -> bool {
    matches!(
        kind,
        ax25::Ax25FrameType::Sabm
            | ax25::Ax25FrameType::Info
            | ax25::Ax25FrameType::Rr
            | ax25::Ax25FrameType::Rnr
            | ax25::Ax25FrameType::Rej
            | ax25::Ax25FrameType::Disc
            | ax25::Ax25FrameType::Ua
            | ax25::Ax25FrameType::Dm
            | ax25::Ax25FrameType::Frmr
    )
}

/// True after at least one digipeater has set its H bit. Session digipeat TX
/// flips our hop then queues the frame on the *arrival* port; TFPCX must still
/// aim the next hop / destination at the radio that station was heard on.
fn digipeater_forward(frame: &ax25::Ax25Frame) -> bool {
    frame.repeated.iter().any(|&hop| hop)
}

/// Beacon (and the mail line after it). Every listed KISS port gets a copy.
/// A call remembered on one radio does not hide the others, and a serial
/// link and a TCP link are both keyed, one modem after the other.
fn send_broadcast(
    tnc: &TncConfig,
    plugins: &[Plugin],
    events: &mpsc::Sender<TncEvent>,
    stagger: &mut Stagger,
    ports: &[u8],
    data: &[u8],
) -> Result<(), TncError> {
    if ports.is_empty() {
        let _ = events.blocking_send(TncEvent::Warning("beacon has no KISS port".into()));
        return Ok(());
    }
    for port in ports {
        if !plugins
            .iter()
            .any(|plugin| !plugin.wa8ded && plugin.ports.contains(port))
        {
            let name = crate::tnc::radio_name(tnc, *port);
            let _ =
                events.blocking_send(TncEvent::Warning(format!("{name} is not on a KISS link")));
        }
    }
    let groups = ports_by_modem(plugins, ports);
    fan_out_groups(tnc, plugins, events, stagger, groups, data)
}

fn fan_out_groups(
    tnc: &TncConfig,
    plugins: &[Plugin],
    events: &mpsc::Sender<TncEvent>,
    stagger: &mut Stagger,
    groups: Vec<Vec<u8>>,
    data: &[u8],
) -> Result<(), TncError> {
    if groups.len() < 2 {
        for group in groups {
            for port in group {
                send_on_logical(tnc, plugins, events, port, data.to_vec())?;
            }
        }
        return Ok(());
    }
    let gap = fanout_gap(data.len());
    let now = Instant::now();
    let mut when = if stagger.free_at > now {
        stagger.free_at
    } else {
        now
    };
    for group in groups {
        if when <= now {
            for port in group {
                send_on_logical(tnc, plugins, events, port, data.to_vec())?;
            }
        } else {
            for port in group {
                stagger.held.push(Held {
                    at: when,
                    logical: port,
                    data: data.to_vec(),
                });
            }
        }
        when += gap;
    }
    stagger.free_at = when;
    Ok(())
}

/// One copy of a frame waiting so a later modem does not key yet.
struct Held {
    at: Instant,
    logical: u8,
    data: Vec<u8>,
}

/// Shared-supply clock for frames that leave on more than one modem.
struct Stagger {
    /// When the last staggered copy should have finished keying.
    free_at: Instant,
    held: Vec<Held>,
}

impl Stagger {
    fn new() -> Self {
        Self {
            free_at: Instant::now(),
            held: Vec::new(),
        }
    }
}

/// Logical ports grouped by physical modem, lowest slot first.
///
/// Ports on one modem stay together: that box has one supply already, and
/// its TNC receives the copies on one link. A port with no modem is its own
/// group so the usual "not on a KISS link" warning still happens.
fn ports_by_modem(plugins: &[Plugin], ports: &[u8]) -> Vec<Vec<u8>> {
    let mut groups: Vec<Vec<u8>> = plugins.iter().map(|_| Vec::new()).collect();
    let mut loose = Vec::new();
    for &port in ports {
        match plugins
            .iter()
            .position(|plugin| !plugin.wa8ded && plugin.ports.contains(&port))
        {
            Some(index) => groups[index].push(port),
            None => loose.push(port),
        }
    }
    let mut out: Vec<Vec<u8>> = groups
        .into_iter()
        .filter(|group| !group.is_empty())
        .collect();
    if !loose.is_empty() {
        out.push(loose);
    }
    out
}

/// How long the next modem waits before it is allowed to key.
///
/// 1200 bit/s is the slow packet-radio case a shared supply has to survive.
/// One byte is about 6.7 ms on the air there. A tenth of a millisecond per
/// byte would be a few tens of milliseconds, and the second transmitter
/// would still be keyed for almost the whole first transmission. The radio
/// is already drawing current through TXDELAY, before the first flag, so
/// that key-up is part of the wait. The result is never under half a second.
fn fanout_gap(frame_len: usize) -> Duration {
    const BAUD: u64 = 1200;
    const TXDELAY: Duration = Duration::from_millis(500);
    const FLOOR: Duration = Duration::from_millis(500);
    // FCS and the two HDLC flags are not in the KISS payload. Worst-case
    // bit stuffing is about one extra bit in five.
    let bytes = (frame_len as u64).saturating_add(4).saturating_mul(12) / 10;
    let air_ms = bytes.saturating_mul(8).saturating_mul(1000) / BAUD;
    TXDELAY
        .saturating_add(Duration::from_millis(air_ms))
        .max(FLOOR)
}

fn release_held(
    tnc: &TncConfig,
    plugins: &[Plugin],
    events: &mpsc::Sender<TncEvent>,
    held: &mut Vec<Held>,
) -> Result<(), TncError> {
    let now = Instant::now();
    let mut index = 0;
    while index < held.len() {
        if held[index].at <= now {
            let item = held.remove(index);
            send_on_logical(tnc, plugins, events, item.logical, item.data)?;
        } else {
            index += 1;
        }
    }
    Ok(())
}

/// Keep polling commands and received frames. A later modem is due on the
/// next tick, or sooner when its wait is almost over.
fn stagger_nap(held: &[Held]) -> Duration {
    let tick = Duration::from_millis(10);
    held.iter()
        .map(|item| item.at.saturating_duration_since(Instant::now()))
        .min()
        .map(|due| due.min(tick))
        .unwrap_or(tick)
}

fn send_on_logical(
    tnc: &TncConfig,
    plugins: &[Plugin],
    events: &mpsc::Sender<TncEvent>,
    logical: u8,
    data: Vec<u8>,
) -> Result<(), TncError> {
    let Some(plugin) = plugins
        .iter()
        .find(|plugin| !plugin.wa8ded && plugin.ports.contains(&logical))
    else {
        let name = crate::tnc::radio_name(tnc, logical);
        let _ = events.blocking_send(TncEvent::Warning(format!("{name} is not on a KISS link")));
        return Ok(());
    };
    let Some(wire) = known_hosts::wire_port(&plugin.ports, logical) else {
        return Ok(());
    };
    let name = crate::tnc::radio_name(tnc, logical);
    plugin
        .commands
        .blocking_send(TncCommand::HostFrame {
            channel: wire,
            data,
        })
        .map_err(|_| TncError::Protocol(format!("KISS {name} stopped")))
}

fn lift(
    index: usize,
    plugin: &Plugin,
    hosts: &mut KnownHosts,
    events: &mpsc::Sender<TncEvent>,
    event: TncEvent,
) {
    match event {
        TncEvent::LinkDown(reason) if reason != "shutdown" => {
            // One modem retrying must not take the other radios down.
            // The driver already reported the reason.
        }
        TncEvent::LinkDown(_) => {}
        TncEvent::LinkIo { tx, .. } => {
            let _ = events.blocking_send(TncEvent::LinkIo {
                tx,
                index: index as u8,
            });
        }
        TncEvent::Modem { label, phase, .. } => {
            let _ = events.blocking_send(TncEvent::Modem {
                index: index as u8,
                label,
                phase,
            });
        }
        TncEvent::AxloraControl { payload, .. } if !plugin.wa8ded => {
            // Control replies arrive on the modem's hardware port 0.
            let Some(logical) = plugin.ports.first().copied() else {
                return;
            };
            let _ = events.blocking_send(TncEvent::AxloraControl {
                port: logical,
                payload,
            });
        }
        TncEvent::KissTx { port, frame } => {
            let Some(logical) = known_hosts::logical_port(&plugin.ports, port) else {
                return;
            };
            let _ = events.blocking_send(TncEvent::KissTx {
                port: logical,
                frame,
            });
        }
        TncEvent::HostFrame {
            channel,
            code: HostCode::Data,
            payload,
        } if !plugin.wa8ded => {
            let Some(logical) = known_hosts::logical_port(&plugin.ports, channel) else {
                return;
            };
            if let Some(frame) = ax25::parse_frame(&payload) {
                // Beacon or any other incoming frame: keep the sending station.
                if !hosts.is_own(&frame.src) {
                    hosts.answer(&frame.src, logical);
                }
            }
            let _ = events.blocking_send(TncEvent::HostFrame {
                channel: logical,
                code: HostCode::Data,
                payload,
            });
        }
        TncEvent::HostFrame {
            channel,
            code,
            payload,
        } if plugin.wa8ded => {
            if matches!(
                code,
                HostCode::Monitor | HostCode::MonitorHeader | HostCode::MonitorData
            ) {
                if let Some(call) = heard_call(&payload) {
                    if let Some(port) = plugin.ports.first().copied() {
                        hosts.remember(&call, port);
                    }
                }
            }
            // Bit 7 keeps a hostmode channel from looking like a KISS port.
            // The session strips it before the hostmode adapter and the UI.
            let _ = events.blocking_send(TncEvent::HostFrame {
                channel: channel | 0x80,
                code,
                payload,
            });
        }
        other => {
            let _ = events.blocking_send(other);
        }
    }
}

fn heard_call(payload: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(payload);
    let (_, rest) = ax25::split_monitor_fm(text.trim())?;
    let call = rest
        .split_whitespace()
        .find(|token| !is_hhmm(token))?
        .trim();
    if call.is_empty() {
        None
    } else {
        Some(call.to_string())
    }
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

fn host_command(data: &[u8]) -> bool {
    !data.is_empty()
        && data
            .iter()
            .all(|byte| byte.is_ascii_graphic() || byte.is_ascii_whitespace())
}

fn shutdown(plugins: &[Plugin]) -> Result<(), TncError> {
    for plugin in plugins {
        let _ = plugin.commands.blocking_send(TncCommand::Shutdown);
    }
    Ok(())
}

fn child_serial(base: &SerialConfig, link: &TncLink) -> SerialConfig {
    let mut serial = base.clone();
    if !link.serial_port.trim().is_empty() {
        serial.port = link.serial_port.clone();
    }
    if link.baud != 0 {
        serial.baud = link.baud;
    }
    serial.port_detail.clear();
    serial
}

fn child_tnc(base: &TncConfig, link: &TncLink, modem: usize) -> TncConfig {
    let mut cfg = base.clone();
    cfg.runtime_alias = crate::config::normalize_link_alias(&link.alias);
    if link.is_wa8ded() {
        cfg.protocol = "wa8ded".into();
        cfg.kiss_port = 0;
        cfg.channel_ports.clear();
        return cfg;
    }
    cfg.protocol = "kiss".into();
    cfg.kiss_transport = if link.uses_tcp() {
        "tcp".into()
    } else {
        "serial".into()
    };
    cfg.kiss_tcp_host = link.tcp_host.clone();
    cfg.kiss_tcp_port = link.tcp_port;
    cfg.kiss_port = 0;
    cfg.channel_ports = (1..link.ports.len() as u8).collect();
    crate::tnc::kiss_ini::prepare_modem(&mut cfg, modem);
    cfg
}

fn link_status(tnc: &TncConfig, slot: usize, link: &TncLink) -> String {
    let ports = link
        .ports
        .iter()
        .map(|port| crate::tnc::radio_name(tnc, *port))
        .collect::<Vec<_>>()
        .join(", ");
    let face = crate::tnc::modem_name_from_link(link);
    if link.is_wa8ded() {
        format!("link {slot}: WA8DED {face} at {} baud, {ports}", link.baud)
    } else if link.uses_tcp() {
        format!(
            "link {slot}: KISS {face} {}:{}, {ports}",
            link.tcp_host.trim(),
            link.tcp_port
        )
    } else {
        format!("link {slot}: KISS {face} at {} baud, {ports}", link.baud)
    }
}

#[cfg(test)]
mod digipeat_route_tests {
    use super::{digipeater_forward, dispatch, lift, send_kiss, stays_on_circuit, Plugin, Stagger};
    use crate::config::TncConfig;
    use crate::tnc::ax25::{self, Ax25FrameType};
    use crate::tnc::known_hosts::{KnownHosts, Route};
    use crate::tnc::TncCommand;
    use tokio::sync::mpsc;

    #[test]
    fn axlora_control_goes_only_to_the_flagged_kiss_port() {
        let (first_tx, mut first_rx) = mpsc::channel(8);
        let (second_tx, mut second_rx) = mpsc::channel(8);
        let (events, _event_rx) = mpsc::channel(8);
        let plugins = [
            Plugin {
                wa8ded: false,
                ports: vec![2],
                commands: first_tx,
            },
            Plugin {
                wa8ded: false,
                ports: vec![0, 1],
                commands: second_tx,
            },
        ];
        let mut hosts = KnownHosts::load(
            std::env::temp_dir().join(format!(
                "gpng-axlora-port-{}-{}.txt",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            )),
            &[],
        );
        dispatch(
            &TncConfig::default(),
            &plugins,
            &[2, 0, 1],
            &mut hosts,
            &events,
            &mut Stagger::new(),
            TncCommand::AxloraControl {
                port: 0,
                payload: b"probe".to_vec(),
            },
        )
        .unwrap();
        assert!(first_rx.try_recv().is_err());
        assert!(matches!(
            second_rx.try_recv(),
            Ok(TncCommand::AxloraControl { port: 0, payload }) if payload == b"probe"
        ));
        dispatch(
            &TncConfig::default(),
            &plugins,
            &[2, 0, 1],
            &mut hosts,
            &events,
            &mut Stagger::new(),
            TncCommand::AxloraControl {
                port: 1,
                payload: b"nope".to_vec(),
            },
        )
        .unwrap();
        assert!(first_rx.try_recv().is_err());
        assert!(second_rx.try_recv().is_err());
    }

    #[test]
    fn axlora_reply_is_lifted_to_the_modems_first_port() {
        let (commands, _command_rx) = mpsc::channel(8);
        let plugin = Plugin {
            wa8ded: false,
            ports: vec![0, 1],
            commands,
        };
        let (events, mut rx) = mpsc::channel(8);
        let mut hosts = KnownHosts::load(
            std::env::temp_dir().join(format!(
                "gpng-axlora-lift-{}-{}.txt",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            )),
            &[],
        );
        lift(
            1,
            &plugin,
            &mut hosts,
            &events,
            crate::tnc::TncEvent::AxloraControl {
                port: 0,
                payload: b"reply".to_vec(),
            },
        );
        assert!(matches!(
            rx.try_recv(),
            Ok(crate::tnc::TncEvent::AxloraControl { port: 0, payload }) if payload == b"reply"
        ));
    }

    #[test]
    fn incoming_kiss_port_is_lifted_to_its_logical_radio() {
        let (commands, _command_rx) = mpsc::channel(8);
        let plugin = Plugin {
            wa8ded: false,
            ports: vec![3, 7],
            commands,
        };
        let (events, mut rx) = mpsc::channel(8);
        let mut hosts = KnownHosts::load(
            std::env::temp_dir().join(format!(
                "gpng-rx-port-{}-{}.txt",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            )),
            &[],
        );
        let frame = ax25::build_sabm("NL0MSK", "NL1AS");
        lift(
            0,
            &plugin,
            &mut hosts,
            &events,
            crate::tnc::TncEvent::HostFrame {
                channel: 1,
                code: crate::tnc::HostCode::Data,
                payload: frame.clone(),
            },
        );
        assert!(matches!(
            rx.try_recv(),
            Ok(crate::tnc::TncEvent::HostFrame {
                channel: 7,
                code: crate::tnc::HostCode::Data,
                payload,
            }) if payload == frame
        ));
    }

    #[test]
    fn local_connect_uses_selected_radio_even_when_other_radio_heard_peer_or_via() {
        let mut hosts = KnownHosts::load(
            std::env::temp_dir().join(format!(
                "gpng-selected-connect-{}-{}.txt",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            )),
            &["LOCAL".into()],
        );
        let (first_tx, mut first_rx) = mpsc::channel(8);
        let (second_tx, mut second_rx) = mpsc::channel(8);
        let (events, mut event_rx) = mpsc::channel(8);
        let plugins = [
            Plugin {
                wa8ded: false,
                ports: vec![1],
                commands: first_tx,
            },
            Plugin {
                wa8ded: false,
                ports: vec![2],
                commands: second_tx,
            },
        ];
        let mut stagger = Stagger::new();
        let frames = [
            ax25::build_sabm("DEST", "LOCAL"),
            ax25::build_sabm_via("DEST", "LOCAL", &["DIGI"]),
        ];
        for known in [false, true] {
            if known {
                hosts.remember("DEST", 2);
                hosts.remember("DIGI", 2);
                hosts.pin("LOCAL", "DEST", Some(2));
            }
            for frame in &frames {
                send_kiss(
                    &TncConfig::default(),
                    &plugins,
                    &[1, 2],
                    &mut hosts,
                    &events,
                    &mut stagger,
                    1,
                    frame,
                )
                .unwrap();
                assert!(matches!(
                    first_rx.try_recv(),
                    Ok(TncCommand::HostFrame { channel: 0, ref data }) if data == frame
                ));
                assert!(second_rx.try_recv().is_err());
                assert!(stagger.held.is_empty());
            }
            let frame = ax25::build_sabm("DEST", "LOCAL");
            send_kiss(
                &TncConfig::default(),
                &plugins,
                &[1, 2],
                &mut hosts,
                &events,
                &mut stagger,
                3,
                &frame,
            )
            .unwrap();
            assert!(first_rx.try_recv().is_err());
            assert!(second_rx.try_recv().is_err());
            assert!(matches!(
                event_rx.try_recv(),
                Ok(crate::tnc::TncEvent::Warning(_))
            ));
        }
    }

    #[test]
    fn forwarded_probe_does_not_move_previous_hop_to_destination_radio() {
        let path = std::env::temp_dir().join(format!(
            "gpng-forward-probe-{}-{}.txt",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut hosts = KnownHosts::load(path, &["NL1AS".into()]);
        hosts.remember("NL0MSK", 2);
        let (cb_tx, _cb_rx) = mpsc::channel(8);
        let (lora_tx, _lora_rx) = mpsc::channel(8);
        let (events, _event_rx) = mpsc::channel(8);
        let plugins = [
            Plugin {
                wa8ded: false,
                ports: vec![2],
                commands: cb_tx,
            },
            Plugin {
                wa8ded: false,
                ports: vec![3],
                commands: lora_tx,
            },
        ];
        let frame = ax25::build_sabm_via_complete("BEER", "NL6MSK", &["NL0MSK", "NL1AS"]);
        send_kiss(
            &TncConfig::default(),
            &plugins,
            &[2, 3],
            &mut hosts,
            &events,
            &mut Stagger::new(),
            2,
            &frame,
        )
        .unwrap();

        hosts.answer("BEER", 3);
        assert_eq!(hosts.port_of("BEER"), Some(3));
        assert_eq!(hosts.port_of("NL0MSK"), Some(2));
        assert_eq!(
            hosts.route(
                "NL6MSK",
                &["NL1AS".into(), "NL0MSK".into()],
                &[true, false],
                &[2, 3],
            ),
            Route::Kiss(vec![2])
        );
    }

    #[test]
    fn digipeated_ua_is_not_locked_to_the_inbound_radio() {
        assert!(stays_on_circuit(Ax25FrameType::Ua));
        assert!(stays_on_circuit(Ax25FrameType::Info));
        let clear = ax25::Ax25Frame {
            dest: "NL6MSK".into(),
            src: "NL1AS".into(),
            via: vec!["NL0MSK".into()],
            repeated: vec![false],
            kind: Ax25FrameType::Ua,
            ns: 0,
            nr: 0,
            poll: true,
            command: false,
            pid: ax25::PID_NO_L3,
            control: 0,
            info: Vec::new(),
        };
        assert!(!digipeater_forward(&clear));
        let forwarded = ax25::Ax25Frame {
            repeated: vec![true],
            ..clear
        };
        assert!(digipeater_forward(&forwarded));
    }

    #[test]
    fn explicitly_selected_return_port_bypasses_heard_station_routing() {
        let mut hosts = KnownHosts::load(
            std::env::temp_dir().join(format!(
                "gpng-via-fixed-port-{}-{}.txt",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            )),
            &["DIGI".into()],
        );
        hosts.remember("ORIGIN", 2);
        let (first_tx, mut first_rx) = mpsc::channel(8);
        let (second_tx, mut second_rx) = mpsc::channel(8);
        let (events, _event_rx) = mpsc::channel(8);
        let plugins = [
            Plugin {
                wa8ded: false,
                ports: vec![1],
                commands: first_tx,
            },
            Plugin {
                wa8ded: false,
                ports: vec![2],
                commands: second_tx,
            },
        ];
        let reply = ax25::build_ua_via_complete("ORIGIN", "DEST", true, &["DIGI"]);
        dispatch(
            &TncConfig::default(),
            &plugins,
            &[1, 2],
            &mut hosts,
            &events,
            &mut Stagger::new(),
            TncCommand::KissBroadcast {
                ports: vec![1],
                data: reply.clone(),
            },
        )
        .unwrap();
        assert!(matches!(
            first_rx.try_recv(),
            Ok(TncCommand::HostFrame { channel: 0, data }) if data == reply
        ));
        assert!(second_rx.try_recv().is_err());
    }

    #[test]
    fn unavailable_selected_port_warns_without_rerouting() {
        let (tx, mut rx) = mpsc::channel(8);
        let (events, mut event_rx) = mpsc::channel(8);
        let plugins = [Plugin {
            wa8ded: false,
            ports: vec![2],
            commands: tx,
        }];
        super::send_broadcast(
            &TncConfig::default(),
            &plugins,
            &events,
            &mut Stagger::new(),
            &[1],
            &ax25::build_ua_via_complete("ORIGIN", "DEST", true, &["DIGI"]),
        )
        .unwrap();
        assert!(rx.try_recv().is_err());
        assert!(matches!(
            event_rx.try_recv(),
            Ok(crate::tnc::TncEvent::Warning(_))
        ));
    }

    #[test]
    fn return_path_aims_at_the_origin_radio() {
        let path = std::env::temp_dir().join(format!(
            "gpng-tfpcx-hosts-{}-{}.txt",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_file(&path);
        let mut hosts = KnownHosts::load(path.clone(), &["NL0MSK".into()]);
        // SABM arrived on Lora (1); answer came on 70cm (2).
        hosts.remember("NL6MSK", 1);
        hosts.remember("NL1AS", 2);
        let kiss = [1u8, 2];
        // After we set our H bit, dest NL6MSK must leave on Lora — not 70cm.
        match hosts.route("NL6MSK", &["NL0MSK".into()], &[true], &kiss) {
            Route::Kiss(ports) => assert_eq!(ports, vec![1]),
            other => panic!("expected Lora, got {other:?}"),
        }
        match hosts.route("NL1AS", &["NL0MSK".into()], &[true], &kiss) {
            Route::Kiss(ports) => assert_eq!(ports, vec![2]),
            other => panic!("expected 70cm, got {other:?}"),
        }
        let _ = std::fs::remove_file(&path);
    }
}
