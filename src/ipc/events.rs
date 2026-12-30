//! Hyprland's event socket (`.socket2.sock`): a read-only stream of
//! `EVENT>>DATA` lines. Used to react to new windows without polling.

use std::env;
use std::io::{ErrorKind, Read};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// After the first `openwindow`, keep listening this long for more, so a burst
/// of windows is handled as one batch.
const SETTLE: Duration = Duration::from_millis(40);

pub struct EventStream {
    stream: UnixStream,
    /// Bytes read that don't form a complete line yet.
    partial: Vec<u8>,
}

/// Path of the event socket of the Hyprland instance in the environment.
fn socket2_path() -> Option<PathBuf> {
    let signature = env::var("HYPRLAND_INSTANCE_SIGNATURE").ok()?;
    let runtime = env::var("XDG_RUNTIME_DIR").ok()?;
    Some(
        PathBuf::from(runtime)
            .join("hypr")
            .join(signature)
            .join(".socket2.sock"),
    )
}

impl EventStream {
    pub fn connect() -> std::io::Result<Self> {
        let path = socket2_path()
            .ok_or_else(|| std::io::Error::new(ErrorKind::NotFound, "no Hyprland instance"))?;
        Ok(Self::new(UnixStream::connect(path)?))
    }

    fn new(stream: UnixStream) -> Self {
        Self {
            stream,
            partial: Vec::new(),
        }
    }

    /// Block until a window opens or `timeout` elapses. Returns whether an
    /// `openwindow` event was seen. Other events are discarded.
    pub fn wait_for_open(&mut self, timeout: Duration) -> bool {
        let mut deadline = Instant::now() + timeout;
        let mut seen = false;
        let mut buf = [0u8; 4096];
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return seen;
            }
            if self.stream.set_read_timeout(Some(remaining)).is_err() {
                return seen;
            }
            match self.stream.read(&mut buf) {
                // Socket closed: don't spin, let the caller's timeout pace it.
                Ok(0) => {
                    std::thread::sleep(remaining);
                    return seen;
                }
                Ok(n) => {
                    self.partial.extend_from_slice(&buf[..n]);
                    if take_open_event(&mut self.partial) && !seen {
                        seen = true;
                        deadline = Instant::now() + SETTLE;
                    }
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                // Read timeout (WouldBlock/TimedOut) or a broken socket.
                Err(_) => return seen,
            }
        }
    }
}

/// Consume every complete line in `buf` and report whether one of them was an
/// `openwindow` event. An incomplete trailing line is kept for the next read.
fn take_open_event(buf: &mut Vec<u8>) -> bool {
    let Some(last_newline) = buf.iter().rposition(|b| *b == b'\n') else {
        return false;
    };
    let complete: Vec<u8> = buf.drain(..=last_newline).collect();
    complete
        .split(|b| *b == b'\n')
        .any(|line| line.starts_with(b"openwindow>>"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn open_event_detected_among_others() {
        let mut buf = b"workspace>>2\nopenwindow>>55d,2,kitty,kitty\nactivewindow>>k".to_vec();
        assert!(take_open_event(&mut buf));
        assert_eq!(buf, b"activewindow>>k");
    }

    #[test]
    fn partial_line_is_not_an_event_yet() {
        let mut buf = b"openwindow>>55d,2,ki".to_vec();
        assert!(!take_open_event(&mut buf));
        buf.extend_from_slice(b"tty,kitty\n");
        assert!(take_open_event(&mut buf));
        assert!(buf.is_empty());
    }

    #[test]
    fn other_events_are_ignored() {
        let mut buf = b"closewindow>>55d\nmovewindow>>55d,3\n".to_vec();
        assert!(!take_open_event(&mut buf));
        assert!(buf.is_empty());
    }

    #[test]
    fn wait_returns_on_event_and_on_timeout() {
        let (mut hyprland, ours) = UnixStream::pair().unwrap();
        let mut events = EventStream::new(ours);

        let start = Instant::now();
        assert!(!events.wait_for_open(Duration::from_millis(60)));
        assert!(start.elapsed() >= Duration::from_millis(55));

        hyprland.write_all(b"openwindow>>1,1,a,b\n").unwrap();
        let start = Instant::now();
        assert!(events.wait_for_open(Duration::from_secs(5)));
        assert!(start.elapsed() < Duration::from_secs(1));
    }
}
