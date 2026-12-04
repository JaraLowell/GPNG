//! Lost COM and KISS TCP links try again once a minute.
//! Ten failures in a row leave that modem closed until GPNG starts it again.

use std::thread;
use std::time::{Duration, Instant};

use tokio::sync::mpsc;

use super::{TncCommand, TncError};

pub const RETRY_EVERY: Duration = Duration::from_secs(60);
pub const RETRY_LIMIT: u8 = 10;

pub enum Attempt {
    /// Shutdown, or the operator closed the driver.
    Stop,
    /// The port or socket dropped. The caller counts this and may try again.
    Again(TncError),
    /// The operator turned the modem off. The COM port is already released.
    Parked,
}

/// Sleep for one minute. `false` means shutdown arrived and the caller must stop.
pub fn wait_retry(commands: &mut mpsc::Receiver<TncCommand>) -> bool {
    let end = Instant::now() + RETRY_EVERY;
    while Instant::now() < end {
        match commands.try_recv() {
            Ok(TncCommand::Shutdown) | Err(mpsc::error::TryRecvError::Disconnected) => {
                return false;
            }
            Ok(_) => {}
            Err(mpsc::error::TryRecvError::Empty) => {
                thread::sleep(Duration::from_millis(200));
            }
        }
    }
    true
}

/// Count one dropped link, tell the UI, and wait before another try.
///
/// `false` means the driver must stop: shutdown arrived, or ten failures
/// left the modem closed. KISS and WA8DED share this so each drop is one
/// event sequence.
pub fn fail_link(
    events: &mpsc::Sender<super::TncEvent>,
    commands: &mut mpsc::Receiver<TncCommand>,
    label: &str,
    failures: &mut u8,
    err: &TncError,
) -> bool {
    use super::{LinkPhase, TncEvent};

    *failures = failures.saturating_add(1);
    let phase = if *failures >= RETRY_LIMIT {
        LinkPhase::Closed
    } else {
        LinkPhase::Retry
    };
    let _ = events.blocking_send(TncEvent::Modem {
        index: 0,
        label: label.to_string(),
        phase,
    });
    let _ = events.blocking_send(TncEvent::Warning(format!(
        "{label} down, try {failures} of {RETRY_LIMIT}: {err}"
    )));
    let _ = events.blocking_send(TncEvent::LinkDown(err.to_string()));
    if phase == LinkPhase::Closed {
        hold_until_shutdown(commands);
        return false;
    }
    wait_retry(commands)
}

/// `true` when the serial bytes were not a modem, so the port stays closed
/// until the operator clicks it. A quiet port is not this case.
pub fn wire_rejected(err: &super::TncError) -> bool {
    matches!(&err, super::TncError::Protocol(msg) if msg.contains("serial closed"))
}

/// Badge goes red and the COM port stays down. A click opens it again.
/// `true` means the operator asked for another try.
pub fn hold_rejected(
    events: &mpsc::Sender<super::TncEvent>,
    commands: &mut mpsc::Receiver<TncCommand>,
    label: &str,
    reason: &str,
) -> bool {
    use super::{LinkPhase, TncEvent};

    let _ = events.blocking_send(TncEvent::LinkDown(reason.to_string()));
    let _ = events.blocking_send(TncEvent::Modem {
        index: 0,
        label: label.to_string(),
        phase: LinkPhase::Closed,
    });
    let _ = events.blocking_send(TncEvent::Warning(reason.to_string()));
    wait_power_on(commands)
}

/// Stay idle until the operator turns the modem on, or shutdown arrives.
/// `true` means run the connect loop again.
pub fn wait_power_on(commands: &mut mpsc::Receiver<TncCommand>) -> bool {
    loop {
        match commands.blocking_recv() {
            None | Some(TncCommand::Shutdown) => return false,
            Some(TncCommand::ModemPower { on: true, .. }) => return true,
            Some(_) => {}
        }
    }
}
pub fn hold_until_shutdown(commands: &mut mpsc::Receiver<TncCommand>) {
    loop {
        match commands.blocking_recv() {
            None | Some(TncCommand::Shutdown) => return,
            Some(_) => {}
        }
    }
}
