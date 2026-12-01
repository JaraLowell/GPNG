//! Raw TCP byte pipe for soft TNCs (Soundmodem / Direwolf KISS TCP).
//!
//! Same TAPR KISS framing as serial; the socket already speaks KISS — no
//! KISS.INI / DTR / exit sequence.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

use socket2::{SockRef, TcpKeepalive};
use tokio::sync::mpsc;
use tracing::info;

use super::{TncError, TncEvent};

const WRITE_TIMEOUT: Duration = Duration::from_secs(2);

/// Nonblocking TCP reads distinguish quiet links from fatal keepalive timeouts.
pub struct TcpKissLink {
    stream: TcpStream,
    pub addr: String,
    activity: Option<mpsc::Sender<TncEvent>>,
    last_tx_note: Option<Instant>,
    last_rx_note: Option<Instant>,
}

impl TcpKissLink {
    pub fn connect(host: &str, port: u16) -> Result<Self, TncError> {
        let host = host.trim();
        let addr = format!("{host}:{port}");
        info!(%addr, "opening KISS TCP");
        let stream = TcpStream::connect(&addr)
            .map_err(|e| TncError::Protocol(format!("KISS TCP connect {addr}: {e}")))?;
        let keepalive = TcpKeepalive::new()
            .with_time(Duration::from_secs(120))
            .with_interval(Duration::from_secs(30))
            .with_retries(5);
        SockRef::from(&stream)
            .set_tcp_keepalive(&keepalive)
            .map_err(|e| TncError::Protocol(format!("KISS TCP keepalive setup {addr}: {e}")))?;
        stream.set_nodelay(true)?;
        stream.set_nonblocking(true)?;
        Ok(Self {
            stream,
            addr,
            activity: None,
            last_tx_note: None,
            last_rx_note: None,
        })
    }

    pub fn watch(&mut self, events: mpsc::Sender<TncEvent>) {
        self.activity = Some(events);
    }

    fn note_link(&mut self, tx: bool) {
        let now = Instant::now();
        let recent = if tx {
            self.last_tx_note
        } else {
            self.last_rx_note
        };
        if recent.is_some_and(|t| now.saturating_duration_since(t) < Duration::from_millis(40)) {
            return;
        }
        if tx {
            self.last_tx_note = Some(now);
        } else {
            self.last_rx_note = Some(now);
        }
        if let Some(events) = &self.activity {
            let _ = events.try_send(TncEvent::LinkIo { tx, index: 0 });
        }
    }

    pub fn write_all(&mut self, buf: &[u8]) -> Result<(), TncError> {
        let deadline = Instant::now() + WRITE_TIMEOUT;
        let mut remaining = buf;
        while !remaining.is_empty() {
            match self.stream.write(remaining) {
                Ok(0) => {
                    return Err(TncError::Io(std::io::Error::new(
                        std::io::ErrorKind::WriteZero,
                        "KISS TCP write returned zero",
                    )));
                }
                Ok(written) => remaining = &remaining[written..],
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                    ) => {}
                Err(e) => return Err(TncError::Io(e)),
            }
            if !remaining.is_empty() {
                if Instant::now() >= deadline {
                    return Err(TncError::Io(std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        "KISS TCP write stalled; acceptance unknown, block not replayed",
                    )));
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        self.stream.flush()?;
        if !buf.is_empty() {
            self.note_link(true);
        }
        Ok(())
    }

    pub fn try_read(&mut self, buf: &mut [u8]) -> Result<usize, TncError> {
        match self.stream.read(buf) {
            Ok(0) => Err(TncError::Protocol(format!(
                "KISS TCP peer closed ({})",
                self.addr
            ))),
            Ok(n) => {
                self.note_link(false);
                Ok(n)
            }
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                ) =>
            {
                Ok(0)
            }
            Err(e) => Err(TncError::Io(e)),
        }
    }

    pub fn flush_input(&mut self) {
        let mut buf = [0u8; 256];
        for _ in 0..32 {
            match self.try_read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(_) => continue,
            }
        }
    }
}

