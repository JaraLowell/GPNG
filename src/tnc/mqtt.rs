//! MQTT radio, logical port 99 (outside KISS 0..=15).
//!
//! The broker socket is plain TCP. There is no TLS and no websocket.
//! This station publishes on `{mount}/{network}/{country}/{node}/ax25`. The node is this
//! computer and is not written into the config, so it survives a restart and
//! does not follow a copy of the program onto another machine. Windows uses
//! MachineGuid, Linux `/etc/machine-id`, and macOS the platform UUID. Retained
//! `status` is `online` or `offline`. Retained `callsign` is the station name
//! on its own, so a callsign change keeps the same node. Local only subscribes
//! to `{mount}/{network}/{country}/#`;
//! otherwise the subscription is `{mount}/{network}/#`. The network is `HAM`
//! for licensed amateurs and `CBR` otherwise. The default mount is `GPng`,
//! the country or local group defaults to `XX` when it is not in the config,
//! and local only is off.
//!
//! A connect on this port is an ordinary AX.25 link: the callsign is enough.
//! Connected traffic crosses between radio and MQTT only through an explicit
//! VIA hop naming this station. Beacons are UI frames on the same topic.

use std::collections::BTreeMap;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use rumqttc::{AsyncClient, Event, Incoming, MqttOptions, Outgoing, QoS, Transport};
use tokio::sync::mpsc;

use crate::config::MqttConfig;

use super::ax25;
use super::session::{Action, KissSessions, Settings};
use super::{SessionCommand, SessionEvent};

/// Logical radio port for the MQTT radio. Outside KISS/BayCom wire ports 0..=15.
pub const MQTT_PORT: u8 = 99;

/// Monitor, MHeard, and session-bar name for [`MQTT_PORT`].
pub const MQTT_NAME: &str = "iNET";

/// Why iNET left the green button. The status bar stays red while retries remain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InetFail {
    Fail,
    Timeout,
    Lost,
}

impl InetFail {
    /// Text after `iNet ` on the monitor. `GPNG HH:MM` is added by the system row.
    pub fn line(self) -> &'static str {
        match self {
            Self::Fail => "Connection Fail",
            Self::Timeout => "Connection Timeout",
            Self::Lost => "Connection Lost",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MqttPhase {
    Off,
    Connecting,
    On,
    Failed(InetFail),
}

#[derive(Debug, Clone)]
pub enum MqttCmd {
    Session(SessionCommand),
    /// Raw AX.25 taken from a local radio and published for MQTT stations.
    Bridge(Vec<u8>),
    /// Every callsign this station answers as, including the primary.
    Calls(Vec<String>),
    Shutdown,
}

#[derive(Debug, Clone)]
pub enum MqttEvt {
    Phase(MqttPhase),
    /// Mount callsigns currently online. Not the stations heard behind them.
    Stations(Vec<String>),
    /// A node we had not seen came online. `node` is its uuid, or the legacy callsign.
    Joined {
        node: String,
        call: String,
        country: String,
    },
    /// Frame from another mount. The monitor lists it on iNET (port 99).
    Downlink(Vec<u8>),
    /// Frame this station originated. The monitor lists it as our traffic.
    Uplink(Vec<u8>),
    Session(SessionEvent),
    Warning(String),
}

enum TopicLeaf {
    Ax25,
    Status,
    Callsign,
}

/// Topic root. `GPng` is kept as written. Empty or wildcard text falls back to it.
pub fn mount_root(mount: &str) -> String {
    let mount = mount.trim();
    if mount.is_empty() || mount.contains(['+', '#', '/', ' ']) {
        "GPng".into()
    } else {
        mount.to_string()
    }
}

/// Callsign used in the topic: uppercase, letters, digits, and one hyphen.
pub fn topic_call(call: &str) -> String {
    call.trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .take(12)
        .collect::<String>()
        .to_ascii_uppercase()
}

/// `NL0MSK-2` → `NL0MSK`.
pub fn base_call(call: &str) -> String {
    topic_call(call).split('-').next().unwrap_or("").to_string()
}

/// Root of the selected license network.
pub fn network_root(mount: &str, licensed_amateur: bool) -> String {
    let network = if licensed_amateur { "HAM" } else { "CBR" };
    format!("{}/{network}", mount_root(mount))
}

/// Subscribe within the selected network, optionally limited to a country or group.
pub fn listen_filter(
    mount: &str,
    country: &str,
    local_only: bool,
    licensed_amateur: bool,
) -> String {
    let mount = network_root(mount, licensed_amateur);
    if local_only {
        format!(
            "{mount}/{}/#",
            crate::config::normalize_mqtt_country(country)
        )
    } else {
        format!("{mount}/#")
    }
}

/// `8-4-4-4-12` hex, the shape of a Windows machine id.
pub fn is_node_uuid(raw: &str) -> bool {
    let bytes = raw.trim().as_bytes();
    if bytes.len() != 36 {
        return false;
    }
    bytes.iter().enumerate().all(|(i, b)| match i {
        8 | 13 | 18 | 23 => *b == b'-',
        _ => b.is_ascii_hexdigit(),
    })
}

/// Topic segment for one station. A machine id is kept whole and lower case.
/// Anything else is a legacy callsign topic.
pub fn node_key(segment: &str) -> Option<String> {
    let segment = segment.trim();
    if segment.is_empty() || segment.contains(['+', '#', '/']) {
        return None;
    }
    if is_node_uuid(segment) {
        return Some(segment.to_ascii_lowercase());
    }
    let call = topic_call(segment);
    if call.is_empty() {
        None
    } else {
        Some(call)
    }
}

/// This computer. Read from the operating system, never from Config.toml, so
/// an app copy is a different node and a restart is the same one.
pub fn machine_node_id() -> String {
    static NODE: OnceLock<String> = OnceLock::new();
    NODE.get_or_init(read_machine_node).clone()
}

fn read_machine_node() -> String {
    if let Some(guid) = windows_reg_sz(r"HKLM\SOFTWARE\Microsoft\Cryptography", "MachineGuid") {
        if is_node_uuid(&guid) {
            return guid.to_ascii_lowercase();
        }
    }
    if let Some(id) = linux_machine_id() {
        return id;
    }
    if let Some(id) = mac_platform_uuid() {
        return id;
    }
    if let Some(id) = windows_reg_sz(
        r"HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion",
        "ProductId",
    ) {
        if !id.is_empty() {
            return uuid_from_material(id.as_bytes());
        }
    }
    let name = std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_default();
    uuid_from_material(name.as_bytes())
}

fn linux_machine_id() -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        for path in ["/etc/machine-id", "/var/lib/dbus/machine-id"] {
            if let Ok(text) = std::fs::read_to_string(path) {
                if let Some(id) = parse_machine_id(&text) {
                    return Some(id);
                }
            }
        }
    }
    None
}

fn mac_platform_uuid() -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        if let Ok(output) = std::process::Command::new("ioreg")
            .args(["-rd1", "-c", "IOPlatformExpertDevice"])
            .output()
        {
            if output.status.success() {
                return parse_platform_uuid(&String::from_utf8_lossy(&output.stdout));
            }
        }
    }
    None
}

/// `/etc/machine-id` is 32 hex digits. A dashed UUID is accepted too.
#[cfg(target_os = "linux")]
fn parse_machine_id(text: &str) -> Option<String> {
    let line = text.lines().map(str::trim).find(|line| !line.is_empty())?;
    if is_node_uuid(line) {
        return Some(line.to_ascii_lowercase());
    }
    if line.len() == 32 && line.chars().all(|c| c.is_ascii_hexdigit()) {
        let h = line.to_ascii_lowercase();
        return Some(format!(
            "{}-{}-{}-{}-{}",
            &h[0..8],
            &h[8..12],
            &h[12..16],
            &h[16..20],
            &h[20..32]
        ));
    }
    None
}

#[cfg(target_os = "macos")]
fn parse_platform_uuid(text: &str) -> Option<String> {
    for line in text.lines() {
        let Some((_, rest)) = line.split_once("IOPlatformUUID") else {
            continue;
        };
        let token = rest
            .split(|c: char| c == '"' || c.is_whitespace() || c == '=')
            .find(|part| is_node_uuid(part))?;
        return Some(token.to_ascii_lowercase());
    }
    None
}

fn uuid_from_material(material: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let dig = Sha256::digest(material);
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        dig[0], dig[1], dig[2], dig[3], dig[4], dig[5], dig[6], dig[7], dig[8], dig[9], dig[10],
        dig[11], dig[12], dig[13], dig[14], dig[15]
    )
}

fn windows_reg_sz(key: &str, value: &str) -> Option<String> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use std::process::Command;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let output = Command::new("reg")
            .args(["query", key, "/v", value])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        parse_reg_sz(&String::from_utf8_lossy(&output.stdout), value)
    }
    #[cfg(not(windows))]
    {
        let _ = (key, value);
        None
    }
}

fn parse_reg_sz(text: &str, value: &str) -> Option<String> {
    for line in text.lines() {
        let line = line.trim();
        let Some(rest) = line.strip_prefix(value) else {
            continue;
        };
        let mut parts = rest.split_whitespace();
        let kind = parts.next()?;
        if !kind.eq_ignore_ascii_case("REG_SZ") && !kind.eq_ignore_ascii_case("REG_EXPAND_SZ") {
            continue;
        }
        return parts.next().map(|data| data.trim().to_string());
    }
    None
}

/// Station topic within the selected license network.
pub fn station_topic(mount: &str, country: &str, node: &str, licensed_amateur: bool) -> String {
    format!(
        "{}/{}/{}",
        network_root(mount, licensed_amateur),
        crate::config::normalize_mqtt_country(country),
        node_key(node).unwrap_or_default()
    )
}

fn split_topic(
    mount: &str,
    licensed_amateur: bool,
    topic: &str,
) -> Option<(String, String, TopicLeaf)> {
    let prefix = format!("{}/", network_root(mount, licensed_amateur));
    let rest = topic.strip_prefix(&prefix)?;
    let mut parts = rest.split('/');
    let country = parts.next()?;
    let node = parts.next()?;
    let leaf = parts.next()?;
    if parts.next().is_some()
        || country.is_empty()
        || country.len() > 8
        || !country.chars().all(|c| c.is_ascii_alphanumeric())
    {
        return None;
    }
    let leaf = match leaf {
        "ax25" => TopicLeaf::Ax25,
        "status" => TopicLeaf::Status,
        "callsign" => TopicLeaf::Callsign,
        _ => return None,
    };
    Some((country.to_ascii_uppercase(), node_key(node)?, leaf))
}

fn station_is(ours: &[String], call: &str) -> bool {
    let base = base_call(call);
    !base.is_empty() && ours.iter().any(|c| base_call(c) == base)
}

/// Repeat our explicit VIA hop toward a next hop reachable on MQTT.
pub fn relay_toward_mqtt(
    raw: &[u8],
    ours: &[String],
    on_mqtt: impl FnOnce(&str) -> bool,
) -> Option<Vec<u8>> {
    let frame = ax25::parse_frame(raw)?;
    if station_is(ours, &frame.src) || station_is(ours, &frame.dest) {
        return None;
    }
    let bytes = ax25::repeat_if_ours(raw, ours)?;
    let next = ax25::parse_frame(&bytes)?;
    on_mqtt(next.next_hop()).then_some(bytes)
}

/// Repeat our explicit VIA hop from MQTT toward a local radio.
///
/// `None` when the frame is for this station. The caller still needs a radio
/// port it has actually heard the destination on.
pub fn relay_toward_radio(raw: &[u8], ours: &[String]) -> Option<Vec<u8>> {
    let frame = ax25::parse_frame(raw)?;
    if station_is(ours, &frame.src) || station_is(ours, &frame.dest) {
        return None;
    }
    ax25::repeat_if_ours(raw, ours)
}

fn for_us(raw: &[u8], calls: &[String]) -> bool {
    let Some(frame) = ax25::parse_frame(raw) else {
        return false;
    };
    if frame.path_complete() && calls.iter().any(|c| c.eq_ignore_ascii_case(&frame.dest)) {
        return true;
    }
    let Some(repeated) = ax25::repeat_if_ours(raw, calls) else {
        return false;
    };
    ax25::parse_frame(&repeated).is_some_and(|frame| {
        frame.path_complete() && calls.iter().any(|c| c.eq_ignore_ascii_case(&frame.dest))
    })
}

fn should_publish(raw: &[u8], calls: &[String]) -> bool {
    let Some(frame) = ax25::parse_frame(raw) else {
        return true;
    };
    // A digipeated copy addressed to us stays local. Our own SABM, I, and
    // beacon frames have our call as the source and must go out.
    !(station_is(calls, &frame.dest) && !station_is(calls, &frame.src))
}

fn status_online(payload: &str) -> bool {
    matches!(
        payload.trim().to_ascii_lowercase().as_str(),
        "online" | "1" | "true" | "up" | "on"
    )
}

/// Retained `status`. The callsign is the sibling `callsign` topic.
pub fn status_body(online: bool) -> &'static str {
    if online {
        "online"
    } else {
        "offline"
    }
}

/// `(online, callsign)` from a status payload. A bare `online` has no callsign.
pub fn parse_status(payload: &str) -> (bool, String) {
    let mut online = false;
    let mut call = String::new();
    for line in payload.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some((key, value)) = line.split_once(':').or_else(|| line.split_once('=')) {
            let key = key.trim();
            if key.eq_ignore_ascii_case("callsign") || key.eq_ignore_ascii_case("call") {
                call = topic_call(value.trim());
            }
            continue;
        }
        if status_online(line) {
            online = true;
        } else if line.eq_ignore_ascii_case("offline") {
            online = false;
        }
    }
    (online, call)
}

/// Online flag, plus a callsign when the old status text still carries one.
/// A legacy callsign topic uses the path when the payload is only `online`.
fn presence_update(node: &str, payload: &str) -> (bool, String) {
    let (online, call) = parse_status(payload);
    let call = if !call.is_empty() {
        call
    } else if online && !is_node_uuid(node) {
        node.to_string()
    } else {
        String::new()
    };
    (online, call)
}

#[derive(Default)]
struct Heard {
    call: String,
    country: String,
    online: bool,
}

/// `true` when the set of online callsigns changes. The name is kept while
/// the node is offline, so the next `online` does not wait for another read.
fn note_name(
    stations: &mut BTreeMap<String, Heard>,
    node: &str,
    country: &str,
    call: &str,
) -> bool {
    let call = topic_call(call);
    if call.is_empty() {
        return false;
    }
    let entry = stations.entry(node.to_string()).or_default();
    entry.country = country.to_ascii_uppercase();
    if entry.call == call {
        return false;
    }
    let was_online = entry.online;
    entry.call = call;
    was_online
}

fn note_presence(
    stations: &mut BTreeMap<String, Heard>,
    node: &str,
    country: &str,
    online: bool,
    call: &str,
) -> bool {
    let entry = stations.entry(node.to_string()).or_default();
    entry.country = country.to_ascii_uppercase();
    let before = if entry.online {
        entry.call.clone()
    } else {
        String::new()
    };
    if !call.is_empty() {
        let call = topic_call(call);
        if !call.is_empty() {
            entry.call = call;
        }
    }
    entry.online = online;
    let after = if entry.online {
        entry.call.clone()
    } else {
        String::new()
    };
    before != after
}

fn named_online(stations: &BTreeMap<String, Heard>, node: &str) -> bool {
    stations
        .get(node)
        .is_some_and(|node| node.online && !node.call.is_empty() && !node.country.is_empty())
}

/// `true` when the UI has not been told about this id in the last minute.
fn note_due(noted: &mut BTreeMap<String, Instant>, node: &str) -> bool {
    let now = Instant::now();
    if noted
        .get(node)
        .is_some_and(|at| now.saturating_duration_since(*at) < Duration::from_secs(60))
    {
        return false;
    }
    noted.insert(node.to_string(), now);
    true
}

fn station_list(stations: &BTreeMap<String, Heard>) -> Vec<String> {
    let mut calls: Vec<String> = stations
        .values()
        .filter(|node| node.online && !node.call.is_empty())
        .map(|node| node.call.clone())
        .collect();
    calls.sort();
    calls.dedup();
    calls
}

fn publish_status(client: &AsyncClient, topic: &str, online: bool, waiting: &mut u8) {
    if client
        .try_publish(topic, QoS::AtLeastOnce, true, status_body(online))
        .is_ok()
    {
        *waiting = waiting.saturating_add(1);
    }
}

fn publish_callsign(client: &AsyncClient, topic: &str, call: &str, waiting: &mut u8) {
    let call = topic_call(call);
    if call.is_empty() {
        return;
    }
    if client
        .try_publish(topic, QoS::AtLeastOnce, true, call)
        .is_ok()
    {
        *waiting = waiting.saturating_add(1);
    }
}

/// Grey-button reason. A timeout stays a timeout after the link was up.
/// Anything else after ConnAck is a lost link. A refused connect is a fail.
fn fail_kind(err: &rumqttc::ConnectionError, was_up: bool) -> InetFail {
    let timeout = match err {
        rumqttc::ConnectionError::NetworkTimeout | rumqttc::ConnectionError::FlushTimeout => true,
        rumqttc::ConnectionError::Io(io) => io.kind() == std::io::ErrorKind::TimedOut,
        _ => false,
    };
    if timeout {
        InetFail::Timeout
    } else if was_up {
        InetFail::Lost
    } else {
        InetFail::Fail
    }
}

/// Start the client on `rt`. The button turns green only after ConnAck.
pub fn start_link(
    rt: &tokio::runtime::Handle,
    cfg: MqttConfig,
    call: String,
    calls: Vec<String>,
) -> (
    mpsc::Sender<MqttCmd>,
    mpsc::Receiver<MqttEvt>,
    tokio::task::JoinHandle<()>,
) {
    start_link_with_dedup(
        rt,
        cfg,
        call,
        calls,
        super::sabm_dedup::SabmDedup::new(Duration::from_secs(2)),
    )
}

pub(crate) fn start_link_with_dedup(
    rt: &tokio::runtime::Handle,
    cfg: MqttConfig,
    call: String,
    calls: Vec<String>,
    dedup: super::sabm_dedup::SabmDedup,
) -> (
    mpsc::Sender<MqttCmd>,
    mpsc::Receiver<MqttEvt>,
    tokio::task::JoinHandle<()>,
) {
    let (cmd_tx, cmd_rx) = mpsc::channel(64);
    let (evt_tx, evt_rx) = mpsc::channel(256);
    let join = rt.spawn(run(cfg, call, calls, cmd_rx, evt_tx, dedup));
    (cmd_tx, evt_rx, join)
}

async fn run(
    cfg: MqttConfig,
    call: String,
    mut our_calls: Vec<String>,
    mut commands: mpsc::Receiver<MqttCmd>,
    events: mpsc::Sender<MqttEvt>,
    dedup: super::sabm_dedup::SabmDedup,
) {
    let mount_call = topic_call(&call);
    if mount_call.is_empty() {
        let _ = events
            .send(MqttEvt::Phase(MqttPhase::Failed(InetFail::Fail)))
            .await;
        return;
    }
    let host = cfg.host.trim().to_string();
    if host.is_empty() || cfg.port == 0 {
        let _ = events
            .send(MqttEvt::Phase(MqttPhase::Failed(InetFail::Fail)))
            .await;
        return;
    }
    let country = crate::config::normalize_mqtt_country(&cfg.country);
    let node = machine_node_id();
    let root = station_topic(&cfg.mount, &country, &node, cfg.licensed_amateur);
    let ax25_topic = format!("{root}/ax25");
    let status_topic = format!("{root}/status");
    let callsign_topic = format!("{root}/callsign");
    let client_id = format!("GPng-{mount_call}-{}", std::process::id());

    let mut opts = MqttOptions::new(client_id, host, cfg.port);
    // The broker on mivabe.org:1883 is plain TCP. Do not wrap it.
    opts.set_transport(Transport::Tcp);
    if !cfg.username.trim().is_empty() {
        opts.set_credentials(cfg.username.trim(), cfg.password.as_str());
    }
    opts.set_keep_alive(Duration::from_secs(15));
    opts.set_clean_session(true);
    opts.set_last_will(rumqttc::LastWill::new(
        status_topic.clone(),
        status_body(false),
        QoS::AtLeastOnce,
        true,
    ));

    let (client, mut eventloop) = AsyncClient::new(opts, 64);
    let mut sessions =
        KissSessions::with_dedup(Settings::default(), dedup, super::sabm_dedup::Owner::Inet);
    let mut stations: BTreeMap<String, Heard> = BTreeMap::new();
    // Last time we told the UI this id is online. Often enough to refresh
    // last-seen, not on every frame.
    let mut noted: BTreeMap<String, Instant> = BTreeMap::new();
    let mut status_call = mount_call.clone();
    let mut tick = tokio::time::interval(Duration::from_millis(20));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut was_up = false;
    // QoS 1 status publishes still waiting for PubAck. Shutdown waits this out
    // before a clean disconnect, which would otherwise cancel the offline will.
    let mut status_waiting: u8 = 0;
    let _ = events.send(MqttEvt::Phase(MqttPhase::Connecting)).await;

    // Poll on its own task. Sharing it with the 20 ms session tick cancels the
    // TCP connect before the broker can answer, so the button never leaves grey.
    let (net_tx, mut net_rx) = mpsc::channel(32);
    let poll_task = tokio::spawn(async move {
        loop {
            let incoming = eventloop.poll().await;
            let stop = incoming.is_err();
            if net_tx.send(incoming).await.is_err() || stop {
                break;
            }
        }
    });

    loop {
        tokio::select! {
            command = commands.recv() => {
                let Some(command) = command else { break; };
                match command {
                    MqttCmd::Shutdown => {
                        let actions = sessions.close("iNet Disconnected");
                        dispatch(
                            &client,
                            &ax25_topic,
                            &events,
                            &our_calls,
                            &mut sessions,
                            actions,
                        );
                        if was_up {
                            leave_online(
                                &client,
                                &status_topic,
                                status_body(false),
                                &mut net_rx,
                                &mut status_waiting,
                            )
                            .await;
                        }
                        break;
                    }
                    MqttCmd::Calls(calls) => {
                        let next = calls
                            .first()
                            .map(|call| topic_call(call))
                            .filter(|call| !call.is_empty());
                        our_calls = calls;
                        if let Some(next) = next {
                            if next != status_call {
                                status_call = next;
                                if was_up {
                                    publish_callsign(
                                        &client,
                                        &callsign_topic,
                                        &status_call,
                                        &mut status_waiting,
                                    );
                                }
                            }
                        }
                    }
                    MqttCmd::Bridge(raw) => {
                        match client.try_publish(
                            ax25_topic.clone(), QoS::AtMostOnce, false, raw.clone()
                        ) {
                            Ok(()) => {
                                if events.send(MqttEvt::Uplink(raw)).await.is_err() {
                                    break;
                                }
                            }
                            Err(err) => {
                                let message = format!("iNET bridge publish: {err}");
                                tracing::warn!("{message}");
                                let _ = events.try_send(MqttEvt::Warning(message));
                            }
                        }
                    }
                    MqttCmd::Session(command) => {
                        let actions = sessions.command(command, Instant::now());
                        dispatch(
                            &client,
                            &ax25_topic,
                            &events,
                            &our_calls,
                            &mut sessions,
                            actions,
                        );
                    }
                }
            }
            _ = tick.tick() => {
                let actions = sessions.tick(Instant::now());
                dispatch(
                    &client,
                    &ax25_topic,
                    &events,
                    &our_calls,
                    &mut sessions,
                    actions,
                );
            }
            incoming = net_rx.recv() => {
                let Some(incoming) = incoming else { break; };
                match incoming {
                    Ok(Event::Incoming(Incoming::ConnAck(_))) => {
                        was_up = true;
                        let _ = client
                            .subscribe(
                                listen_filter(
                                    &cfg.mount,
                                    &country,
                                    cfg.local_only,
                                    cfg.licensed_amateur,
                                ),
                                QoS::AtLeastOnce,
                            )
                            .await;
                        publish_status(&client, &status_topic, true, &mut status_waiting);
                        publish_callsign(
                            &client,
                            &callsign_topic,
                            &status_call,
                            &mut status_waiting,
                        );
                        let _ = events.send(MqttEvt::Phase(MqttPhase::On)).await;
                    }
                    Ok(Event::Incoming(Incoming::PubAck(_))) => {
                        status_waiting = status_waiting.saturating_sub(1);
                    }
                    Ok(Event::Incoming(Incoming::Publish(publish))) => {
                        on_publish(
                            &cfg.mount,
                            cfg.licensed_amateur,
                            &node,
                            cfg.local_only.then_some(country.as_str()),
                            &our_calls,
                            &publish.topic,
                            &publish.payload,
                            &mut sessions,
                            &mut stations,
                            &mut noted,
                            &client,
                            &ax25_topic,
                            &events,
                        );
                    }
                    Ok(_) => {}
                    Err(err) => {
                        let kind = fail_kind(&err, was_up);
                        let actions = sessions.close(&format!("iNet {}", kind.line()));
                        dispatch(
                            &client,
                            &ax25_topic,
                            &events,
                            &our_calls,
                            &mut sessions,
                            actions,
                        );
                        let _ = events
                            .send(MqttEvt::Phase(MqttPhase::Failed(kind)))
                            .await;
                        if was_up {
                            publish_status(&client, &status_topic, false, &mut status_waiting);
                        }
                        break;
                    }
                }
            }
        }
    }
    poll_task.abort();
}

/// Retained `offline`, then a clean disconnect. A clean disconnect cancels
/// the last-will, so the PubAck has to land first or the broker keeps `online`.
async fn leave_online(
    client: &AsyncClient,
    status_topic: &str,
    payload: &str,
    net_rx: &mut mpsc::Receiver<Result<Event, rumqttc::ConnectionError>>,
    status_waiting: &mut u8,
) {
    if client
        .try_publish(status_topic, QoS::AtLeastOnce, true, payload)
        .is_ok()
    {
        *status_waiting = status_waiting.saturating_add(1);
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while *status_waiting > 0 && tokio::time::Instant::now() < deadline {
        if !note_status_ack(net_rx, status_waiting).await {
            break;
        }
    }
    if client.try_disconnect().is_err() {
        return;
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(200), net_rx.recv()).await {
            Ok(Some(Ok(Event::Outgoing(Outgoing::Disconnect)))) => break,
            Ok(Some(Ok(Event::Incoming(Incoming::PubAck(_))))) => {
                *status_waiting = status_waiting.saturating_sub(1);
            }
            Ok(Some(Ok(_))) => {}
            Err(_) => {}
            Ok(Some(Err(_))) | Ok(None) => break,
        }
    }
}

/// `true` while the poll task is still delivering events.
async fn note_status_ack(
    net_rx: &mut mpsc::Receiver<Result<Event, rumqttc::ConnectionError>>,
    status_waiting: &mut u8,
) -> bool {
    match tokio::time::timeout(Duration::from_millis(200), net_rx.recv()).await {
        Ok(Some(Ok(Event::Incoming(Incoming::PubAck(_))))) => {
            *status_waiting = status_waiting.saturating_sub(1);
            true
        }
        Ok(Some(Ok(_))) => true,
        // The broker has not answered yet. The caller keeps the deadline.
        Err(_) => true,
        Ok(Some(Err(_))) | Ok(None) => false,
    }
}

fn on_publish(
    mount: &str,
    licensed_amateur: bool,
    our_node: &str,
    country_only: Option<&str>,
    our_calls: &[String],
    topic: &str,
    payload: &[u8],
    sessions: &mut KissSessions,
    stations: &mut BTreeMap<String, Heard>,
    noted: &mut BTreeMap<String, Instant>,
    client: &AsyncClient,
    ax25_topic: &str,
    events: &mpsc::Sender<MqttEvt>,
) {
    if let Some(country) = country_only {
        let prefix = format!("{}/{}/", network_root(mount, licensed_amateur), country);
        if !topic.starts_with(&prefix) {
            return;
        }
    }
    let Some((country, node, leaf)) = split_topic(mount, licensed_amateur, topic) else {
        return;
    };
    if node.eq_ignore_ascii_case(our_node) {
        return;
    }
    // Our previous callsign topic. The node id replaced it.
    if !is_node_uuid(&node) && station_is(our_calls, &node) {
        return;
    }
    let previous = stations
        .get(&node)
        .map(|station| (station.call.clone(), station.online));
    match leaf {
        TopicLeaf::Callsign => {
            if note_name(stations, &node, &country, &String::from_utf8_lossy(payload)) {
                let _ = events.try_send(MqttEvt::Stations(station_list(stations)));
            }
        }
        TopicLeaf::Status => {
            let (online, call) = presence_update(&node, &String::from_utf8_lossy(payload));
            if note_presence(stations, &node, &country, online, &call) {
                let _ = events.try_send(MqttEvt::Stations(station_list(stations)));
            }
        }
        TopicLeaf::Ax25 => {
            if payload.is_empty() {
                return;
            }
            // A callsign path is the station. A node path already learned the
            // name from the retained callsign topic.
            if !is_node_uuid(&node) && note_presence(stations, &node, &country, true, &node) {
                let _ = events.try_send(MqttEvt::Stations(station_list(stations)));
            }
            if for_us(payload, our_calls) {
                let actions = sessions.receive(MQTT_PORT, payload, Instant::now());
                dispatch(client, ax25_topic, events, our_calls, sessions, actions);
            }
            let _ = events.try_send(MqttEvt::Downlink(payload.to_vec()));
        }
    }
    let current = stations.get(&node);
    if current.map(|station| &station.call) != previous.as_ref().map(|(call, _)| call)
        || (current.is_some_and(|station| station.online)
            && !previous.is_some_and(|(_, online)| online))
    {
        noted.remove(&node);
    }
    if named_online(stations, &node) && note_due(noted, &node) {
        let Some(entry) = stations.get(&node) else {
            return;
        };
        if let Err(err) = events.try_send(MqttEvt::Joined {
            node: node.clone(),
            call: entry.call.clone(),
            country: entry.country.clone(),
        }) {
            noted.remove(&node);
            tracing::warn!("Could not report iNET station {node}: {err}");
        }
    }
}

fn dispatch(
    client: &AsyncClient,
    topic: &str,
    events: &mpsc::Sender<MqttEvt>,
    calls: &[String],
    sessions: &mut KissSessions,
    actions: Vec<Action>,
) {
    for action in actions {
        match action {
            Action::Transmit { frame, .. } | Action::Broadcast { frame, .. } => {
                if !should_publish(&frame, calls) {
                    continue;
                }
                if client
                    .try_publish(topic, QoS::AtMostOnce, false, frame.clone())
                    .is_err()
                {
                    continue;
                }
                // Publishing is the modem write. An iNET peer answers in
                // milliseconds, before a later tick, and an I-frame ack is
                // refused until this credit lands.
                sessions.transmitted(MQTT_PORT, &frame, Instant::now());
                let _ = events.try_send(MqttEvt::Uplink(frame));
            }
            Action::Event(event) => {
                let _ = events.try_send(MqttEvt::Session(event));
            }
            Action::Warning(message) => {
                let _ = events.try_send(MqttEvt::Warning(message));
            }
            Action::Digipeat { .. } => {
                let _ = events.try_send(MqttEvt::Warning(
                    "iNET received an unexpected transit routing request".into(),
                ));
            }
            Action::HostCommand { .. } => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn via_crosses_inet_between_two_radio_bridges_in_both_directions() {
        let first = vec!["NL0MSK".to_string()];
        let second = vec!["NL1AS".to_string()];
        let sabm = ax25::build_sabm_via("BEER", "NL6MSK", &["NL0MSK", "NL1AS"]);
        let over_inet = relay_toward_mqtt(&sabm, &first, |hop| hop == "NL1AS").unwrap();
        let frame = ax25::parse_frame(&over_inet).unwrap();
        assert_eq!(frame.repeated, [true, false]);
        assert_eq!(frame.next_hop(), "NL1AS");
        let on_radio = relay_toward_radio(&over_inet, &second).unwrap();
        let frame = ax25::parse_frame(&on_radio).unwrap();
        assert_eq!(frame.repeated, [true, true]);
        assert_eq!(frame.next_hop(), "BEER");

        let ua = ax25::build_ua_via("NL6MSK", "BEER", true, &["NL1AS", "NL0MSK"]);
        let over_inet = relay_toward_mqtt(&ua, &second, |hop| hop == "NL0MSK").unwrap();
        let frame = ax25::parse_frame(&over_inet).unwrap();
        assert_eq!(frame.repeated, [true, false]);
        assert_eq!(frame.next_hop(), "NL0MSK");
        let on_radio = relay_toward_radio(&over_inet, &first).unwrap();
        let frame = ax25::parse_frame(&on_radio).unwrap();
        assert_eq!(frame.repeated, [true, true]);
        assert_eq!(frame.next_hop(), "NL6MSK");
        assert_eq!(frame.kind, ax25::Ax25FrameType::Ua);
    }

    #[test]
    fn relay_respects_next_hop_and_does_not_skip_other_digipeaters() {
        let ours = vec!["NL0MSK".to_string()];
        let sabm = ax25::build_sabm_via("BEER", "NL6MSK", &["NL0MSK", "NL1AS", "NL2DIG"]);
        assert!(relay_toward_mqtt(&sabm, &ours, |hop| hop == "BEER").is_none());
        let mqtt = relay_toward_mqtt(&sabm, &ours, |hop| hop == "NL1AS").unwrap();
        assert!(relay_toward_radio(&mqtt, &["NL2DIG".into()]).is_none());
        let radio = relay_toward_radio(&mqtt, &["NL1AS".into()]).unwrap();
        let parsed = ax25::parse_frame(&radio).unwrap();
        assert_eq!(parsed.repeated, [true, true, false]);
        assert_eq!(parsed.next_hop(), "NL2DIG");
    }

    #[test]
    fn direct_frames_and_other_stations_via_are_not_bridged() {
        let ours = vec!["NL0MSK".to_string()];
        let frames = [
            ax25::build_sabm("NL1WNB", "NL6MSK"),
            ax25::build_ua("NL6MSK", "NL1WNB", true),
            ax25::build_i("NL6MSK", "NL1WNB", 0, 0, false, b"hello"),
            ax25::build_rr("NL6MSK", "NL1WNB", 0, true, true),
            ax25::build_disc("NL1WNB", "NL6MSK"),
            ax25::build_sabm_via("NL1WNB", "NL6MSK", &["NL1AS"]),
            ax25::build_sabm_via_complete("NL1WNB", "NL6MSK", &["NL0MSK"]),
        ];
        for frame in frames {
            assert!(relay_toward_mqtt(&frame, &ours, |_| true).is_none());
            assert!(relay_toward_radio(&frame, &ours).is_none());
        }
    }

    #[test]
    fn direct_inet_frames_addressed_to_us_still_reach_sessions() {
        let ours = vec!["NL0MSK".to_string()];
        let addressed = ax25::build_sabm("NL0MSK", "NL1WNB");
        let other = ax25::build_sabm("NL6MSK", "NL1WNB");
        assert!(for_us(&addressed, &ours));
        assert!(!for_us(&other, &ours));
        assert!(relay_toward_radio(&addressed, &ours).is_none());
        assert!(relay_toward_radio(&other, &ours).is_none());

        let mut sessions = KissSessions::new(Settings::default());
        let now = Instant::now();
        let configured = sessions.command(
            SessionCommand::Configure(vec![super::super::session::ChannelConfig {
                channel: 1,
                port: MQTT_PORT,
                local: "NL0MSK".into(),
                elsewhere: false,
                peer: None,
            }]),
            now,
        );
        assert!(configured.is_empty());
        assert!(sessions.receive(MQTT_PORT, &other, now).is_empty());
        assert!(sessions
            .receive(MQTT_PORT, &addressed, now)
            .iter()
            .any(|action| {
                matches!(
                    action,
                    Action::Event(SessionEvent::Connected { channel: 1, .. })
                )
            }));
    }

    #[test]
    fn license_network_topics_and_subscriptions_are_separate() {
        for (licensed, network) in [(true, "HAM"), (false, "CBR")] {
            assert_eq!(
                station_topic("GPng", "nl", "TEST-1", licensed),
                format!("GPng/{network}/NL/TEST-1")
            );
            assert_eq!(
                listen_filter("GPng", "nl", false, licensed),
                format!("GPng/{network}/#")
            );
            assert_eq!(
                listen_filter("GPng", "nl", true, licensed),
                format!("GPng/{network}/NL/#")
            );
            let topic = format!("GPng/{network}/NL/TEST-1/ax25");
            assert!(split_topic("GPng", licensed, &topic).is_some());
            assert!(split_topic("GPng", !licensed, &topic).is_none());
            assert!(split_topic("GPng", licensed, "GPng/NL/TEST-1/ax25").is_none());
        }
    }

    #[test]
    fn custom_and_invalid_mounts_use_the_selected_network() {
        assert_eq!(
            station_topic("Custom", "group1", "TEST", true),
            "Custom/HAM/GROUP1/TEST"
        );
        assert_eq!(listen_filter("bad/#", "nl", true, false), "GPng/CBR/NL/#");
    }

    #[test]
    fn incoming_presence_obeys_network_and_local_scope() {
        let (client, _eventloop) =
            AsyncClient::new(MqttOptions::new("test", "localhost", 1883), 10);
        let (events, mut rx) = mpsc::channel(10);
        let mut sessions = KissSessions::new(Settings::default());
        let mut stations = BTreeMap::new();
        let mut noted = BTreeMap::new();
        for (licensed, country_only, topic) in [
            (false, Some("NL"), "GPng/HAM/NL/OTHER/status"),
            (false, Some("NL"), "GPng/CBR/BE/OTHER/status"),
            (false, Some("NL"), "GPng/CBR/NL/OTHER/status"),
            (true, None, "GPng/CBR/BE/FOREIGN/status"),
            (true, None, "GPng/HAM/BE/FOREIGN/status"),
        ] {
            on_publish(
                "GPng",
                licensed,
                "OURS",
                country_only,
                &[],
                topic,
                b"online",
                &mut sessions,
                &mut stations,
                &mut noted,
                &client,
                "unused",
                &events,
            );
        }
        assert_eq!(stations.len(), 2);
        assert_eq!(stations["OTHER"].country, "NL");
        assert_eq!(stations["FOREIGN"].country, "BE");
        let mut joins = Vec::new();
        while let Ok(event) = rx.try_recv() {
            if let MqttEvt::Joined { call, .. } = event {
                joins.push(call);
            }
        }
        assert_eq!(joins, ["OTHER", "FOREIGN"]);
    }

    #[test]
    fn changed_callsign_and_reconnect_are_reported_without_waiting_for_throttle() {
        let (client, _eventloop) =
            AsyncClient::new(MqttOptions::new("test", "localhost", 1883), 10);
        let (events, mut rx) = mpsc::channel(20);
        let mut sessions = KissSessions::new(Settings::default());
        let mut stations = BTreeMap::new();
        let mut noted = BTreeMap::new();
        let base = "GPng/CBR/NL/12345678-1234-1234-1234-123456789abc";
        for (leaf, payload) in [
            ("callsign", "NL1AS"),
            ("status", "online"),
            ("callsign", "BEER"),
            ("callsign", "BEER"),
            ("status", "offline"),
            ("status", "online"),
        ] {
            on_publish(
                "GPng",
                false,
                "OURS",
                None,
                &[],
                &format!("{base}/{leaf}"),
                payload.as_bytes(),
                &mut sessions,
                &mut stations,
                &mut noted,
                &client,
                "unused",
                &events,
            );
        }
        let mut joins = Vec::new();
        while let Ok(event) = rx.try_recv() {
            if let MqttEvt::Joined { call, .. } = event {
                joins.push(call);
            }
        }
        assert_eq!(joins, ["NL1AS", "BEER", "BEER"]);
    }
}
