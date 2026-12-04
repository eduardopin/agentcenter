//! Lifecycle management for a user-chosen loopback `llama-server` child process.

use super::endpoint::Endpoint;
use super::probe::{ProbeStatus, probe};
use crate::actions::send_signal;
use std::fmt;
use std::fs;
use std::io::ErrorKind;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

/// Maximum GGUF size accepted by default (1.3 GB).
pub const DEFAULT_MODEL_BUDGET_BYTES: u64 = 1_300_000_000;
/// Default context window passed to `llama-server`.
pub const DEFAULT_CTX_SIZE: u32 = 4096;
/// Default CPU threads passed to `llama-server`.
pub const DEFAULT_THREADS: u32 = 4;
/// Default time to wait for `/health` to report Ready after spawn.
pub const DEFAULT_READY_TIMEOUT: Duration = Duration::from_secs(30);
/// Default graceful shutdown budget before escalating to SIGKILL.
pub const DEFAULT_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);

const SIGTERM: i32 = 15;
const MAX_GRACE_MS: u64 = 1_500;
const PROBE_STEP_MS: u64 = 200;
const POLL_SLEEP_MS: u64 = 20;

/// Configuration for spawning a local loopback model server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerConfig {
    pub binary: PathBuf,
    pub model: PathBuf,
    pub port: u16,
    pub ctx_size: u32,
    pub threads: u32,
    pub max_model_bytes: u64,
    pub ready_timeout: Duration,
    pub shutdown_timeout: Duration,
    pub extra_args: Vec<String>,
}

impl ServerConfig {
    /// Creates a loopback server config with single-slot defaults and the 1.3 GB model budget.
    pub fn new(binary: PathBuf, model: PathBuf) -> Self {
        Self {
            binary,
            model,
            port: 0,
            ctx_size: DEFAULT_CTX_SIZE,
            threads: DEFAULT_THREADS,
            max_model_bytes: DEFAULT_MODEL_BUDGET_BYTES,
            ready_timeout: DEFAULT_READY_TIMEOUT,
            shutdown_timeout: DEFAULT_SHUTDOWN_TIMEOUT,
            extra_args: Vec::new(),
        }
    }
}

/// Errors returned while validating or starting a managed model server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerError {
    ModelMissing(PathBuf),
    ModelTooLarge {
        path: PathBuf,
        size_bytes: u64,
        budget_bytes: u64,
    },
    ModelMetadata {
        path: PathBuf,
        reason: String,
    },
    BinaryMissing(PathBuf),
    PortBind(String),
    Spawn(String),
    ExitedEarly {
        status: Option<i32>,
    },
    Cancelled,
    NotReady {
        timeout: Duration,
    },
}

impl fmt::Display for ServerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ServerError::ModelMissing(p) => {
                write!(f, "model file not found: {}", p.display())
            }
            ServerError::ModelTooLarge {
                path,
                size_bytes,
                budget_bytes,
            } => write!(
                f,
                "model file {} is {} bytes ({:.1} MB), exceeding the {} bytes ({:.1} MB) budget",
                path.display(),
                size_bytes,
                *size_bytes as f64 / 1_000_000.0,
                budget_bytes,
                *budget_bytes as f64 / 1_000_000.0
            ),
            ServerError::ModelMetadata { path, reason } => {
                write!(f, "cannot inspect model {}: {reason}", path.display())
            }
            ServerError::BinaryMissing(p) => {
                write!(f, "server binary not found: {}", p.display())
            }
            ServerError::PortBind(e) => write!(f, "cannot pick a loopback port: {e}"),
            ServerError::Spawn(e) => write!(f, "failed to start server: {e}"),
            ServerError::ExitedEarly { status } => match status {
                Some(code) => write!(f, "server exited before ready (status {code})"),
                None => f.write_str("server terminated by signal before ready"),
            },
            ServerError::Cancelled => f.write_str("server startup cancelled"),
            ServerError::NotReady { timeout } => {
                write!(
                    f,
                    "server did not become ready within {} ms",
                    timeout.as_millis()
                )
            }
        }
    }
}

impl std::error::Error for ServerError {}

/// Validates that `path` exists, is a regular file, and fits within `max_model_bytes`.
pub fn validate_model(path: &Path, max_model_bytes: u64) -> Result<u64, ServerError> {
    let meta = fs::metadata(path).map_err(|e| match e.kind() {
        ErrorKind::NotFound => ServerError::ModelMissing(path.to_path_buf()),
        _ => ServerError::ModelMetadata {
            path: path.to_path_buf(),
            reason: e.to_string(),
        },
    })?;
    if !meta.is_file() {
        return Err(ServerError::ModelMetadata {
            path: path.to_path_buf(),
            reason: "not a regular file".into(),
        });
    }
    let size_bytes = meta.len();
    if size_bytes > max_model_bytes {
        return Err(ServerError::ModelTooLarge {
            path: path.to_path_buf(),
            size_bytes,
            budget_bytes: max_model_bytes,
        });
    }
    Ok(size_bytes)
}

fn pick_port(requested: u16) -> Result<u16, ServerError> {
    if requested != 0 {
        return Ok(requested);
    }
    let listener =
        TcpListener::bind("127.0.0.1:0").map_err(|e| ServerError::PortBind(e.to_string()))?;
    listener
        .local_addr()
        .map(|a| a.port())
        .map_err(|e| ServerError::PortBind(e.to_string()))
}

/// Running loopback `llama-server` child process. Stopped and reaped on [`Server::stop`] or [`Drop`].
#[derive(Debug)]
pub struct Server {
    child: Option<Child>,
    pid: u32,
    endpoint: Endpoint,
    shutdown_timeout: Duration,
}

impl Server {
    /// Validates the model budget, spawns the server on loopback, and waits until `/health` is Ready.
    pub fn spawn(config: &ServerConfig) -> Result<Self, ServerError> {
        let never = AtomicBool::new(false);
        Self::spawn_cancellable(config, &never)
    }

    /// Spawns the server on loopback, aborting and reaping the child immediately if `cancel` is set.
    pub fn spawn_cancellable(
        config: &ServerConfig,
        cancel: &AtomicBool,
    ) -> Result<Self, ServerError> {
        if cancel.load(Ordering::SeqCst) {
            return Err(ServerError::Cancelled);
        }
        validate_model(&config.model, config.max_model_bytes)?;
        let port = pick_port(config.port)?;
        let endpoint = Endpoint::parse(&format!("http://127.0.0.1:{port}"))
            .map_err(|e| ServerError::PortBind(e.to_string()))?;

        let mut cmd = Command::new(&config.binary);
        cmd.args([
            "--host",
            "127.0.0.1",
            "--port",
            &port.to_string(),
            "--ctx-size",
            &config.ctx_size.to_string(),
            "--threads",
            &config.threads.to_string(),
            "--parallel",
            "1",
        ])
        .arg("-m")
        .arg(&config.model)
        .args(&config.extra_args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

        let child = cmd.spawn().map_err(|e| match e.kind() {
            ErrorKind::NotFound => ServerError::BinaryMissing(config.binary.clone()),
            _ => ServerError::Spawn(e.to_string()),
        })?;
        let pid = child.id();
        let mut server = Self {
            child: Some(child),
            pid,
            endpoint,
            shutdown_timeout: config.shutdown_timeout,
        };

        let deadline = Instant::now() + config.ready_timeout;
        loop {
            if cancel.load(Ordering::SeqCst) {
                return Err(ServerError::Cancelled);
            }
            if let Some(child) = server.child.as_mut()
                && let Ok(Some(status)) = child.try_wait()
            {
                server.child = None;
                return Err(ServerError::ExitedEarly {
                    status: status.code(),
                });
            }
            let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                return Err(ServerError::NotReady {
                    timeout: config.ready_timeout,
                });
            };
            let probe_timeout = rem.min(Duration::from_millis(PROBE_STEP_MS));
            if matches!(probe(&server.endpoint, probe_timeout), ProbeStatus::Ready) {
                return Ok(server);
            }
            let sleep_for = deadline
                .saturating_duration_since(Instant::now())
                .min(Duration::from_millis(POLL_SLEEP_MS));
            if !sleep_for.is_zero() {
                thread::sleep(sleep_for);
            }
        }
    }

    /// Loopback endpoint served by this child process.
    pub fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }

    /// OS process id of the child server.
    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// Checks whether the child process has exited without blocking.
    pub fn try_wait_exited(&mut self) -> Option<Option<i32>> {
        let child = self.child.as_mut()?;
        match child.try_wait() {
            Ok(Some(status)) => {
                self.child = None;
                Some(status.code())
            }
            _ => None,
        }
    }

    /// Stops and reaps the child server, escalating from SIGTERM to SIGKILL within the shutdown budget.
    pub fn stop(&mut self) {
        let Some(mut child) = self.child.take() else {
            return;
        };
        if matches!(child.try_wait(), Ok(Some(_))) {
            return;
        }
        let _ = send_signal(self.pid, SIGTERM);
        let grace = self
            .shutdown_timeout
            .min(Duration::from_millis(MAX_GRACE_MS));
        let deadline = Instant::now() + grace;
        while Instant::now() < deadline {
            if matches!(child.try_wait(), Ok(Some(_))) {
                return;
            }
            thread::sleep(Duration::from_millis(POLL_SLEEP_MS));
        }
        let _ = child.kill();
        let _ = child.wait();
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop();
    }
}
