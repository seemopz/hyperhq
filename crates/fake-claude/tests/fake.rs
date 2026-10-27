use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Stdio};

use serde_json::Value;

fn fake(dir: &Path, scenario: &str) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_fake-claude"));
    c.args([
        "-p",
        "--output-format",
        "stream-json",
        "--verbose",
        "--model",
        &format!("fake:{scenario}"),
    ])
    .current_dir(dir)
    .stdin(Stdio::piped())
    .stdout(Stdio::piped());
    c
}

fn only_record(dir: &Path) -> Value {
    let recs: Vec<_> = std::fs::read_dir(dir.join(".fake-claude"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "json"))
        .collect();
    assert_eq!(recs.len(), 1);
    serde_json::from_slice(&std::fs::read(&recs[0]).unwrap()).unwrap()
}

#[test]
fn success_records_invocation_and_emits_result() {
    let dir = tempfile::tempdir().unwrap();
    let mut child = fake(dir.path(), "success").spawn().unwrap();
    child.stdin.take().unwrap().write_all(b"brief").unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let last = String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .last()
        .unwrap()
        .to_owned();
    assert_eq!(serde_json::from_str::<Value>(&last).unwrap()["type"], "result");
    let rec = only_record(dir.path());
    assert_eq!(rec["stdin_bytes"], 5);
    assert!(rec["argv"].as_array().unwrap().iter().any(|a| a == "fake:success"));
}

#[test]
fn sigterm_default_exits_143() {
    use std::os::unix::process::ExitStatusExt;
    let dir = tempfile::tempdir().unwrap();
    let mut child = fake(dir.path(), "silence").spawn().unwrap();
    drop(child.stdin.take());
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    lines.next().unwrap().unwrap();
    nix::sys::signal::kill(
        nix::unistd::Pid::from_raw(child.id() as i32),
        nix::sys::signal::Signal::SIGTERM,
    )
    .unwrap();
    let status = child.wait().unwrap();
    assert_eq!(status.code(), Some(143), "{:?}", status.signal());
}

#[test]
fn unknown_scenario_exits_2() {
    let dir = tempfile::tempdir().unwrap();
    let mut child = fake(dir.path(), "nope").spawn().unwrap();
    drop(child.stdin.take());
    assert_eq!(child.wait().unwrap().code(), Some(2));
}
