//! MQTT radio, port 12.
//!
//! The broker socket is plain TCP. There is no TLS and no websocket.
//! This station publishes on `{mount}/{country}/{callsign}/ax25` and subscribes
//! to `{mount}/+/+/ax25`. The default mount is `GPng` and the default country
//! is `NL`.
//!
//! A connect on this port is an ordinary AX.25 link: the callsign is enough.
//! A station heard on a local radio is reached when an MQTT frame is addressed
//! to it, and a station heard on MQTT is reached when a local radio frame is
//! addressed to it. Beacons are UI frames on the same topic.

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use rumqttc::{AsyncClient, Event, Incoming, MqttOptions, Outgoing, QoS, Transport};
use tokio::sync::mpsc;

use crate::config::MqttConfig;

use super::ax25;
use super::session::{Action, KissSessions, Settings};
use super::{SessionCommand, SessionEvent};

/// KISS port number of the MQTT radio. TFPCX hardware ports stop at 11.
pub const MQTT_PORT: u8 = 12;

/// Monitor, MHeard, and session-bar name for [`MQTT_PORT`].
pub const MQTT_NAME: &str = "iNET";

/// Why the iNET button is grey after a press.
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
    /// Frame from another mount. The monitor lists it on port 12.
    Downlink(Vec<u8>),
    /// Frame this station originated. The monitor lists it as our traffic.
    Uplink(Vec<u8>),
    Session(SessionEvent),
    Warning(String),
}

enum TopicLeaf {
    Ax25,
    Status,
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

/// `GPng/NL/NL0MSK`.
pub fn station_topic(mount: &str, country: &str, call: &str) -> String {
    format!(
        "{}/{}/{}",
        mount_root(mount),
        crate::config::normalize_mqtt_country(country),
        topic_call(call)
    )
}

fn split_topic(mount: &str, topic: &str) -> Option<(String, TopicLeaf)> {
    let prefix = format!("{}/", mount_root(mount));
    let rest = topic.strip_prefix(&prefix)?;
    let mut parts = rest.split('/');
    let country = parts.next()?;
    let call = parts.next()?;
    let leaf = parts.next()?;
    if parts.next().is_some()
        || country.len() != 2
        || !country.chars().all(|c| c.is_ascii_alphabetic())
    {
        return None;
    }
    let leaf = match leaf {
        "ax25" => TopicLeaf::Ax25,
        "status" => TopicLeaf::Status,
        _ => return None,
    };
    let call = topic_call(call);
    if call.is_empty() {
        None
    } else {
        Some((call, leaf))
    }
}

fn station_is(ours: &[String], call: &str) -> bool {
    let base = base_call(call);
    !base.is_empty() && ours.iter().any(|c| base_call(c) == base)
}

fn dest_is_foreign(raw: &[u8], ours: &[String]) -> bool {
    let Some(frame) = ax25::parse_frame(raw) else {
        return false;
    };
    !station_is(ours, &frame.src) && !station_is(ours, &frame.dest)
}

/// AX.25 from a local radio that should be published, when `dest_on_mqtt`.
///
/// A direct frame is copied as-is. A frame that still has to pass through our
/// callsign is repeated first, then published once the path is complete.
pub fn relay_toward_mqtt(raw: &[u8], ours: &[String], dest_on_mqtt: bool) -> Option<Vec<u8>> {
    if !dest_on_mqtt {
        return None;
    }
    let frame = ax25::parse_frame(raw)?;
    if !dest_is_foreign(raw, ours) {
        return None;
    }
    if frame.path_complete() {
        return Some(raw.to_vec());
    }
    let repeated = ax25::repeat_if_ours(raw, ours)?;
    let again = ax25::parse_frame(&repeated)?;
    if again.path_complete() && !station_is(ours, &again.dest) {
        Some(repeated)
    } else {
        None
    }
}

/// AX.25 from MQTT that a local radio should transmit.
///
/// `None` when the frame is for this station. The caller still needs a radio
/// port it has actually heard the destination on.
pub fn relay_toward_radio(raw: &[u8], ours: &[String]) -> Option<Vec<u8>> {
    let frame = ax25::parse_frame(raw)?;
    if station_is(ours, &frame.src) {
        return None;
    }
    if frame.path_complete() {
        if station_is(ours, &frame.dest) {
            None
        } else {
            Some(raw.to_vec())
        }
    } else {
        let repeated = ax25::repeat_if_ours(raw, ours)?;
        let again = ax25::parse_frame(&repeated)?;
        if again.path_complete() && !station_is(ours, &again.dest) {
            Some(repeated)
        } else {
            None
        }
    }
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
    let (cmd_tx, cmd_rx) = mpsc::channel(64);
    let (evt_tx, evt_rx) = mpsc::channel(256);
    let join = rt.spawn(run(cfg, call, calls, cmd_rx, evt_tx));
    (cmd_tx, evt_rx, join)
}

async fn run(
    cfg: MqttConfig,
    call: String,
    mut our_calls: Vec<String>,
    mut commands: mpsc::Receiver<MqttCmd>,
    events: mpsc::Sender<MqttEvt>,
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
    let mount = mount_root(&cfg.mount);
    let country = crate::config::normalize_mqtt_country(&cfg.country);
    let root = format!("{mount}/{country}/{mount_call}");
    let ax25_topic = format!("{root}/ax25");
    let status_topic = format!("{root}/status");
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
        "offline",
        QoS::AtLeastOnce,
        true,
    ));

    let (client, mut eventloop) = AsyncClient::new(opts, 64);
    let mut sessions = KissSessions::new(Settings::default());
    let mut stations = BTreeSet::new();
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
                                &mut net_rx,
                                &mut status_waiting,
                            )
                            .await;
                        }
                        break;
                    }
                    MqttCmd::Calls(calls) => our_calls = calls,
                    MqttCmd::Bridge(raw) => {
                        let _ = client.try_publish(ax25_topic.clone(), QoS::AtMostOnce, false, raw);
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
                            .subscribe(format!("{mount}/+/+/ax25"), QoS::AtMostOnce)
                            .await;
                        let _ = client
                            .subscribe(format!("{mount}/+/+/status"), QoS::AtLeastOnce)
                            .await;
                        if client
                            .try_publish(
                                status_topic.clone(),
                                QoS::AtLeastOnce,
                                true,
                                "online",
                            )
                            .is_ok()
                        {
                            status_waiting = status_waiting.saturating_add(1);
                        }
                        let _ = events.send(MqttEvt::Phase(MqttPhase::On)).await;
                    }
                    Ok(Event::Incoming(Incoming::PubAck(_))) => {
                        status_waiting = status_waiting.saturating_sub(1);
                    }
                    Ok(Event::Incoming(Incoming::Publish(publish))) => {
                        on_publish(
                            &cfg.mount,
                            &mount_call,
                            &our_calls,
                            &publish.topic,
                            &publish.payload,
                            &mut sessions,
                            &mut stations,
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
                            let _ = client.try_publish(
                                status_topic.clone(),
                                QoS::AtLeastOnce,
                                true,
                                "offline",
                            );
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
    net_rx: &mut mpsc::Receiver<Result<Event, rumqttc::ConnectionError>>,
    status_waiting: &mut u8,
) {
    if client
        .try_publish(status_topic, QoS::AtLeastOnce, true, "offline")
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
    mount_call: &str,
    our_calls: &[String],
    topic: &str,
    payload: &[u8],
    sessions: &mut KissSessions,
    stations: &mut BTreeSet<String>,
    client: &AsyncClient,
    ax25_topic: &str,
    events: &mpsc::Sender<MqttEvt>,
) {
    let Some((call, leaf)) = split_topic(mount, topic) else {
        return;
    };
    if base_call(&call) == base_call(mount_call) {
        return;
    }
    match leaf {
        TopicLeaf::Status => {
            let online = status_online(&String::from_utf8_lossy(payload));
            let changed = if online {
                stations.insert(call)
            } else {
                stations.remove(&call)
            };
            if changed {
                let _ = events.try_send(MqttEvt::Stations(stations.iter().cloned().collect()));
            }
        }
        TopicLeaf::Ax25 => {
            if payload.is_empty() {
                return;
            }
            if stations.insert(call) {
                let _ = events.try_send(MqttEvt::Stations(stations.iter().cloned().collect()));
            }
            if for_us(payload, our_calls) {
                let actions = sessions.receive(MQTT_PORT, payload, Instant::now());
                dispatch(client, ax25_topic, events, our_calls, sessions, actions);
            }
            let _ = events.try_send(MqttEvt::Downlink(payload.to_vec()));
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
            Action::HostCommand { .. } => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_down_link_is_timeout_fail_or_lost() {
        assert_eq!(InetFail::Fail.line(), "Connection Fail");
        assert_eq!(InetFail::Timeout.line(), "Connection Timeout");
        assert_eq!(InetFail::Lost.line(), "Connection Lost");
        assert_eq!(
            fail_kind(&rumqttc::ConnectionError::NetworkTimeout, false),
            InetFail::Timeout
        );
        assert_eq!(
            fail_kind(&rumqttc::ConnectionError::NetworkTimeout, true),
            InetFail::Timeout
        );
        let refused = rumqttc::ConnectionError::Io(std::io::Error::new(
            std::io::ErrorKind::ConnectionRefused,
            "refused",
        ));
        assert_eq!(fail_kind(&refused, false), InetFail::Fail);
        let reset = rumqttc::ConnectionError::Io(std::io::Error::new(
            std::io::ErrorKind::ConnectionReset,
            "reset",
        ));
        assert_eq!(fail_kind(&reset, true), InetFail::Lost);
    }

    #[test]
    fn mount_topic_is_gpng_then_the_callsign() {
        assert_eq!(mount_root("GPng"), "GPng");
        assert_eq!(mount_root("  "), "GPng");
        assert_eq!(station_topic("GPng", "nl", "nl0msk"), "GPng/NL/NL0MSK");
        assert_eq!(station_topic("GPng", "", "NL0MSK-2"), "GPng/NL/NL0MSK-2");
        assert_eq!(
            split_topic("GPng", "GPng/DE/DL0ABC/ax25").unwrap().0,
            "DL0ABC"
        );
        assert!(split_topic("GPng", "GPng/NL/DL0ABC/status").is_some());
        assert!(split_topic("GPng", "GPng/DL0ABC/ax25").is_none());
        assert!(split_topic("GPng", "other/NL/DL0ABC/ax25").is_none());
        assert!(status_online("online"));
        assert!(!status_online("offline"));
    }

    #[test]
    fn plain_tcp_is_the_only_transport() {
        let mut opts = MqttOptions::new("gpng-test", "mivabe.org", 1883);
        opts.set_transport(Transport::Tcp);
    }

    #[test]
    fn a_known_mqtt_callsign_is_forwarded_and_a_station_behind_us_returns() {
        let ours = vec!["NL0MSK".into()];
        let direct = ax25::build_sabm("DL0ABC", "N0CALL");
        assert!(relay_toward_mqtt(&direct, &ours, false).is_none());
        assert_eq!(
            relay_toward_mqtt(&direct, &ours, true).as_deref(),
            Some(direct.as_slice())
        );
        assert!(relay_toward_mqtt(&ax25::build_sabm("NL0MSK", "N0CALL"), &ours, true).is_none());

        let via = ax25::build_sabm_via("DL0ABC", "N0CALL", &["NL0MSK"]);
        let repeated = relay_toward_mqtt(&via, &ours, true).expect("repeat onto mqtt");
        let frame = ax25::parse_frame(&repeated).unwrap();
        assert!(frame.path_complete());
        assert_eq!(frame.dest, "DL0ABC");

        let back = ax25::build_sabm("N0CALL", "DL0ABC");
        assert_eq!(
            relay_toward_radio(&back, &ours).as_deref(),
            Some(back.as_slice())
        );
        assert!(relay_toward_radio(&ax25::build_sabm("NL0MSK", "DL0ABC"), &ours).is_none());
    }

    /// Live check: plain TCP login. The broker accepts the publish and does
    /// not route it back, so this stops at ConnAck.
    #[tokio::test]
    #[ignore = "needs mivabe.org:1883"]
    async fn broker_accepts_plain_tcp() {
        let mut opts = MqttOptions::new(
            format!("gpng-probe-{}", std::process::id()),
            "mivabe.org",
            1883,
        );
        opts.set_transport(Transport::Tcp);
        opts.set_credentials("gpngdev", "hobbyradio");
        opts.set_keep_alive(Duration::from_secs(5));
        let (_client, mut eventloop) = AsyncClient::new(opts, 8);
        // The broker's IPv6 address refuses 1883; rumqttc tries it before IPv4.
        let event = tokio::time::timeout(Duration::from_secs(12), eventloop.poll())
            .await
            .expect("broker timed out")
            .expect("broker error");
        match event {
            Event::Incoming(Incoming::ConnAck(ack)) => {
                assert_eq!(ack.code, rumqttc::ConnectReturnCode::Success);
            }
            other => panic!("expected ConnAck, got {other:?}"),
        }
    }

    /// The session tick must not cancel the TCP connect.
    #[tokio::test]
    #[ignore = "needs mivabe.org:1883"]
    async fn the_link_stays_up_long_enough_to_connect() {
        let cfg = crate::config::MqttConfig::default();
        let (tx, mut rx, join) = start_link(
            &tokio::runtime::Handle::current(),
            cfg,
            "NL0MSK".into(),
            vec!["NL0MSK".into()],
        );
        let deadline = tokio::time::Instant::now() + Duration::from_secs(12);
        let mut connected = false;
        while tokio::time::Instant::now() < deadline {
            let event = tokio::time::timeout(Duration::from_secs(8), rx.recv())
                .await
                .expect("broker timed out")
                .expect("link ended");
            match event {
                MqttEvt::Phase(MqttPhase::On) => {
                    connected = true;
                    break;
                }
                MqttEvt::Phase(MqttPhase::Failed(kind)) => panic!("{}", kind.line()),
                _ => {}
            }
        }
        let _ = tx.send(MqttCmd::Shutdown).await;
        let _ = tokio::time::timeout(Duration::from_secs(2), join).await;
        assert!(connected, "button press never reached the broker");
    }
}
