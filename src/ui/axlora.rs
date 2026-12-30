use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use serde_json::Value;
use tokio::sync::mpsc;

use crate::tnc::TncCommand;

const SIGNATURE: &[u8] = b"AXLoRaTNC";
const LIMIT: usize = 2048;
const TIMEOUT: Duration = Duration::from_secs(5);
/// Radio writes apply the setting, save it, and only then answer. That pause
/// is longer than a discovery or snapshot read, especially on KISS TCP.
const WRITE_TIMEOUT: Duration = Duration::from_secs(15);
pub(super) const FIELDS: [(&str, &str); 8] = [
    ("frequency", "Frequency (MHz)"),
    ("bandwidth", "Bandwidth (kHz)"),
    ("sf", "Spreading factor"),
    ("cr", "Coding rate"),
    ("power", "Power (dBm)"),
    ("duty", "Duty cycle (%)"),
    ("guard", "Duty-cycle guard"),
    ("correction", "Correction (kHz)"),
];

#[derive(Clone, Debug)]
enum Operation {
    Discover,
    Callsign,
    Get,
    Set(String),
}

struct Pending {
    id: u16,
    op: Operation,
    next: u8,
    bytes: Vec<u8>,
    deadline: Instant,
}

#[derive(Default)]
pub(super) struct Axlora {
    next_id: u16,
    pending: Option<Pending>,
    pub verified: bool,
    pub open: bool,
    pub port: u8,
    pub board: String,
    pub chip: String,
    pub build: String,
    pub max_power: i64,
    pub values: Vec<(String, String)>,
    pub message: String,
    max_reply: usize,
    mycall: String,
}

impl Axlora {
    pub fn reset(&mut self) {
        let next_id = self.next_id;
        *self = Self {
            next_id,
            ..Self::default()
        };
    }
}

pub(super) fn receive_on<'a>(
    radios: &'a mut BTreeMap<u8, Axlora>,
    port: u8,
    payload: &[u8],
    tx: &mpsc::Sender<TncCommand>,
) -> Option<&'a Axlora> {
    let radio = radios.get_mut(&port)?;
    radio.receive(payload, tx);
    Some(radio)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(rx: &mut mpsc::Receiver<TncCommand>) -> (u8, Vec<u8>) {
        match rx.try_recv().unwrap() {
            TncCommand::AxloraControl { port, payload } => (port, payload),
            other => panic!("unexpected command: {other:?}"),
        }
    }

    fn reply(request: &[u8], sequence: u8, flags: u8, text: &str) -> Vec<u8> {
        let mut response = request[..15].to_vec();
        response[10] |= 0x80;
        response[13] = sequence;
        response[14] = flags;
        response.extend_from_slice(text.as_bytes());
        response
    }

    fn discovered(
        client: &mut Axlora,
        tx: &mpsc::Sender<TncCommand>,
        rx: &mut mpsc::Receiver<TncCommand>,
    ) -> Vec<u8> {
        client.discover(tx, 0, "N0CALL");
        let (port, probe) = request(rx);
        assert_eq!(port, 0);
        client.receive(
            &reply(
                &probe,
                0,
                0,
                r#"{"product":"AXLoRaTNC","protocol":1,"maxReply":2048}"#,
            ),
            tx,
        );
        assert!(client.verified);
        let (port, callsign) = request(rx);
        assert_eq!(port, 0);
        assert_eq!(&callsign[15..], b"callsign N0CALL\n");
        client.receive(&reply(&callsign, 0, 0, "OK"), tx);
        request(rx).1
    }

    fn snapshot() -> &'static str {
        r#"@AXL 1 {"schema":1,"board":"heltec_v4","chip":"SX1262","maxPower":22,"build":"test","settings":{"frequency":433.775,"bandwidth":125.0,"sf":9,"cr":5,"power":12,"duty":9.5,"guard":true}}"#
    }

    #[test]
    fn verifies_discovery_and_assembles_config() {
        let (tx, mut rx) = mpsc::channel(8);
        let mut client = Axlora::default();
        let get = discovered(&mut client, &tx, &mut rx);
        assert_eq!(&get[15..], b"config get 1");
        let text = snapshot();
        let split = 70;
        client.receive(&reply(&get, 0, 1, &text[..split]), &tx);
        assert!(client.values.is_empty());
        client.receive(&reply(&get, 1, 0, &text[split..]), &tx);
        assert_eq!(client.board, "heltec v4");
        assert_eq!(client.values.len(), 7);
        assert!(!client.values.iter().any(|(name, _)| name == "correction"));
        assert!(client
            .values
            .iter()
            .any(|(name, value)| name == "duty" && value == "9.5"));
        assert!(client
            .values
            .iter()
            .any(|(name, value)| name == "guard" && value == "true"));
        assert!(client
            .values
            .iter()
            .any(|(name, value)| name == "cr" && value == "4/5"));
    }

    #[test]
    fn rejects_stale_and_out_of_order_chunks() {
        let (tx, mut rx) = mpsc::channel(8);
        let mut client = Axlora::default();
        client.discover(&tx, 0, "N0CALL");
        let probe = request(&mut rx).1;
        let mut stale = reply(
            &probe,
            0,
            0,
            r#"{"product":"AXLoRaTNC","protocol":1,"maxReply":2048}"#,
        );
        stale[11] = stale[11].wrapping_add(1);
        client.receive(&stale, &tx);
        assert!(!client.verified);
        assert!(client.busy());
        client.receive(&reply(&probe, 1, 0, "{}"), &tx);
        assert!(!client.verified);
        assert!(!client.busy());
        assert!(client.message.contains("malformed"));
    }

    #[test]
    fn coding_rate_uses_fraction_in_ui_and_firmware_value_in_command() {
        let (tx, mut rx) = mpsc::channel(8);
        let mut client = Axlora::default();
        let get = discovered(&mut client, &tx, &mut rx);
        client.receive(&reply(&get, 0, 0, snapshot()), &tx);
        assert!(client
            .values
            .iter()
            .any(|(name, value)| name == "cr" && value == "4/5"));
        client.set(&tx, "cr", "4/5");
        assert_eq!(&request(&mut rx).1[15..], b"config set 1 cr 5");
    }

    #[test]
    fn writes_one_field_and_reads_back_after_error_or_timeout() {
        let (tx, mut rx) = mpsc::channel(8);
        let mut client = Axlora::default();
        let get = discovered(&mut client, &tx, &mut rx);
        client.receive(&reply(&get, 0, 0, snapshot()), &tx);
        client.set(&tx, "sf", "9");
        let set = request(&mut rx).1;
        assert_eq!(&set[15..], b"config set 1 sf 9");
        client.receive(
            &reply(&set, 0, 0, "\r\n@AXL 1 {\"error\":\"TX active\"}\r\n"),
            &tx,
        );
        assert!(client.message.contains("TX active"));
        assert!(client.values.is_empty());
        let get = request(&mut rx).1;
        assert_eq!(&get[15..], b"config get 1");
        client.receive(&reply(&get, 0, 0, snapshot()), &tx);
        client.set(&tx, "sf", "9");
        let set = request(&mut rx).1;
        client.receive(&reply(&set, 0, 0, "\r\n@AXL 1 {\"ok\":true}\r\n"), &tx);
        assert!(client.message.is_empty());
        assert!(client.busy());
        let get = request(&mut rx).1;
        assert_eq!(&get[15..], b"config get 1");
        client.receive(&reply(&get, 0, 0, snapshot()), &tx);
        assert!(!client.busy());
        client.set(&tx, "guard", "false");
        let set = request(&mut rx).1;
        assert_eq!(&set[15..], b"config set 1 guard false");
        client.receive(&reply(&set, 0, 0, "\r\n@AXL 1 {\"ok\":true}\r\n"), &tx);
        let get = request(&mut rx).1;
        client.receive(&reply(&get, 0, 0, snapshot()), &tx);
        client.set(&tx, "duty", "1.5");
        assert_eq!(&request(&mut rx).1[15..], b"config set 1 duty 1.5");
        client.set(&tx, "power", "15");
        assert!(client.message.contains("busy"));
        client.pending.as_mut().unwrap().deadline = Instant::now() - Duration::from_secs(1);
        client.tick(&tx);
        assert!(client.message.contains("outcome may be unknown"));
        assert_eq!(&request(&mut rx).1[15..], b"config get 1");
    }

    #[test]
    fn rejects_truncation_and_invalid_input() {
        let (tx, mut rx) = mpsc::channel(8);
        let mut client = Axlora::default();
        let get = discovered(&mut client, &tx, &mut rx);
        client.receive(&reply(&get, 0, 2, snapshot()), &tx);
        assert!(client.values.is_empty());
        assert!(client.message.contains("truncated"));
        client.refresh(&tx);
        let get = request(&mut rx).1;
        client.receive(&reply(&get, 0, 0, snapshot()), &tx);
        client.set(&tx, "sf", "9.5");
        assert!(client.message.contains("integer"));
        assert!(rx.try_recv().is_err());
        client.set(&tx, "guard", "1");
        assert!(client.message.contains("valid"));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn reconnect_invalidates_old_replies_and_sx1276_exposes_correction() {
        let (tx, mut rx) = mpsc::channel(8);
        let mut client = Axlora::default();
        let stale_get = discovered(&mut client, &tx, &mut rx);
        let get = discovered(&mut client, &tx, &mut rx);
        client.receive(&reply(&stale_get, 0, 0, snapshot()), &tx);
        assert!(client.values.is_empty());
        let sx1276 = snapshot()
            .replace("SX1262", "SX1276")
            .replace(r#""power":12"#, r#""power":12,"correction":-1.5"#);
        client.receive(&reply(&get, 0, 0, &sx1276), &tx);
        assert!(client
            .values
            .iter()
            .any(|(name, value)| name == "correction" && value == "-1.5"));
    }

    #[test]
    fn commands_keep_the_flagged_radio_port() {
        let (tx, mut rx) = mpsc::channel(8);
        let mut client = Axlora::default();
        client.discover(&tx, 3, "N0CALL");
        assert_eq!(request(&mut rx).0, 3);
        assert_eq!(client.port, 3);
    }

    #[test]
    fn simultaneous_radios_keep_replies_writes_and_disconnects_separate() {
        let (tx, mut rx) = mpsc::channel(16);
        let mut radios = BTreeMap::new();
        radios
            .entry(1)
            .or_insert_with(Axlora::default)
            .discover(&tx, 1, "N0CALL");
        radios
            .entry(3)
            .or_insert_with(Axlora::default)
            .discover(&tx, 3, "N0CALL");
        let (first_port, first_probe) = request(&mut rx);
        let (second_port, second_probe) = request(&mut rx);
        assert_eq!((first_port, second_port), (1, 3));
        assert_eq!(&first_probe[11..13], &second_probe[11..13]);

        let discovery = r#"{"product":"AXLoRaTNC","protocol":1,"maxReply":2048}"#;
        assert!(receive_on(&mut radios, 2, &reply(&first_probe, 0, 0, discovery), &tx).is_none());
        receive_on(&mut radios, 3, &reply(&second_probe, 0, 0, discovery), &tx);
        receive_on(&mut radios, 1, &reply(&first_probe, 0, 0, discovery), &tx);
        let (second_port, second_call) = request(&mut rx);
        let (first_port, first_call) = request(&mut rx);
        assert_eq!((second_port, first_port), (3, 1));
        receive_on(&mut radios, 1, &reply(&first_call, 0, 0, "OK"), &tx);
        receive_on(&mut radios, 3, &reply(&second_call, 0, 0, "OK"), &tx);
        let (first_port, first_get) = request(&mut rx);
        let (second_port, second_get) = request(&mut rx);
        assert_eq!((first_port, second_port), (1, 3));
        receive_on(
            &mut radios,
            3,
            &reply(&second_get, 0, 0, &snapshot().replace("433.775", "869.4")),
            &tx,
        );
        receive_on(&mut radios, 1, &reply(&first_get, 0, 0, snapshot()), &tx);
        assert!(radios[&1]
            .values
            .iter()
            .any(|(key, value)| key == "frequency" && value == "433.775"));
        assert!(radios[&3]
            .values
            .iter()
            .any(|(key, value)| key == "frequency" && value == "869.4"));

        radios.get_mut(&1).unwrap().set(&tx, "power", "10");
        radios.get_mut(&3).unwrap().set(&tx, "power", "11");
        let (first_port, first_set) = request(&mut rx);
        let (second_port, second_set) = request(&mut rx);
        assert_eq!((first_port, second_port), (1, 3));
        assert_eq!(&first_set[15..], b"config set 1 power 10");
        assert_eq!(&second_set[15..], b"config set 1 power 11");
        radios.get_mut(&1).unwrap().reset();
        receive_on(
            &mut radios,
            3,
            &reply(&second_set, 0, 0, "@AXL 1 {\"ok\":true}"),
            &tx,
        );
        assert_eq!(request(&mut rx).0, 3);
        assert!(!radios[&1].verified);
        assert!(radios[&3].verified && radios[&3].busy());
    }
}

impl Axlora {
    pub fn discover(&mut self, tx: &mpsc::Sender<TncCommand>, port: u8, mycall: &str) {
        self.reset();
        self.port = port;
        self.max_reply = LIMIT;
        self.mycall = mycall.to_owned();
        self.send(tx, Operation::Discover, "");
    }

    pub fn busy(&self) -> bool {
        self.pending.is_some()
    }

    pub fn refresh(&mut self, tx: &mpsc::Sender<TncCommand>) {
        if self.verified && !self.busy() {
            self.send(tx, Operation::Get, "config get 1");
        }
    }

    pub fn set(&mut self, tx: &mpsc::Sender<TncCommand>, field: &str, value: &str) {
        if !self.verified || self.busy() || !self.values.iter().any(|(name, _)| name == field) {
            self.message = "Cannot write this field while the radio is unavailable or busy".into();
            return;
        }
        let raw_value = if field == "cr" {
            match value.trim() {
                "4/5" => "5",
                "4/6" => "6",
                "4/7" => "7",
                "4/8" => "8",
                value => value,
            }
        } else {
            value.trim()
        };
        let parsed = serde_json::from_str::<Value>(raw_value);
        let encoded = match (field, parsed) {
            ("guard", Ok(value @ Value::Bool(_))) => value.to_string(),
            (_, Ok(Value::Number(n)))
                if field != "guard"
                    && (!matches!(field, "sf" | "cr" | "power") || n.as_i64().is_some()) =>
            {
                n.to_string()
            }
            _ => {
                self.message = format!(
                    "{field}: enter a valid {}",
                    if field == "guard" {
                        "true/false value"
                    } else if matches!(field, "sf" | "cr" | "power") {
                        "integer number"
                    } else {
                        "number"
                    }
                );
                return;
            }
        };
        let command = format!("config set 1 {field} {encoded}");
        self.message.clear();
        self.send(tx, Operation::Set(field.to_owned()), &command);
    }

    fn send(&mut self, tx: &mpsc::Sender<TncCommand>, op: Operation, command: &str) {
        if self.busy() {
            self.message = "AXLoRaTNC is busy".into();
            return;
        }
        if command.len() > 240
            || !command.bytes().enumerate().all(|(index, byte)| {
                (0x20..=0x7e).contains(&byte) || (byte == b'\n' && index + 1 == command.len())
            })
        {
            self.message = "Invalid AXLoRaTNC command".into();
            return;
        }
        self.next_id = self.next_id.wrapping_add(1);
        let id = self.next_id;
        let mut payload = SIGNATURE.to_vec();
        payload.push(1);
        payload.push(if matches!(op, Operation::Discover) {
            1
        } else {
            2
        });
        payload.extend_from_slice(&id.to_le_bytes());
        payload.extend_from_slice(&[0, 0]);
        payload.extend_from_slice(command.as_bytes());
        let timeout = if matches!(op, Operation::Set(_)) {
            WRITE_TIMEOUT
        } else {
            TIMEOUT
        };
        match tx.try_send(TncCommand::AxloraControl {
            port: self.port,
            payload,
        }) {
            Ok(()) => {
                self.pending = Some(Pending {
                    id,
                    op,
                    next: 0,
                    bytes: Vec::new(),
                    deadline: Instant::now() + timeout,
                })
            }
            Err(error) => self.message = format!("AXLoRaTNC request not queued: {error}"),
        }
    }

    pub fn tick(&mut self, tx: &mpsc::Sender<TncCommand>) {
        if self
            .pending
            .as_ref()
            .is_some_and(|p| Instant::now() >= p.deadline)
        {
            self.fail(tx, "request timed out");
        }
    }

    pub fn receive(&mut self, payload: &[u8], tx: &mpsc::Sender<TncCommand>) {
        let Some(p) = self.pending.as_mut() else {
            return;
        };
        if payload.len() < 15
            || &payload[..9] != SIGNATURE
            || u16::from_le_bytes([payload[11], payload[12]]) != p.id
        {
            return;
        }
        let expected = if matches!(p.op, Operation::Discover) {
            0x81
        } else {
            0x82
        };
        let flags = payload[14];
        if payload[9] != 1
            || payload[10] != expected
            || payload[13] != p.next
            || flags & !0x07 != 0
            || flags & 0x02 != 0
            || payload.len() - 15 > 240
            || p.bytes.len() + payload.len() - 15 > self.max_reply
        {
            self.fail(tx, "malformed, incomplete, or truncated response");
            return;
        }
        p.bytes.extend_from_slice(&payload[15..]);
        if flags & 0x04 != 0 {
            let error = String::from_utf8_lossy(&p.bytes).trim().to_string();
            self.fail(tx, &format!("request rejected: {error}"));
            return;
        }
        if flags & 1 != 0 {
            if let Some(next) = p.next.checked_add(1) {
                p.next = next;
            } else {
                self.fail(tx, "too many response chunks");
            }
            return;
        }
        let p = self.pending.take().expect("pending response");
        let result = self.complete(&p);
        match result {
            Ok(()) => match p.op {
                Operation::Discover => {
                    let command = format!("callsign {}\n", self.mycall);
                    self.send(tx, Operation::Callsign, &command);
                    if !self.busy() {
                        self.refresh(tx);
                    }
                }
                Operation::Callsign => self.refresh(tx),
                Operation::Set(_) => {
                    self.values.clear();
                    self.refresh(tx);
                }
                Operation::Get => {}
            },
            Err(error) => {
                self.message = format!("AXLoRaTNC {:?}: {error}", p.op);
                if matches!(p.op, Operation::Set(_)) {
                    self.values.clear();
                    self.refresh(tx);
                } else if matches!(p.op, Operation::Callsign) {
                    self.refresh(tx);
                } else if matches!(p.op, Operation::Get) {
                    self.values.clear();
                }
            }
        }
    }

    fn fail(&mut self, tx: &mpsc::Sender<TncCommand>, reason: &str) {
        if let Some(p) = self.pending.take() {
            self.message = match &p.op {
                Operation::Set(field) => format!("{field}: {reason}; write outcome may be unknown"),
                _ => format!("AXLoRaTNC: {reason}"),
            };
            if matches!(p.op, Operation::Set(_)) {
                self.values.clear();
                self.refresh(tx);
            } else if matches!(p.op, Operation::Callsign) {
                self.refresh(tx);
            } else if matches!(p.op, Operation::Get) {
                self.values.clear();
            }
        }
    }

    fn complete(&mut self, p: &Pending) -> Result<(), String> {
        let text = std::str::from_utf8(&p.bytes)
            .map_err(|e| e.to_string())?
            .trim();
        if matches!(p.op, Operation::Callsign) {
            return Ok(());
        }
        if matches!(p.op, Operation::Discover) {
            let json: Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
            if json["product"] != "AXLoRaTNC" || json["protocol"] != 1 {
                return Err("unrecognized discovery response".into());
            }
            let max = json["maxReply"].as_u64().ok_or("missing maxReply")?;
            if max == 0 {
                return Err("invalid maxReply".into());
            }
            self.max_reply = usize::try_from(max).unwrap_or(LIMIT).min(LIMIT);
            self.verified = true;
            self.message.clear();
            return Ok(());
        }
        let body = text
            .strip_prefix("@AXL 1 ")
            .ok_or("invalid config envelope")?;
        let json: Value = serde_json::from_str(body).map_err(|e| e.to_string())?;
        if let Some(error) = json.get("error") {
            return Err(error.as_str().unwrap_or("unknown firmware error").into());
        }
        if matches!(p.op, Operation::Set(_)) {
            return if json["ok"] == true {
                Ok(())
            } else {
                Err("invalid write response".into())
            };
        }
        if json["schema"] != 1 {
            return Err("unsupported configuration schema".into());
        }
        let board = json["board"].as_str().ok_or("missing board")?;
        let chip = json["chip"].as_str().ok_or("missing chip")?;
        let build = json["build"].as_str().ok_or("missing build")?;
        let max_power = json["maxPower"].as_i64().ok_or("missing maxPower")?;
        let settings = json["settings"].as_object().ok_or("missing settings")?;
        let mut values = Vec::new();
        for (field, _) in FIELDS {
            if field == "correction" && chip != "SX1276" {
                continue;
            }
            let value = if field == "guard" {
                settings
                    .get(field)
                    .and_then(Value::as_bool)
                    .map(|v| v.to_string())
            } else if field == "cr" {
                settings
                    .get(field)
                    .and_then(Value::as_u64)
                    .filter(|rate| (5..=8).contains(rate))
                    .map(|rate| format!("{}/{}", rate - 1, rate))
            } else {
                settings
                    .get(field)
                    .and_then(Value::as_number)
                    .map(|number| number.to_string())
            }
            .ok_or_else(|| format!("missing or invalid {field}"))?;
            values.push((field.to_string(), value));
        }
        self.board = board.replace('_', " ");
        self.chip = chip.into();
        self.build = build.into();
        self.max_power = max_power;
        self.values = values;
        Ok(())
    }
}
