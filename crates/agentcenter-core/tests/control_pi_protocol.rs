//! Pi control protocol version gate: a manifest or request that announces a
//! version this build does not speak is refused with `Error::ProtocolMismatch`
//! before any socket write. A reply that announces an unsupported version
//! arrives after the write, so it returns `Error::Unknown` and the caller must
//! reconcile instead of retrying.

use agentcenter_core::control::pi::{self, Action, Endpoint, Error};
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    io::{self, BufRead, BufReader, Write},
    os::{
        fd::AsRawFd,
        unix::{
            fs::{MetadataExt, PermissionsExt},
            net::UnixListener,
        },
    },
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
    thread,
    time::{Duration, Instant},
};

const OP: &str = "12345678-1234-1234-1234-123456789abc";
static NEXT: AtomicU64 = AtomicU64::new(0);

struct Fixture {
    root: PathBuf,
    endpoint: Endpoint,
    listener: UnixListener,
}

fn starttime(pid: u32) -> String {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
    let rest = &stat[stat.rfind(')').unwrap() + 2..];
    rest.split(' ').nth(19).unwrap().to_string()
}

fn uid() -> u32 {
    fs::metadata("/proc/self").unwrap().uid()
}

fn private_base() -> PathBuf {
    let safe = |base: &PathBuf| {
        base.is_absolute()
            && base.ancestors().all(|path| {
                fs::symlink_metadata(path).is_ok_and(|metadata| {
                    metadata.is_dir()
                        && (metadata.uid() == uid() || metadata.uid() == 0)
                        && metadata.mode() & 0o022 == 0
                })
            })
    };
    ["HOME", "XDG_RUNTIME_DIR"]
        .iter()
        .filter_map(|key| std::env::var_os(key).map(PathBuf::from))
        .find(safe)
        .expect("HOME or XDG_RUNTIME_DIR must have no group/world-writable ancestor")
}

impl Fixture {
    fn new() -> Self {
        let root = private_base().join(format!(
            ".ac-pi-protocol-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
        let dir = root.join("ac-test");
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        let socket = dir.join("s");
        let pinned = File::open(&dir).unwrap();
        let listener =
            UnixListener::bind(format!("/proc/self/fd/{}/s", pinned.as_raw_fd())).unwrap();
        fs::set_permissions(&socket, fs::Permissions::from_mode(0o600)).unwrap();
        let endpoint = serde_json::from_value(json!({
            "protocol_version":2,"session_id":"test","session_file":"/private/session.jsonl",
            "pid":std::process::id(),"process_starttime":starttime(std::process::id()),
            "instance_nonce":"a".repeat(64),"socket":socket,
            "expected":{"managerId":"manager","revision":"1","sessionId":"test",
                "sessionFile":"/private/session.jsonl","leafId":"leaf"},
            "capabilities":{"handoff":{"enabled":true,"disabled_reason":null},
                "compact":{"enabled":true,"disabled_reason":null}}
        }))
        .unwrap();
        Self {
            root,
            endpoint,
            listener,
        }
    }

    fn reply(&self, value: Value) -> thread::JoinHandle<Value> {
        let listener = self.listener.try_clone().unwrap();
        thread::spawn(move || {
            listener.set_nonblocking(true).unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(_) if Instant::now() < deadline => {
                        thread::sleep(Duration::from_millis(1));
                    }
                    Err(error) => panic!("no client connected: {error}"),
                }
            };
            stream.set_nonblocking(false).unwrap();
            let mut line = String::new();
            BufReader::new(&mut stream).read_line(&mut line).unwrap();
            let request = serde_json::from_str(&line).unwrap();
            let _ = writeln!(stream, "{value}");
            request
        })
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.root).unwrap();
    }
}

fn assert_no_client_connects(listener: &UnixListener, window: Duration) {
    listener.set_nonblocking(true).unwrap();
    let deadline = Instant::now() + window;
    while Instant::now() < deadline {
        match listener.accept() {
            Ok(_) => panic!("a mismatched protocol still connected and sent a request"),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(2));
            }
            Err(error) => panic!("accept failed: {error}"),
        }
    }
}

#[test]
fn manifest_protocol_mismatch_is_refused_before_any_request() {
    let fixture = Fixture::new();
    assert_eq!(fixture.endpoint.protocol_version, 2);
    for version in [3, 4, 99] {
        let mut endpoint = fixture.endpoint.clone();
        endpoint.protocol_version = version;
        let refused = endpoint.request(OP.into(), Action::Status);
        assert!(
            matches!(refused, Err(Error::ProtocolMismatch)),
            "{version}: {refused:?}"
        );
    }
    assert_no_client_connects(&fixture.listener, Duration::from_millis(100));
}

#[test]
fn unknown_request_protocol_is_refused_before_connecting() {
    let fixture = Fixture::new();
    let base = fixture
        .endpoint
        .request(OP.into(), Action::Handoff)
        .unwrap();
    for version in [0, 1, 4, 99] {
        let mut request = base.clone();
        request.protocol_version = version;
        let refused = pi::exchange(&fixture.endpoint, &request, Duration::from_secs(1));
        assert!(
            matches!(refused, Err(Error::ProtocolMismatch)),
            "{version}: {refused:?}"
        );
    }
    assert_no_client_connects(&fixture.listener, Duration::from_millis(100));
}

#[test]
fn action_not_offered_by_the_requested_version_is_refused_before_connecting() {
    let fixture = Fixture::new();
    let mut pickup = fixture
        .endpoint
        .request(OP.into(), Action::HandoffPickup)
        .unwrap();
    pickup.protocol_version = 2;
    let refused = pi::exchange(&fixture.endpoint, &pickup, Duration::from_secs(1));
    assert!(matches!(refused, Err(Error::Invalid)), "{refused:?}");
    let mut handoff = fixture
        .endpoint
        .request(OP.into(), Action::Handoff)
        .unwrap();
    handoff.protocol_version = 3;
    let refused = pi::exchange(&fixture.endpoint, &handoff, Duration::from_secs(1));
    assert!(matches!(refused, Err(Error::Invalid)), "{refused:?}");
    assert_no_client_connects(&fixture.listener, Duration::from_millis(100));
}

#[test]
fn unknown_reply_protocol_returns_unknown_after_write() {
    let fixture = Fixture::new();
    for version in [4, 99] {
        let server = fixture.reply(json!({
            "protocol_version": version,
            "operation_id": OP,
            "state": "rejected",
            "code": "incompatible"
        }));
        let mut request = fixture.endpoint.request(OP.into(), Action::Status).unwrap();
        request.protocol_version = 3;
        let refused = pi::exchange(&fixture.endpoint, &request, Duration::from_secs(1));
        let wire = server.join().unwrap();
        assert_eq!(wire["operation_id"], OP);
        match refused {
            Err(Error::Unknown(detail)) => {
                assert!(detail.contains("protocol"), "{version}: {detail}");
                assert!(detail.contains(&version.to_string()), "{version}: {detail}");
            }
            other => panic!("{version}: expected unknown after write, got {other:?}"),
        }
    }
}

#[test]
fn supported_versions_still_round_trip_after_the_gate() {
    let fixture = Fixture::new();
    for (version, action) in [(2, Action::Handoff), (3, Action::Status)] {
        let server = fixture.reply(json!({
            "protocol_version": version,
            "operation_id": OP,
            "state": "accepted",
            "code": "accepted"
        }));
        let mut request = fixture.endpoint.request(OP.into(), action).unwrap();
        request.protocol_version = version;
        let reply = pi::exchange(&fixture.endpoint, &request, Duration::from_secs(1)).unwrap();
        assert_eq!(reply.protocol_version, version);
        assert_eq!(server.join().unwrap()["protocol_version"], version);
    }
}

#[test]
fn discovering_a_manifest_with_a_mismatched_version_skips_it() {
    let fixture = Fixture::new();
    let manifest = json!({
        "protocol_version":3,
        "session_id":fixture.endpoint.session_id,
        "session_file":fixture.endpoint.session_file,
        "pid":fixture.endpoint.pid,
        "process_starttime":fixture.endpoint.process_starttime,
        "instance_nonce":"a".repeat(64),
        "socket":fixture.endpoint.socket,
        "expected":fixture.endpoint.expected,
        "capabilities":fixture.endpoint.capabilities
    });
    let path = fixture.root.join("ac-test/manifest.json");
    fs::write(&path, manifest.to_string()).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    assert!(pi::discover(&fixture.root).unwrap().is_empty());
}
