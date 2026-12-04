//! Health probe against a loopback SLM server (`GET /health`).

use super::client::record_connection_attempt;
use super::endpoint::Endpoint;
use serde::Serialize;
use std::io::{ErrorKind, Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

/// Default total timeout for a loopback health probe.
pub const DEFAULT_PROBE_TIMEOUT: Duration = Duration::from_millis(450);

const MAX_PROBE_HEAD: usize = 4096;

/// Outcome of probing a local model server's `/health` endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "lowercase")]
pub enum ProbeStatus {
    Ready,
    Loading,
    Unavailable { reason: String },
}

fn unavailable(reason: impl Into<String>) -> ProbeStatus {
    ProbeStatus::Unavailable {
        reason: reason.into(),
    }
}

fn remaining(deadline: Instant) -> Option<Duration> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|d| !d.is_zero())
}

fn parse_status_code(buf: &[u8]) -> Option<u16> {
    let end = buf.iter().position(|&b| b == b'\n')?;
    let line = std::str::from_utf8(&buf[..end])
        .ok()?
        .trim_end_matches('\r');
    if !line.starts_with("HTTP/1.") {
        return None;
    }
    line.split_whitespace().nth(1)?.parse::<u16>().ok()
}

/// Probes `GET /health` on `endpoint` within `timeout`.
pub fn probe(endpoint: &Endpoint, timeout: Duration) -> ProbeStatus {
    let deadline = Instant::now() + timeout;
    let Some(connect_timeout) = remaining(deadline) else {
        return unavailable("timed out");
    };
    record_connection_attempt();
    let mut stream = match TcpStream::connect_timeout(&endpoint.addr(), connect_timeout) {
        Ok(s) => s,
        Err(e) if matches!(e.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) => {
            return unavailable("timed out");
        }
        Err(e) => return unavailable(e.to_string()),
    };
    let Some(write_timeout) = remaining(deadline) else {
        return unavailable("timed out");
    };
    if let Err(e) = stream.set_write_timeout(Some(write_timeout)) {
        return unavailable(e.to_string());
    }
    let request = format!(
        "GET /health HTTP/1.1\r\nHost: {}\r\nAccept: application/json\r\nConnection: close\r\n\r\n",
        endpoint.addr()
    );
    if let Err(e) = stream.write_all(request.as_bytes()) {
        return unavailable(e.to_string());
    }
    let mut buf = Vec::with_capacity(256);
    let mut chunk = [0u8; 512];
    loop {
        if let Some(code) = parse_status_code(&buf) {
            return match code {
                200 => ProbeStatus::Ready,
                503 => ProbeStatus::Loading,
                other => unavailable(format!("http status {other}")),
            };
        }
        if buf.len() >= MAX_PROBE_HEAD {
            return unavailable("malformed health response");
        }
        let Some(read_timeout) = remaining(deadline) else {
            return unavailable("timed out");
        };
        if let Err(e) = stream.set_read_timeout(Some(read_timeout)) {
            return unavailable(e.to_string());
        }
        match stream.read(&mut chunk) {
            Ok(0) => return unavailable("unexpected eof"),
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) if matches!(e.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) => {
                return unavailable("timed out");
            }
            Err(e) => return unavailable(e.to_string()),
        }
    }
}
