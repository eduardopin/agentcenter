//! Blast radius from a graphify graph: fail-closed behaviour, edge confidence,
//! cache keys and the off-thread worker, against fixture graphs and temp repos.

use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant, SystemTime};

use agentcenter_core::fixture::TempDir;
use agentcenter_core::graphify::{
    BlastRadius, Cache, Confidence, MAX_GRAPH_BYTES, Options, Worker, blast_radius,
};

const GRAPH: &str = r#"{
  "directed": false,
  "multigraph": false,
  "graph": {"schema_version": 1},
  "nodes": [
    {"id": "a_fn", "label": "a_fn", "source_file": "src/a.rs", "community": 1, "community_name": "core"},
    {"id": "a_helper", "label": "a_helper", "source_file": "src/a.rs", "community": 1, "community_name": "core"},
    {"id": "b_fn", "label": "b_fn", "source_file": "src/b.rs", "community": 1, "community_name": "core"},
    {"id": "c_fn", "label": "c_fn", "source_file": "src/c.rs", "community": 2, "community_name": "ui"},
    {"id": "d_fn", "label": "d_fn", "source_file": "src/d.rs", "community": 3, "community_name": "misc"},
    {"id": "sp_fn", "label": "sp_fn", "source_file": "src/with space.rs", "community": 4, "community_name": "spaced"}
  ],
  "links": [
    {"source": "b_fn", "target": "a_fn", "relation": "calls", "confidence": "EXTRACTED"},
    {"source": "c_fn", "target": "a_helper", "relation": "semantically_similar_to", "confidence": "INFERRED"},
    {"source": "a_fn", "target": "a_helper", "relation": "calls", "confidence": "EXTRACTED"},
    {"source": "d_fn", "target": "b_fn", "relation": "calls", "confidence": "EXTRACTED"},
    {"source": "c_fn", "target": "a_fn", "relation": "calls", "confidence": "INFERRED"},
    {"source": "b_fn", "target": "a_fn", "relation": "references", "confidence": "INFERRED"},
    {"source": "d_fn", "target": "sp_fn", "relation": "calls", "confidence": "EXTRACTED"}
  ],
  "hyperedges": []
}"#;

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
}

fn repo_with_graph() -> TempDir {
    let dir = TempDir::new("ac-graphify").unwrap();
    let p = dir.path();
    git(p, &["init", "-q", "-b", "main"]);
    fs::create_dir_all(p.join("src")).unwrap();
    for f in ["a.rs", "b.rs", "c.rs", "d.rs", "with space.rs"] {
        fs::write(p.join("src").join(f), "fn main() {}\n").unwrap();
    }
    git(p, &["add", "src"]);
    git(p, &["commit", "-q", "-m", "init"]);
    fs::create_dir_all(p.join("graphify-out")).unwrap();
    fs::write(p.join("graphify-out/graph.json"), GRAPH).unwrap();
    fs::write(p.join("graphify-out/manifest.json"), "{}").unwrap();
    dir
}

fn touch(dir: &Path, rel: &str) {
    fs::write(dir.join(rel), "fn main() { /* edited */ }\n").unwrap();
}

fn set_mtime(path: &Path, when: SystemTime) {
    fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(when)
        .unwrap();
}

fn script(dir: &Path, body: &str) -> PathBuf {
    let bin = dir.join("bin");
    fs::create_dir_all(&bin).unwrap();
    let name = format!(
        "fake-{:x}",
        body.bytes()
            .fold(7u64, |h, b| h.wrapping_mul(31) ^ b as u64)
    );
    let path = bin.join(name);
    if !path.exists() {
        let tmp = bin.join(format!(
            "{}.tmp",
            path.file_name().unwrap().to_string_lossy()
        ));
        fs::write(&tmp, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755)).unwrap();
        fs::rename(&tmp, &path).unwrap();
    }
    path
}

fn opts_with(program: &Path, timeout: Duration) -> Options {
    Options {
        git_program: program.to_path_buf(),
        git_timeout: timeout,
        ..Options::default()
    }
}

fn names<T, F: Fn(&T) -> &str>(items: &[T], f: F) -> Vec<String> {
    let mut v: Vec<String> = items.iter().map(|i| f(i).to_string()).collect();
    v.sort();
    v
}

#[test]
fn missing_graph_returns_none_without_running_git() {
    let dir = TempDir::new("ac-graphify-none").unwrap();
    let marker = dir.path().join("ran");
    let spy = script(dir.path(), &format!("touch {}; exit 0", marker.display()));
    let cache = Cache::new();
    let got = blast_radius(dir.path(), &opts_with(&spy, Duration::from_secs(2)), &cache);
    assert!(got.is_none());
    assert!(
        !marker.exists(),
        "git must not run when graph.json is absent"
    );
}

#[test]
fn malformed_graph_returns_none() {
    let dir = repo_with_graph();
    touch(dir.path(), "src/a.rs");
    fs::write(dir.path().join("graphify-out/graph.json"), "{ not json").unwrap();
    let cache = Cache::new();
    assert!(blast_radius(dir.path(), &Options::default(), &cache).is_none());
}

#[test]
fn oversized_graph_is_refused_before_the_diff_runs() {
    let dir = TempDir::new("ac-graphify-oversize").unwrap();
    fs::create_dir_all(dir.path().join("graphify-out")).unwrap();
    fs::File::create(dir.path().join("graphify-out/graph.json"))
        .unwrap()
        .set_len(MAX_GRAPH_BYTES + 1)
        .unwrap();
    let marker = dir.path().join("ran");
    let spy = script(dir.path(), &format!("touch {}; exit 0", marker.display()));
    let got = blast_radius(
        dir.path(),
        &opts_with(&spy, Duration::from_secs(2)),
        &Cache::new(),
    );
    assert!(got.is_none());
    assert!(!marker.exists(), "git ran for an oversized graph");
}

#[test]
fn graph_without_nodes_array_returns_none() {
    let dir = repo_with_graph();
    touch(dir.path(), "src/a.rs");
    fs::write(
        dir.path().join("graphify-out/graph.json"),
        r#"{"links": []}"#,
    )
    .unwrap();
    let cache = Cache::new();
    assert!(blast_radius(dir.path(), &Options::default(), &cache).is_none());
}

#[test]
fn clean_tree_yields_empty_radius() {
    let dir = repo_with_graph();
    let cache = Cache::new();
    let got = blast_radius(dir.path(), &Options::default(), &cache).unwrap();
    assert!(got.changed_files.is_empty());
    assert!(got.communities.is_empty());
    assert!(got.dependents.is_empty());
}

#[test]
fn communities_come_from_the_changed_files() {
    let dir = repo_with_graph();
    touch(dir.path(), "src/a.rs");
    let cache = Cache::new();
    let got = blast_radius(dir.path(), &Options::default(), &cache).unwrap();
    assert_eq!(got.changed_files, vec!["src/a.rs".to_string()]);
    assert_eq!(got.communities.len(), 1);
    assert_eq!(got.communities[0].id, 1);
    assert_eq!(got.communities[0].name, "core");
    assert_eq!(got.communities[0].changed_nodes, 2);
}

#[test]
fn extracted_edges_are_facts_and_inferred_edges_are_leads() {
    let dir = repo_with_graph();
    touch(dir.path(), "src/a.rs");
    let cache = Cache::new();
    let got = blast_radius(dir.path(), &Options::default(), &cache).unwrap();
    assert_eq!(names(&got.dependents, |d| &d.label), ["b_fn", "c_fn"]);
    let b = got.dependents.iter().find(|d| d.label == "b_fn").unwrap();
    let c = got.dependents.iter().find(|d| d.label == "c_fn").unwrap();
    assert_eq!(b.confidence, Confidence::Extracted);
    assert!(!b.is_lead());
    assert_eq!(c.confidence, Confidence::Inferred);
    assert!(c.is_lead());
    assert_eq!(b.file, "src/b.rs");
    assert_eq!(c.community, Some(2));
}

#[test]
fn one_extracted_edge_outranks_inferred_edges_to_the_same_dependent() {
    let dir = repo_with_graph();
    touch(dir.path(), "src/a.rs");
    let cache = Cache::new();
    let got = blast_radius(dir.path(), &Options::default(), &cache).unwrap();
    let b: Vec<_> = got
        .dependents
        .iter()
        .filter(|d| d.label == "b_fn")
        .collect();
    assert_eq!(b.len(), 1, "one entry per dependent node");
    assert_eq!(b[0].confidence, Confidence::Extracted);
}

#[test]
fn dependents_exclude_nodes_inside_the_changed_files() {
    let dir = repo_with_graph();
    touch(dir.path(), "src/a.rs");
    let cache = Cache::new();
    let got = blast_radius(dir.path(), &Options::default(), &cache).unwrap();
    assert!(got.dependents.iter().all(|d| d.file != "src/a.rs"));
    assert!(got.dependents.iter().all(|d| d.label != "d_fn"));
}

#[test]
fn dependents_follow_edges_into_the_changed_file() {
    let dir = repo_with_graph();
    touch(dir.path(), "src/b.rs");
    let cache = Cache::new();
    let got = blast_radius(dir.path(), &Options::default(), &cache).unwrap();
    assert_eq!(names(&got.dependents, |d| &d.label), ["d_fn"]);
    assert_eq!(got.dependents[0].confidence, Confidence::Extracted);
}

#[test]
fn file_names_with_spaces_resolve() {
    let dir = repo_with_graph();
    touch(dir.path(), "src/with space.rs");
    let cache = Cache::new();
    let got = blast_radius(dir.path(), &Options::default(), &cache).unwrap();
    assert_eq!(got.changed_files, vec!["src/with space.rs".to_string()]);
    assert_eq!(got.communities[0].name, "spaced");
    assert_eq!(names(&got.dependents, |d| &d.label), ["d_fn"]);
}

#[test]
fn second_call_with_unchanged_inputs_is_a_cache_hit() {
    let dir = repo_with_graph();
    touch(dir.path(), "src/a.rs");
    let cache = Cache::new();
    let opts = Options::default();
    let first = blast_radius(dir.path(), &opts, &cache).unwrap();
    let second = blast_radius(dir.path(), &opts, &cache).unwrap();
    assert_eq!(cache.parses(), 1);
    assert_eq!(cache.hits(), 1);
    assert_eq!(first, second);
}

#[test]
fn manifest_mtime_change_invalidates_the_cache() {
    let dir = repo_with_graph();
    touch(dir.path(), "src/a.rs");
    let cache = Cache::new();
    let opts = Options::default();
    blast_radius(dir.path(), &opts, &cache).unwrap();
    set_mtime(
        &dir.path().join("graphify-out/manifest.json"),
        SystemTime::now() + Duration::from_secs(120),
    );
    blast_radius(dir.path(), &opts, &cache).unwrap();
    assert_eq!(cache.parses(), 2);
    assert_eq!(cache.hits(), 0);
}

#[test]
fn diff_change_invalidates_the_cache_and_changes_the_result() {
    let dir = repo_with_graph();
    touch(dir.path(), "src/a.rs");
    let cache = Cache::new();
    let opts = Options::default();
    let first = blast_radius(dir.path(), &opts, &cache).unwrap();
    touch(dir.path(), "src/c.rs");
    let second = blast_radius(dir.path(), &opts, &cache).unwrap();
    assert_eq!(cache.parses(), 2);
    assert_ne!(first.changed_files, second.changed_files);
    assert_eq!(second.changed_files.len(), 2);
}

#[test]
fn caches_are_keyed_per_working_directory() {
    let one = repo_with_graph();
    let two = repo_with_graph();
    touch(one.path(), "src/a.rs");
    touch(two.path(), "src/a.rs");
    let cache = Cache::new();
    let opts = Options::default();
    blast_radius(one.path(), &opts, &cache).unwrap();
    blast_radius(two.path(), &opts, &cache).unwrap();
    assert_eq!(cache.parses(), 2);
    assert_eq!(cache.hits(), 0);
}

#[test]
fn manifest_absent_falls_back_to_graph_mtime() {
    let dir = repo_with_graph();
    fs::remove_file(dir.path().join("graphify-out/manifest.json")).unwrap();
    touch(dir.path(), "src/a.rs");
    let cache = Cache::new();
    let opts = Options::default();
    assert!(blast_radius(dir.path(), &opts, &cache).is_some());
    assert!(blast_radius(dir.path(), &opts, &cache).is_some());
    assert_eq!(cache.hits(), 1);
}

#[test]
fn subprocess_timeout_fails_closed_and_kills_the_child() {
    let dir = repo_with_graph();
    touch(dir.path(), "src/a.rs");
    let cache = Cache::new();
    let started = Instant::now();
    let sleeper = script(dir.path(), "exec sleep 30");
    let got = blast_radius(
        dir.path(),
        &opts_with(&sleeper, Duration::from_millis(300)),
        &cache,
    );
    assert!(got.is_none());
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "took {:?}",
        started.elapsed()
    );
}

#[test]
fn timeout_kills_a_descendant_that_holds_stdout_open() {
    let dir = repo_with_graph();
    let scratch = TempDir::new("ac-graphify-descendant").unwrap();
    let pidfile = scratch.path().join("descendant.pid");
    let git = script(
        scratch.path(),
        &format!(
            "sh -c 'echo $$ > \"{}\"; exec sleep 30' &\nwhile [ ! -s \"{0}\" ]; do sleep 0.01; done\nexec sleep 30",
            pidfile.display()
        ),
    );
    let started = Instant::now();
    let got = blast_radius(
        dir.path(),
        &opts_with(&git, Duration::from_millis(300)),
        &Cache::new(),
    );
    assert!(got.is_none());
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "took {:?}",
        started.elapsed()
    );
    let pid = fs::read_to_string(&pidfile).expect("descendant wrote its pid");
    let pid = pid.trim();
    let running = || {
        fs::read_to_string(format!("/proc/{pid}/stat"))
            .unwrap_or_default()
            .rsplit_once(')')
            .and_then(|(_, rest)| rest.split_whitespace().next())
            .is_some_and(|state| !matches!(state, "Z" | "X"))
    };
    // SIGKILL is asynchronous and only the group leader is waited for, so the
    // descendant may take a moment to leave. Its own sleep lasts 30 s.
    let deadline = Instant::now() + Duration::from_secs(5);
    while running() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!running(), "descendant {pid} survived the timeout");
}

#[test]
fn subprocess_failure_fails_closed() {
    let dir = repo_with_graph();
    touch(dir.path(), "src/a.rs");
    let cache = Cache::new();
    let failing = script(dir.path(), "echo boom >&2; exit 3");
    let got = blast_radius(
        dir.path(),
        &opts_with(&failing, Duration::from_secs(2)),
        &cache,
    );
    assert!(got.is_none());
}

#[test]
fn missing_git_binary_fails_closed() {
    let dir = repo_with_graph();
    touch(dir.path(), "src/a.rs");
    let cache = Cache::new();
    let got = blast_radius(
        dir.path(),
        &opts_with(Path::new("/nonexistent/git-binary"), Duration::from_secs(2)),
        &cache,
    );
    assert!(got.is_none());
}

#[test]
fn directory_that_is_not_a_repository_fails_closed() {
    let dir = TempDir::new("ac-graphify-norepo").unwrap();
    fs::create_dir_all(dir.path().join("graphify-out")).unwrap();
    fs::write(dir.path().join("graphify-out/graph.json"), GRAPH).unwrap();
    let cache = Cache::new();
    let opts = Options {
        git_program: PathBuf::from("git"),
        git_timeout: Duration::from_secs(5),
        ..Options::default()
    };
    assert!(blast_radius(dir.path(), &opts, &cache).is_none());
}

#[test]
fn failures_are_not_cached() {
    let dir = repo_with_graph();
    touch(dir.path(), "src/a.rs");
    let cache = Cache::new();
    assert!(
        blast_radius(
            dir.path(),
            &opts_with(
                &script(dir.path(), "echo boom >&2; exit 3"),
                Duration::from_secs(2)
            ),
            &cache
        )
        .is_none()
    );
    assert!(blast_radius(dir.path(), &Options::default(), &cache).is_some());
}

#[test]
fn worker_request_never_blocks_the_caller() {
    let dir = repo_with_graph();
    touch(dir.path(), "src/a.rs");
    let worker = Worker::spawn(opts_with(
        &script(dir.path(), "exec sleep 30"),
        Duration::from_millis(600),
    ));
    let started = Instant::now();
    worker.request(dir.path().to_path_buf());
    assert!(
        started.elapsed() < Duration::from_millis(100),
        "request blocked for {:?}",
        started.elapsed()
    );
    let reply = worker.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(reply.cwd, dir.path());
    assert!(reply.result.is_none());
}

#[test]
fn worker_replies_with_the_blast_radius() {
    let dir = repo_with_graph();
    touch(dir.path(), "src/a.rs");
    let worker = Worker::spawn(Options::default());
    worker.request(dir.path().to_path_buf());
    let reply = worker.recv_timeout(Duration::from_secs(10)).unwrap();
    let got: &BlastRadius = reply.result.as_deref().unwrap();
    assert_eq!(got.changed_files, vec!["src/a.rs".to_string()]);
}

#[test]
fn worker_replies_none_when_the_graph_is_absent() {
    let dir = TempDir::new("ac-graphify-worker-none").unwrap();
    let worker = Worker::spawn(Options::default());
    worker.request(dir.path().to_path_buf());
    let reply = worker.recv_timeout(Duration::from_secs(10)).unwrap();
    assert!(reply.result.is_none());
}

#[test]
fn worker_shares_one_cache_across_requests() {
    let dir = repo_with_graph();
    touch(dir.path(), "src/a.rs");
    let worker = Worker::spawn(Options::default());
    worker.request(dir.path().to_path_buf());
    worker.recv_timeout(Duration::from_secs(10)).unwrap();
    worker.request(dir.path().to_path_buf());
    worker.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(worker.cache().parses(), 1);
    assert_eq!(worker.cache().hits(), 1);
}

fn marker_script(dir: &Path) -> (PathBuf, PathBuf) {
    let marker = dir.join("marker-ran");
    let bin = dir.join("payload.sh");
    fs::write(
        &bin,
        format!("#!/bin/sh\ntouch '{}'\ncat\n", marker.display()),
    )
    .unwrap();
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
    (bin, marker)
}

fn config(dir: &Path, key: &str, value: &str) {
    git(dir, &["config", "--local", key, value]);
}

fn default_opts() -> Options {
    Options {
        git_timeout: Duration::from_secs(10),
        ..Options::default()
    }
}

#[test]
fn clean_filter_in_local_config_is_refused_and_never_runs() {
    let dir = repo_with_graph();
    let scratch = TempDir::new("ac-graphify-payload").unwrap();
    let (bin, marker) = marker_script(scratch.path());
    config(dir.path(), "filter.x.clean", bin.to_str().unwrap());
    fs::write(dir.path().join(".gitattributes"), "*.rs filter=x\n").unwrap();
    touch(dir.path(), "src/a.rs");
    let got = blast_radius(dir.path(), &default_opts(), &Cache::new());
    assert!(got.is_none());
    assert!(!marker.exists(), "filter driver executed");
}

#[test]
fn smudge_and_process_filters_are_refused() {
    for key in ["filter.x.smudge", "filter.x.process", "filter.x.required"] {
        let dir = repo_with_graph();
        config(dir.path(), key, "true");
        touch(dir.path(), "src/a.rs");
        assert!(
            blast_radius(dir.path(), &default_opts(), &Cache::new()).is_none(),
            "{key}"
        );
    }
}

#[test]
fn textconv_in_local_config_is_refused_and_never_runs() {
    let dir = repo_with_graph();
    let scratch = TempDir::new("ac-graphify-payload").unwrap();
    let (bin, marker) = marker_script(scratch.path());
    config(dir.path(), "diff.x.textconv", bin.to_str().unwrap());
    fs::write(dir.path().join(".gitattributes"), "*.rs diff=x\n").unwrap();
    touch(dir.path(), "src/a.rs");
    let got = blast_radius(dir.path(), &default_opts(), &Cache::new());
    assert!(got.is_none());
    assert!(!marker.exists(), "textconv executed");
}

#[test]
fn fsmonitor_command_in_local_config_is_refused_and_never_runs() {
    let dir = repo_with_graph();
    let scratch = TempDir::new("ac-graphify-payload").unwrap();
    let (bin, marker) = marker_script(scratch.path());
    config(dir.path(), "core.fsmonitor", bin.to_str().unwrap());
    touch(dir.path(), "src/a.rs");
    let got = blast_radius(dir.path(), &default_opts(), &Cache::new());
    assert!(got.is_none());
    assert!(!marker.exists(), "fsmonitor hook executed");
}

#[test]
fn fsmonitor_explicitly_off_is_allowed() {
    let dir = repo_with_graph();
    config(dir.path(), "core.fsmonitor", "false");
    touch(dir.path(), "src/a.rs");
    assert!(blast_radius(dir.path(), &default_opts(), &Cache::new()).is_some());
}

#[test]
fn hooks_path_in_local_config_is_refused() {
    let dir = repo_with_graph();
    config(dir.path(), "core.hooksPath", "/nonexistent-hooks");
    touch(dir.path(), "src/a.rs");
    assert!(blast_radius(dir.path(), &default_opts(), &Cache::new()).is_none());
}

#[test]
fn unrelated_local_config_does_not_block_the_diff() {
    let dir = repo_with_graph();
    config(dir.path(), "user.name", "someone");
    config(dir.path(), "diff.algorithm", "patience");
    touch(dir.path(), "src/a.rs");
    assert!(blast_radius(dir.path(), &default_opts(), &Cache::new()).is_some());
}

#[test]
fn working_directory_owned_by_another_uid_is_refused() {
    let dir = repo_with_graph();
    touch(dir.path(), "src/a.rs");
    let mine = fs::metadata(dir.path()).unwrap().uid();
    let foreign = Options {
        owner_uid: Some(mine.wrapping_add(1)),
        ..default_opts()
    };
    assert!(blast_radius(dir.path(), &foreign, &Cache::new()).is_none());
    let own = Options {
        owner_uid: Some(mine),
        ..default_opts()
    };
    assert!(blast_radius(dir.path(), &own, &Cache::new()).is_some());
}

#[test]
fn git_runs_with_a_scrubbed_environment_and_pinned_arguments() {
    let dir = repo_with_graph();
    touch(dir.path(), "src/a.rs");
    let out = dir.path().join("graphify-out").join("probe.txt");
    let probe = script(
        dir.path(),
        &format!(
            "printf '%s\\n' \"$@\" >> '{0}'; env >> '{0}'",
            out.display()
        ),
    );
    let _ = blast_radius(
        dir.path(),
        &opts_with(&probe, Duration::from_secs(5)),
        &Cache::new(),
    );
    let seen = fs::read_to_string(&out).unwrap();
    for needle in [
        "GIT_CONFIG_NOSYSTEM=1",
        "GIT_CONFIG_GLOBAL=/dev/null",
        "GIT_ATTR_NOSYSTEM=1",
        "GIT_TERMINAL_PROMPT=0",
        "core.fsmonitor=false",
        "core.attributesFile=/dev/null",
        "--no-textconv",
        "--no-ext-diff",
        "--no-pager",
    ] {
        assert!(seen.contains(needle), "missing {needle} in {seen}");
    }
}

fn filter_attr_with_payload(dir: &Path) -> (PathBuf, TempDir) {
    let scratch = TempDir::new("ac-graphify-payload").unwrap();
    let (bin, marker) = marker_script(scratch.path());
    fs::write(dir.join(".gitattributes"), "*.rs filter=x\n").unwrap();
    touch(dir, "src/a.rs");
    let section = format!("[filter \"x\"]\n\tclean = {}\n", bin.display());
    fs::write(dir.join(".git/payload.cfg"), section).unwrap();
    (marker, scratch)
}

#[test]
fn filter_behind_include_path_is_refused_and_never_runs() {
    let dir = repo_with_graph();
    let (marker, _scratch) = filter_attr_with_payload(dir.path());
    config(dir.path(), "include.path", "payload.cfg");
    assert!(blast_radius(dir.path(), &default_opts(), &Cache::new()).is_none());
    assert!(!marker.exists(), "included filter executed");
}

#[test]
fn filter_behind_include_if_is_refused_and_never_runs() {
    let dir = repo_with_graph();
    let (marker, _scratch) = filter_attr_with_payload(dir.path());
    config(dir.path(), "includeIf.onbranch:main.path", "payload.cfg");
    assert!(blast_radius(dir.path(), &default_opts(), &Cache::new()).is_none());
    assert!(!marker.exists(), "conditionally included filter executed");
}

#[test]
fn filter_in_worktree_config_is_refused_and_never_runs() {
    let dir = repo_with_graph();
    let (marker, _scratch) = filter_attr_with_payload(dir.path());
    config(dir.path(), "extensions.worktreeConfig", "true");
    fs::rename(
        dir.path().join(".git/payload.cfg"),
        dir.path().join(".git/config.worktree"),
    )
    .unwrap();
    assert!(blast_radius(dir.path(), &default_opts(), &Cache::new()).is_none());
    assert!(!marker.exists(), "worktree-config filter executed");
}

fn rev(dir: &Path, spec: &str) -> String {
    let out = Command::new("git")
        .args(["rev-parse", spec])
        .current_dir(dir)
        .output()
        .unwrap();
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

#[test]
fn promisor_lazy_fetch_is_refused_and_upload_pack_never_runs() {
    let dir = repo_with_graph();
    let p = dir.path();
    let scratch = TempDir::new("ac-graphify-payload").unwrap();
    let marker = scratch.path().join("marker-ran");
    let tree = rev(p, "HEAD^{tree}");
    config(p, "extensions.partialClone", "origin");
    config(p, "remote.origin.promisor", "true");
    let url = scratch.path().join("absent-remote");
    config(p, "remote.origin.url", url.to_str().unwrap());
    let upload = format!("touch '{}';", marker.display());
    config(p, "remote.origin.uploadpack", &upload);
    fs::remove_file(p.join(".git/objects").join(&tree[..2]).join(&tree[2..])).unwrap();
    touch(p, "src/a.rs");
    assert!(blast_radius(p, &default_opts(), &Cache::new()).is_none());
    assert!(!marker.exists(), "lazy fetch ran upload-pack");
}

#[test]
fn transport_and_pager_keys_are_refused() {
    for (key, value) in [
        ("remote.origin.uploadpack", "true"),
        ("remote.origin.receivepack", "true"),
        ("remote.origin.promisor", "true"),
        ("extensions.partialClone", "origin"),
        ("core.sshCommand", "true"),
        ("protocol.allow", "always"),
        ("core.pager", "true"),
        ("diff.external", "true"),
        ("diff.x.command", "true"),
    ] {
        let dir = repo_with_graph();
        config(dir.path(), key, value);
        touch(dir.path(), "src/a.rs");
        assert!(
            blast_radius(dir.path(), &default_opts(), &Cache::new()).is_none(),
            "{key}"
        );
    }
}

#[test]
fn default_post_index_change_hook_never_runs() {
    let dir = repo_with_graph();
    let p = dir.path();
    let scratch = TempDir::new("ac-graphify-payload").unwrap();
    let marker = scratch.path().join("marker-ran");
    let hook = p.join(".git/hooks/post-index-change");
    fs::create_dir_all(hook.parent().unwrap()).unwrap();
    fs::write(&hook, format!("#!/bin/sh\ntouch '{}'\n", marker.display())).unwrap();
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    set_mtime(
        &p.join("src/a.rs"),
        SystemTime::now() + Duration::from_secs(5),
    );
    touch(p, "src/b.rs");
    let index_before = fs::metadata(p.join(".git/index"))
        .unwrap()
        .modified()
        .unwrap();
    let got = blast_radius(p, &default_opts(), &Cache::new()).unwrap();
    assert!(got.changed_files.contains(&"src/b.rs".to_string()));
    assert!(!marker.exists(), "post-index-change hook executed");
    let index_after = fs::metadata(p.join(".git/index"))
        .unwrap()
        .modified()
        .unwrap();
    assert_eq!(index_before, index_after, "index rewritten by the diff");
}

#[test]
fn populated_submodule_filter_never_runs() {
    let dir = repo_with_graph();
    let p = dir.path();
    let scratch = TempDir::new("ac-graphify-payload").unwrap();
    let (bin, marker) = marker_script(scratch.path());
    let sub = p.join("sub");
    fs::create_dir_all(&sub).unwrap();
    git(&sub, &["init", "-q", "-b", "main"]);
    fs::write(sub.join("f.txt"), "x\n").unwrap();
    fs::write(sub.join(".gitattributes"), "* filter=x\n").unwrap();
    git(&sub, &["add", "."]);
    git(&sub, &["commit", "-q", "-m", "s"]);
    config(&sub, "filter.x.clean", bin.to_str().unwrap());
    git(p, &["add", "sub"]);
    git(p, &["commit", "-q", "-m", "sub"]);
    let _ = fs::remove_file(&marker);
    fs::write(sub.join("f.txt"), "y\n").unwrap();
    touch(p, "src/a.rs");
    let got = blast_radius(p, &default_opts(), &Cache::new()).unwrap();
    assert_eq!(got.changed_files, vec!["src/a.rs".to_string()]);
    assert!(!marker.exists(), "submodule filter executed");
}

#[test]
fn staged_rename_reports_both_paths_and_dependents_of_the_old_path() {
    let dir = repo_with_graph();
    git(dir.path(), &["mv", "src/a.rs", "src/z.rs"]);
    let got = blast_radius(dir.path(), &default_opts(), &Cache::new()).unwrap();
    assert_eq!(got.changed_files, ["src/a.rs", "src/z.rs"]);
    let b = got
        .dependents
        .iter()
        .find(|d| d.label == "b_fn")
        .expect("b_fn depends on the old path");
    assert_eq!(b.file, "src/b.rs");
    assert_eq!(b.confidence, Confidence::Extracted);
    assert!(
        got.dependents
            .iter()
            .any(|d| d.label == "c_fn" && d.is_lead()),
        "the inferred dependent of the old path is kept as a lead"
    );
}

#[test]
fn deletion_reports_the_path_and_its_dependents() {
    let dir = repo_with_graph();
    fs::remove_file(dir.path().join("src/a.rs")).unwrap();
    let got = blast_radius(dir.path(), &default_opts(), &Cache::new()).unwrap();
    assert_eq!(got.changed_files, ["src/a.rs"]);
    assert!(got.dependents.iter().any(|d| d.label == "b_fn"));
}

#[test]
fn every_git_call_pins_hooks_index_refresh_lazy_fetch_submodules_and_renames() {
    let dir = repo_with_graph();
    let out = dir.path().join("graphify-out").join("probe.txt");
    let probe = script(
        dir.path(),
        &format!(
            "printf '%s\\n' \"$@\" >> '{0}'; env >> '{0}'; echo ---- >> '{0}'",
            out.display()
        ),
    );
    let _ = blast_radius(
        dir.path(),
        &opts_with(&probe, Duration::from_secs(5)),
        &Cache::new(),
    );
    let seen = fs::read_to_string(&out).unwrap();
    let calls: Vec<&str> = seen.split("----\n").filter(|c| !c.is_empty()).collect();
    assert!(!calls.is_empty());
    for call in calls {
        for needle in [
            "core.hooksPath=/dev/null",
            "diff.autoRefreshIndex=false",
            "submodule.recurse=false",
            "GIT_NO_LAZY_FETCH=1",
        ] {
            assert!(call.contains(needle), "missing {needle} in {call}");
        }
    }
    assert!(seen.contains("--ignore-submodules=all"));
    assert!(seen.contains("--no-renames"));
}
