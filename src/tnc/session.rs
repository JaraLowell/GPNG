//! Channel-level interface shared by software AX.25 and hostmode TNCs.
//!
//! A terminal channel is not a radio port. KISS circuits are identified by
//! (port, local callsign/SSID, remote callsign/SSID), never by a peer alone.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::time::{Duration, Instant};

use super::ax25::{self, Ax25Frame, Ax25FrameType};
use super::sabm_dedup::{Accepted, Owner, SabmDedup};
use super::{buffers_from_tx, BufferReport, TxSnap};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelConfig {
    pub channel: u8,
    pub port: u8,
    pub local: String,
    /// Already in use on another path (radio vs iNET). The callsign stays
    /// attached: an incoming call is not moved onto a different callsign.
    pub elsewhere: bool,
    /// Peer using this channel on another session service, if known.
    pub peer: Option<String>,
}

/// First channel that answers as `local` and is not already taken.
///
/// Channel numbers are the terminal's. A driver does not invent one, and a
/// free channel with a different callsign is not a substitute.
pub(super) fn steer<'a, I>(
    channels: I,
    taken: impl Fn(u8) -> bool,
    local: &str,
) -> Option<&'a ChannelConfig>
where
    I: IntoIterator<Item = &'a ChannelConfig>,
{
    channels
        .into_iter()
        .find(|config| !config.elsewhere && !taken(config.channel) && config.local == local)
}

pub(super) fn same_endpoint(left: &ChannelConfig, right: &ChannelConfig) -> bool {
    left.channel == right.channel && left.port == right.port && left.local == right.local
}

/// Call this station answers with for one more link to `peer`.
///
/// `circuits` are `(our call, their call)`. The same two calls in either
/// order are one pair. The first link of that pair keeps the pool name,
/// including when that name is already `CALL-10` on the BBS channel.
/// The next link of the same pair takes the next free SSID after that
/// number, then wraps through 0..=15. A different station stays on the
/// pool name. `None` when SSIDs 0..=15 are already in use for this pair.
pub(crate) fn air_call_for_pair(
    pool: &str,
    peer: &str,
    circuits: &[(&str, &str)],
) -> Option<String> {
    let ssid = pair_ssid(pool, peer, circuits)?;
    Some(call_with_ssid(pool, ssid))
}

fn pair_ssid(pool: &str, peer: &str, circuits: &[(&str, &str)]) -> Option<u8> {
    let mut used = [false; 16];
    for &(a, b) in circuits {
        let Some(our) = our_call_in_circuit(pool, peer, a, b) else {
            continue;
        };
        let Some(ssid) = occupied_ssid(our, pool) else {
            continue;
        };
        if (ssid as usize) < used.len() {
            used[ssid as usize] = true;
        }
    }
    let prefer = numeric_ssid(pool).unwrap_or(0);
    if !used[usize::from(prefer)] {
        return Some(prefer);
    }
    let mut n = if prefer == 15 { 0 } else { prefer + 1 };
    for _ in 0..16 {
        if !used[usize::from(n)] {
            return Some(n);
        }
        n = if n == 15 { 0 } else { n + 1 };
    }
    None
}

/// SSID on the air. A bare call is 0. `CALL-10` is 10, not "the pool's first slot".
fn numeric_ssid(call: &str) -> Option<u8> {
    let base = crate::cipher::base_call(call);
    if call.eq_ignore_ascii_case(&base) {
        return Some(0);
    }
    let (_, ssid) = call.rsplit_once('-')?;
    let n: u8 = ssid.parse().ok()?;
    (n <= 15).then_some(n)
}

/// End of the circuit that is this station, when the other end is `peer`.
fn our_call_in_circuit<'a>(pool: &str, peer: &str, a: &'a str, b: &'a str) -> Option<&'a str> {
    let base = crate::cipher::base_call(pool);
    let ours = |call: &str| crate::cipher::base_call(call).eq_ignore_ascii_case(&base);
    let is_peer = |call: &str| call.eq_ignore_ascii_case(peer);
    if ours(a) && is_peer(b) {
        Some(a)
    } else if ours(b) && is_peer(a) {
        Some(b)
    } else {
        None
    }
}

/// SSID this call occupies against `pool`. `CALL-10` occupies 10 even when
/// the pool itself is `CALL-10`, so a BBS does not consume the bare call.
fn occupied_ssid(call: &str, pool: &str) -> Option<u8> {
    let base = crate::cipher::base_call(pool);
    if !crate::cipher::base_call(call).eq_ignore_ascii_case(&base) {
        return None;
    }
    numeric_ssid(call)
}

fn same_station(a: &str, b: &str) -> bool {
    crate::cipher::base_call(a).eq_ignore_ascii_case(&crate::cipher::base_call(b))
}

/// Call the answering side of an internal `{mycall} <-> {mycall}` link.
///
/// `NL0MSK` to `NL0MSK-1` stays inside: the `-1` does not have to exist yet.
/// A requested SSID that is free is kept. One that is already on a link takes
/// the next SSID, the same walk as a second connect from one outside station.
/// The caller's own SSID is never used for both ends, so `NL0MSK` to `NL0MSK`
/// answers as `NL0MSK-1`.
fn self_answer_call(
    pool: &str,
    caller: &str,
    requested: &str,
    live: &[(&str, &str)],
) -> Option<String> {
    let mut used = [false; 16];
    let mut mark = |call: &str| {
        if !same_station(call, pool) {
            return;
        }
        if let Some(ssid) = numeric_ssid(call) {
            used[usize::from(ssid)] = true;
        }
    };
    mark(caller);
    for &(local, remote) in live {
        mark(local);
        mark(remote);
    }
    if let Some(ssid) = numeric_ssid(requested) {
        if !used[usize::from(ssid)] {
            return Some(call_with_ssid(pool, ssid));
        }
    }
    let prefer = numeric_ssid(pool).unwrap_or(0);
    if !used[usize::from(prefer)] {
        return Some(call_with_ssid(pool, prefer));
    }
    let mut n = if prefer == 15 { 0 } else { prefer + 1 };
    for _ in 0..16 {
        if !used[usize::from(n)] {
            return Some(call_with_ssid(pool, n));
        }
        n = if n == 15 { 0 } else { n + 1 };
    }
    None
}

fn call_with_ssid(pool: &str, ssid: u8) -> String {
    let base = crate::cipher::base_call(pool);
    if ssid == numeric_ssid(pool).unwrap_or(0) {
        if ssid == 0 && pool.eq_ignore_ascii_case(&base) {
            base
        } else {
            pool.to_ascii_uppercase()
        }
    } else if ssid == 0 {
        base
    } else {
        format!("{base}-{ssid}")
    }
}

#[derive(Debug, Clone)]
pub enum SessionCommand {
    Configure(Vec<ChannelConfig>),
    Unproto {
        port: u8,
        local: String,
        remote: String,
        via: Vec<String>,
        data: Vec<u8>,
    },
    /// Beacon UI on every listed KISS port. Not the monitor's one-port unproto:
    /// TFPCX must not fold this onto the known-host radio.
    UnprotoBroadcast {
        ports: Vec<u8>,
        local: String,
        remote: String,
        via: Vec<String>,
        data: Vec<u8>,
    },
    Connect {
        channel: u8,
        port: u8,
        local: String,
        remote: String,
        via: Vec<String>,
    },
    Disconnect {
        channel: u8,
    },
    Send {
        channel: u8,
        data: Vec<u8>,
        /// Application receipt, independent of wrapping AX.25 sequence numbers.
        id: Option<u64>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionEvent {
    Error {
        channel: Option<u8>,
        reason: String,
    },
    Connected {
        channel: u8,
        port: u8,
        local: String,
        remote: String,
        via: Vec<String>,
        outgoing: bool,
    },
    Disconnected {
        channel: u8,
        port: u8,
        reason: String,
    },
    Data {
        channel: u8,
        local: String,
        remote: String,
        data: Vec<u8>,
    },
    Acknowledged {
        channel: u8,
        id: u64,
    },
    Reset {
        channel: u8,
        reason: String,
    },
}

#[derive(Debug)]
pub(super) enum Action {
    Transmit {
        port: u8,
        frame: Vec<u8>,
    },
    /// One UI frame, delivered on each port. The switch does not reroute it.
    Broadcast {
        ports: Vec<u8>,
        frame: Vec<u8>,
    },
    HostCommand {
        channel: u8,
        data: Vec<u8>,
    },
    Event(SessionEvent),
    Warning(String),
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Settings {
    pub t1: Duration,
    pub t3: Duration,
    pub retries: u32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            t1: Duration::from_secs(5),
            t3: Duration::from_secs(300),
            retries: 10,
        }
    }
}

impl Settings {
    pub fn from_config(config: &crate::config::TncConfig) -> Self {
        let timing = super::timing::timing_from_tnc_config(config);
        Self {
            t1: Duration::from_secs(u64::from(timing.frack.unwrap_or(5).max(1))),
            ..Self::default()
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Connecting,
    Connected,
    Disconnecting,
}

struct Packet {
    data: Vec<u8>,
    id: Option<u64>,
}

struct Inflight {
    packet: Packet,
    ns: u8,
    sent: Instant,
    written: bool,
}

struct Link {
    config: ChannelConfig,
    remote: String,
    via: Vec<String>,
    state: State,
    vs: u8,
    va: u8,
    vr: u8,
    busy: bool,
    reject_sent: bool,
    received: bool,
    queued: VecDeque<Packet>,
    inflight: Option<Inflight>,
    /// Connection/disconnection retry clock, or an outstanding RR(P).
    timer: Option<Instant>,
    retries: u32,
    activity: Instant,
    local_peer: Option<u8>,
    awaiting_write: bool,
    /// The peer has moved past SABM/UA. Until then a repeated SABM is the
    /// same handshake, not another connection.
    established: bool,
}

impl Link {
    fn new(config: ChannelConfig, remote: String, via: Vec<String>, now: Instant) -> Self {
        Self {
            config,
            remote,
            via,
            state: State::Connecting,
            vs: 0,
            va: 0,
            vr: 0,
            busy: false,
            reject_sent: false,
            received: false,
            queued: VecDeque::new(),
            inflight: None,
            timer: Some(now),
            retries: 0,
            activity: now,
            local_peer: None,
            awaiting_write: true,
            established: false,
        }
    }

    fn reset(&mut self, now: Instant) {
        self.vs = 0;
        self.va = 0;
        self.vr = 0;
        self.busy = false;
        self.reject_sent = false;
        self.received = false;
        self.queued.clear();
        self.inflight = None;
        self.timer = None;
        self.retries = 0;
        self.activity = now;
        self.awaiting_write = false;
        self.established = false;
    }

    fn tx(&self, frame: Vec<u8>, out: &mut Vec<Action>) {
        out.push(Action::Transmit {
            port: self.config.port,
            frame,
        });
    }

    fn sabm(&self, out: &mut Vec<Action>) {
        let via = refs(&self.via);
        self.tx(
            ax25::build_sabm_via(&self.remote, &self.config.local, &via),
            out,
        );
    }

    fn disc(&self, out: &mut Vec<Action>) {
        let via = refs(&self.via);
        self.tx(
            ax25::build_disc_via(&self.remote, &self.config.local, &via),
            out,
        );
    }

    fn rr(&self, pf: bool, command: bool, out: &mut Vec<Action>) {
        self.tx(
            ax25::build_rr_via(
                &self.remote,
                &self.config.local,
                self.vr,
                pf,
                command,
                &refs(&self.via),
            ),
            out,
        );
    }

    fn connected(&self, outgoing: bool, out: &mut Vec<Action>) {
        out.push(Action::Event(SessionEvent::Connected {
            channel: self.config.channel,
            port: self.config.port,
            local: self.config.local.clone(),
            remote: self.remote.clone(),
            via: self.via.clone(),
            outgoing,
        }));
    }

    fn retransmit(&mut self, now: Instant, out: &mut Vec<Action>) {
        if let Some(cur) = &mut self.inflight {
            cur.sent = now;
            self.awaiting_write = true;
            let frame = ax25::build_i_via(
                &self.remote,
                &self.config.local,
                cur.ns,
                self.vr,
                false,
                &cur.packet.data,
                &refs(&self.via),
            );
            self.tx(frame, out);
        }
    }

    fn send_next(&mut self, now: Instant, out: &mut Vec<Action>) {
        if self.state != State::Connected
            || self.busy
            || self.timer.is_some()
            || self.inflight.is_some()
        {
            return;
        }
        let Some(packet) = self.queued.pop_front() else {
            return;
        };
        let ns = self.vs;
        self.vs = (self.vs + 1) & 7;
        let frame = ax25::build_i_via(
            &self.remote,
            &self.config.local,
            ns,
            self.vr,
            false,
            &packet.data,
            &refs(&self.via),
        );
        self.inflight = Some(Inflight {
            packet,
            ns,
            sent: now,
            written: false,
        });
        self.awaiting_write = true;
        self.activity = now;
        self.tx(frame, out);
    }

    fn acknowledge(&mut self, nr: u8, out: &mut Vec<Action>) -> bool {
        if nr != self.va && nr != self.vs {
            return false;
        }
        if nr == self.vs {
            if self.inflight.as_ref().is_some_and(|cur| !cur.written) {
                return false;
            }
            if let Some(cur) = self.inflight.take() {
                self.awaiting_write = false;
                if let Some(id) = cur.packet.id {
                    out.push(Action::Event(SessionEvent::Acknowledged {
                        channel: self.config.channel,
                        id,
                    }));
                }
            }
            self.va = nr;
            if self.timer.is_none() {
                self.retries = 0;
            }
        }
        true
    }

    fn recover(&mut self, now: Instant, reason: &str, out: &mut Vec<Action>) {
        self.reset(now);
        self.state = State::Connecting;
        self.timer = Some(now);
        self.awaiting_write = true;
        out.push(Action::Event(SessionEvent::Reset {
            channel: self.config.channel,
            reason: reason.into(),
        }));
        self.sabm(out);
    }
}

pub(super) struct KissSessions {
    configs: BTreeMap<u8, ChannelConfig>,
    links: BTreeMap<u8, Link>,
    settings: Settings,
    /// TFPCX: a free channel may answer a SABM on any KISS radio.
    any_kiss_port: bool,
    /// Connect dialog named this radio for `(local, remote)`. Not moved
    /// when that station is also heard on another radio.
    pins: BTreeMap<(String, String), u8>,
    dedup: SabmDedup,
    owner: Owner,
}

impl KissSessions {
    #[cfg(test)]
    pub fn new(settings: Settings) -> Self {
        Self::with_dedup(settings, SabmDedup::default(), Owner::Radio)
    }

    pub fn with_dedup(settings: Settings, dedup: SabmDedup, owner: Owner) -> Self {
        Self {
            configs: BTreeMap::new(),
            links: BTreeMap::new(),
            settings,
            any_kiss_port: false,
            pins: BTreeMap::new(),
            dedup,
            owner,
        }
    }

    /// Radio the connect chose for this pair. `None` lets an unanswered
    /// probe lock onto the port that sends UA. Cleared when the connect ends.
    pub fn pin_radio(&mut self, local: &str, remote: &str, port: Option<u8>) {
        let Ok(local) = canonical_call(local) else {
            return;
        };
        let Ok(remote) = canonical_call(remote) else {
            return;
        };
        match port {
            Some(port) => {
                self.pins.insert((local, remote), port);
            }
            None => {
                self.pins.remove(&(local, remote));
            }
        }
    }

    fn pinned_port(&self, local: &str, remote: &str) -> Option<u8> {
        let local = canonical_call(local).unwrap_or_else(|_| local.to_ascii_uppercase());
        let remote = canonical_call(remote).unwrap_or_else(|_| remote.to_ascii_uppercase());
        self.pins.get(&(local, remote)).copied()
    }

    /// This call pair already has a circuit on a different radio.
    fn live_elsewhere(&self, port: u8, local: &str, remote: &str) -> bool {
        self.links.values().any(|link| {
            link.config.port != port && link.config.local == local && link.remote == remote
        })
    }

    /// Radio that already owns `(local, remote)`, including SSID variants of `local`.
    fn circuit_port(&self, local: &str, remote: &str) -> Option<u8> {
        self.links.iter().find_map(|(_, link)| {
            (same_station(&link.config.local, local) && link.remote == remote)
                .then_some(link.config.port)
        })
    }

    /// A connect request on one TFPCX radio can use a channel set up for another.
    pub fn listen_on_every_kiss_port(&mut self) {
        self.any_kiss_port = true;
    }

    pub(super) fn held_channels(&self) -> BTreeSet<u8> {
        self.links.keys().copied().collect()
    }

    pub fn command(&mut self, command: SessionCommand, now: Instant) -> Vec<Action> {
        let mut out = Vec::new();
        let channel = command_channel(&command);
        if let Err(err) = self.handle_command(command, now, &mut out) {
            out.push(Action::Event(SessionEvent::Error {
                channel,
                reason: err,
            }));
        }
        out
    }

    fn handle_command(
        &mut self,
        command: SessionCommand,
        now: Instant,
        out: &mut Vec<Action>,
    ) -> Result<(), String> {
        match command {
            SessionCommand::Unproto {
                port,
                local,
                remote,
                via,
                data,
            } => {
                if !crate::tnc::is_logical_port(port) || data.len() > 256 {
                    return Err(
                        "unproto requires KISS port 0..15 or iNET 99, and at most 256 information bytes"
                            .into(),
                    );
                }
                let local = canonical_call(&local)?;
                let remote = canonical_call(&remote)?;
                let via = validate_via(via)?;
                out.push(Action::Transmit {
                    port,
                    frame: ax25::build_ui(&remote, &local, &refs(&via), &data),
                });
            }
            SessionCommand::UnprotoBroadcast {
                mut ports,
                local,
                remote,
                via,
                data,
            } => {
                if ports.is_empty()
                    || ports.iter().any(|port| !crate::tnc::is_logical_port(*port))
                    || data.len() > 256
                {
                    return Err(
                        "beacon requires KISS ports 0..15 or iNET 99, and at most 256 information bytes"
                            .into(),
                    );
                }
                ports.sort_unstable();
                ports.dedup();
                let local = canonical_call(&local)?;
                let remote = canonical_call(&remote)?;
                let via = validate_via(via)?;
                out.push(Action::Broadcast {
                    ports,
                    frame: ax25::build_ui(&remote, &local, &refs(&via), &data),
                });
            }
            SessionCommand::Configure(configs) => {
                let configs = validate_configs(configs)?;
                for (&ch, link) in &self.links {
                    if configs
                        .get(&ch)
                        .is_none_or(|cfg| !same_endpoint(cfg, &link.config))
                    {
                        return Err(format!(
                            "ch{ch}: disconnect before changing its callsign or radio port"
                        ));
                    }
                }
                self.configs = configs;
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
                    .ok_or_else(|| format!("ch{channel}: no session configuration"))?
                    .clone();
                if port != config.port || canonical_call(&local)? != config.local {
                    return Err(format!(
                        "ch{channel}: requested endpoint does not match session configuration"
                    ));
                }
                if config.elsewhere || self.links.contains_key(&channel) {
                    return Err(format!("ch{channel}: already in use"));
                }
                let remote = canonical_call(&remote)?;
                let via = validate_via(via)?;
                if same_station(&config.local, &remote) {
                    // Our own call, with or without an SSID. Nothing is sent.
                    // The first idle channel becomes the called side.
                    let Some(mut answer) = self
                        .configs
                        .values()
                        .find(|c| {
                            c.channel != channel
                                && !c.elsewhere
                                && !self.links.contains_key(&c.channel)
                        })
                        .cloned()
                    else {
                        return Err("all local channels for this endpoint are busy".into());
                    };
                    let live: Vec<(String, String)> = self
                        .links
                        .values()
                        .map(|link| (link.config.local.clone(), link.remote.clone()))
                        .collect();
                    let refs: Vec<(&str, &str)> = live
                        .iter()
                        .map(|(ours, theirs)| (ours.as_str(), theirs.as_str()))
                        .collect();
                    let Some(answer_call) =
                        self_answer_call(&config.local, &config.local, &remote, &refs)
                    else {
                        return Err("all local channels for this endpoint are busy".into());
                    };
                    answer.local = answer_call.clone();
                    answer.port = config.port;
                    answer.elsewhere = false;
                    if let Some(stored) = self.configs.get_mut(&answer.channel) {
                        stored.local.clone_from(&answer.local);
                        stored.port = answer.port;
                        stored.elsewhere = false;
                    }
                    let mut link = Link::new(config.clone(), answer_call, Vec::new(), now);
                    let mut other =
                        Link::new(answer.clone(), config.local.clone(), Vec::new(), now);
                    link.reset(now);
                    other.reset(now);
                    link.state = State::Connected;
                    other.state = State::Connected;
                    link.local_peer = Some(answer.channel);
                    other.local_peer = Some(channel);
                    // The answer is reported first so the UI can name that
                    // channel before it rewrites the session table.
                    other.connected(false, out);
                    link.connected(true, out);
                    self.links.insert(answer.channel, other);
                    self.links.insert(channel, link);
                } else {
                    if self.find(config.port, &config.local, &remote).is_some() {
                        return Err(
                            "this exact radio port and callsign pair is already in use".into()
                        );
                    }
                    let mut link = Link::new(config.clone(), remote.clone(), via.clone(), now);
                    let local = via
                        .is_empty()
                        .then(|| {
                            self.configs
                                .values()
                                .find(|c| {
                                    c.channel != channel
                                        && c.port == config.port
                                        && c.local == remote
                                        && !self.links.contains_key(&c.channel)
                                })
                                .cloned()
                        })
                        .flatten();
                    if let Some(answer) = local {
                        let mut other =
                            Link::new(answer.clone(), config.local.clone(), Vec::new(), now);
                        link.reset(now);
                        other.reset(now);
                        link.state = State::Connected;
                        other.state = State::Connected;
                        link.local_peer = Some(answer.channel);
                        other.local_peer = Some(channel);
                        other.connected(false, out);
                        link.connected(true, out);
                        self.links.insert(answer.channel, other);
                    } else {
                        if via.is_empty() && self.owns(config.port, &remote) {
                            return Err("all local channels for this endpoint are busy".into());
                        }
                        link.sabm(out);
                    }
                    self.links.insert(channel, link);
                }
            }
            SessionCommand::Disconnect { channel } => {
                let Some(mut link) = self.links.remove(&channel) else {
                    return Err(format!("ch{channel}: no connection to disconnect"));
                };
                link.queued.clear();
                link.inflight = None;
                if let Some(other) = link.local_peer {
                    let other_port = self
                        .links
                        .get(&other)
                        .map(|link| link.config.port)
                        .unwrap_or(link.config.port);
                    self.links.remove(&other);
                    disconnected(other, other_port, "local disconnect", out);
                    disconnected(channel, link.config.port, "local disconnect", out);
                } else if link.state == State::Connecting {
                    link.disc(out);
                    disconnected(
                        channel,
                        link.config.port,
                        "connection attempt cancelled",
                        out,
                    );
                } else {
                    link.state = State::Disconnecting;
                    link.timer = Some(now);
                    link.awaiting_write = true;
                    link.retries = 0;
                    link.disc(out);
                    self.links.insert(channel, link);
                }
            }
            SessionCommand::Send { channel, data, id } => {
                let link = self
                    .links
                    .get_mut(&channel)
                    .ok_or_else(|| format!("ch{channel}: not connected"))?;
                if link.state != State::Connected {
                    return Err(format!("ch{channel}: not connected"));
                }
                if data.len() > 256 {
                    return Err(format!("ch{channel}: AX.25 information exceeds 256 bytes"));
                }
                if let Some(other) = link.local_peer {
                    let local = link.config.local.clone();
                    let remote = link.remote.clone();
                    out.push(Action::Event(SessionEvent::Data {
                        channel: other,
                        local: remote,
                        remote: local,
                        data,
                    }));
                    if let Some(id) = id {
                        out.push(Action::Event(SessionEvent::Acknowledged { channel, id }));
                    }
                } else {
                    link.queued.push_back(Packet { data, id });
                    link.send_next(now, out);
                }
            }
        }
        Ok(())
    }

    fn pair_circuits(&self) -> Vec<(String, String)> {
        let mut circuits: Vec<_> = self
            .links
            .values()
            .map(|link| (link.config.local.clone(), link.remote.clone()))
            .collect();
        circuits.extend(self.configs.values().filter_map(|config| {
            if config.elsewhere && !self.links.contains_key(&config.channel) {
                config
                    .peer
                    .as_ref()
                    .map(|peer| (config.local.clone(), peer.clone()))
            } else {
                None
            }
        }));
        circuits
    }

    /// UA whose source SSID is not the call we sent SABM to. The called
    /// station stepped its own SSID because this from/to pair was already up.
    fn take_bumped_answer(&mut self, port: u8, frame: &Ax25Frame) -> Option<u8> {
        if frame.kind != Ax25FrameType::Ua || frame.command || !frame.poll {
            return None;
        }
        let ch = self.links.iter().find_map(|(&ch, link)| {
            (link.config.port == port
                && link.state == State::Connecting
                && link.config.local == frame.dest
                && crate::cipher::base_call(&link.remote)
                    .eq_ignore_ascii_case(&crate::cipher::base_call(&frame.src)))
            .then_some(ch)
        })?;
        if let Some(link) = self.links.get_mut(&ch) {
            link.remote = frame.src.clone();
        }
        Some(ch)
    }

    /// A SABM that still belongs to a link whose UA may not have been heard.
    /// The newest such channel is the one just opened, including when it
    /// answered as `CALL-1` while the SABM is still addressed to `CALL`.
    fn open_handshake(&self, port: u8, dest: &str, src: &str) -> Option<u8> {
        self.links
            .iter()
            .filter(|(_, link)| {
                link.config.port == port
                    && !link.established
                    && link.state != State::Disconnecting
                    && link.local_peer.is_none()
                    && link.remote == src
                    && same_station(&link.config.local, dest)
            })
            .map(|(&channel, _)| channel)
            .max()
    }

    fn find(&self, port: u8, local: &str, remote: &str) -> Option<u8> {
        self.links.iter().find_map(|(&ch, l)| {
            (l.config.port == port && l.config.local == local && l.remote == remote).then_some(ch)
        })
    }

    pub fn receive(&mut self, port: u8, payload: &[u8], now: Instant) -> Vec<Action> {
        let mut out = Vec::new();
        let Some(frame) = ax25::parse_frame(payload) else {
            return out;
        };
        let ours: Vec<_> = self
            .configs
            .values()
            .filter(|c| self.any_kiss_port || c.port == port)
            .map(|c| c.local.clone())
            .collect();
        if let Some(repeated) = ax25::repeat_if_ours(payload, &ours) {
            let Some(again) = ax25::parse_frame(&repeated) else {
                return out;
            };
            // Digipeat turn is done. If we are the destination, consume the
            // frame on the circuit's radio — do not TX a copy and do not run
            // endpoint logic on the digipeater RX port (that spawned CALL-1
            // answers and dropped cross-port UAs via live_elsewhere).
            if again.path_complete() && self.owns(port, &again.dest) {
                let deliver = self
                    .circuit_port(&again.dest, &again.src)
                    .unwrap_or(port);
                out.extend(self.receive(deliver, &repeated, now));
                return out;
            }
            out.push(Action::Transmit {
                port,
                frame: repeated,
            });
            return out;
        }
        if !frame.path_complete() {
            return out;
        }
        // A copy of a pair that is already linked on another radio is not
        // traffic for this port. A new SABM is a second connect: the answer
        // below takes the next SSID. The monitor still lists the copy.
        if frame.kind != Ax25FrameType::Sabm
            && self.find(port, &frame.dest, &frame.src).is_none()
            && self.live_elsewhere(port, &frame.dest, &frame.src)
        {
            return out;
        }
        let channel = self.find(port, &frame.dest, &frame.src);
        if frame.kind == Ax25FrameType::Sabm && frame.command {
            let dedup = self.dedup.clone();
            let mut dedup = match dedup.lock() {
                Ok(guard) => guard,
                Err(reason) => return vec![Action::Warning(reason.into())],
            };
            if let Some(accepted) = dedup.find(&frame.src, &frame.dest, now) {
                if accepted.owner != self.owner || accepted.port != port {
                    return out;
                }
                if let Some(link) = self.links.get(&accepted.channel) {
                    reply_from(&frame, port, &link.config.local, &mut out);
                    return out;
                }
                dedup.release(self.owner, port, accepted.channel);
            }
            if let Some(ch) = self.open_handshake(port, &frame.dest, &frame.src) {
                if !dedup.has_capacity() {
                    reply(&frame, port, false, &mut out);
                    out.push(Action::Warning("SABM deduplication table is full".into()));
                    return out;
                }
                let Some(link) = self.links.get_mut(&ch) else {
                    out.push(Action::Warning(format!(
                        "missing link ch{ch} during SABM handshake"
                    )));
                    return out;
                };
                let announce = link.state == State::Connecting;
                let local = link.config.local.clone();
                link.reset(now);
                link.state = State::Connected;
                link.via = ax25::reply_via(&frame.via);
                reply_from(&frame, port, &local, &mut out);
                if announce {
                    link.connected(true, &mut out);
                }
                dedup.record(
                    &frame.src,
                    &frame.dest,
                    Accepted {
                        owner: self.owner,
                        port,
                        channel: ch,
                        at: now,
                    },
                );
                return out;
            }
            if let Some(ch) = channel {
                let state = self.links[&ch].state;
                let local_peer = self.links[&ch].local_peer.is_some();
                if state == State::Disconnecting || local_peer {
                    reply(&frame, port, false, &mut out);
                    return out;
                }
                // Digipeated SABM for a link that is already up is AX.25 reset
                // of that circuit — not a second SSID (CALL-1) answer.
                if !frame.via.is_empty() {
                    let local = self.links[&ch].config.local.clone();
                    if let Some(link) = self.links.get_mut(&ch) {
                        link.reset(now);
                        link.state = State::Connected;
                        link.established = false;
                        link.via = ax25::reply_via(&frame.via);
                    }
                    reply_from(&frame, port, &local, &mut out);
                    return out;
                }
                // Direct SABM while the pair is up: another connection, next SSID.
            }
            if let Some(mut config) = self.incoming_config(port, &frame.dest) {
                if !dedup.has_capacity() {
                    reply(&frame, port, false, &mut out);
                    out.push(Action::Warning("SABM deduplication table is full".into()));
                    return out;
                }
                // The pair counts on every radio. The station being connected
                // to answers the next one as the next SSID (`CALL-1`).
                let circuits = self.pair_circuits();
                let refs: Vec<(&str, &str)> = circuits
                    .iter()
                    .map(|(ours, theirs)| (ours.as_str(), theirs.as_str()))
                    .collect();
                let Some(local) = air_call_for_pair(&config.local, &frame.src, &refs) else {
                    reply(&frame, port, false, &mut out);
                    return out;
                };
                config.local = local;
                if let Some(stored) = self.configs.get_mut(&config.channel) {
                    stored.local = config.local.clone();
                }
                let mut link = Link::new(
                    config.clone(),
                    frame.src.clone(),
                    ax25::reply_via(&frame.via),
                    now,
                );
                link.reset(now);
                link.state = State::Connected;
                reply_from(&frame, port, &config.local, &mut out);
                link.connected(false, &mut out);
                self.links.insert(config.channel, link);
                dedup.record(
                    &frame.src,
                    &frame.dest,
                    Accepted {
                        owner: self.owner,
                        port,
                        channel: config.channel,
                        at: now,
                    },
                );
            } else if self.owns(port, &frame.dest) {
                reply(&frame, port, false, &mut out);
            }
            return out;
        }
        let Some(ch) = channel.or_else(|| self.take_bumped_answer(port, &frame)) else {
            if self.owns(port, &frame.dest)
                && frame.command
                && (frame.kind == Ax25FrameType::Disc
                    || (frame.poll && frame.kind != Ax25FrameType::Sabm))
            {
                reply(&frame, port, false, &mut out);
            }
            return out;
        };
        let Some(link) = self.links.get_mut(&ch) else {
            out.push(Action::Warning(format!("missing link ch{ch} for matched frame")));
            return out;
        };
        if link.local_peer.is_some() {
            return out;
        }
        if frame.kind == Ax25FrameType::Disc && frame.command {
            let ua = link.state != State::Connecting;
            let link_port = link.config.port;
            reply(&frame, port, ua, &mut out);
            self.links.remove(&ch);
            disconnected(ch, link_port, "peer disconnected", &mut out);
            return out;
        }
        if frame.kind == Ax25FrameType::Dm
            && !frame.command
            && (frame.poll || link.state == State::Connected)
        {
            let link_port = link.config.port;
            self.links.remove(&ch);
            disconnected(ch, link_port, "peer refused or closed the link", &mut out);
            return out;
        }
        if frame.kind == Ax25FrameType::Ua && !frame.command && frame.poll {
            match link.state {
                State::Connecting => {
                    link.reset(now);
                    link.state = State::Connected;
                    link.established = true;
                    link.connected(true, &mut out);
                }
                State::Connected => {
                    link.established = true;
                }
                State::Disconnecting => {
                    let link_port = link.config.port;
                    self.links.remove(&ch);
                    disconnected(ch, link_port, "disconnect acknowledged", &mut out);
                }
            }
            return out;
        }
        if link.state != State::Connected {
            return out;
        }
        if frame.kind == Ax25FrameType::Frmr && !frame.command {
            link.recover(now, "peer rejected a frame", &mut out);
            return out;
        }
        if !matches!(
            frame.kind,
            Ax25FrameType::Info | Ax25FrameType::Rr | Ax25FrameType::Rnr | Ax25FrameType::Rej
        ) || (frame.kind == Ax25FrameType::Info && !frame.command)
        {
            return out;
        }
        if frame.info.len() > 256 {
            link.recover(now, "AX.25 information exceeds the receive limit", &mut out);
            return out;
        }
        if !link.acknowledge(frame.nr, &mut out) {
            link.recover(now, "invalid acknowledgement sequence", &mut out);
            return out;
        }
        // I or RR means the peer heard the UA. The handshake is over.
        link.established = true;
        link.activity = now;
        if frame.kind == Ax25FrameType::Info {
            match ax25::classify_recv_i(link.vr, frame.ns, link.received) {
                ax25::RecvI::Accept => {
                    link.vr = (link.vr + 1) & 7;
                    link.reject_sent = false;
                    link.received = true;
                    out.push(Action::Event(SessionEvent::Data {
                        channel: ch,
                        local: link.config.local.clone(),
                        remote: link.remote.clone(),
                        data: frame.info,
                    }));
                    link.rr(frame.poll, false, &mut out);
                }
                ax25::RecvI::Duplicate => {
                    link.rr(frame.poll, false, &mut out);
                }
                ax25::RecvI::Reject { expected, .. } => {
                    if !link.reject_sent {
                        link.reject_sent = true;
                        link.tx(
                            ax25::build_rej_via(
                                &link.remote,
                                &link.config.local,
                                expected,
                                frame.poll,
                                &refs(&link.via),
                            ),
                            &mut out,
                        );
                    } else if frame.poll {
                        link.rr(true, false, &mut out);
                    }
                }
            }
        } else {
            link.busy = frame.kind == Ax25FrameType::Rnr;
            let final_reply = !frame.command && frame.poll && link.timer.is_some();
            if final_reply {
                link.timer = None;
                link.awaiting_write = false;
                link.retries = 0;
            }
            if frame.command && frame.poll {
                link.rr(true, false, &mut out);
            }
            if frame.kind == Ax25FrameType::Rej {
                match ax25::classify_rej(link.vs, frame.nr) {
                    ax25::RecvRej::Resend if !link.busy => link.retransmit(now, &mut out),
                    ax25::RecvRej::Ack => {}
                    ax25::RecvRej::Reset { .. } => {
                        link.recover(now, "REJ N(R) outside the send window", &mut out);
                    }
                    ax25::RecvRej::Resend => {}
                }
            } else if !link.busy && final_reply {
                link.retransmit(now, &mut out);
            }
        }
        link.send_next(now, &mut out);
        out
    }

    fn owns(&self, port: u8, call: &str) -> bool {
        self.configs
            .values()
            .any(|c| (self.any_kiss_port || c.port == port) && c.local == call)
    }

    /// Free channel whose callsign is `local`. TFPCX may move it onto the radio that called.
    fn incoming_config(&self, port: u8, local: &str) -> Option<ChannelConfig> {
        let busy: Vec<u8> = self.links.keys().copied().collect();
        let taken = |channel: u8| busy.contains(&channel);
        if let Some(config) = steer(
            self.configs.values().filter(|c| c.port == port),
            &taken,
            local,
        ) {
            let mut config = config.clone();
            config.elsewhere = false;
            return Some(config);
        }
        if !self.any_kiss_port {
            return None;
        }
        steer(self.configs.values(), &taken, local).map(|config| {
            let mut config = config.clone();
            config.port = port;
            config.elsewhere = false;
            config
        })
    }

    pub fn tick(&mut self, now: Instant) -> Vec<Action> {
        let mut out = Vec::new();
        let mut failed = Vec::new();
        for (&ch, link) in &mut self.links {
            if link.local_peer.is_some() || link.awaiting_write {
                continue;
            }
            let due = if let Some(sent) = link.timer {
                now.duration_since(sent) >= self.settings.t1
            } else if link.state == State::Connected {
                link.inflight
                    .as_ref()
                    .is_some_and(|p| now.duration_since(p.sent) >= self.settings.t1)
                    || now.duration_since(link.activity)
                        >= if link.busy {
                            self.settings.t1
                        } else {
                            self.settings.t3
                        }
            } else {
                false
            };
            if !due {
                continue;
            }
            if link.retries >= self.settings.retries {
                failed.push(ch);
                continue;
            }
            link.retries += 1;
            link.timer = Some(now);
            link.awaiting_write = true;
            match link.state {
                State::Connecting => link.sabm(&mut out),
                State::Disconnecting => link.disc(&mut out),
                State::Connected => link.rr(true, true, &mut out),
            }
        }
        for ch in failed {
            let link_port = self
                .links
                .get(&ch)
                .map(|link| link.config.port)
                .unwrap_or(0);
            self.links.remove(&ch);
            disconnected(ch, link_port, "AX.25 retry limit exceeded", &mut out);
        }
        out
    }

    /// Lock an unanswered probe onto the radio that sent UA or DM.
    /// A connect that already named its radio does not move. Once the link
    /// is up, hearing the station on another radio does not move it either.
    /// Standalone KISS never calls this.
    pub fn adopt_port(&mut self, port: u8, payload: &[u8]) -> bool {
        let Some(frame) = ax25::parse_frame(payload) else {
            return false;
        };
        if frame.command || !matches!(frame.kind, Ax25FrameType::Ua | Ax25FrameType::Dm) {
            return false;
        }
        if self.find(port, &frame.dest, &frame.src).is_some() {
            return false;
        }
        if self.pinned_port(&frame.dest, &frame.src).is_some() {
            return false;
        }
        let Some(channel) = self.links.iter().find_map(|(&channel, link)| {
            (link.state == State::Connecting
                && link.config.local == frame.dest
                && link.remote == frame.src
                && link.config.port != port)
                .then_some(channel)
        }) else {
            return false;
        };
        if let Some(link) = self.links.get_mut(&channel) {
            link.config.port = port;
        }
        if let Some(config) = self.configs.get_mut(&channel) {
            config.port = port;
        }
        true
    }

    /// Credit a write to the circuit with these calls, whichever port carried it.
    /// TFPCX may probe more than one port before the answer locks the circuit.
    pub fn credit_transmit(&mut self, payload: &[u8], now: Instant) {
        let Some(frame) = ax25::parse_frame(payload) else {
            return;
        };
        let Some(port) = self.links.iter().find_map(|(_, link)| {
            (link.config.local == frame.src && link.remote == frame.dest)
                .then_some(link.config.port)
        }) else {
            return;
        };
        self.transmitted(port, payload, now);
    }

    pub fn transmitted(&mut self, port: u8, payload: &[u8], now: Instant) {
        let Some(frame) = ax25::parse_frame(payload) else {
            return;
        };
        let Some(ch) = self.find(port, &frame.src, &frame.dest) else {
            return;
        };
        let Some(link) = self.links.get_mut(&ch) else {
            return;
        };
        link.activity = now;
        let timed_control = match frame.kind {
            Ax25FrameType::Sabm => link.state == State::Connecting,
            Ax25FrameType::Disc => link.state == State::Disconnecting,
            Ax25FrameType::Rr => frame.command && frame.poll && link.timer.is_some(),
            _ => false,
        };
        if timed_control {
            link.timer = Some(now);
            link.awaiting_write = false;
        } else if frame.kind == Ax25FrameType::Info {
            if let Some(cur) = link.inflight.as_mut().filter(|cur| cur.ns == frame.ns) {
                cur.sent = now;
                cur.written = true;
                link.awaiting_write = false;
            }
        }
    }

    pub fn close(&mut self, reason: &str) -> Vec<Action> {
        let mut out = Vec::new();
        for link in self.links.values() {
            disconnected(link.config.channel, link.config.port, reason, &mut out);
        }
        self.links.clear();
        out
    }

    /// A circuit that is connecting, connected, or disconnecting.
    /// An empty `ports` set means every circuit on this modem.
    pub fn busy_on(&self, ports: &BTreeSet<u8>) -> bool {
        self.links
            .values()
            .any(|link| ports.is_empty() || ports.contains(&link.config.port))
    }

    /// Drop circuits on `ports` without sending DISC. The COM port is about to go away.
    pub fn close_on(&mut self, ports: &BTreeSet<u8>, reason: &str) -> Vec<Action> {
        let channels: Vec<(u8, u8)> = self
            .links
            .iter()
            .filter(|(_, link)| ports.is_empty() || ports.contains(&link.config.port))
            .map(|(channel, link)| (*channel, link.config.port))
            .collect();
        let mut out = Vec::new();
        for (channel, port) in channels {
            disconnected(channel, port, reason, &mut out);
            self.links.remove(&channel);
        }
        out
    }

    pub fn buffers(&self) -> BufferReport {
        let snaps: Vec<_> = self
            .links
            .values()
            .map(|l| {
                let pending = l.inflight.as_ref().filter(|p| !p.written);
                TxSnap {
                    channel: l.config.channel,
                    peer: l.remote.clone(),
                    not_sent: l.queued.len() as u32 + u32::from(pending.is_some()),
                    unack: u32::from(l.inflight.as_ref().is_some_and(|p| p.written)),
                    tries: l.retries,
                    waiting_bytes: l.queued.iter().map(|p| p.data.len() as u32).sum::<u32>()
                        + pending.map_or(0, |p| p.packet.data.len() as u32),
                }
            })
            .collect();
        buffers_from_tx(&snaps)
    }
}

fn disconnected(channel: u8, port: u8, reason: &str, out: &mut Vec<Action>) {
    out.push(Action::Event(SessionEvent::Disconnected {
        channel,
        port,
        reason: reason.into(),
    }));
}

fn reply(frame: &Ax25Frame, port: u8, ua: bool, out: &mut Vec<Action>) {
    let via = ax25::reply_via(&frame.via);
    let frame = if ua {
        ax25::build_ua_via(&frame.src, &frame.dest, frame.poll, &refs(&via))
    } else {
        ax25::build_dm_via(&frame.src, &frame.dest, frame.poll, &refs(&via))
    };
    out.push(Action::Transmit { port, frame });
}

/// UA from `our` rather than the callsign the SABM was addressed to.
fn reply_from(frame: &Ax25Frame, port: u8, our: &str, out: &mut Vec<Action>) {
    let via = ax25::reply_via(&frame.via);
    out.push(Action::Transmit {
        port,
        frame: ax25::build_ua_via(&frame.src, our, frame.poll, &refs(&via)),
    });
}

fn refs(calls: &[String]) -> Vec<&str> {
    calls.iter().map(String::as_str).collect()
}

pub(super) fn canonical_call(call: &str) -> Result<String, String> {
    let (base, ssid) = ax25::parse_call_ssid(call)?;
    if ssid == 0 {
        Ok(base)
    } else {
        Ok(format!("{base}-{ssid}"))
    }
}

pub(super) fn command_channel(command: &SessionCommand) -> Option<u8> {
    match command {
        SessionCommand::Connect { channel, .. }
        | SessionCommand::Send { channel, .. }
        | SessionCommand::Disconnect { channel } => Some(*channel),
        _ => None,
    }
}

pub(super) fn validate_configs(
    configs: Vec<ChannelConfig>,
) -> Result<BTreeMap<u8, ChannelConfig>, String> {
    let mut result = BTreeMap::new();
    for mut config in configs {
        if config.channel == 0
            || config.channel > 15
            || !crate::tnc::is_logical_port(config.port)
        {
            return Err(
                "session channel must be 1..=15 and radio port must be KISS 0..15 or iNET 99"
                    .into(),
            );
        }
        config.local = canonical_call(&config.local)?;
        if let Some(peer) = &mut config.peer {
            *peer = canonical_call(peer)?;
        }
        let ch = config.channel;
        if result.insert(ch, config).is_some() {
            return Err(format!("duplicate session channel {ch}"));
        }
    }
    Ok(result)
}

pub(super) fn validate_via(via: Vec<String>) -> Result<Vec<String>, String> {
    if via.len() > 8 {
        return Err("AX.25 supports at most eight digipeaters".into());
    }
    via.iter().map(|v| canonical_call(v)).collect()
}

#[cfg(test)]
mod port_tests {
    use super::*;
    use std::time::Instant;

    fn connecting() -> (KissSessions, Instant) {
        let mut sessions = KissSessions::new(Settings::default());
        sessions.listen_on_every_kiss_port();
        let now = Instant::now();
        let setup = sessions.command(
            SessionCommand::Configure(vec![ChannelConfig {
                channel: 1,
                port: 1,
                local: "NL0MSK".into(),
                elsewhere: false,
                peer: None,
            }]),
            now,
        );
        assert!(setup.is_empty());
        let started = sessions.command(
            SessionCommand::Connect {
                channel: 1,
                port: 1,
                local: "NL0MSK".into(),
                remote: "NL1AS".into(),
                via: Vec::new(),
            },
            now,
        );
        assert!(started
            .iter()
            .any(|action| matches!(action, Action::Transmit { port: 1, .. })));
        (sessions, now)
    }

    fn connected_port(actions: &[Action]) -> Option<u8> {
        actions.iter().find_map(|action| match action {
            Action::Event(SessionEvent::Connected { port, .. }) => Some(*port),
            _ => None,
        })
    }

    #[test]
    fn named_radio_stays_when_the_answer_is_also_heard_elsewhere() {
        let (mut sessions, now) = connecting();
        sessions.pin_radio("NL0MSK", "NL1AS", Some(1));
        let ua = ax25::build_ua("NL0MSK", "NL1AS", true);
        assert!(!sessions.adopt_port(2, &ua));
        assert!(sessions.receive(2, &ua, now).is_empty());
        assert_eq!(connected_port(&sessions.receive(1, &ua, now)), Some(1));
    }

    #[test]
    fn up_link_keeps_its_radio_when_the_pair_is_heard_again() {
        let (mut sessions, now) = connecting();
        sessions.pin_radio("NL0MSK", "NL1AS", Some(1));
        let ua = ax25::build_ua("NL0MSK", "NL1AS", true);
        assert_eq!(connected_port(&sessions.receive(1, &ua, now)), Some(1));
        let rr = ax25::build_rr("NL0MSK", "NL1AS", 0, true, true);
        assert!(!sessions.adopt_port(2, &rr));
        // No channel data and no DM. The copy is only a monitor line.
        assert!(sessions.receive(2, &rr, now).is_empty());
        let disc = sessions.command(SessionCommand::Disconnect { channel: 1 }, now);
        assert!(disc
            .iter()
            .any(|action| matches!(action, Action::Transmit { port: 1, .. })));
    }

    fn dedup_session(dedup: SabmDedup, owner: Owner, channel: u8, port: u8) -> KissSessions {
        let mut sessions = KissSessions::with_dedup(Settings::default(), dedup, owner);
        assert!(sessions
            .command(
                SessionCommand::Configure(vec![ChannelConfig {
                    channel,
                    port,
                    local: "NL0MSK".into(),
                    elsewhere: false,
                    peer: None,
                }]),
                Instant::now()
            )
            .is_empty());
        sessions
    }

    #[test]
    fn simultaneous_radio_and_inet_accept_only_one_sabm() {
        use std::sync::{Arc, Barrier};
        let dedup = SabmDedup::new(Duration::from_secs(2));
        let barrier = Arc::new(Barrier::new(2));
        let now = Instant::now();
        let inet = crate::tnc::mqtt::MQTT_PORT;
        let workers: Vec<_> = [(Owner::Radio, 1, 0), (Owner::Inet, 2, inet)]
            .into_iter()
            .map(|(owner, channel, port)| {
                let mut sessions = dedup_session(dedup.clone(), owner, channel, port);
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    sessions.receive(port, &ax25::build_sabm("NL0MSK", "NL1AS"), now)
                })
            })
            .collect();
        let results: Vec<_> = workers
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .collect();
        assert_eq!(
            results
                .iter()
                .filter(|actions| actions
                    .iter()
                    .any(|action| matches!(action, Action::Event(SessionEvent::Connected { .. }))))
                .count(),
            1
        );
        assert_eq!(
            results.iter().filter(|actions| actions.is_empty()).count(),
            1
        );
    }

    #[test]
    fn sabm_window_preserves_retry_and_expires_from_first_acceptance() {
        let dedup = SabmDedup::new(Duration::from_millis(2000));
        let inet_port = crate::tnc::mqtt::MQTT_PORT;
        let mut radio = dedup_session(dedup.clone(), Owner::Radio, 1, 0);
        radio.listen_on_every_kiss_port();
        let mut inet = dedup_session(dedup, Owner::Inet, 2, inet_port);
        let now = Instant::now();
        let sabm = ax25::build_sabm("NL0MSK", "NL1AS");
        assert_eq!(connected_port(&radio.receive(0, &sabm, now)), Some(0));
        assert!(radio.receive(1, &sabm, now).is_empty());
        let _ = radio.receive(0, &ax25::build_rr("NL0MSK", "NL1AS", 0, true, true), now);
        let retry = radio.receive(0, &sabm, now + Duration::from_millis(1999));
        assert!(retry.iter().any(|a| matches!(a, Action::Transmit { .. })));
        assert!(!retry
            .iter()
            .any(|a| matches!(a, Action::Event(SessionEvent::Connected { .. }))));
        assert!(inet
            .receive(inet_port, &sabm, now + Duration::from_millis(1999))
            .is_empty());
        assert_eq!(
            connected_port(&inet.receive(inet_port, &sabm, now + Duration::from_millis(2000))),
            Some(inet_port)
        );
    }

    #[test]
    fn rejected_sabm_does_not_reserve_and_zero_disables_filter() {
        let dedup = SabmDedup::new(Duration::from_secs(2));
        let inet_port = crate::tnc::mqtt::MQTT_PORT;
        let mut empty = KissSessions::with_dedup(Settings::default(), dedup.clone(), Owner::Radio);
        let mut inet = dedup_session(dedup, Owner::Inet, 2, inet_port);
        let now = Instant::now();
        let sabm = ax25::build_sabm("NL0MSK", "NL1AS");
        let _ = empty.receive(0, &sabm, now);
        assert_eq!(
            connected_port(&inet.receive(inet_port, &sabm, now)),
            Some(inet_port)
        );

        let dedup = SabmDedup::new(Duration::ZERO);
        let mut radio = dedup_session(dedup.clone(), Owner::Radio, 1, 0);
        let mut inet = dedup_session(dedup, Owner::Inet, 2, inet_port);
        assert_eq!(connected_port(&radio.receive(0, &sabm, now)), Some(0));
        assert_eq!(
            connected_port(&inet.receive(inet_port, &sabm, now)),
            Some(inet_port)
        );
    }

    #[test]
    fn dedup_distinguishes_peers_and_destinations() {
        let dedup = SabmDedup::new(Duration::from_secs(2));
        let now = Instant::now();
        let mut state = dedup.lock().unwrap();
        state.record(
            "NL1AS",
            "NL0MSK",
            Accepted {
                owner: Owner::Radio,
                port: 0,
                channel: 1,
                at: now,
            },
        );
        assert!(state.find("NL1AS", "NL0MSK", now).is_some());
        assert!(state.find("NL2AS", "NL0MSK", now).is_none());
        assert!(state.find("NL1AS", "NL0MSK-1", now).is_none());
    }

    #[test]
    fn second_port_answers_the_same_station_as_ssid_1() {
        let mut sessions = KissSessions::new(Settings::default());
        sessions.listen_on_every_kiss_port();
        let now = Instant::now();
        let setup = sessions.command(
            SessionCommand::Configure(vec![
                ChannelConfig {
                    channel: 1,
                    port: 1,
                    local: "NL0MSK".into(),
                    elsewhere: false,
                    peer: None,
                },
                ChannelConfig {
                    channel: 2,
                    port: 1,
                    local: "NL0MSK".into(),
                    elsewhere: false,
                    peer: None,
                },
            ]),
            now,
        );
        assert!(setup.is_empty());
        let first = sessions.receive(1, &ax25::build_sabm("NL0MSK", "NL1AS"), now);
        assert_eq!(connected_port(&first), Some(1));
        assert!(first.iter().any(|action| matches!(
            action,
            Action::Event(SessionEvent::Connected { local, .. }) if local == "NL0MSK"
        )));
        // The pair is already up on port 1. Port 2 is a new connect, so the
        // answer is NL0MSK-1. Port 1 is left alone.
        let second = sessions.receive(2, &ax25::build_sabm("NL0MSK", "NL1AS"), now);
        assert!(second.iter().any(|action| matches!(
            action,
            Action::Event(SessionEvent::Connected {
                channel: 2,
                port: 2,
                local,
                remote,
                ..
            }) if local == "NL0MSK-1" && remote == "NL1AS"
        )));
        let copy = ax25::build_i("NL0MSK", "NL1AS", 0, 0, false, b"heard on 2");
        assert!(sessions.receive(2, &copy, now).is_empty());
    }

    #[test]
    fn four_radios_answer_the_same_pair_with_distinct_on_air_calls() {
        let mut sessions = KissSessions::new(Settings::default());
        sessions.listen_on_every_kiss_port();
        let now = Instant::now();
        let configs = (1..=4)
            .map(|channel| ChannelConfig {
                channel,
                port: 1,
                local: "NL0MSK".into(),
                elsewhere: false,
                peer: None,
            })
            .collect();
        assert!(sessions
            .command(SessionCommand::Configure(configs), now)
            .is_empty());

        let sabm = ax25::build_sabm("NL0MSK", "NL1AS");
        for (channel, port) in (1..=4).zip([0, 1, 7, 11]) {
            let actions = sessions.receive(port, &sabm, now);
            let expected = if channel == 1 {
                "NL0MSK".to_string()
            } else {
                format!("NL0MSK-{}", channel - 1)
            };
            assert!(actions.iter().any(|action| matches!(
                action,
                Action::Event(SessionEvent::Connected { channel: ch, port: radio, local, remote, .. })
                    if *ch == channel && *radio == port && local == &expected && remote == "NL1AS"
            )), "{actions:?}");
            assert!(
                actions.iter().any(|action| match action {
                    Action::Transmit { port: radio, frame } => {
                        *radio == port
                            && ax25::parse_frame(frame).is_some_and(|reply| {
                                reply.kind == Ax25FrameType::Ua
                                    && reply.src == expected
                                    && reply.dest == "NL1AS"
                            })
                    }
                    _ => false,
                }),
                "{actions:?}"
            );
            let retry = sessions.receive(port, &sabm, now);
            assert!(!retry
                .iter()
                .any(|action| matches!(action, Action::Event(SessionEvent::Connected { .. }))));
        }
        assert_eq!(sessions.held_channels(), (1..=4).collect());
    }

    #[test]
    fn repeated_sabm_stays_on_the_channel_until_the_link_is_up() {
        let mut sessions = KissSessions::new(Settings::default());
        sessions.listen_on_every_kiss_port();
        let now = Instant::now();
        let setup = sessions.command(
            SessionCommand::Configure(vec![
                ChannelConfig {
                    channel: 1,
                    port: 1,
                    local: "NL0MSK".into(),
                    elsewhere: false,
                    peer: None,
                },
                ChannelConfig {
                    channel: 2,
                    port: 1,
                    local: "NL0MSK".into(),
                    elsewhere: false,
                    peer: None,
                },
            ]),
            now,
        );
        assert!(setup.is_empty());
        let first = sessions.receive(1, &ax25::build_sabm("NL0MSK", "NL1AS"), now);
        assert!(first.iter().any(|action| matches!(
            action,
            Action::Event(SessionEvent::Connected { channel: 1, local, .. }) if local == "NL0MSK"
        )));
        let retry = sessions.receive(1, &ax25::build_sabm("NL0MSK", "NL1AS"), now);
        assert!(
            retry
                .iter()
                .all(|action| !matches!(action, Action::Event(SessionEvent::Connected { .. }))),
            "a SABM retry must not open another channel"
        );
        assert!(retry
            .iter()
            .any(|action| matches!(action, Action::Transmit { .. })));
        assert!(sessions.links.get(&2).is_none());
        let rr = ax25::build_rr("NL0MSK", "NL1AS", 0, true, true);
        let _ = sessions.receive(1, &rr, now);
        let again = sessions.receive(1, &ax25::build_sabm("NL0MSK", "NL1AS"), now);
        assert!(again.iter().any(|action| matches!(
            action,
            Action::Event(SessionEvent::Connected {
                channel: 2,
                local,
                remote,
                ..
            }) if local == "NL0MSK-1" && remote == "NL1AS"
        )));
    }

    #[test]
    fn self_connect_puts_ssid_1_on_the_first_free_channel() {
        let mut sessions = KissSessions::new(Settings::default());
        sessions.listen_on_every_kiss_port();
        let now = Instant::now();
        let configs = (1..=10)
            .map(|channel| ChannelConfig {
                channel,
                port: if channel == 10 { 2 } else { 1 },
                local: "NL0MSK".into(),
                elsewhere: false,
                peer: None,
            })
            .collect();
        assert!(sessions
            .command(SessionCommand::Configure(configs), now)
            .is_empty());
        let started = sessions.command(
            SessionCommand::Connect {
                channel: 1,
                port: 1,
                local: "NL0MSK".into(),
                remote: "NL1AS".into(),
                via: Vec::new(),
            },
            now,
        );
        assert!(started
            .iter()
            .any(|action| matches!(action, Action::Transmit { port: 1, .. })));
        let _ = sessions.receive(1, &ax25::build_ua("NL0MSK", "NL1AS", true), now);

        let actions = sessions.command(
            SessionCommand::Connect {
                channel: 10,
                port: 2,
                local: "NL0MSK".into(),
                remote: "NL0MSK".into(),
                via: Vec::new(),
            },
            now,
        );
        let connected: Vec<_> = actions
            .iter()
            .filter_map(|action| match action {
                Action::Event(SessionEvent::Connected {
                    channel,
                    port,
                    local,
                    remote,
                    outgoing,
                    ..
                }) => Some((*channel, *port, local.as_str(), remote.as_str(), *outgoing)),
                Action::Event(SessionEvent::Error { reason, .. }) => panic!("{reason}"),
                _ => None,
            })
            .collect();
        assert_eq!(
            connected,
            vec![
                (2, 2, "NL0MSK-1", "NL0MSK", false),
                (10, 2, "NL0MSK", "NL0MSK-1", true),
            ]
        );
        assert!(actions
            .iter()
            .all(|action| !matches!(action, Action::Transmit { .. })));
    }

    #[test]
    fn self_connect_to_an_ssid_stays_inside_and_keeps_numbering() {
        let mut sessions = KissSessions::new(Settings::default());
        sessions.listen_on_every_kiss_port();
        let now = Instant::now();
        let configs = (1..=10)
            .map(|channel| ChannelConfig {
                channel,
                port: 2,
                local: "NL0MSK".into(),
                elsewhere: false,
                peer: None,
            })
            .collect();
        assert!(sessions
            .command(SessionCommand::Configure(configs), now)
            .is_empty());
        let first = sessions.command(
            SessionCommand::Connect {
                channel: 10,
                port: 2,
                local: "NL0MSK".into(),
                remote: "NL0MSK-1".into(),
                via: Vec::new(),
            },
            now,
        );
        assert!(first
            .iter()
            .all(|action| !matches!(action, Action::Transmit { .. })));
        assert!(first.iter().any(|action| matches!(
            action,
            Action::Event(SessionEvent::Connected {
                channel: 1,
                local,
                remote,
                outgoing: false,
                ..
            }) if local == "NL0MSK-1" && remote == "NL0MSK"
        )));
        let second = sessions.command(
            SessionCommand::Connect {
                channel: 9,
                port: 2,
                local: "NL0MSK".into(),
                remote: "NL0MSK".into(),
                via: Vec::new(),
            },
            now,
        );
        assert!(second
            .iter()
            .all(|action| !matches!(action, Action::Transmit { .. })));
        assert!(second.iter().any(|action| matches!(
            action,
            Action::Event(SessionEvent::Connected {
                channel: 2,
                local,
                remote,
                outgoing: false,
                ..
            }) if local == "NL0MSK-2" && remote == "NL0MSK"
        )));
    }

    #[test]
    fn unnamed_probe_locks_onto_the_radio_that_answers() {
        let (mut sessions, now) = connecting();
        let ua = ax25::build_ua("NL0MSK", "NL1AS", true);
        assert!(sessions.adopt_port(2, &ua));
        assert_eq!(connected_port(&sessions.receive(2, &ua, now)), Some(2));
    }

    /// NL6MSK on Lora connects via digi NL0MSK; UA comes back on 70cm.
    /// Must complete the Lora circuit — not TX a digi copy into receive on 70cm
    /// (that hit live_elsewhere and left the link Connecting forever).
    #[test]
    fn digipeated_ua_completes_outbound_on_other_radio() {
        let mut sessions = KissSessions::new(Settings::default());
        sessions.listen_on_every_kiss_port();
        let now = Instant::now();
        let lora = 0u8;
        let cm70 = 1u8;
        assert!(sessions
            .command(
                SessionCommand::Configure(vec![
                    ChannelConfig {
                        channel: 1,
                        port: lora,
                        local: "NL6MSK".into(),
                        elsewhere: false,
                        peer: None,
                    },
                    ChannelConfig {
                        channel: 2,
                        port: cm70,
                        local: "NL0MSK".into(),
                        elsewhere: false,
                        peer: None,
                    },
                ]),
                now,
            )
            .is_empty());
        let started = sessions.command(
            SessionCommand::Connect {
                channel: 1,
                port: lora,
                local: "NL6MSK".into(),
                remote: "NL1AS".into(),
                via: vec!["NL0MSK".into()],
            },
            now,
        );
        assert!(started
            .iter()
            .any(|a| matches!(a, Action::Transmit { port: p, .. } if *p == lora)));

        let ua = ax25::build_ua_via("NL6MSK", "NL1AS", true, &["NL0MSK"]);
        let actions = sessions.receive(cm70, &ua, now);
        assert!(
            actions
                .iter()
                .all(|a| !matches!(a, Action::Transmit { .. })),
            "endpoint after digi must not retransmit: {actions:?}"
        );
        assert_eq!(connected_port(&actions), Some(lora));
        assert!(actions.iter().any(|a| matches!(
            a,
            Action::Event(SessionEvent::Connected {
                local,
                remote,
                ..
            }) if local == "NL6MSK" && remote == "NL1AS"
        )));
    }

    /// Peer SABM back through the digi while our NL6MSK link is Connecting
    /// must UA on that channel — never open NL6MSK-1.
    #[test]
    fn digipeated_sabm_does_not_step_ssid_on_live_pair() {
        let mut sessions = KissSessions::new(Settings::default());
        sessions.listen_on_every_kiss_port();
        let now = Instant::now();
        let lora = 0u8;
        let cm70 = 1u8;
        assert!(sessions
            .command(
                SessionCommand::Configure(vec![
                    ChannelConfig {
                        channel: 1,
                        port: lora,
                        local: "NL6MSK".into(),
                        elsewhere: false,
                        peer: None,
                    },
                    ChannelConfig {
                        channel: 2,
                        port: lora,
                        local: "NL6MSK".into(),
                        elsewhere: false,
                        peer: None,
                    },
                    ChannelConfig {
                        channel: 3,
                        port: cm70,
                        local: "NL0MSK".into(),
                        elsewhere: false,
                        peer: None,
                    },
                ]),
                now,
            )
            .is_empty());
        assert!(sessions
            .command(
                SessionCommand::Connect {
                    channel: 1,
                    port: lora,
                    local: "NL6MSK".into(),
                    remote: "NL1AS".into(),
                    via: vec!["NL0MSK".into()],
                },
                now,
            )
            .iter()
            .any(|a| matches!(a, Action::Transmit { .. })));

        let sabm = ax25::build_sabm_via("NL6MSK", "NL1AS", &["NL0MSK"]);
        let actions = sessions.receive(cm70, &sabm, now);
        assert!(
            actions.iter().any(|a| match a {
                Action::Transmit { frame, .. } => ax25::parse_frame(frame).is_some_and(|f| {
                    f.kind == Ax25FrameType::Ua && f.src == "NL6MSK" && f.dest == "NL1AS"
                }),
                _ => false,
            }),
            "expected UA as NL6MSK, got {actions:?}"
        );
        assert!(
            actions.iter().all(|a| match a {
                Action::Transmit { frame, .. } => {
                    ax25::parse_frame(frame).is_none_or(|f| f.src != "NL6MSK-1")
                }
                Action::Event(SessionEvent::Connected { local, .. }) => local != "NL6MSK-1",
                _ => true,
            }),
            "must not answer as NL6MSK-1: {actions:?}"
        );
        assert_eq!(sessions.held_channels(), [1].into_iter().collect());
    }

    /// Pure digipeater forward (dest is not us) still TX-only.
    #[test]
    fn digipeat_forward_does_not_run_endpoint() {
        let mut sessions = KissSessions::new(Settings::default());
        sessions.listen_on_every_kiss_port();
        let now = Instant::now();
        assert!(sessions
            .command(
                SessionCommand::Configure(vec![ChannelConfig {
                    channel: 1,
                    port: 0,
                    local: "NL0MSK".into(),
                    elsewhere: false,
                    peer: None,
                }]),
                now,
            )
            .is_empty());
        let sabm = ax25::build_sabm_via("NL1AS", "NL6MSK", &["NL0MSK"]);
        let actions = sessions.receive(0, &sabm, now);
        assert_eq!(actions.len(), 1, "{actions:?}");
        assert!(matches!(
            &actions[0],
            Action::Transmit { port: 0, frame } if ax25::parse_frame(frame).is_some_and(|f| {
                f.repeated == vec![true] && f.dest == "NL1AS" && f.src == "NL6MSK"
            })
        ));
    }
}

#[cfg(test)]
mod ssid_tests {
    use super::air_call_for_pair;

    #[test]
    fn repeated_pair_steps_ssid_and_bbs_keeps_dash_10() {
        assert_eq!(
            air_call_for_pair("NL0MSK", "NL1ACC", &[]).as_deref(),
            Some("NL0MSK")
        );
        let first = [("NL0MSK", "NL1ACC")];
        assert_eq!(
            air_call_for_pair("NL0MSK", "NL1ACC", &first).as_deref(),
            Some("NL0MSK-1")
        );
        // A different station still gets the pool name.
        assert_eq!(
            air_call_for_pair("NL0MSK", "NL2ACC", &first).as_deref(),
            Some("NL0MSK")
        );
        // The BBS pool is CALL-10. The same station already on the bare call
        // does not push the BBS off -10, and the reverse does not consume SSID 0.
        let personal = [("NL0MSK", "NL1ACC")];
        assert_eq!(
            air_call_for_pair("NL0MSK-10", "NL1ACC", &personal).as_deref(),
            Some("NL0MSK-10")
        );
        let bbs = [("NL0MSK-10", "NL1ACC")];
        assert_eq!(
            air_call_for_pair("NL0MSK", "NL1ACC", &bbs).as_deref(),
            Some("NL0MSK")
        );
        assert_eq!(
            air_call_for_pair("NL0MSK-10", "NL1ACC", &bbs).as_deref(),
            Some("NL0MSK-11")
        );

        let mut circuits: Vec<(String, String)> = (0..=15)
            .map(|n| {
                let call = if n == 0 {
                    "NL0MSK".to_string()
                } else {
                    format!("NL0MSK-{n}")
                };
                (call, "NL1ACC".to_string())
            })
            .collect();
        let refs: Vec<(&str, &str)> = circuits
            .iter()
            .map(|(ours, theirs)| (ours.as_str(), theirs.as_str()))
            .collect();
        assert_eq!(air_call_for_pair("NL0MSK", "NL1ACC", &refs), None);
        // Either direction is the same pair.
        circuits[0].0 = "NL1ACC".into();
        circuits[0].1 = "NL0MSK".into();
        let refs: Vec<(&str, &str)> = circuits
            .iter()
            .map(|(ours, theirs)| (ours.as_str(), theirs.as_str()))
            .collect();
        assert_eq!(air_call_for_pair("NL0MSK", "NL1ACC", &refs), None);
    }
}
