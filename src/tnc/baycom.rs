//! Portable BayCom frame/HDLC and half-duplex core.
//!
//! The caller supplies recovered bits, carrier state, monotonic timestamps and
//! random persistence samples. The backend must clock the transmitted bits,
//! confirm PTT changes and report completion only after all bits leave hardware.
//! AX.25 addressing, connections and retransmissions belong to the session layer.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use thiserror::Error;

pub const EXPERIMENTAL_WARNING: &str =
    "Experimental BayCom: FT232R full-handshake RS232 only, 1200 bit/s. Verify wiring and PTT with the transmitter disabled; see docs/BAYCOM.md.";
pub const BIT_RATE: u32 = 1200;
/// AX.25 frame bytes, excluding HDLC flags and the two-byte FCS.
pub const MAX_FRAME_BYTES: usize = 330;
const FLAG: u8 = 0x7e;
const MAX_STUFFED_BITS: usize = (MAX_FRAME_BYTES + 2) * 8 * 6 / 5 + 8;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum BaycomError {
    #[error("BayCom frame length {0} is outside 1..={MAX_FRAME_BYTES}")]
    FrameLength(usize),
    #[error("BayCom receive frame exceeded its bounded buffer")]
    ReceiveOverflow,
    #[error("HDLC frame aborted")]
    Abort,
    #[error("invalid HDLC bit stuffing")]
    BitStuffing,
    #[error("HDLC frame did not end on a byte boundary")]
    Unaligned,
    #[error("HDLC frame is too short to contain data and FCS")]
    TooShort,
    #[error("HDLC FCS mismatch")]
    Fcs,
    #[error("BayCom transmit queue is full")]
    QueueFull,
    #[error("invalid BayCom settings: {0}")]
    Settings(&'static str),
    #[error("unexpected BayCom hardware completion or PTT state")]
    UnexpectedCompletion,
}

/// CRC-16/IBM-SDLC (AX.25 FCS), transmitted low byte first.
pub fn fcs(bytes: &[u8]) -> u16 {
    let mut crc = 0xffffu16;
    for &byte in bytes {
        crc ^= u16::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0x8408
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

fn flag(bits: &mut Vec<bool>) {
    bits.extend((0..8).map(|shift| FLAG & (1 << shift) != 0));
}

fn encode(frame: &[u8], preamble: usize, tail: usize) -> Vec<bool> {
    let mut bits = Vec::new();
    for _ in 0..preamble {
        flag(&mut bits);
    }
    let mut ones = 0;
    for byte in frame.iter().copied().chain(fcs(frame).to_le_bytes()) {
        for shift in 0..8 {
            let bit = byte & (1 << shift) != 0;
            bits.push(bit);
            ones = if bit { ones + 1 } else { 0 };
            if ones == 5 {
                bits.push(false);
                ones = 0;
            }
        }
    }
    for _ in 0..tail {
        flag(&mut bits);
    }
    bits
}

/// One opening flag, stuffed data/FCS, and one closing flag; bits are LSB first.
pub fn encode_frame(frame: &[u8]) -> Result<Vec<bool>, BaycomError> {
    validate_frame(frame)?;
    Ok(encode(frame, 1, 1))
}

fn validate_frame(frame: &[u8]) -> Result<(), BaycomError> {
    if frame.is_empty() || frame.len() > MAX_FRAME_BYTES {
        Err(BaycomError::FrameLength(frame.len()))
    } else {
        Ok(())
    }
}

/// Use separate instances for transmit and receive line polarity.
pub struct Nrzi {
    level: bool,
}

impl Nrzi {
    pub fn new(initial_level: bool) -> Self {
        Self {
            level: initial_level,
        }
    }

    pub fn encode(&mut self, bit: bool) -> bool {
        self.level ^= !bit;
        self.level
    }

    pub fn decode(&mut self, level: bool) -> bool {
        let bit = level == self.level;
        self.level = level;
        bit
    }
}

/// Streaming, bounded HDLC receiver. Read boundaries have no significance.
#[derive(Default)]
pub struct Receiver {
    window: u8,
    seen: u8,
    ones: u8,
    collecting: bool,
    raw: Vec<bool>,
}

impl Receiver {
    pub fn reset(&mut self) {
        self.window = 0;
        self.seen = 0;
        self.ones = 0;
        self.collecting = false;
        self.raw.clear();
    }

    pub fn push(&mut self, bit: bool) -> Option<Result<Vec<u8>, BaycomError>> {
        self.window = (self.window >> 1) | if bit { 0x80 } else { 0 };
        self.seen = self.seen.saturating_add(1).min(8);
        self.ones = if bit { self.ones.saturating_add(1) } else { 0 };
        if self.collecting {
            self.raw.push(bit);
        }
        if self.ones >= 7 && self.collecting {
            self.collecting = false;
            self.raw.clear();
            return Some(Err(BaycomError::Abort));
        }
        if self.seen == 8 && self.window == FLAG {
            let result = if self.collecting && self.raw.len() > 8 {
                self.raw.truncate(self.raw.len() - 8);
                Some(decode(&self.raw))
            } else {
                None
            };
            self.raw.clear();
            self.collecting = true;
            return result;
        }
        if self.raw.len() > MAX_STUFFED_BITS {
            self.raw.clear();
            self.collecting = false;
            return Some(Err(BaycomError::ReceiveOverflow));
        }
        None
    }
}

fn decode(bits: &[bool]) -> Result<Vec<u8>, BaycomError> {
    let mut bytes = Vec::new();
    let (mut ones, mut used, mut byte) = (0, 0, 0u8);
    for &bit in bits {
        if ones == 5 {
            if bit {
                return Err(BaycomError::BitStuffing);
            }
            ones = 0;
            continue;
        }
        ones = if bit { ones + 1 } else { 0 };
        byte |= u8::from(bit) << used;
        used += 1;
        if used == 8 {
            bytes.push(byte);
            if bytes.len() > MAX_FRAME_BYTES + 2 {
                return Err(BaycomError::ReceiveOverflow);
            }
            used = 0;
            byte = 0;
        }
    }
    if ones == 5 {
        return Err(BaycomError::BitStuffing);
    }
    if used != 0 {
        return Err(BaycomError::Unaligned);
    }
    if bytes.len() < 3 {
        return Err(BaycomError::TooShort);
    }
    let end = bytes.len() - 2;
    if bytes[end..] != fcs(&bytes[..end]).to_le_bytes() {
        return Err(BaycomError::Fcs);
    }
    bytes.truncate(end);
    Ok(bytes)
}

#[derive(Debug, Clone)]
pub struct Settings {
    pub tx_delay: Duration,
    pub tx_tail: Duration,
    pub turnaround: Duration,
    pub slot_time: Duration,
    pub persist: u8,
    /// Bounds include the active frame until completion or explicit failure.
    pub max_frames: usize,
    pub max_bytes: usize,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            tx_delay: Duration::from_millis(300),
            tx_tail: Duration::from_millis(30),
            turnaround: Duration::from_millis(100),
            slot_time: Duration::from_millis(100),
            persist: 63,
            max_frames: 32,
            max_bytes: 32 * MAX_FRAME_BYTES,
        }
    }
}

impl Settings {
    pub fn set_parameter(&mut self, command: u8, value: u8) -> Result<(), BaycomError> {
        let duration = Duration::from_millis(u64::from(value) * 10);
        match command {
            1 => self.tx_delay = duration,
            2 => self.persist = value,
            3 if value != 0 => self.slot_time = duration,
            3 => return Err(BaycomError::Settings("slot time must be positive")),
            4 => self.tx_tail = duration,
            5 if value == 0 => {}
            5 => return Err(BaycomError::Settings("BayCom supports half duplex only")),
            _ => return Err(BaycomError::Settings("unsupported radio parameter")),
        }
        Ok(())
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    /// The backend must confirm the actual line change with `ptt_changed`.
    Ptt(bool),
    /// Clock every bit at 1200 baud; includes preamble, FCS and tail flags.
    SendBits(Vec<bool>),
    /// Local bit-stream completion, NOT an RF acknowledgement.
    Transmitted(Vec<u8>),
    /// An explicitly failed active frame is removed and never replayed here.
    Failed { frame: Vec<u8>, reason: String },
}

#[derive(Clone, Copy)]
enum State {
    Listening,
    AwaitPttOn,
    Sending,
    AwaitPttOff,
    Turnaround(Instant),
}

/// One radio's FIFO, shared by every logical AX.25 channel using that radio.
pub struct Baycom {
    settings: Settings,
    queue: VecDeque<Vec<u8>>,
    active: Option<Vec<u8>>,
    buffered_bytes: usize,
    next_slot: Option<Instant>,
    state: State,
    receiver: Receiver,
}

impl Baycom {
    pub fn new(settings: Settings) -> Result<Self, BaycomError> {
        if settings.max_frames == 0 || settings.max_bytes == 0 {
            return Err(BaycomError::Settings("queue limits must be nonzero"));
        }
        if settings.slot_time.is_zero()
            || [
                settings.tx_delay,
                settings.tx_tail,
                settings.turnaround,
                settings.slot_time,
            ]
            .iter()
            .any(|&d| d > Duration::from_secs(60))
        {
            return Err(BaycomError::Settings(
                "slot time must be positive; timings must not exceed 60 seconds",
            ));
        }
        Ok(Self {
            settings,
            queue: VecDeque::new(),
            active: None,
            buffered_bytes: 0,
            next_slot: None,
            state: State::Listening,
            receiver: Receiver::default(),
        })
    }

    pub fn buffered_frames(&self) -> usize {
        self.queue.len() + usize::from(self.active.is_some())
    }

    pub fn set_parameter(&mut self, command: u8, value: u8) -> Result<(), BaycomError> {
        self.settings.set_parameter(command, value)
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    pub fn buffered_bytes(&self) -> usize {
        self.buffered_bytes
    }

    pub fn enqueue(&mut self, frame: &[u8]) -> Result<(), BaycomError> {
        validate_frame(frame)?;
        let bytes = self
            .buffered_bytes
            .checked_add(frame.len())
            .ok_or(BaycomError::QueueFull)?;
        if self.buffered_frames() >= self.settings.max_frames || bytes > self.settings.max_bytes {
            return Err(BaycomError::QueueFull);
        }
        self.queue.push_back(frame.to_vec());
        self.buffered_bytes = bytes;
        Ok(())
    }

    /// Call on carrier transitions and timer ticks. `random` is uniform 0..=255.
    pub fn poll(&mut self, now: Instant, carrier_busy: bool, random: u8) -> Vec<Action> {
        if let State::Turnaround(until) = self.state {
            if now < until {
                return Vec::new();
            }
            self.state = State::Listening;
        }
        if !matches!(self.state, State::Listening) {
            return Vec::new();
        }
        if carrier_busy || self.queue.is_empty() {
            self.next_slot = None;
            return Vec::new();
        }
        let due = *self.next_slot.get_or_insert(now + self.settings.slot_time);
        if now < due {
            return Vec::new();
        }
        self.next_slot = Some(now + self.settings.slot_time);
        if random > self.settings.persist {
            return Vec::new();
        }
        self.active = self.queue.pop_front();
        self.next_slot = None;
        self.receiver.reset();
        self.state = State::AwaitPttOn;
        vec![Action::Ptt(true)]
    }

    pub fn ptt_changed(&mut self, keyed: bool, now: Instant) -> Result<Vec<Action>, BaycomError> {
        match (self.state, keyed) {
            (State::AwaitPttOn, true) => {
                let frame = self
                    .active
                    .as_ref()
                    .ok_or(BaycomError::UnexpectedCompletion)?;
                let bits = encode(
                    frame,
                    flag_count(self.settings.tx_delay),
                    flag_count(self.settings.tx_tail),
                );
                self.state = State::Sending;
                Ok(vec![Action::SendBits(bits)])
            }
            (State::AwaitPttOff, false) => {
                self.state = State::Turnaround(now + self.settings.turnaround);
                self.receiver.reset();
                Ok(Vec::new())
            }
            _ => Err(BaycomError::UnexpectedCompletion),
        }
    }

    /// Called only after the backend has physically emitted the entire burst.
    pub fn transmit_complete(&mut self) -> Result<Vec<Action>, BaycomError> {
        if !matches!(self.state, State::Sending) {
            return Err(BaycomError::UnexpectedCompletion);
        }
        let frame = self
            .active
            .take()
            .ok_or(BaycomError::UnexpectedCompletion)?;
        self.buffered_bytes -= frame.len();
        self.state = State::AwaitPttOff;
        Ok(vec![Action::Transmitted(frame), Action::Ptt(false)])
    }

    pub fn fail_transmission(&mut self, reason: String) -> Result<Vec<Action>, BaycomError> {
        let frame = self
            .active
            .take()
            .ok_or(BaycomError::UnexpectedCompletion)?;
        self.buffered_bytes -= frame.len();
        self.state = State::AwaitPttOff;
        Ok(vec![Action::Failed { frame, reason }, Action::Ptt(false)])
    }

    /// Recovered HDLC bits, after NRZI decoding; self-reception is suppressed.
    pub fn receive_bit(&mut self, bit: bool) -> Option<Result<Vec<u8>, BaycomError>> {
        if !matches!(self.state, State::Listening) {
            return None;
        }
        self.receiver.push(bit)
    }
}

fn flag_count(duration: Duration) -> usize {
    // Settings cap durations at 60s, so this also fits a 32-bit usize.
    ((duration.as_nanos() * u128::from(BIT_RATE) + 7_999_999_999) / 8_000_000_000).max(1) as usize
}

