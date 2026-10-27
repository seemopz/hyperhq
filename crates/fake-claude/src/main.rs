//! Test double for the `claude` CLI.
//!
//! Invoked exactly like the real CLI. `--model fake:<name>` selects `scenarios/<name>.jsonl`,
//! a script of steps (see `Step`). Before running it, the fake reads stdin to EOF and records its
//! invocation in `.fake-claude/<pid>.json` in its working directory, so tests can assert on argv,
//! environment and briefing size.

use std::io::{Read, Write};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::signal::unix::{SignalKind, signal};

macro_rules! scenarios {
    ($($name:literal),* $(,)?) => {
        fn scenario(name: &str) -> Option<&'static str> {
            match name {
                $($name => Some(include_str!(concat!("../scenarios/", $name, ".jsonl"))),)*
                _ => None,
            }
        }
    };
}

scenarios!(
    "success",
    "tool_call_long",
    "silence",
    "max_runtime",
    "exit143_after_success",
    "sigint_graceful",
    "ignores_signals",
    "rate_limit",
    "rate_limit_no_reset",
    "rate_limit_past_reset",
    "auth_error",
    "login_text_in_tool_output",
    "crash",
    "garbage_lines",
    "spawn_grandchild",
    "result_then_linger",
);

/// What to do when a signal arrives.
#[derive(Clone)]
enum OnSignal {
    Exit(i32),
    Ignore,
    EmitThenExit(Value, i32),
}

impl OnSignal {
    fn parse(v: &Value) -> OnSignal {
        if v == "ignore" {
            return OnSignal::Ignore;
        }
        if let Some(code) = v.get("exit").and_then(Value::as_i64) {
            return OnSignal::Exit(code as i32);
        }
        if let Some([ev, code]) = v.get("emit_then_exit").and_then(Value::as_array).map(Vec::as_slice) {
            return OnSignal::EmitThenExit(ev.clone(), code.as_i64().unwrap_or(0) as i32);
        }
        panic!("bad signal action: {v}");
    }

    fn run(&self) {
        match self {
            OnSignal::Ignore => {}
            OnSignal::Exit(code) => std::process::exit(*code),
            OnSignal::EmitThenExit(ev, code) => {
                emit(&ev.to_string());
                std::process::exit(*code);
            }
        }
    }
}

fn emit(line: &str) {
    let mut out = std::io::stdout().lock();
    let _ = out.write_all(line.as_bytes());
    let _ = out.write_all(b"\n");
    let _ = out.flush();
}

fn arg_value(args: &[String], flag: &str) -> Option<String> {
    args.iter()
        .position(|a| a == flag)
        .and_then(|i| args.get(i + 1))
        .cloned()
}

fn record(args: &[String], stdin: &[u8]) -> std::io::Result<()> {
    std::fs::create_dir_all(".fake-claude")?;
    let env: serde_json::Map<String, Value> = std::env::vars().map(|(k, v)| (k, Value::String(v))).collect();
    let digest = Sha256::digest(stdin);
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    let rec = json!({
        "argv": args,
        "env": env,
        "stdin_bytes": stdin.len(),
        "stdin_sha256": hex,
    });
    std::fs::write(format!(".fake-claude/{}.json", std::process::id()), rec.to_string())
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    let model = arg_value(&args, "--model").unwrap_or_default();
    let Some(name) = model.strip_prefix("fake:") else {
        eprintln!("fake-claude: --model must be fake:<scenario>, got {model:?}");
        std::process::exit(2);
    };
    let Some(script) = scenario(name) else {
        eprintln!("fake-claude: unknown scenario {name:?}");
        std::process::exit(2);
    };

    let mut stdin = Vec::new();
    let _ = std::io::stdin().read_to_end(&mut stdin);
    if let Err(e) = record(&args, &stdin) {
        eprintln!("fake-claude: cannot write record: {e}");
        std::process::exit(2);
    }

    // Tokio replaces the default signal disposition, so both handlers always exist and the
    // scenario only decides what they do.
    let handlers = Arc::new(Mutex::new((OnSignal::Exit(130), OnSignal::Exit(143))));
    let mut sigint = signal(SignalKind::interrupt()).expect("sigint handler");
    let mut sigterm = signal(SignalKind::terminate()).expect("sigterm handler");
    let h = handlers.clone();
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = sigint.recv() => { let a = h.lock().unwrap().0.clone(); a.run(); }
                _ = sigterm.recv() => { let a = h.lock().unwrap().1.clone(); a.run(); }
            }
        }
    });

    for line in script.lines().filter(|l| !l.trim().is_empty()) {
        let step: Value = serde_json::from_str(line).unwrap_or_else(|e| panic!("bad scenario line {line}: {e}"));
        if let Some(ev) = step.get("emit") {
            emit(&ev.to_string());
        } else if let Some(raw) = step.get("emit_raw").and_then(Value::as_str) {
            emit(raw);
        } else if let Some(n) = step.get("emit_big_line").and_then(Value::as_u64) {
            emit(&"x".repeat(n as usize));
        } else if let Some(text) = step.get("stderr").and_then(Value::as_str) {
            eprintln!("{text}");
        } else if let Some(ms) = step.get("sleep_ms").and_then(Value::as_u64) {
            tokio::time::sleep(Duration::from_millis(ms)).await;
        } else if let Some(ms) = step.get("emit_every_ms").and_then(Value::as_u64) {
            let ev = step["event"].to_string();
            loop {
                emit(&ev);
                tokio::time::sleep(Duration::from_millis(ms)).await;
            }
        } else if step.get("hang").is_some() {
            std::future::pending::<()>().await;
        } else if let Some(code) = step.get("exit").and_then(Value::as_i64) {
            std::process::exit(code as i32);
        } else if step.get("crash").is_some() {
            std::process::abort();
        } else if step.get("spawn_grandchild").is_some() {
            // Deliberately left running: the test checks that the supervisor kills it.
            #[allow(clippy::zombie_processes)]
            let child = std::process::Command::new("sleep")
                .arg("3600")
                .spawn()
                .expect("spawn sleep");
            std::fs::write(".fake-claude/grandchild.pid", child.id().to_string()).expect("write pid");
        } else if let Some(a) = step.get("on_sigint") {
            handlers.lock().unwrap().0 = OnSignal::parse(a);
        } else if let Some(a) = step.get("on_sigterm") {
            handlers.lock().unwrap().1 = OnSignal::parse(a);
        } else if step.get("comment").is_none() {
            panic!("unknown scenario step: {line}");
        }
    }
    std::process::exit(0);
}
