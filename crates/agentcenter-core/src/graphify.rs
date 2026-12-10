//! Blast radius of the working-tree diff, resolved from a graphify graph.
//!
//! When `<cwd>/graphify-out/graph.json` exists, a bounded `git diff --name-only`
//! lists the changed files and the graph supplies the communities they live in
//! and the nodes that depend on them. Edges graphify only guessed (`INFERRED`)
//! are reported as leads, never as facts. Every failure (no graph, malformed
//! graph, git error, git timeout) yields `None`.
//!
//! The work is a pure function, [`blast_radius`], plus a [`Worker`] that runs it
//! on its own thread so a UI thread only ever enqueues a path and polls replies.

use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::hash::{Hash, Hasher};
use std::io::{self, Read};
use std::os::unix::fs::MetadataExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use serde::Deserialize;

mod sys {
    unsafe extern "C" {
        pub fn setpgid(pid: i32, pgid: i32) -> i32;
        pub fn kill(pid: i32, sig: i32) -> i32;
    }
}

/// SIGKILL is 9 on every Linux architecture.
const SIGKILL: i32 = 9;

/// Directory graphify writes into, relative to the session cwd.
pub const GRAPH_DIR: &str = "graphify-out";
/// Graph file inside [`GRAPH_DIR`].
pub const GRAPH_FILE: &str = "graph.json";
/// Manifest file inside [`GRAPH_DIR`], rewritten on every graphify build.
pub const MANIFEST_FILE: &str = "manifest.json";

/// Largest `graph.json` that is parsed; a bigger file fails closed.
pub const MAX_GRAPH_BYTES: u64 = 128 * 1024 * 1024;
/// Largest `git diff` output that is read; a bigger one fails closed.
pub const MAX_DIFF_BYTES: usize = 4 * 1024 * 1024;
/// Dependents kept in a result; the rest set [`BlastRadius::truncated`].
pub const MAX_DEPENDENTS: usize = 500;
/// Working directories the cache remembers before it starts over.
const MAX_CACHE_ENTRIES: usize = 64;
/// Interval at which a running git is polled for exit.
const POLL: Duration = Duration::from_millis(5);
/// Longest the reply thread waits for stdout to reach EOF after git is gone.
const READ_GRACE: Duration = Duration::from_secs(1);

/// How graphify came to believe an edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Confidence {
    /// Read from the code; a fact.
    Extracted,
    /// Guessed by graphify (or labelled with anything unknown); a lead.
    Inferred,
}

impl Confidence {
    fn parse(raw: Option<&str>) -> Self {
        match raw {
            Some("EXTRACTED") => Self::Extracted,
            _ => Self::Inferred,
        }
    }
}

/// A graph community that contains at least one changed file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommunityHit {
    /// Community id as graphify numbered it.
    pub id: i64,
    /// Human name graphify gave the community, empty when it has none.
    pub name: String,
    /// Graph nodes of this community that sit in changed files.
    pub changed_nodes: usize,
}

/// A node outside the changed files that depends on a changed node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dependent {
    /// Graph node id.
    pub id: String,
    /// Display label of the node.
    pub label: String,
    /// File the node lives in, relative to the cwd.
    pub file: String,
    /// Relation of the strongest edge that reaches the change.
    pub relation: String,
    /// Strongest confidence among the edges that reach the change.
    pub confidence: Confidence,
    /// Community of the node, when the graph has one.
    pub community: Option<i64>,
}

impl Dependent {
    /// True when only inferred edges tie this node to the change.
    pub fn is_lead(&self) -> bool {
        self.confidence == Confidence::Inferred
    }
}

/// Everything the graph knows about the current diff.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BlastRadius {
    /// Changed paths relative to the cwd, sorted.
    pub changed_files: Vec<String>,
    /// Communities holding changed nodes, by id.
    pub communities: Vec<CommunityHit>,
    /// Dependent nodes, facts before leads, then by label.
    pub dependents: Vec<Dependent>,
    /// True when more than [`MAX_DEPENDENTS`] dependents were found.
    pub truncated: bool,
}

/// Knobs of the git subprocess.
#[derive(Debug, Clone)]
pub struct Options {
    /// Program run as git.
    pub git_program: PathBuf,
    /// Wall-clock limit for the git subprocess; it is killed past it.
    pub git_timeout: Duration,
    /// Uid the working directory must belong to; `None` means the current user.
    pub owner_uid: Option<u32>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            git_program: PathBuf::from("git"),
            git_timeout: Duration::from_secs(2),
            owner_uid: None,
        }
    }
}

struct Entry {
    stamp: SystemTime,
    fingerprint: u64,
    value: Arc<BlastRadius>,
}

/// Results keyed by working directory, graph timestamp and diff fingerprint.
#[derive(Default)]
pub struct Cache {
    entries: Mutex<HashMap<PathBuf, Entry>>,
    hits: AtomicU64,
    parses: AtomicU64,
}

impl Cache {
    /// An empty cache.
    pub fn new() -> Self {
        Self::default()
    }

    /// Lookups answered without parsing the graph.
    pub fn hits(&self) -> u64 {
        self.hits.load(Ordering::Relaxed)
    }

    /// Times the graph was parsed.
    pub fn parses(&self) -> u64 {
        self.parses.load(Ordering::Relaxed)
    }

    fn lookup(&self, cwd: &Path, stamp: SystemTime, fingerprint: u64) -> Option<Arc<BlastRadius>> {
        let entries = self.entries.lock().ok()?;
        let e = entries.get(cwd)?;
        (e.stamp == stamp && e.fingerprint == fingerprint).then(|| Arc::clone(&e.value))
    }

    fn store(&self, cwd: &Path, stamp: SystemTime, fingerprint: u64, value: Arc<BlastRadius>) {
        if let Ok(mut entries) = self.entries.lock() {
            if entries.len() >= MAX_CACHE_ENTRIES && !entries.contains_key(cwd) {
                entries.clear();
            }
            entries.insert(
                cwd.to_path_buf(),
                Entry {
                    stamp,
                    fingerprint,
                    value,
                },
            );
        }
    }
}

/// Blast radius of the diff in `cwd`, or `None` when it cannot be known.
///
/// Blocks for at most `opts.git_timeout` plus the graph parse on a cache miss,
/// so call it from a worker thread; [`Worker`] does.
pub fn blast_radius(cwd: &Path, opts: &Options, cache: &Cache) -> Option<Arc<BlastRadius>> {
    let graph_path = cwd.join(GRAPH_DIR).join(GRAPH_FILE);
    let graph_meta = fs::metadata(&graph_path).ok()?;
    if !graph_meta.is_file() || graph_meta.len() > MAX_GRAPH_BYTES {
        return None;
    }
    let stamp = graph_stamp(cwd, &graph_meta);
    let changed = changed_files(cwd, opts)?;
    let fingerprint = fingerprint(&changed);
    if let Some(hit) = cache.lookup(cwd, stamp, fingerprint) {
        cache.hits.fetch_add(1, Ordering::Relaxed);
        return Some(hit);
    }
    let graph = parse_graph(&graph_path)?;
    cache.parses.fetch_add(1, Ordering::Relaxed);
    let value = Arc::new(resolve(&graph, changed));
    cache.store(cwd, stamp, fingerprint, Arc::clone(&value));
    Some(value)
}

fn graph_stamp(cwd: &Path, graph_meta: &fs::Metadata) -> SystemTime {
    let graph = graph_meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
    let manifest = fs::metadata(cwd.join(GRAPH_DIR).join(MANIFEST_FILE))
        .and_then(|m| m.modified())
        .unwrap_or(SystemTime::UNIX_EPOCH);
    graph.max(manifest)
}

fn fingerprint(changed: &[String]) -> u64 {
    let mut h = DefaultHasher::new();
    for name in changed {
        name.hash(&mut h);
        0u8.hash(&mut h);
    }
    h.finish()
}

fn changed_files(cwd: &Path, opts: &Options) -> Option<Vec<String>> {
    if !owned_by_expected_user(cwd, opts) || !config_is_inert(cwd, opts)? {
        return None;
    }
    let raw = run_git(
        cwd,
        opts,
        &[
            "--no-pager",
            "diff",
            "--name-only",
            "-z",
            "--relative",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            "--ignore-submodules=all",
            "HEAD",
            "--",
        ],
    )?;
    let mut names: Vec<String> = raw
        .split(|b| *b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect();
    names.sort();
    names.dedup();
    Some(names)
}

fn current_uid() -> Option<u32> {
    fs::metadata("/proc/self").ok().map(|m| m.uid())
}

fn owned_by_expected_user(cwd: &Path, opts: &Options) -> bool {
    let Some(expected) = opts.owner_uid.or_else(current_uid) else {
        return false;
    };
    let owned = |p: &Path| fs::symlink_metadata(p).map(|m| m.uid() == expected);
    owned(cwd).unwrap_or(false) && owned(&cwd.join(".git")).unwrap_or(true)
}

/// True when the effective repository config, includes and worktree config
/// resolved, defines nothing git would execute or fetch during a diff.
/// `None` when the config could not be read.
fn config_is_inert(cwd: &Path, opts: &Options) -> Option<bool> {
    let raw = run_git(
        cwd,
        opts,
        &[
            "--no-pager",
            "config",
            "--list",
            "--show-scope",
            "--includes",
            "--null",
        ],
    )?;
    let fields: Vec<&[u8]> = raw.split(|b| *b == 0).collect();
    let inert = fields
        .chunks(2)
        .filter(|pair| pair.len() == 2 && pair[0] != b"command")
        .all(|pair| {
            let text = String::from_utf8_lossy(pair[1]);
            let (key, value) = text.split_once('\n').unwrap_or((text.as_ref(), ""));
            !runs_code(&key.to_ascii_lowercase(), value)
        });
    Some(inert)
}

/// True when a lowercased config key names a command, a hook location, a
/// transport or an include that a diff could act on.
fn runs_code(key: &str, value: &str) -> bool {
    const PREFIXES: [&str; 4] = ["filter.", "include.", "includeif.", "protocol."];
    const EXACT: [&str; 6] = [
        "extensions.worktreeconfig",
        "extensions.partialclone",
        "core.sshcommand",
        "core.pager",
        "diff.external",
        "core.hookspath",
    ];
    let remote = key.starts_with("remote.")
        && [".promisor", ".uploadpack", ".receivepack"]
            .iter()
            .any(|s| key.ends_with(s));
    let diff_driver =
        key.starts_with("diff.") && (key.ends_with(".textconv") || key.ends_with(".command"));
    let fsmonitor = key == "core.fsmonitor"
        && !matches!(
            value.to_ascii_lowercase().as_str(),
            "false" | "0" | "no" | "off"
        );
    PREFIXES.iter().any(|p| key.starts_with(p))
        || EXACT.contains(&key)
        || remote
        || diff_driver
        || fsmonitor
}

fn kill_group(pgid: i32) {
    if pgid > 0 {
        unsafe {
            let _ = sys::kill(-pgid, SIGKILL);
        }
    }
}

fn run_git(cwd: &Path, opts: &Options, args: &[&str]) -> Option<Vec<u8>> {
    let mut command = Command::new(&opts.git_program);
    command
        .args([
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.attributesFile=/dev/null",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "diff.autoRefreshIndex=false",
            "-c",
            "submodule.recurse=false",
        ])
        .args(args)
        .current_dir(cwd)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_CONFIG_PARAMETERS")
        .env_remove("GIT_CONFIG_COUNT")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    unsafe {
        command.pre_exec(|| {
            if sys::setpgid(0, 0) == 0 {
                Ok(())
            } else {
                Err(io::Error::last_os_error())
            }
        });
    }
    let mut child = command.spawn().ok()?;
    let pgid = child.id() as i32;
    let mut stdout = child.stdout.take()?;
    let (tx, rx) = mpsc::channel();
    let _ = thread::spawn(move || {
        let mut buf = Vec::with_capacity(64 * 1024);
        let read = stdout
            .by_ref()
            .take(MAX_DIFF_BYTES as u64 + 1)
            .read_to_end(&mut buf);
        let _ = tx.send(read.ok().map(|_| buf));
    });
    let deadline = Instant::now() + opts.git_timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => thread::sleep(POLL),
            _ => {
                kill_group(pgid);
                let _ = child.wait();
                let _ = rx.recv_timeout(READ_GRACE);
                return None;
            }
        }
    };
    let Some(Some(buf)) = rx.recv_timeout(READ_GRACE).ok() else {
        kill_group(pgid);
        return None;
    };
    (status.success() && buf.len() <= MAX_DIFF_BYTES).then_some(buf)
}

#[derive(Deserialize)]
struct RawGraph {
    nodes: Vec<RawNode>,
    #[serde(default)]
    links: Vec<RawLink>,
}

#[derive(Deserialize)]
struct RawNode {
    id: String,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    source_file: Option<String>,
    #[serde(default)]
    community: Option<i64>,
    #[serde(default)]
    community_name: Option<String>,
}

#[derive(Deserialize)]
struct RawLink {
    source: String,
    target: String,
    #[serde(default)]
    relation: Option<String>,
    #[serde(default)]
    confidence: Option<String>,
}

fn parse_graph(path: &Path) -> Option<RawGraph> {
    let mut bytes = Vec::with_capacity(1024 * 1024);
    fs::File::open(path)
        .ok()?
        .take(MAX_GRAPH_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_GRAPH_BYTES {
        return None;
    }
    serde_json::from_slice(&bytes).ok()
}

fn resolve(graph: &RawGraph, changed: Vec<String>) -> BlastRadius {
    let changed_set: HashSet<&str> = changed.iter().map(String::as_str).collect();
    let by_id: HashMap<&str, &RawNode> = graph.nodes.iter().map(|n| (n.id.as_str(), n)).collect();
    let in_change = |n: &RawNode| {
        n.source_file
            .as_deref()
            .is_some_and(|f| changed_set.contains(f))
    };

    let mut communities: HashMap<i64, CommunityHit> = HashMap::new();
    for n in graph.nodes.iter().filter(|n| in_change(n)) {
        if let Some(id) = n.community {
            let hit = communities.entry(id).or_insert_with(|| CommunityHit {
                id,
                name: n.community_name.clone().unwrap_or_default(),
                changed_nodes: 0,
            });
            hit.changed_nodes += 1;
        }
    }

    let mut dependents: HashMap<&str, Dependent> = HashMap::new();
    for link in &graph.links {
        let (Some(src), Some(dst)) = (
            by_id.get(link.source.as_str()),
            by_id.get(link.target.as_str()),
        ) else {
            continue;
        };
        if !in_change(dst) || in_change(src) {
            continue;
        }
        let confidence = Confidence::parse(link.confidence.as_deref());
        let candidate = Dependent {
            id: src.id.clone(),
            label: src.label.clone().unwrap_or_else(|| src.id.clone()),
            file: src.source_file.clone().unwrap_or_default(),
            relation: link.relation.clone().unwrap_or_default(),
            confidence,
            community: src.community,
        };
        dependents
            .entry(src.id.as_str())
            .and_modify(|cur| {
                if confidence < cur.confidence {
                    *cur = candidate.clone();
                }
            })
            .or_insert(candidate);
    }

    let mut dependents: Vec<Dependent> = dependents.into_values().collect();
    dependents
        .sort_by(|a, b| (a.confidence, &a.label, &a.id).cmp(&(b.confidence, &b.label, &b.id)));
    let truncated = dependents.len() > MAX_DEPENDENTS;
    dependents.truncate(MAX_DEPENDENTS);

    let mut communities: Vec<CommunityHit> = communities.into_values().collect();
    communities.sort_by_key(|c| c.id);

    BlastRadius {
        changed_files: changed,
        communities,
        dependents,
        truncated,
    }
}

/// One answered request.
#[derive(Debug, Clone)]
pub struct Reply {
    /// The directory the request named.
    pub cwd: PathBuf,
    /// The blast radius, or `None` when it could not be known.
    pub result: Option<Arc<BlastRadius>>,
}

/// A thread that answers blast-radius requests so callers never wait on git.
///
/// Requests queued while one is running are coalesced per directory. Dropping
/// the worker detaches the thread; it exits once its current request is done.
pub struct Worker {
    requests: Option<Sender<PathBuf>>,
    replies: Receiver<Reply>,
    cache: Arc<Cache>,
}

impl Worker {
    /// Starts the worker thread.
    pub fn spawn(opts: Options) -> Self {
        let (req_tx, req_rx) = mpsc::channel::<PathBuf>();
        let (rep_tx, rep_rx) = mpsc::channel::<Reply>();
        let cache = Arc::new(Cache::new());
        let thread_cache = Arc::clone(&cache);
        thread::Builder::new()
            .name("graphify-worker".into())
            .spawn(move || {
                while let Ok(first) = req_rx.recv() {
                    let mut batch = vec![first];
                    while let Ok(next) = req_rx.try_recv() {
                        if !batch.contains(&next) {
                            batch.push(next);
                        }
                    }
                    for cwd in batch {
                        let result = blast_radius(&cwd, &opts, &thread_cache);
                        if rep_tx.send(Reply { cwd, result }).is_err() {
                            return;
                        }
                    }
                }
            })
            .ok();
        Self {
            requests: Some(req_tx),
            replies: rep_rx,
            cache,
        }
    }

    /// Queues a request and returns at once.
    pub fn request(&self, cwd: PathBuf) {
        if let Some(tx) = &self.requests {
            let _ = tx.send(cwd);
        }
    }

    /// The next finished reply, if any, without waiting.
    pub fn try_recv(&self) -> Option<Reply> {
        self.replies.try_recv().ok()
    }

    /// The next finished reply, waiting at most `timeout`.
    pub fn recv_timeout(&self, timeout: Duration) -> Option<Reply> {
        self.replies.recv_timeout(timeout).ok()
    }

    /// The cache the worker thread fills.
    pub fn cache(&self) -> &Cache {
        &self.cache
    }
}

#[cfg(test)]
mod tests {
    use super::{MAX_GRAPH_BYTES, parse_graph};
    use crate::fixture::TempDir;
    use std::fs;

    /// A sparse file of `len` bytes; reading it yields zeros without writing them.
    fn sparse(path: &std::path::Path, len: u64) {
        fs::File::create(path).unwrap().set_len(len).unwrap();
    }

    #[test]
    fn parse_graph_rejects_a_file_over_the_byte_cap() {
        let dir = TempDir::new("ac-graphify-cap").unwrap();
        let path = dir.path().join("graph.json");
        sparse(&path, MAX_GRAPH_BYTES + 1);
        assert!(parse_graph(&path).is_none());
    }

    #[test]
    fn parse_graph_accepts_a_small_valid_file() {
        let dir = TempDir::new("ac-graphify-small").unwrap();
        let path = dir.path().join("graph.json");
        fs::write(&path, r#"{"nodes": [], "links": []}"#).unwrap();
        assert!(parse_graph(&path).is_some());
    }
}
