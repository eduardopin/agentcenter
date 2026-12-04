//! Off-tick background worker for SLM jobs with zero idle threads and clean server teardown.

use super::endpoint::Endpoint;
use super::guard::Guard;
use super::job::Job;
use super::server::{Server, ServerConfig};
use super::{Outcome, Source, run};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

struct PendingJob {
    job: Job,
    guard: Guard,
    rules: String,
    reply: Sender<Outcome>,
}

enum Target {
    Disabled,
    Endpoint(Endpoint),
    LazyServer(ServerConfig),
    ManagedServer(Endpoint),
}

struct Shared {
    target: Target,
    queue: VecDeque<PendingJob>,
    thread_active: bool,
    stopped: bool,
    join: Option<JoinHandle<()>>,
}

/// Handle to the result of a job submitted to a [`Worker`].
pub struct JobHandle {
    rx: Receiver<Outcome>,
    fallback: String,
}

impl JobHandle {
    fn resolved(outcome: Outcome) -> Self {
        let fallback = outcome.text.clone();
        let (tx, rx) = mpsc::channel();
        let _ = tx.send(outcome);
        Self { rx, fallback }
    }

    /// Returns the outcome if ready without blocking the caller.
    pub fn try_recv(&self) -> Option<Outcome> {
        match self.rx.try_recv() {
            Ok(outcome) => Some(outcome),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Outcome {
                text: self.fallback.clone(),
                source: Source::Rules,
                refused: Some("worker stopped".into()),
            }),
        }
    }

    /// Waits for the job outcome, falling back to rules if the worker stopped.
    pub fn recv(self) -> Outcome {
        self.rx.recv().unwrap_or(Outcome {
            text: self.fallback,
            source: Source::Rules,
            refused: Some("worker stopped".into()),
        })
    }

    /// Waits up to `timeout` for the job outcome.
    pub fn recv_timeout(&self, timeout: Duration) -> Option<Outcome> {
        match self.rx.recv_timeout(timeout) {
            Ok(outcome) => Some(outcome),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => Some(Outcome {
                text: self.fallback.clone(),
                source: Source::Rules,
                refused: Some("worker stopped".into()),
            }),
        }
    }
}

/// Asynchronous SLM job runner that stays at zero background threads and sockets while idle.
pub struct Worker {
    shared: Arc<Mutex<Shared>>,
    server: Arc<Mutex<Option<Server>>>,
    cancel: Arc<AtomicBool>,
}

impl Worker {
    /// Creates a disabled worker that always resolves immediately with rules and never opens sockets.
    pub fn disabled() -> Self {
        Self::new_with(Target::Disabled, None)
    }

    /// Creates a worker targeting an external loopback endpoint. No thread starts until `submit`.
    pub fn for_endpoint(endpoint: Endpoint) -> Self {
        Self::new_with(Target::Endpoint(endpoint), None)
    }

    /// Creates a worker that lazily spawns a managed server when the first job is submitted.
    pub fn for_server(config: ServerConfig) -> Self {
        Self::new_with(Target::LazyServer(config), None)
    }

    /// Creates a worker that takes ownership of an already running [`Server`] and stops it on teardown.
    pub fn managing_server(server: Server) -> Self {
        let endpoint = server.endpoint().clone();
        Self::new_with(Target::ManagedServer(endpoint), Some(server))
    }

    fn new_with(target: Target, server: Option<Server>) -> Self {
        Self {
            shared: Arc::new(Mutex::new(Shared {
                target,
                queue: VecDeque::new(),
                thread_active: false,
                stopped: false,
                join: None,
            })),
            server: Arc::new(Mutex::new(server)),
            cancel: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Number of background threads currently running for this worker (0 when idle).
    pub fn active_threads(&self) -> usize {
        let shared = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        usize::from(shared.thread_active)
    }

    /// OS process id of the managed child server, if one is currently running.
    pub fn server_pid(&self) -> Option<u32> {
        let server = self.server.lock().unwrap_or_else(|e| e.into_inner());
        server.as_ref().map(Server::pid)
    }

    /// Enqueues a job for off-tick execution and returns immediately with a [`JobHandle`].
    pub fn submit(&self, job: Job, guard: Guard, rules: String) -> JobHandle {
        let mut stale_join = None;
        let handle = {
            let mut shared = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            if shared.stopped {
                return JobHandle::resolved(Outcome {
                    text: rules,
                    source: Source::Rules,
                    refused: Some("worker stopped".into()),
                });
            }
            if matches!(shared.target, Target::Disabled) {
                return JobHandle::resolved(Outcome {
                    text: rules,
                    source: Source::Rules,
                    refused: None,
                });
            }
            let (tx, rx) = mpsc::channel();
            let fallback = rules.clone();
            shared.queue.push_back(PendingJob {
                job,
                guard,
                rules,
                reply: tx,
            });
            if !shared.thread_active {
                stale_join = shared.join.take();
                shared.thread_active = true;
                let shared_bg = Arc::clone(&self.shared);
                let server_bg = Arc::clone(&self.server);
                let cancel_bg = Arc::clone(&self.cancel);
                match thread::Builder::new()
                    .name("agentcenter-slm-worker".into())
                    .spawn(move || worker_loop(shared_bg, server_bg, cancel_bg))
                {
                    Ok(join) => shared.join = Some(join),
                    Err(e) => {
                        shared.thread_active = false;
                        if let Some(pending) = shared.queue.pop_back() {
                            let _ = pending.reply.send(Outcome {
                                text: pending.rules,
                                source: Source::Rules,
                                refused: Some(format!("worker spawn failed: {e}")),
                            });
                        }
                    }
                }
            }
            JobHandle { rx, fallback }
        };
        if let Some(join) = stale_join {
            let _ = join.join();
        }
        handle
    }

    /// Cancels queued work, stops and reaps any managed child server, and joins the background thread.
    pub fn stop(&mut self) {
        self.cancel.store(true, Ordering::SeqCst);
        let (pending, join) = {
            let mut shared = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            shared.stopped = true;
            let pending: Vec<PendingJob> = shared.queue.drain(..).collect();
            let join = shared.join.take();
            (pending, join)
        };
        for item in pending {
            let _ = item.reply.send(Outcome {
                text: item.rules,
                source: Source::Rules,
                refused: Some("worker stopped".into()),
            });
        }
        let managed = {
            let mut guard = self.server.lock().unwrap_or_else(|e| e.into_inner());
            guard.take()
        };
        if let Some(mut srv) = managed {
            srv.stop();
        }
        if let Some(join) = join {
            let _ = join.join();
        }
        let late_managed = {
            let mut guard = self.server.lock().unwrap_or_else(|e| e.into_inner());
            guard.take()
        };
        if let Some(mut srv) = late_managed {
            srv.stop();
        }
        let mut shared = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        shared.thread_active = false;
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.stop();
    }
}

fn worker_loop(
    shared: Arc<Mutex<Shared>>,
    server: Arc<Mutex<Option<Server>>>,
    cancel: Arc<AtomicBool>,
) {
    loop {
        let next = {
            let mut guard = shared.lock().unwrap_or_else(|e| e.into_inner());
            if guard.stopped {
                guard.thread_active = false;
                return;
            }
            match guard.queue.pop_front() {
                Some(job) => {
                    let target = match &guard.target {
                        Target::Disabled => None,
                        Target::Endpoint(ep) | Target::ManagedServer(ep) => Some(Ok(ep.clone())),
                        Target::LazyServer(cfg) => Some(Err(cfg.clone())),
                    };
                    (job, target)
                }
                None => {
                    guard.thread_active = false;
                    return;
                }
            }
        };

        let (pending, target) = next;
        let outcome = match target {
            None => Outcome {
                text: pending.rules,
                source: Source::Rules,
                refused: None,
            },
            Some(Ok(endpoint)) => run(
                Some(&endpoint),
                &pending.job,
                &pending.guard,
                &pending.rules,
            ),
            Some(Err(cfg)) => match Server::spawn_cancellable(&cfg, &cancel) {
                Ok(spawned) => {
                    let endpoint = spawned.endpoint().clone();
                    let still_running = {
                        let mut guard = shared.lock().unwrap_or_else(|e| e.into_inner());
                        if guard.stopped || cancel.load(Ordering::SeqCst) {
                            false
                        } else {
                            guard.target = Target::ManagedServer(endpoint.clone());
                            true
                        }
                    };
                    if still_running {
                        {
                            let mut srv_guard = server.lock().unwrap_or_else(|e| e.into_inner());
                            *srv_guard = Some(spawned);
                        }
                        if cancel.load(Ordering::SeqCst) {
                            let taken = server.lock().unwrap_or_else(|e| e.into_inner()).take();
                            if let Some(mut srv) = taken {
                                srv.stop();
                            }
                            Outcome {
                                text: pending.rules,
                                source: Source::Rules,
                                refused: Some("worker stopped".into()),
                            }
                        } else {
                            run(
                                Some(&endpoint),
                                &pending.job,
                                &pending.guard,
                                &pending.rules,
                            )
                        }
                    } else {
                        drop(spawned);
                        Outcome {
                            text: pending.rules,
                            source: Source::Rules,
                            refused: Some("worker stopped".into()),
                        }
                    }
                }
                Err(e) => Outcome {
                    text: pending.rules,
                    source: Source::Rules,
                    refused: Some(e.to_string()),
                },
            },
        };
        let _ = pending.reply.send(outcome);
    }
}
