//! The server console: a command typed in through the attach endpoint of the Docker API,
//! followed by `echo <marker>`. What the console prints up to the marker is the answer,
//! and what follows until the console has been quiet for a while, which catches answers
//! that come from database callbacks.

use std::time::{Duration, Instant};

use super::report::{lines_of, plain, trim, trim_end};

/// How long the console has to print the marker.
pub const ANSWER_WITHIN: Duration = Duration::from_secs(15);

/// A marker that nothing else prints: `fpkg_server_` and 32 hexadecimal digits.
pub fn marker() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut digits = String::from("fpkg_server_");
    for round in 0..2u64 {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u64(round);
        h.write_u128(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos()),
        );
        h.write_u32(std::process::id());
        digits.push_str(&format!("{:016x}", h.finish()));
    }
    digits
}

/// What is typed into the console: the command, then the echo of the marker.
pub fn input(command: &str, marker: &str) -> String {
    format!("{command}\necho {marker}\n")
}

/// Whether the console has printed the marker on a line of its own.
pub fn has_marker(output: &str, marker: &str) -> bool {
    lines_of(output)
        .into_iter()
        .any(|l| trim(&plain(l)) == marker)
}

/// The answer in what the console printed: its lines without escape sequences, minus the
/// marker and, when the console is a terminal (`echoed`), the echo of what was typed (the
/// command, then `echo <marker>`, each the first line equal to it after the one before),
/// without blank lines around it. Without a terminal nothing is echoed, and a line of the
/// answer that equals the command stays.
pub fn answer(output: &str, command: &str, marker: &str, echoed: bool) -> Vec<String> {
    let echo = format!("echo {marker}");
    let mut echoes: Vec<&str> = if echoed {
        vec![command, &echo]
    } else {
        Vec::new()
    };
    let mut lines = Vec::new();
    for raw in lines_of(output) {
        let line = trim_end(&plain(raw)).to_string();
        let bare = trim(&line);
        if echoes.first().is_some_and(|e| bare == *e) {
            echoes.remove(0);
        } else if bare != marker {
            lines.push(line);
        }
    }
    while lines.last().is_some_and(|l| trim(l).is_empty()) {
        lines.pop();
    }
    let blank = lines.iter().take_while(|l| trim(l).is_empty()).count();
    lines.drain(..blank);
    lines
}

/// The payload of the frames of a multiplexed stream (a container without a terminal):
/// each frame is a type byte, three zero bytes and a big-endian length, then that many
/// bytes. Takes the complete frames from the start of `raw` and leaves the rest there.
pub fn demultiplex(raw: &mut Vec<u8>, out: &mut Vec<u8>) {
    let mut at = 0;
    while raw.len() - at >= 8 {
        let size =
            u32::from_be_bytes([raw[at + 4], raw[at + 5], raw[at + 6], raw[at + 7]]) as usize;
        if raw.len() - at - 8 < size {
            break;
        }
        out.extend_from_slice(&raw[at + 8..at + 8 + size]);
        at += 8 + size;
    }
    raw.drain(..at);
}

/// The response head of the attach request: whether Docker switched protocols, and
/// whether the stream is multiplexed.
#[derive(Debug, PartialEq, Eq)]
pub struct Head {
    pub upgraded: bool,
    pub multiplexed: bool,
    pub status: String,
}

pub fn parse_head(head: &str) -> Head {
    let status = head.lines().next().unwrap_or_default().to_string();
    let upgraded = status.split(' ').nth(1) == Some("101");
    let multiplexed = head.lines().skip(1).any(|l| {
        l.split_once(':').is_some_and(|(k, v)| {
            k.trim().eq_ignore_ascii_case("content-type")
                && v.trim()
                    .eq_ignore_ascii_case("application/vnd.docker.multiplexed-stream")
        })
    });
    Head {
        upgraded,
        multiplexed,
        status,
    }
}

/// How reading the console ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The marker came: the answer is complete.
    Answered,
    /// The console closed before the marker came, as when the server stops.
    Closed,
    /// The marker did not come in time.
    TimedOut,
}

/// When to stop reading the console: once the marker has come and the console has been
/// quiet for `idle`, or at `deadline`.
pub struct Reading {
    pub deadline: Instant,
    pub idle: Duration,
    pub marked_at: Option<Instant>,
    pub last_output: Instant,
}

impl Reading {
    pub fn new(now: Instant, within: Duration, idle: Duration) -> Reading {
        Reading {
            deadline: now + within,
            idle,
            marked_at: None,
            last_output: now,
        }
    }

    /// Records output that arrived at `now`, which holds the marker or not.
    pub fn output(&mut self, now: Instant, marked: bool) {
        self.last_output = now;
        if self.marked_at.is_none() && marked {
            self.marked_at = Some(now);
        }
    }

    pub fn done(&self, now: Instant) -> bool {
        now >= self.deadline
            || (self.marked_at.is_some() && now.duration_since(self.last_output) >= self.idle)
    }
}

#[cfg(unix)]
pub use unix::Console;

#[cfg(unix)]
mod unix {
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;
    use std::time::{Duration, Instant};

    use anyhow::{Result, anyhow};

    use super::{Outcome, Reading, demultiplex, has_marker, parse_head};

    /// A connection to the console of a container.
    pub struct Console {
        stream: UnixStream,
        /// Whether the stream is multiplexed, which it is when the container has no
        /// terminal, and so no echo of what is typed.
        pub multiplexed: bool,
        /// What the stream carried, frames included when it is multiplexed.
        raw: Vec<u8>,
        /// What the console printed.
        pub output: Vec<u8>,
    }

    impl Console {
        /// Attaches to the standard streams of `container` through the Docker API at the
        /// Unix socket `socket`.
        pub fn attach(socket: &str, container: &str) -> Result<Console> {
            let mut stream = UnixStream::connect(socket)
                .map_err(|e| anyhow!("connecting to the Docker API at {socket}: {e}"))?;
            stream.set_read_timeout(Some(Duration::from_secs(10)))?;
            stream.write_all(
                format!(
                    "POST /containers/{container}/attach?stream=1&stdin=1&stdout=1&stderr=1 HTTP/1.1\r\n\
                     Host: docker\r\nConnection: Upgrade\r\nUpgrade: tcp\r\nContent-Length: 0\r\n\r\n"
                )
                .as_bytes(),
            )?;
            let mut head = Vec::new();
            let mut chunk = [0u8; 4096];
            let end = loop {
                if let Some(at) = head.windows(4).position(|w| w == b"\r\n\r\n") {
                    break at;
                }
                if head.len() > 64 * 1024 {
                    return Err(anyhow!("the Docker API sent no end of its response head"));
                }
                let n = stream
                    .read(&mut chunk)
                    .map_err(|e| anyhow!("reading the answer of the Docker API: {e}"))?;
                if n == 0 {
                    return Err(anyhow!("the Docker API closed the connection"));
                }
                head.extend_from_slice(&chunk[..n]);
            };
            let parsed = parse_head(&String::from_utf8_lossy(&head[..end]));
            if !parsed.upgraded {
                return Err(anyhow!(
                    "attaching to the container failed: {}",
                    parsed.status
                ));
            }
            let mut console = Console {
                stream,
                multiplexed: parsed.multiplexed,
                raw: Vec::new(),
                output: Vec::new(),
            };
            console.take(&head[end + 4..]);
            console.output.clear();
            Ok(console)
        }

        fn take(&mut self, bytes: &[u8]) {
            if self.multiplexed {
                self.raw.extend_from_slice(bytes);
                demultiplex(&mut self.raw, &mut self.output);
            } else {
                self.output.extend_from_slice(bytes);
            }
        }

        /// Types `input` and reads what the console prints until `reading` is done.
        pub fn run(&mut self, input: &str, marker: &str, mut reading: Reading) -> Result<Outcome> {
            self.stream.write_all(input.as_bytes())?;
            self.stream
                .set_read_timeout(Some(Duration::from_millis(100)))?;
            let mut chunk = vec![0u8; 65536];
            let mut closed = false;
            while !reading.done(Instant::now()) {
                match self.stream.read(&mut chunk) {
                    Ok(0) => {
                        closed = true;
                        break;
                    }
                    Ok(n) => {
                        self.take(&chunk[..n]);
                        let marked = reading.marked_at.is_none()
                            && has_marker(&String::from_utf8_lossy(&self.output), marker);
                        reading.output(Instant::now(), marked);
                    }
                    Err(e)
                        if matches!(
                            e.kind(),
                            std::io::ErrorKind::WouldBlock
                                | std::io::ErrorKind::TimedOut
                                | std::io::ErrorKind::Interrupted
                        ) => {}
                    Err(e) => return Err(anyhow!("reading the console: {e}")),
                }
            }
            Ok(match (reading.marked_at.is_some(), closed) {
                (true, _) => Outcome::Answered,
                (false, true) => Outcome::Closed,
                (false, false) => Outcome::TimedOut,
            })
        }
    }
}
