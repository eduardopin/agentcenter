//! Cross-runtime test of Pi `kind:"path"` identity from Node (`extensions/pi-control/transport.mjs`)
//! to Rust (`agentcenter_core::control::pi::discover` and `herdr::Endpoint::check_agent`).
use agentcenter_core::control::{herdr, pi};
use serde_json::{Value, json};
use std::{
    ffi::OsStr,
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, PermissionsExt},
        net::UnixListener,
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
    time::Duration,
};

const TIMEOUT: Duration = Duration::from_secs(2);
static SEQ: AtomicU64 = AtomicU64::new(0);

struct TempPrivate {
    root: PathBuf,
    runtime: PathBuf,
}

impl TempPrivate {
    fn new() -> Self {
        let base = ["HOME", "XDG_RUNTIME_DIR"]
            .iter()
            .filter_map(|key| std::env::var_os(key).map(PathBuf::from))
            .find(|base| {
                base.is_absolute()
                    && base.ancestors().all(|p| {
                        fs::symlink_metadata(p).is_ok_and(|m| {
                            m.is_dir()
                                && (m.uid() == uid() || m.uid() == 0)
                                && m.mode() & 0o022 == 0
                        })
                    })
            })
            .expect("HOME or XDG_RUNTIME_DIR must have no group/world-writable ancestor");
        let root = base.join(format!(
            ".ac-pi-id-cross-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
        let runtime = root.join("run");
        fs::create_dir(&runtime).unwrap();
        fs::set_permissions(&runtime, fs::Permissions::from_mode(0o700)).unwrap();
        Self { root, runtime }
    }
}

impl Drop for TempPrivate {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn uid() -> u32 {
    fs::metadata("/proc/self").unwrap().uid()
}

fn self_starttime() -> u64 {
    let text = fs::read_to_string("/proc/self/stat").unwrap();
    agentcenter_core::procfs::stat::parse_stat(&text)
        .unwrap()
        .starttime
}

fn transport_url() -> String {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let path = manifest_dir
        .join("../../extensions/pi-control/transport.mjs")
        .canonicalize()
        .expect("extensions/pi-control/transport.mjs must exist");
    format!("file://{}", path.display())
}

fn start_fake_herdr(
    socket_path: &Path,
    pid: u32,
    reported_session: Value,
    stop: Arc<AtomicBool>,
) -> thread::JoinHandle<()> {
    let listener = UnixListener::bind(socket_path).unwrap();
    fs::set_permissions(socket_path, fs::Permissions::from_mode(0o600)).unwrap();
    listener.set_nonblocking(true).unwrap();
    thread::spawn(move || {
        while !stop.load(Ordering::Relaxed) {
            let Ok((mut stream, _)) = listener.accept() else {
                thread::sleep(Duration::from_millis(2));
                continue;
            };
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_millis(500)))
                .unwrap();
            let mut line = String::new();
            if BufReader::new(&mut stream).read_line(&mut line).is_err() || line.is_empty() {
                continue;
            }
            let req: Value = serde_json::from_str(&line).unwrap();
            let info = json!({
                "agent": "pi",
                "pane_id": "w1:p1",
                "workspace_id": "w1",
                "tab_id": "w1:t1",
                "terminal_id": "t",
                "focused": false,
                "revision": 1,
                "agent_status": "idle",
                "agent_session": reported_session,
            });
            let result = match req["method"].as_str().unwrap() {
                "agent.list" => json!({"type":"agent_list","agents":[info]}),
                "pane.process_info" => json!({"type":"pane_process_info","process_info":{
                    "pane_id":"w1:p1","foreground_processes":[{"pid":pid,"name":"pi"}]
                }}),
                "agent.get" => json!({"type":"agent_info","agent":info}),
                other => panic!("unexpected herdr method {other}"),
            };
            let reply = json!({"id": req["id"], "result": result});
            let _ = writeln!(stream, "{reply}");
        }
    })
}

/// Spawns Node running `extensions/pi-control/transport.mjs::listenPrivate`,
/// lets it publish `manifest.json` with its real PID and `/proc/self/stat`
/// starttime, runs `check` against the live runtime directory, and shuts Node
/// down cleanly.
fn with_node_published_identity(
    runtime: &Path,
    node_session_expr: &str,
    check: impl FnOnce(u32, u64, &[u8], &str),
) {
    let script = format!(
        r#"
import {{ readFileSync }} from 'node:fs';
import {{ readdirSync }} from 'node:fs';
import {{ join }} from 'node:path';
import {{ listenPrivate }} from {url};

const runtime = process.env.AC_RUNTIME;
const sessionFile = {expr};
const stat = readFileSync('/proc/self/stat', 'utf8');
const starttime = stat.slice(stat.lastIndexOf(')') + 2).split(' ')[19];
const identity = {{
  session_id: 'pi-cross-session',
  session_file: sessionFile,
  pid: process.pid,
  process_starttime: starttime,
  expected: {{
    managerId: 'manager-cross',
    revision: '1',
    sessionId: 'pi-cross-session',
    sessionFile,
    leafId: 'leaf-1',
  }},
}};
const ep = await listenPrivate(runtime, identity);
process.stdout.write(JSON.stringify({{
  pid: process.pid,
  starttime,
  session_file_hex: Buffer.from(sessionFile, 'utf8').toString('hex'),
  agent_session: JSON.stringify({{ kind: 'path', value: sessionFile }}),
}}) + '\n');
await new Promise(resolve => {{
  process.stdin.resume();
  process.stdin.once('end', resolve);
  process.stdin.once('data', resolve);
}});
await ep.close();
"#,
        url = serde_json::to_string(&transport_url()).unwrap(),
        expr = node_session_expr,
    );

    let mut child = Command::new("node")
        .arg("--input-type=module")
        .arg("-e")
        .arg(&script)
        .env("AC_RUNTIME", runtime)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("node must be available on PATH");

    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut ready = String::new();
    stdout.read_line(&mut ready).unwrap();
    assert!(!ready.is_empty(), "node publisher exited before ready");
    let info: Value = serde_json::from_str(&ready).unwrap();
    let pid = info["pid"].as_u64().unwrap() as u32;
    let starttime: u64 = info["starttime"].as_str().unwrap().parse().unwrap();
    let expected_bytes = decode_hex(info["session_file_hex"].as_str().unwrap());

    let agent_session = info["agent_session"].as_str().unwrap().to_owned();

    check(pid, starttime, &expected_bytes, &agent_session);

    drop(child.stdin.take());
    let status = child.wait().unwrap();
    assert!(status.success(), "node publisher failed with {status}");
}

fn decode_hex(hex: &str) -> Vec<u8> {
    assert_eq!(hex.len() % 2, 0);
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect()
}

fn assert_node_to_rust_identity_roundtrip(
    node_session_expr: &str,
    extra_mismatch: Option<(&Path, &str)>,
    expect_lossy: bool,
) {
    let tmp = TempPrivate::new();
    with_node_published_identity(
        &tmp.runtime,
        node_session_expr,
        |pid, starttime, expected, node_agent_session| {
            if expect_lossy {
                assert!(
                    expected.windows(3).any(|w| w == [0xEF, 0xBF, 0xBD]),
                    "published bytes must carry U+FFFD where the OS name had invalid bytes"
                );
                assert!(
                    !expected.contains(&0xff) && !expected.contains(&0xfe),
                    "published bytes must not carry the raw invalid bytes"
                );
            }
            let discovered = pi::discover(&tmp.runtime).unwrap();
            assert_eq!(discovered.len(), 1, "expected exactly one Pi endpoint");
            let endpoint = &discovered[0];
            assert_eq!(endpoint.pid, pid);
            assert_eq!(endpoint.session_file.as_bytes(), expected);

            let status_req = endpoint
                .request(
                    "11111111-2222-4333-8444-555555555555".into(),
                    pi::Action::Status,
                )
                .unwrap();
            let reply = pi::exchange(endpoint, &status_req, TIMEOUT).unwrap();
            assert_eq!(
                reply.code, "unknown_operation",
                "Node transport must accept Rust's echoed session_file without stale_instance"
            );

            let herdr_sock = tmp.root.join("herdr-ok.sock");
            let stop = Arc::new(AtomicBool::new(false));
            let mut reported: Value = serde_json::from_str(node_agent_session).unwrap();
            reported["source"] = json!("hook");
            reported["agent"] = json!("pi");
            let server = start_fake_herdr(&herdr_sock, pid, reported, Arc::clone(&stop));
            let herdr_ep = herdr::Endpoint {
                socket: herdr_sock,
                server_pid: std::process::id(),
                server_starttime: self_starttime(),
            };
            let target = herdr::Target {
                pid,
                starttime,
                adapter: "pi".into(),
                workspace_id: "w1".into(),
                tab_id: "w1:t1".into(),
                pane_id: "w1:p1".into(),
            };
            herdr_ep
                .check_agent(
                    &target,
                    herdr::AgentSession::Path(Path::new(&endpoint.session_file)),
                    TIMEOUT,
                )
                .expect("matching kind=path identity must pass check_agent");
            assert_eq!(
                herdr_ep.check_agent(
                    &target,
                    herdr::AgentSession::Id(&endpoint.session_file),
                    TIMEOUT,
                ),
                Err(herdr::Error::Session),
                "kind=id must never match a kind=path report"
            );
            assert_eq!(
                herdr_ep.check_agent(
                    &target,
                    herdr::AgentSession::Path(Path::new("/different/session.jsonl")),
                    TIMEOUT,
                ),
                Err(herdr::Error::Session),
                "different path must fail closed with Session"
            );
            if let Some((mismatch, message)) = extra_mismatch {
                assert_eq!(
                    herdr_ep.check_agent(&target, herdr::AgentSession::Path(mismatch), TIMEOUT),
                    Err(herdr::Error::Session),
                    "{message}"
                );
            }
            stop.store(true, Ordering::Relaxed);
            server.join().unwrap();
        },
    );
}

#[test]
fn node_to_rust_pi_identity_kind_path_matches_for_ascii_spaces_unicode_and_unnormalized_paths() {
    assert_node_to_rust_identity_roundtrip("'/private/pi/session-ascii.jsonl'", None, false);
    assert_node_to_rust_identity_roundtrip(
        "'/private/my workspace/session 01 with spaces.jsonl'",
        None,
        false,
    );
    assert_node_to_rust_identity_roundtrip(
        "'/private/sessão-日本語/π-session.jsonl'",
        None,
        false,
    );
    assert_node_to_rust_identity_roundtrip(
        "'/private/pi/../pi/session.jsonl'",
        Some((
            Path::new("/private/pi/session.jsonl"),
            "the normalized form must not match the unnormalized reported path",
        )),
        false,
    );
}

#[test]
fn node_to_rust_pi_identity_kind_path_handles_non_utf8_os_path_and_rejects_invalid_json_bytes() {
    let tmp = TempPrivate::new();
    let dir = tmp.root.join("nonutf8-dir");
    fs::create_dir(&dir).unwrap();
    let raw_name = OsStr::from_bytes(b"session-\xff-\xfe.jsonl");
    let raw_file = dir.join(raw_name);
    fs::write(&raw_file, b"{}\n").unwrap();

    let expr = format!(
        "join({dir}, readdirSync({dir})[0])",
        dir = serde_json::to_string(dir.to_str().unwrap()).unwrap()
    );
    assert_node_to_rust_identity_roundtrip(
        &expr,
        Some((
            &raw_file,
            "raw non-UTF-8 OS path bytes must fail closed against lossy UTF-8 JSON value",
        )),
        true,
    );

    let entry = "ac-raw-nonutf8";
    let bad_dir = tmp.runtime.join(entry);
    fs::create_dir(&bad_dir).unwrap();
    fs::set_permissions(&bad_dir, fs::Permissions::from_mode(0o700)).unwrap();
    let manifest_path = bad_dir.join("manifest.json");
    let socket = bad_dir.join("s");
    let write_manifest = |marker: u8| {
        let mut raw = Vec::new();
        raw.extend_from_slice(b"{\"protocol_version\":2,\"session_id\":\"s\",\"session_file\":\"/bad/");
        raw.push(marker);
        raw.extend_from_slice(
            format!(
                ".jsonl\",\"pid\":{},\"process_starttime\":\"{}\",\"instance_nonce\":\"{}\",\"socket\":{},",
                std::process::id(),
                self_starttime(),
                "a".repeat(64),
                serde_json::to_string(socket.to_str().unwrap()).unwrap(),
            )
            .as_bytes(),
        );
        raw.extend_from_slice(b"\"capabilities\":{\"handoff\":{\"enabled\":false,\"disabled_reason\":\"x\"},\"compact\":{\"enabled\":false,\"disabled_reason\":\"x\"}}}");
        let _ = fs::remove_file(&manifest_path);
        fs::write(&manifest_path, raw).unwrap();
        fs::set_permissions(&manifest_path, fs::Permissions::from_mode(0o600)).unwrap();
    };

    write_manifest(b'x');
    let control = pi::discover(&tmp.runtime).unwrap();
    assert_eq!(
        control.len(),
        1,
        "the same manifest with a valid byte must be discovered"
    );

    write_manifest(0xff);
    let discovered = pi::discover(&tmp.runtime).unwrap();
    assert!(
        discovered.is_empty(),
        "raw non-UTF-8 bytes in manifest.json must be rejected cleanly"
    );
}
