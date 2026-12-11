//! Monitor beacon clock.
//!
//! The period is wall-clock time and the send runs on its own thread. The
//! window paint loop is the wrong place for it: egui only runs `update` when
//! Windows delivers a paint, and a minimized or covered window stops getting
//! those. `Instant` also stands still across sleep, so a 60-minute setting
//! would quietly never come due. This thread keeps sending one UI frame per
//! period either way. A long gap (sleep, a stalled window) sends once, then
//! waits the full period again. When that send goes out and `data/MAIL` has
//! `{CALL}.GPM` files, a second UI frame follows to the same address.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime};

use chrono::Local;
use eframe::egui::Context;
use tokio::sync::mpsc;

use crate::config::{clip_beacon, BeaconConfig, BEACON_TEXT_MAX};
use crate::remote::gpi;
use crate::remote::macros::{self, MacroContext};
use crate::tnc::ax25;
use crate::tnc::mqtt::{self, MqttCmd, MQTT_NAME, MQTT_PORT};
use crate::tnc::{SessionCommand, TncCommand};

/// Values the paint loop copies in. The thread reads a clone and does not
/// hold the lock while it reads the beacon file.
#[derive(Clone)]
pub struct BeaconSnap {
    /// KISS or BayCom, or a TFPCX switch that has a KISS radio.
    pub kiss: bool,
    /// WA8DED, alone or as one modem on a TFPCX switch.
    pub wa8ded: bool,
    /// Every KISS port that must carry the beacon. One entry for a single
    /// serial or TCP KISS radio. Every serial and TCP port when several
    /// modems are on.
    pub ports: Vec<u8>,
    pub beacon: BeaconConfig,
    /// Per-port settings are used for TFPCX or while iNET is enabled.
    pub multi_radio: bool,
    /// Logical port belonging to the WA8DED modem.
    pub wa8ded_port: u8,
    /// Maximum information-field size in bytes.
    pub packet_payload: u32,
    pub my_call: String,
    pub qrg: String,
    pub version: String,
    pub cmd_tx: mpsc::Sender<TncCommand>,
    /// MQTT radio, when the session-bar button is on. Beacons go out there too.
    pub mqtt: Option<mpsc::Sender<MqttCmd>>,
    /// `data/MAIL`. Read when a beacon goes out, so a closed window still
    /// sees mail that arrived since the last paint.
    pub mail_dir: PathBuf,
}

/// Background period. Dropping it asks the thread to stop.
pub struct BeaconSchedule {
    shared: Arc<Mutex<Shared>>,
    stop: Arc<AtomicBool>,
}

struct Shared {
    snap: BeaconSnap,
    note: Option<String>,
}

impl BeaconSchedule {
    pub fn start(ctx: Context, snap: BeaconSnap) -> Self {
        let shared = Arc::new(Mutex::new(Shared { snap, note: None }));
        let stop = Arc::new(AtomicBool::new(false));
        let shared_thread = Arc::clone(&shared);
        let stop_thread = Arc::clone(&stop);
        thread::Builder::new()
            .name("beacon".into())
            .spawn(move || run(ctx, shared_thread, stop_thread))
            .expect("beacon thread");
        Self { shared, stop }
    }

    /// Latest setup, callsign, QRG, and radio sender.
    pub fn publish(&self, snap: BeaconSnap) {
        lock(&self.shared).snap = snap;
    }

    /// Send independently of the scheduled clock.
    pub fn send_now(&self) -> String {
        let snap = lock(&self.shared).snap.clone();
        send_now(&snap)
    }

    /// Status from the last send. One take, so a later frame does not repeat it.
    pub fn take_note(&self) -> Option<String> {
        lock(&self.shared).note.take()
    }
}

impl Drop for BeaconSchedule {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|err| err.into_inner())
}

fn run(ctx: Context, shared: Arc<Mutex<Shared>>, stop: Arc<AtomicBool>) {
    let mut clock = BeaconClock::default();
    while !stop.load(Ordering::Relaxed) {
        thread::sleep(Duration::from_secs(1));
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let snap = lock(&shared).snap.clone();
        let now = SystemTime::now();
        let period = period_of(&snap.beacon);
        if !snap.armed() || period.is_zero() {
            clock.disarm();
            continue;
        }
        if !clock.due(period, now) {
            continue;
        }
        // No radio that can send a UI frame. Count the period anyway so
        // turning a modem on later is not a burst of stored beacons.
        if !snap.kiss && !snap.wa8ded && snap.mqtt.is_none() {
            clock.commit(now);
            continue;
        }
        match transmit(&snap) {
            Attempt::Sent(note) | Attempt::Skip(note) => {
                clock.commit(now);
                lock(&shared).note = Some(note);
                ctx.request_repaint();
            }
            // The radio queue did not take the frame. Stay due and try again.
            Attempt::Retry => {}
        }
    }
}

/// Wait since the beacon was armed, or since the last send.
#[derive(Debug, Default)]
struct BeaconClock {
    wait_from: Option<SystemTime>,
}

impl BeaconClock {
    /// `true` when the period has elapsed.
    ///
    /// The first call after [`Self::disarm`] starts the wait and returns
    /// false, so turning the beacon on does not transmit immediately.
    /// A clock step backwards restarts that wait instead of panicking.
    fn due(&mut self, period: Duration, now: SystemTime) -> bool {
        if period.is_zero() {
            self.wait_from = None;
            return false;
        }
        let Some(start) = self.wait_from else {
            self.wait_from = Some(now);
            return false;
        };
        match now.duration_since(start) {
            Ok(elapsed) if elapsed >= period => true,
            Ok(_) => false,
            Err(_) => {
                self.wait_from = Some(now);
                false
            }
        }
    }

    fn commit(&mut self, now: SystemTime) {
        self.wait_from = Some(now);
    }

    fn disarm(&mut self) {
        self.wait_from = None;
    }
}

fn period_of(beacon: &BeaconConfig) -> Duration {
    Duration::from_secs(u64::from(beacon.period_minutes) * 60)
}

#[derive(Debug)]
enum Attempt {
    Sent(String),
    /// Nothing to put on the air. Wait the period before saying so again.
    Skip(String),
    /// `try_send` did not take the frame. Try on the next tick.
    Retry,
}

/// Send once even when the periodic beacon is disabled.
pub fn send_now(snap: &BeaconSnap) -> String {
    if !snap.kiss && !snap.wa8ded && snap.mqtt.is_none() {
        return format!("Manual beacon requires KISS, WA8DED, or {MQTT_NAME}");
    }
    match transmit(snap) {
        Attempt::Sent(note) | Attempt::Skip(note) => note,
        Attempt::Retry => "Beacon not queued: radio queue is full or closed".into(),
    }
}

fn transmit(snap: &BeaconSnap) -> Attempt {
    if !snap.multi_radio {
        return transmit_one(snap);
    }
    let mut notes = Vec::new();
    let mut failures = Vec::new();
    let mut retry = false;
    for radio in snap.radio_snaps() {
        if radio.beacon.source.eq_ignore_ascii_case("none") {
            continue;
        }
        let label = if radio.mqtt.is_some() {
            MQTT_NAME.to_string()
        } else if radio.wa8ded {
            format!("fm{}", radio.wa8ded_port)
        } else {
            format!("fm{}", radio.ports[0])
        };
        match transmit_one(&radio) {
            Attempt::Sent(note) => notes.push(format!("{label}: {note}")),
            Attempt::Skip(note) => failures.push(format!("{label}: {note}")),
            Attempt::Retry => {
                retry = true;
                failures.push(format!("{label}: radio queue is full or closed"));
            }
        }
    }
    if notes.is_empty() {
        if retry {
            Attempt::Retry
        } else if failures.is_empty() {
            Attempt::Skip("All beacons are disabled".into())
        } else {
            Attempt::Skip(failures.join("; "))
        }
    } else {
        notes.extend(failures);
        Attempt::Sent(notes.join("; "))
    }
}

impl BeaconSnap {
    fn radio_snaps(&self) -> Vec<Self> {
        let mut radios = Vec::new();
        if self.kiss {
            for &port in &self.ports {
                let mut radio = self.clone();
                radio.beacon = self.beacon.for_radio(port);
                radio.ports = vec![port];
                radio.wa8ded = false;
                radio.mqtt = None;
                radios.push(radio);
            }
        }
        if self.wa8ded {
            let mut radio = self.clone();
            radio.beacon = self.beacon.for_radio(self.wa8ded_port);
            radio.kiss = false;
            radio.ports.clear();
            radio.mqtt = None;
            radios.push(radio);
        }
        if self.mqtt.is_some() {
            let mut radio = self.clone();
            radio.beacon = self.beacon.for_radio(MQTT_PORT);
            radio.kiss = false;
            radio.wa8ded = false;
            radio.ports.clear();
            radios.push(radio);
        }
        radios
    }

    fn armed(&self) -> bool {
        if self.multi_radio {
            self.radio_snaps().iter().any(|radio| radio.beacon.armed())
        } else {
            self.beacon.armed()
        }
    }
}

fn transmit_one(snap: &BeaconSnap) -> Attempt {
    if !(1..=256).contains(&snap.packet_payload) {
        return Attempt::Skip("Beacon packet length must be between 1 and 256 bytes".into());
    }
    let raw = match snap.beacon.body_for_transmit() {
        Ok(Some(text)) => text,
        Ok(None) => {
            if snap.beacon.uses_file() {
                return Attempt::Skip("Beacon file is empty".into());
            }
            return Attempt::Skip("Beacon is empty".into());
        }
        Err(err) => return Attempt::Skip(err),
    };
    let text = beacon_on_air(
        &raw,
        snap.beacon.uses_file(),
        &macro_ctx(snap),
        snap.packet_payload as usize,
    );
    if text.trim().is_empty() {
        return Attempt::Skip("Beacon is empty".into());
    }
    let (dest, vias) = ax25::parse_unproto(&snap.beacon.address);
    let bytes = text.into_bytes();
    let mut queued = false;
    let mut failed = false;
    if snap.kiss {
        if snap.ports.is_empty() {
            if !snap.wa8ded && snap.mqtt.is_none() {
                return Attempt::Skip("Beacon has no KISS port".into());
            }
            failed = true;
        } else {
            match queue_broadcast(snap, &dest, &vias, bytes.clone()) {
                Ok(()) => queued = true,
                Err(()) => failed = true,
            }
        }
    }
    if snap.wa8ded {
        // The TNC owns the UI header. Point channel 0 at the beacon address,
        // then send the text the same way a monitor line leaves.
        match queue_wa8ded(snap, &dest, &vias, &bytes) {
            Ok(()) => queued = true,
            Err(()) => failed = true,
        }
    }
    if snap.mqtt.is_some() {
        match queue_mqtt(snap, &dest, &vias, bytes.clone()) {
            Ok(()) => queued = true,
            Err(()) => failed = true,
        }
    }
    if !queued {
        return if failed {
            Attempt::Retry
        } else {
            Attempt::Skip("Beacon is empty".into())
        };
    }
    let mut where_to = ax25::unproto_to(&dest, &vias);
    if snap.ports.len() > 1 {
        let list = snap
            .ports
            .iter()
            .map(u8::to_string)
            .collect::<Vec<_>>()
            .join(",");
        where_to = format!("{where_to} ports {list}");
    }
    if snap.mqtt.is_some() {
        where_to = format!("{where_to} {MQTT_NAME}");
    }
    let note = match queue_mail_beacon(snap, &dest, &vias) {
        MailSend::None => format!("beacon {} {}", snap.my_call, where_to),
        MailSend::Sent(line) => format!("beacon {} {}; {line}", snap.my_call, where_to),
        // The beacon already left. Do not retry it; the mail line
        // waits for the next period.
        MailSend::NotQueued => {
            format!(
                "beacon {} {} (mail notice not queued)",
                snap.my_call, where_to
            )
        }
    };
    let note = if failed {
        format!("{note} (one radio did not queue)")
    } else {
        note
    };
    Attempt::Sent(note)
}

/// One UI frame, queued for every KISS port on this station. A single serial
/// or TCP modem has one port. TFPCX names each serial port and each TCP port.
fn queue_mqtt(snap: &BeaconSnap, dest: &str, vias: &[String], data: Vec<u8>) -> Result<(), ()> {
    let Some(tx) = &snap.mqtt else {
        return Ok(());
    };
    tx.try_send(mqtt::MqttCmd::Session(SessionCommand::Unproto {
        port: MQTT_PORT,
        local: snap.my_call.clone(),
        remote: dest.to_string(),
        via: vias.to_vec(),
        data,
    }))
    .map_err(|_| ())
}

fn queue_broadcast(
    snap: &BeaconSnap,
    dest: &str,
    vias: &[String],
    data: Vec<u8>,
) -> Result<(), ()> {
    snap.cmd_tx
        .try_send(TncCommand::Session(SessionCommand::UnprotoBroadcast {
            ports: snap.ports.clone(),
            local: snap.my_call.clone(),
            remote: dest.to_string(),
            via: vias.to_vec(),
            data,
        }))
        .map_err(|_| ())
}

/// `C CALL [via…]` then the information bytes. TFPCX delivers both to the
/// WA8DED modem; a KISS port never sees them.
fn queue_wa8ded(snap: &BeaconSnap, dest: &str, vias: &[String], data: &[u8]) -> Result<(), ()> {
    let mut command = format!("C {dest}");
    for hop in vias {
        command.push(' ');
        command.push_str(hop);
    }
    snap.cmd_tx
        .try_send(TncCommand::HostFrame {
            channel: 0,
            data: command.into_bytes(),
        })
        .map_err(|_| ())?;
    snap.cmd_tx
        .try_send(TncCommand::HostData {
            channel: 0,
            data: data.to_vec(),
        })
        .map_err(|_| ())
}

enum MailSend {
    None,
    Sent(String),
    NotQueued,
}

/// Same destination as the beacon that just queued. No frame when nobody
/// has a `.GPM` file.
fn queue_mail_beacon(snap: &BeaconSnap, dest: &str, via: &[String]) -> MailSend {
    let calls = crate::remote::mail::waiting_calls(&snap.mail_dir);
    let Some(line) = mail_beacon_line(&snap.my_call, &calls) else {
        return MailSend::None;
    };
    let bytes = line.as_bytes();
    let mut sent = false;
    let mut failed = false;
    if snap.kiss && !snap.ports.is_empty() {
        match queue_broadcast(snap, dest, via, bytes.to_vec()) {
            Ok(()) => sent = true,
            Err(()) => failed = true,
        }
    }
    if snap.wa8ded {
        match snap.cmd_tx.try_send(TncCommand::HostData {
            channel: 0,
            data: bytes.to_vec(),
        }) {
            Ok(()) => sent = true,
            Err(_) => failed = true,
        }
    }
    if snap.mqtt.is_some() {
        match queue_mqtt(snap, dest, via, bytes.to_vec()) {
            Ok(()) => sent = true,
            Err(()) => failed = true,
        }
    }
    if sent && !failed {
        MailSend::Sent(line)
    } else if sent {
        MailSend::Sent(format!("{line} (one radio did not queue)"))
    } else {
        MailSend::NotQueued
    }
}

/// `New Mail at {call} for: …`
///
/// Up to seven callsigns, separated by `", "`. More than seven drops the
/// seventh call and ends with ` and others` (no comma before it).
fn mail_beacon_line(mycall: &str, calls: &[String]) -> Option<String> {
    let mycall = mycall.trim();
    if mycall.is_empty() || calls.is_empty() {
        return None;
    }
    let list = if calls.len() > 7 {
        let shown: Vec<&str> = calls.iter().take(6).map(String::as_str).collect();
        format!("{} and others", shown.join(", "))
    } else {
        calls.join(", ")
    };
    Some(format!("New Mail at {mycall} for: {list}"))
}

fn macro_ctx(snap: &BeaconSnap) -> MacroContext {
    let now = Local::now();
    MacroContext {
        version: snap.version.clone(),
        peer_call: String::new(),
        peer_name: String::new(),
        my_call: snap.my_call.clone(),
        channel: 0,
        time: now.format("%H:%M:%S").to_string(),
        date: now.format("%d-%m-%Y").to_string(),
        zone: macros::local_zone(),
        news_hint: if gpi::news_available() {
            "News available — //NEws".into()
        } else {
            String::new()
        },
        origin_line: gpi::random_origin_line(),
        digi: String::new(),
        qrg: snap.qrg.clone(),
        activity: String::new(),
        name_unknown: false,
        home: macros::user_home(
            &snap
                .mail_dir
                .parent()
                .map(|dir| dir.join("USER"))
                .unwrap_or_else(|| std::path::PathBuf::from("data").join("USER")),
        ),
    }
}

/// Expand `%` macros, then keep the beacon inside one UI frame.
pub fn beacon_on_air(raw: &str, from_file: bool, ctx: &MacroContext, max: usize) -> String {
    let expanded = macros::expand(raw, ctx);
    let mut text = if from_file {
        expanded
    } else {
        clip_beacon(expanded.trim(), BEACON_TEXT_MAX)
    };
    if text.len() > max {
        let mut end = max;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn file_beacon_queues_multiple_lines_with_configured_byte_limit() {
        let path =
            std::env::temp_dir().join(format!("gpng-beacon-lines-{}.gpi", std::process::id()));
        let (cmd_tx, mut commands) = mpsc::channel(4);
        let mut snap = BeaconSnap {
            kiss: true,
            wa8ded: false,
            ports: vec![0],
            beacon: BeaconConfig {
                source: "file".into(),
                file: path.to_string_lossy().into_owned(),
                ..BeaconConfig::default()
            },
            multi_radio: false,
            wa8ded_port: 0,
            packet_payload: 128,
            my_call: "N0CALL".into(),
            qrg: String::new(),
            version: String::new(),
            cmd_tx,
            mqtt: None,
            mail_dir: path.with_extension("missing-mail-dir"),
        };

        fs::write(&path, "  %Y\r\nSecond line\n\nThird line\n").unwrap();
        assert!(send_now(&snap).starts_with("beacon "));
        let TncCommand::Session(SessionCommand::UnprotoBroadcast { data, .. }) =
            commands.try_recv().unwrap()
        else {
            panic!("expected beacon broadcast");
        };
        assert_eq!(data, b"  N0CALL\r\nSecond line\n\nThird line\n");
        assert!(commands.try_recv().is_err());

        fs::write(&path, format!("first\n{}", "x".repeat(130))).unwrap();
        assert!(send_now(&snap).starts_with("beacon "));
        let TncCommand::Session(SessionCommand::UnprotoBroadcast { data, .. }) =
            commands.try_recv().unwrap()
        else {
            panic!("expected beacon broadcast");
        };
        assert_eq!(data, format!("first\n{}", "x".repeat(122)).as_bytes());
        assert_eq!(data.len(), 128);

        fs::write(&path, format!("%Y\n{}ëtail", "x".repeat(120))).unwrap();
        assert!(send_now(&snap).starts_with("beacon "));
        let TncCommand::Session(SessionCommand::UnprotoBroadcast { data, .. }) =
            commands.try_recv().unwrap()
        else {
            panic!("expected beacon broadcast");
        };
        assert_eq!(data.len(), 127);
        assert_eq!(data, format!("N0CALL\n{}", "x".repeat(120)).as_bytes());

        snap.packet_payload = 5;
        assert!(send_now(&snap).starts_with("beacon "));
        let TncCommand::Session(SessionCommand::UnprotoBroadcast { data, .. }) =
            commands.try_recv().unwrap()
        else {
            panic!("expected beacon broadcast");
        };
        assert_eq!(data, b"N0CAL");

        snap.packet_payload = 0;
        assert!(send_now(&snap).contains("packet length"));
        assert!(commands.try_recv().is_err());
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn beacon_limit_is_applied_after_expansion() {
        let ctx = MacroContext {
            my_call: "N0CALL".into(),
            ..MacroContext::default()
        };
        assert_eq!(beacon_on_air("%Y\në!", true, &ctx, 8), "N0CALL\n");
        assert_eq!(beacon_on_air("%Y\në!", true, &ctx, 9), "N0CALL\në");
        assert_eq!(beacon_on_air(" %Y ", false, &ctx, 4), "N0CA");
    }

    #[test]
    fn multi_radio_beacons_route_independent_settings() {
        let path =
            std::env::temp_dir().join(format!("gpng-beacon-radio-{}.gpi", std::process::id()));
        fs::write(&path, "Second\nline").unwrap();
        let (cmd_tx, mut commands) = mpsc::channel(16);
        let (mqtt_tx, mut mqtt_commands) = mpsc::channel(4);
        let mut beacon = BeaconConfig {
            text: "Inherited".into(),
            period_minutes: 5,
            ..BeaconConfig::default()
        };
        let mut file = beacon.radio(1);
        file.source = "file".into();
        file.file = path.to_string_lossy().into_owned();
        beacon.set_radio(file);
        let mut disabled = beacon.radio(2);
        disabled.source = "none".into();
        beacon.set_radio(disabled);
        let mut inet = beacon.radio(MQTT_PORT);
        inet.text = "Internet".into();
        beacon.set_radio(inet);
        let mut snap = BeaconSnap {
            kiss: true,
            wa8ded: true,
            ports: vec![0, 1],
            beacon,
            multi_radio: true,
            wa8ded_port: 2,
            packet_payload: 128,
            my_call: "N0CALL".into(),
            qrg: String::new(),
            version: String::new(),
            cmd_tx,
            mqtt: Some(mqtt_tx),
            mail_dir: path.with_extension("missing-mail-dir"),
        };
        assert!(snap.armed());
        assert!(send_now(&snap).contains("iNET"));
        let TncCommand::Session(SessionCommand::UnprotoBroadcast { ports, data, .. }) =
            commands.try_recv().unwrap()
        else {
            panic!("expected first radio");
        };
        assert_eq!(ports, vec![0]);
        assert_eq!(data, b"Inherited");
        let TncCommand::Session(SessionCommand::UnprotoBroadcast { ports, data, .. }) =
            commands.try_recv().unwrap()
        else {
            panic!("expected second radio");
        };
        assert_eq!(ports, vec![1]);
        assert_eq!(data, b"Second\nline");
        assert!(commands.try_recv().is_err());
        let MqttCmd::Session(SessionCommand::Unproto { port, data, .. }) =
            mqtt_commands.try_recv().unwrap()
        else {
            panic!("expected iNET");
        };
        assert_eq!(port, MQTT_PORT);
        assert_eq!(data, b"Internet");

        let mut radio = snap.beacon.radio(2);
        radio.source = "text".into();
        radio.text = "Host modem".into();
        snap.beacon.set_radio(radio);
        let mut file = snap.beacon.radio(1);
        file.file = path
            .with_extension("missing")
            .to_string_lossy()
            .into_owned();
        snap.beacon.set_radio(file);
        assert!(send_now(&snap).contains("cannot be read"));
        assert!(matches!(
            commands.try_recv().unwrap(),
            TncCommand::Session(_)
        ));
        assert!(matches!(
            commands.try_recv().unwrap(),
            TncCommand::HostFrame { channel: 0, .. }
        ));
        let TncCommand::HostData { channel, data } = commands.try_recv().unwrap() else {
            panic!("expected WA8DED data");
        };
        assert_eq!(channel, 0);
        assert_eq!(data, b"Host modem");
        assert!(commands.try_recv().is_err());
        assert!(mqtt_commands.try_recv().is_ok());

        for port in [0, 1, 2, MQTT_PORT] {
            let mut radio = snap.beacon.radio(port);
            radio.source = "none".into();
            snap.beacon.set_radio(radio);
        }
        assert!(!snap.armed());
        assert_eq!(send_now(&snap), "All beacons are disabled");
        assert!(commands.try_recv().is_err());
        assert!(mqtt_commands.try_recv().is_err());
        fs::remove_file(path).unwrap();
    }
}
