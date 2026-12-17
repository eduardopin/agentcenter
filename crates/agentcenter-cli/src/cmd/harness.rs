//! `agentcenter-cli harness [options]`: a versioned NDJSON snapshot stream and an
//! opt-in `0600` Unix socket query server for an external orchestrator.

use super::training::{collect_runs, now_ms, run_entries, sample_gpus};
use agentcenter_core::slm::Endpoint;
use agentcenter_core::training::GpuMetrics;
use agentcenter_core::{ProcRoot, Registry, Sampler};
use serde_json::{Value, json};
use std::ffi::CString;
use std::fs;
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

pub const HARNESS_SCHEMA_VERSION: u32 = 1;

pub const HELP: &str = "\
usage: agentcenter-cli harness --once [options]
       agentcenter-cli harness --stream [--interval-ms N] [--max-frames N] [options]
       agentcenter-cli harness --socket PATH [--max-requests N] [options]

Deterministic integration bridge for an external harness: one versioned JSON
snapshot, one NDJSON frame per interval, or an opt-in Unix socket that answers
newline-delimited query commands. Every mode accepts --run-dir, --no-gpu and
--llm, so a test drives every path without a GPU or a live training process.

  --once              print one snapshot frame and exit
  --stream            print one compact frame per interval, flushed immediately
  --interval-ms N     time between stream frames (default 1000, minimum 100)
  --max-frames N      stop the stream after N frames
  --socket PATH       serve queries on a Unix socket with mode 0600
  --max-requests N    stop the socket server after N requests
  --run-dir DIR       inspect DIR as a training run (repeatable, no /proc scan)
  --no-gpu            skip GPU probing (gpus is empty and deterministic)
  --llm URL           loopback model for the guarded advisory (env AGENTCENTER_LLM)

The socket is created only inside an existing directory this user can write, is
refused on a symlink or an existing regular file (which is never removed), and
is removed again on a clean shutdown. Request lines are capped at 4096 bytes,
client reads and writes time out so a slow peer cannot stall the server, and
unknown or malformed commands answer `ok: false` without stopping it.

Query commands (one JSON object per line):
  {\"cmd\":\"ping\"}      -> schema_version 1, ok true, event pong
  {\"cmd\":\"snapshot\"}  -> full snapshot frame with sessions, training, gpus
  {\"cmd\":\"training\"}  -> runs with deterministic findings, and gpus

Only loopback model addresses are accepted. Dataset samples, prompts and
assistant text never appear in any frame.";

const LLM_ENV: &str = "AGENTCENTER_LLM";
const MAX_REQUEST_BYTES: usize = 4096;
const MAX_LINE_BYTES: u64 = MAX_REQUEST_BYTES as u64 + 2;
const MIN_INTERVAL_MS: u64 = 100;
const CLIENT_READ_TIMEOUT: Duration = Duration::from_millis(200);
const CLIENT_WRITE_TIMEOUT: Duration = Duration::from_secs(2);
const REQUEST_DEADLINE: Duration = Duration::from_secs(2);
const POLL_STEP: Duration = Duration::from_millis(20);
const POLL_SLEEP: Duration = Duration::from_millis(20);
const W_OK: i32 = 2;

static STOP_REQUESTED: AtomicBool = AtomicBool::new(false);

const SIGINT: i32 = 2;
const SIGTERM: i32 = 15;

mod sys {
    use std::ffi::c_char;

    unsafe extern "C" {
        /// Asks whether this user can access a path, so `--socket` lands in a writable directory.
        pub fn access(path: *const c_char, mode: i32) -> i32;
        /// Applies a permissive mask only around `bind`, so the socket never exists world readable.
        pub fn umask(mask: u32) -> u32;
        /// Standard C `signal(2)` used to stop the stream and the socket server cleanly.
        pub fn signal(sig: i32, handler: extern "C" fn(i32)) -> usize;
    }
}

extern "C" fn on_terminate(_sig: i32) {
    STOP_REQUESTED.store(true, Ordering::SeqCst);
}

fn install_termination_handlers() {
    STOP_REQUESTED.store(false, Ordering::SeqCst);
    unsafe {
        sys::signal(SIGINT, on_terminate);
        sys::signal(SIGTERM, on_terminate);
    }
}

/// Options of `harness`.
#[derive(Debug)]
pub struct Options {
    pub once: bool,
    pub stream: bool,
    pub socket: Option<PathBuf>,
    pub interval_ms: u64,
    pub max_frames: Option<u64>,
    pub max_requests: Option<u64>,
    pub run_dirs: Vec<PathBuf>,
    pub no_gpu: bool,
    pub llm: Option<Endpoint>,
}

fn parse_number(flag: &str, raw: &str) -> Result<u64, String> {
    raw.parse()
        .map_err(|_| format!("{flag}: `{raw}` is not a valid non-negative integer"))
}

fn parse_endpoint(raw: &str) -> Result<Endpoint, String> {
    Endpoint::parse(raw.trim()).map_err(|e| {
        format!("--llm: {e}; only loopback addresses are accepted (http://127.0.0.1:PORT)")
    })
}

/// Parses `harness` arguments. `Ok(None)` means `--help` was requested.
pub fn parse(args: &[String]) -> Result<Option<Options>, String> {
    let mut options = Options {
        once: false,
        stream: false,
        socket: None,
        interval_ms: 1000,
        max_frames: None,
        max_requests: None,
        run_dirs: Vec::new(),
        no_gpu: false,
        llm: None,
    };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let (flag, inline) = match a.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f, Some(v.to_string())),
            _ => (a.as_str(), None),
        };
        let mut value = |name: &str| -> Result<String, String> {
            inline
                .clone()
                .or_else(|| it.next().cloned())
                .ok_or_else(|| format!("{name} needs a value"))
        };
        match flag {
            "--once" => options.once = true,
            "--stream" => options.stream = true,
            "--socket" => options.socket = Some(PathBuf::from(value("--socket")?)),
            "--interval-ms" => {
                options.interval_ms = parse_number("--interval-ms", &value("--interval-ms")?)?;
            }
            "--max-frames" => {
                options.max_frames = Some(parse_number("--max-frames", &value("--max-frames")?)?);
            }
            "--max-requests" => {
                options.max_requests =
                    Some(parse_number("--max-requests", &value("--max-requests")?)?);
            }
            "--run-dir" => options.run_dirs.push(PathBuf::from(value("--run-dir")?)),
            "--no-gpu" => options.no_gpu = true,
            "--llm" => options.llm = Some(parse_endpoint(&value("--llm")?)?),
            "-h" | "--help" => return Ok(None),
            other => return Err(format!("harness: unknown option `{other}`\n\n{HELP}")),
        }
    }
    Ok(Some(options))
}

/// Everything a frame needs, with one sampler shared by the frames of this process.
struct FrameSource {
    run_dirs: Vec<PathBuf>,
    no_gpu: bool,
    llm: Option<Endpoint>,
    sampler: Sampler,
}

impl FrameSource {
    fn new(options: &Options) -> Self {
        Self {
            run_dirs: options.run_dirs.clone(),
            no_gpu: options.no_gpu,
            llm: options.llm.clone(),
            sampler: Sampler::new(Registry::from_env()),
        }
    }

    fn training(&self) -> Result<(Vec<Value>, Vec<GpuMetrics>), String> {
        let gpus = sample_gpus(!self.no_gpu);
        let runs = collect_runs(&self.run_dirs, &gpus)?;
        let entries = run_entries(&runs, self.llm.as_ref());
        Ok((entries, gpus))
    }

    fn sessions(&mut self) -> Value {
        match self.sampler.tick(&ProcRoot::default()) {
            Ok(snapshot) => json!(snapshot.summary),
            Err(error) => json!({ "error": error.to_string() }),
        }
    }

    fn snapshot_frame(&mut self) -> Result<Value, String> {
        let (runs, gpus) = self.training()?;
        let sessions = self.sessions();
        Ok(json!({
            "schema_version": HARNESS_SCHEMA_VERSION,
            "event": "snapshot",
            "timestamp_ms": now_ms(),
            "sessions": sessions,
            "training": runs,
            "gpus": gpus,
        }))
    }
}

fn error_reply(error: &str) -> Value {
    json!({
        "schema_version": HARNESS_SCHEMA_VERSION,
        "ok": false,
        "error": error,
    })
}

fn reply(source: &mut FrameSource, line: &str) -> Value {
    let command = match serde_json::from_str::<Value>(line) {
        Ok(value) => value.get("cmd").and_then(Value::as_str).map(str::to_string),
        Err(error) => return error_reply(&format!("invalid JSON: {error}")),
    };
    match command.as_deref() {
        Some("ping") => {
            json!({ "schema_version": HARNESS_SCHEMA_VERSION, "ok": true, "event": "pong" })
        }
        Some("snapshot") => match source.snapshot_frame() {
            Ok(mut frame) => {
                frame["ok"] = json!(true);
                frame
            }
            Err(error) => error_reply(&error),
        },
        Some("training") => match source.training() {
            Ok((runs, gpus)) => json!({
                "schema_version": HARNESS_SCHEMA_VERSION,
                "ok": true,
                "event": "training",
                "runs": runs,
                "gpus": gpus,
            }),
            Err(error) => error_reply(&error),
        },
        Some(other) => error_reply(&format!("unknown command `{other}`")),
        None => error_reply("request has no string `cmd`"),
    }
}

fn write_reply(writer: &mut UnixStream, reply: &Value) -> std::io::Result<()> {
    let mut bytes = serde_json::to_vec(reply).map_err(std::io::Error::other)?;
    bytes.push(b'\n');
    writer.write_all(&bytes)?;
    writer.flush()
}

enum RequestLine {
    Eof,
    TooLong,
    Text(String),
}

fn finish_request_line(buffer: &[u8]) -> RequestLine {
    let payload = buffer.strip_suffix(b"\n").unwrap_or(buffer);
    let payload = payload.strip_suffix(b"\r").unwrap_or(payload);
    if payload.len() > MAX_REQUEST_BYTES {
        return RequestLine::TooLong;
    }
    RequestLine::Text(String::from_utf8_lossy(payload).trim().to_string())
}

fn request_deadline_error() -> std::io::Error {
    std::io::Error::new(ErrorKind::TimedOut, "request deadline exceeded")
}

fn read_request_line<R: BufRead>(
    reader: &mut R,
    buffer: &mut Vec<u8>,
) -> std::io::Result<RequestLine> {
    buffer.clear();
    let deadline = Instant::now() + REQUEST_DEADLINE;
    let capacity = MAX_LINE_BYTES as usize + 1;
    loop {
        if STOP_REQUESTED.load(Ordering::SeqCst) || Instant::now() >= deadline {
            return Err(request_deadline_error());
        }
        let (used, newline, eof) = {
            let chunk = match reader.fill_buf() {
                Ok(chunk) => chunk,
                Err(error)
                    if matches!(
                        error.kind(),
                        ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                    ) =>
                {
                    if STOP_REQUESTED.load(Ordering::SeqCst) || Instant::now() >= deadline {
                        return Err(error);
                    }
                    continue;
                }
                Err(error) => return Err(error),
            };
            if chunk.is_empty() {
                (0usize, false, true)
            } else {
                let room = capacity - buffer.len();
                let take = chunk.len().min(room);
                match chunk[..take].iter().position(|byte| *byte == b'\n') {
                    Some(index) => {
                        buffer.extend_from_slice(&chunk[..=index]);
                        (index + 1, true, false)
                    }
                    None => {
                        buffer.extend_from_slice(&chunk[..take]);
                        (take, false, false)
                    }
                }
            }
        };
        reader.consume(used);
        if eof {
            if buffer.is_empty() {
                return Ok(RequestLine::Eof);
            }
            return Ok(finish_request_line(buffer));
        }
        if newline {
            return Ok(finish_request_line(buffer));
        }
        if buffer.len() > MAX_LINE_BYTES as usize {
            return Ok(RequestLine::TooLong);
        }
        if STOP_REQUESTED.load(Ordering::SeqCst) || Instant::now() >= deadline {
            return Err(request_deadline_error());
        }
    }
}

fn handle_client(
    stream: UnixStream,
    source: &mut FrameSource,
    served: &mut u64,
    max_requests: Option<u64>,
) -> std::io::Result<()> {
    stream.set_read_timeout(Some(CLIENT_READ_TIMEOUT))?;
    stream.set_write_timeout(Some(CLIENT_WRITE_TIMEOUT))?;
    let mut writer = stream.try_clone()?;
    let mut reader = BufReader::new(stream);
    let mut buffer = Vec::new();
    loop {
        if STOP_REQUESTED.load(Ordering::SeqCst) {
            break;
        }
        if max_requests.is_some_and(|max| *served >= max) {
            break;
        }
        match read_request_line(&mut reader, &mut buffer) {
            Ok(RequestLine::Eof) => break,
            Ok(RequestLine::TooLong) => {
                *served += 1;
                let reply = error_reply(&format!("request exceeds {MAX_REQUEST_BYTES} bytes"));
                if write_reply(&mut writer, &reply).is_err() {
                    break;
                }
                break;
            }
            Ok(RequestLine::Text(text)) => {
                *served += 1;
                let reply = reply(source, &text);
                if write_reply(&mut writer, &reply).is_err() {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    Ok(())
}

fn user_writable(path: &Path) -> bool {
    let Ok(raw) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    unsafe { sys::access(raw.as_ptr(), W_OK) == 0 }
}

fn prepare_socket_path(path: &Path) -> Result<(), String> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .ok_or_else(|| "--socket: the path needs a directory".to_string())?;
    let metadata = fs::metadata(parent)
        .map_err(|e| format!("--socket: cannot read {}: {e}", parent.display()))?;
    if !metadata.is_dir() {
        return Err(format!("--socket: {} is not a directory", parent.display()));
    }
    if !user_writable(parent) {
        return Err(format!(
            "--socket: {} is not writable by this user",
            parent.display()
        ));
    }
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!(
            "--socket: cannot inspect {}: {error}",
            path.display()
        )),
        Ok(metadata) if metadata.file_type().is_symlink() => Err(format!(
            "--socket: {} is a symlink and is refused",
            path.display()
        )),
        Ok(metadata) if metadata.file_type().is_socket() => match UnixStream::connect(path) {
            Ok(_) => Err(format!(
                "--socket: another server is already listening on socket {}",
                path.display()
            )),
            Err(error)
                if matches!(
                    error.kind(),
                    ErrorKind::ConnectionRefused | ErrorKind::NotFound
                ) =>
            {
                fs::remove_file(path)
                    .map_err(|e| format!("--socket: cannot remove stale socket: {e}"))
            }
            Err(error) => Err(format!(
                "--socket: cannot probe {}: {error}",
                path.display()
            )),
        },
        Ok(_) => Err(format!(
            "--socket: {} exists and is not a Unix socket; refusing to replace it",
            path.display()
        )),
    }
}

/// Removes the socket on every exit path, and only while it is still the same socket.
struct SocketGuard {
    path: PathBuf,
    identity: Option<(u64, u64)>,
}

impl Drop for SocketGuard {
    fn drop(&mut self) {
        let Some((dev, ino)) = self.identity else {
            return;
        };
        if let Ok(metadata) = fs::symlink_metadata(&self.path)
            && metadata.file_type().is_socket()
            && metadata.dev() == dev
            && metadata.ino() == ino
        {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn bind_socket(path: &Path) -> Result<(UnixListener, SocketGuard), String> {
    prepare_socket_path(path)?;
    let previous = unsafe { sys::umask(0o177) };
    let bound = UnixListener::bind(path);
    unsafe {
        sys::umask(previous);
    }
    let listener = bound.map_err(|e| format!("--socket: cannot bind {}: {e}", path.display()))?;
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) => {
            let _ = fs::remove_file(path);
            return Err(format!(
                "--socket: cannot verify {}: {error}",
                path.display()
            ));
        }
    };
    let guard = SocketGuard {
        path: path.to_path_buf(),
        identity: Some((metadata.dev(), metadata.ino())),
    };
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
        .map_err(|e| format!("--socket: cannot set mode 0600: {e}"))?;
    let mode = fs::symlink_metadata(path)
        .map_err(|e| format!("--socket: cannot verify {}: {e}", path.display()))?
        .permissions()
        .mode()
        & 0o777;
    if mode != 0o600 {
        return Err(format!(
            "--socket: {} has mode {mode:o}, expected 600",
            path.display()
        ));
    }
    Ok((listener, guard))
}

fn serve_socket(
    path: &Path,
    source: &mut FrameSource,
    max_requests: Option<u64>,
) -> Result<(), String> {
    let (listener, guard) = bind_socket(path)?;
    listener
        .set_nonblocking(true)
        .map_err(|e| format!("--socket: cannot set non-blocking accept: {e}"))?;
    let mut served = 0u64;
    while !STOP_REQUESTED.load(Ordering::SeqCst) {
        if max_requests.is_some_and(|max| served >= max) {
            break;
        }
        match listener.accept() {
            Ok((stream, _)) => {
                let _ = handle_client(stream, source, &mut served, max_requests);
            }
            Err(error) if error.kind() == ErrorKind::WouldBlock => thread::sleep(POLL_STEP),
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) => return Err(format!("--socket: accept failed: {error}")),
        }
    }
    drop(guard);
    Ok(())
}

fn write_frame(out: &mut impl Write, frame: &Value) -> Result<bool, String> {
    let mut bytes = serde_json::to_vec(frame).map_err(|e| e.to_string())?;
    bytes.push(b'\n');
    match out.write_all(&bytes).and_then(|()| out.flush()) {
        Err(error) if error.kind() == ErrorKind::BrokenPipe => Ok(false),
        Err(error) => Err(error.to_string()),
        Ok(()) => Ok(true),
    }
}

fn run_once(source: &mut FrameSource) -> Result<(), String> {
    let frame = source.snapshot_frame()?;
    let stdout = std::io::stdout();
    write_frame(&mut stdout.lock(), &frame).map(|_written| ())
}

fn sleep_interruptible(total: Duration) {
    let mut left = total;
    while !left.is_zero() {
        if STOP_REQUESTED.load(Ordering::SeqCst) {
            return;
        }
        let step = left.min(POLL_SLEEP);
        thread::sleep(step);
        left = left.saturating_sub(step);
    }
}

fn run_stream(source: &mut FrameSource, options: &Options) -> Result<(), String> {
    install_termination_handlers();
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    let mut frames = 0u64;
    loop {
        if STOP_REQUESTED.load(Ordering::SeqCst) {
            return Ok(());
        }
        if options.max_frames.is_some_and(|max| frames >= max) {
            return Ok(());
        }
        let frame = source.snapshot_frame()?;
        frames += 1;
        if !write_frame(&mut out, &frame)? {
            return Ok(());
        }
        if options.max_frames.is_some_and(|max| frames >= max) {
            return Ok(());
        }
        sleep_interruptible(Duration::from_millis(options.interval_ms));
    }
}

pub fn run(args: Vec<String>) -> Result<(), String> {
    let Some(mut options) = parse(&args)? else {
        println!("{HELP}");
        return Ok(());
    };
    if options.llm.is_none() {
        options.llm = std::env::var(LLM_ENV)
            .ok()
            .filter(|raw| !raw.trim().is_empty())
            .map(|raw| parse_endpoint(&raw))
            .transpose()?;
    }
    let modes = usize::from(options.once)
        + usize::from(options.stream)
        + usize::from(options.socket.is_some());
    if modes != 1 {
        return Err(format!(
            "harness: pass exactly one of --once, --stream or --socket\n\n{HELP}"
        ));
    }
    if options.interval_ms < MIN_INTERVAL_MS {
        return Err(format!(
            "harness: --interval-ms must be at least {MIN_INTERVAL_MS}"
        ));
    }
    if options.max_frames.is_some() && !options.stream {
        return Err(format!("harness: --max-frames needs --stream\n\n{HELP}"));
    }
    if options.max_requests.is_some() && options.socket.is_none() {
        return Err(format!("harness: --max-requests needs --socket\n\n{HELP}"));
    }
    let mut source = FrameSource::new(&options);
    if options.once {
        return run_once(&mut source);
    }
    if options.stream {
        return run_stream(&mut source, &options);
    }
    match options.socket.as_deref() {
        Some(path) => {
            install_termination_handlers();
            serve_socket(path, &mut source, options.max_requests)
        }
        None => Err(format!(
            "harness: pass --once, --stream or --socket\n\n{HELP}"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|value| value.to_string()).collect()
    }

    #[test]
    fn parses_each_mode_and_defaults() {
        let once = parse(&args(&["--once", "--no-gpu"])).unwrap().unwrap();
        assert!(once.once && !once.stream && once.socket.is_none());
        assert_eq!(once.interval_ms, 1000);
        assert!(once.no_gpu);

        let stream = parse(&args(&[
            "--stream",
            "--interval-ms=250",
            "--max-frames",
            "3",
        ]))
        .unwrap()
        .unwrap();
        assert!(stream.stream);
        assert_eq!(stream.interval_ms, 250);
        assert_eq!(stream.max_frames, Some(3));

        let socket = parse(&args(&["--socket", "/tmp/h.sock", "--max-requests", "4"]))
            .unwrap()
            .unwrap();
        assert_eq!(socket.socket, Some(PathBuf::from("/tmp/h.sock")));
        assert_eq!(socket.max_requests, Some(4));
        assert!(parse(&args(&["--help"])).unwrap().is_none());
    }

    #[test]
    fn refuses_non_loopback_llm_and_bad_modes() {
        assert!(parse(&args(&["--llm", "https://example.com"])).is_err());
        assert!(run(args(&["--once", "--stream"])).is_err());
        assert!(run(args(&["--stream", "--interval-ms", "50"])).is_err());
    }

    #[test]
    fn ping_and_unknown_commands_are_versioned() {
        let options = Options {
            once: true,
            stream: false,
            socket: None,
            interval_ms: 1000,
            max_frames: None,
            max_requests: None,
            run_dirs: Vec::new(),
            no_gpu: true,
            llm: None,
        };
        let mut source = FrameSource::new(&options);
        assert_eq!(
            reply(&mut source, r#"{"cmd":"ping"}"#),
            json!({ "schema_version": 1, "ok": true, "event": "pong" })
        );
        assert_eq!(reply(&mut source, r#"{"cmd":"bogus"}"#)["ok"], json!(false));
        assert_eq!(reply(&mut source, "not json")["ok"], json!(false));
    }

    #[test]
    fn socket_path_refuses_symlinks_and_regular_files() {
        let dir = agentcenter_core::fixture::TempDir::new("ac-harness-sock").unwrap();
        let regular = dir.path().join("regular");
        fs::write(&regular, b"keep").unwrap();
        let err = prepare_socket_path(&regular).unwrap_err();
        assert!(err.contains("not a Unix socket"), "{err}");
        assert_eq!(fs::read(&regular).unwrap(), b"keep");

        let target = dir.path().join("target");
        fs::write(&target, b"keep").unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let err = prepare_socket_path(&link).unwrap_err();
        assert!(err.contains("symlink"), "{err}");
        assert!(target.exists());

        let missing = dir.path().join("missing-parent").join("h.sock");
        assert!(prepare_socket_path(&missing).is_err());
    }
}
