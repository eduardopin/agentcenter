//! Single-test binary proving an idle Worker spawns zero background threads and opens zero sockets.

use agentcenter_core::slm::{Endpoint, Worker, connection_attempts};
use std::fs;

fn thread_count() -> usize {
    let status = fs::read_to_string("/proc/self/status").unwrap();
    status
        .lines()
        .find_map(|line| line.strip_prefix("Threads:"))
        .and_then(|rest| rest.trim().parse::<usize>().ok())
        .unwrap()
}

fn open_socket_count() -> usize {
    fs::read_dir("/proc/self/fd")
        .unwrap()
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| fs::read_link(entry.path()).ok())
        .filter(|target| target.to_string_lossy().starts_with("socket:["))
        .count()
}

#[test]
fn idle_worker_uses_zero_extra_threads_and_zero_open_sockets() {
    let baseline_threads = thread_count();
    let baseline_sockets = open_socket_count();

    let endpoint = Endpoint::parse("http://127.0.0.1:18095").unwrap();
    let worker = Worker::for_endpoint(endpoint);
    let disabled = Worker::disabled();

    assert_eq!(connection_attempts(), 0);
    assert_eq!(thread_count(), baseline_threads);
    assert_eq!(open_socket_count(), baseline_sockets);
    assert_eq!(worker.active_threads(), 0);
    assert_eq!(disabled.active_threads(), 0);

    drop(worker);
    drop(disabled);
    assert_eq!(connection_attempts(), 0);
}
