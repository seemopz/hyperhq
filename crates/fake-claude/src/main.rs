//! Test double for the `claude` CLI.
//!
//! Invoked exactly like the real CLI. `--model fake:<name>` selects `scenarios/<name>.jsonl`,
//! a script of steps (see `Step`). Before running it, the fake reads stdin to EOF and records its
//! invocation in `.fake-claude/<pid>.json` in its working directory, so tests can assert on argv,
//! environment and briefing (size and text).
//!
//! With `--input-format stream-json --replay-user-messages` (a task run that takes messages while
//! it works) the briefing is the first stdin line. Every later line is echoed back at once, as the
//! CLI confirms it, unless a `no_replay` step came first; after a scenario that emitted a result,
//! each such message gets a turn of its own ("Seen: <its last line>"), and the fake waits for
//! stdin to close, like the CLI. The messages go to `.fake-claude/<pid>.steer` (JSON).

use std::io::{BufRead, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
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
    "billing_error",
    "login_text_in_tool_output",
    "crash",
    "garbage_lines",
    "spawn_grandchild",
    "result_then_linger",
    "delegate",
    "set_done",
    "triage",
    "ask_then_finish",
    "results_then_hang",
    "results_bad_name",
    "escape_write",
    "approval_then_finish",
    "attachments",
    "request_sudo",
    "steer",
    "steer_then_exit",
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

/// Live-chat mode: one answer per user message on stdin, until stdin closes.
fn chat(args: &[String]) -> ! {
    let mut seen = Vec::new();
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        let Ok(msg) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let text = msg
            .pointer("/message/content")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        seen.push(text.clone());
        emit(&json!({"type": "system", "subtype": "init", "session_id": "fake-chat", "model": "fake"}).to_string());
        // The last line is the newest message; earlier lines are the history briefing.
        let last = text.lines().last().unwrap_or("").to_owned();
        // A message asking for it makes the chat hit the rate limit, as the real CLI reports one.
        if last == "/rate-limit" {
            emit(&json!({"type": "rate_limit_event", "rate_limit_info": {"status": "rejected", "resetsAt": 4102444800i64,
                         "rateLimitType": "five_hour"}, "session_id": "fake-chat"}).to_string());
            std::process::exit(1);
        }
        // A message asking for it makes the agent work a step before it answers.
        if last == "/work" {
            emit(&json!({"type": "assistant", "message": {"role": "assistant", "content": [{"type": "text", "text": "Let me check."}]}, "session_id": "fake-chat"}).to_string());
            emit(&json!({"type": "assistant", "message": {"role": "assistant", "content": [{"type": "tool_use", "id": "toolu_w", "name": "Bash", "input": {"command": "ls"}}]}, "session_id": "fake-chat"}).to_string());
            emit(&json!({"type": "user", "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "toolu_w", "content": "a.txt"}]}, "session_id": "fake-chat"}).to_string());
        }
        let reply = format!("You said: {last}");
        emit(&json!({"type": "assistant", "message": {"role": "assistant", "content": [{"type": "text", "text": reply}]}, "session_id": "fake-chat"}).to_string());
        emit(&json!({"type": "result", "subtype": "success", "is_error": false, "result": reply, "session_id": "fake-chat",
                     "total_cost_usd": 0.001, "usage": {"input_tokens": 3, "output_tokens": 2}}).to_string());
    }
    let _ = std::fs::create_dir_all(".fake-claude");
    let _ = std::fs::write(
        format!(".fake-claude/{}-chat.json", std::process::id()),
        json!({"argv": args, "messages": seen}).to_string(),
    );
    std::process::exit(0);
}

fn emit_tool_pair(name: &str, result: &str) {
    let id = format!("toolu_fake_{name}");
    emit(&json!({"type": "assistant", "message": {"role": "assistant", "content": [{"type": "tool_use", "id": id, "name": name, "input": {}}]}, "session_id": "fake-session"}).to_string());
    emit(&json!({"type": "user", "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": id, "content": result}]}, "session_id": "fake-session"}).to_string());
}

/// Starts the `hyperhq` MCP server from `--mcp-config` and calls one tool, like the CLI does.
fn mcp_call(args: &[String], name: &str, arguments: Value) -> String {
    use std::io::BufRead;
    let Some(path) = arg_value(args, "--mcp-config") else {
        return "no --mcp-config".into();
    };
    let cfg: Value = serde_json::from_slice(&std::fs::read(&path).expect("mcp config")).expect("mcp json");
    let server = &cfg["mcpServers"]["hyperhq"];
    let mut child = std::process::Command::new(server["command"].as_str().expect("command"))
        .args(
            server["args"]
                .as_array()
                .expect("args")
                .iter()
                .map(|a| a.as_str().unwrap_or("").to_owned()),
        )
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("start MCP server");
    let mut stdin = child.stdin.take().unwrap();
    let mut out = std::io::BufReader::new(child.stdout.take().unwrap()).lines();
    let mut send = |v: Value| {
        stdin.write_all(format!("{v}\n").as_bytes()).unwrap();
        stdin.flush().unwrap();
    };
    send(json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18"}}));
    let _init = out.next();
    send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    send(json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": name, "arguments": arguments}}));
    let reply: Value = out
        .next()
        .and_then(Result::ok)
        .and_then(|l| serde_json::from_str(&l).ok())
        .unwrap_or(Value::Null);
    drop(stdin);
    let _ = child.wait();
    reply["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or("no reply")
        .to_owned()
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
        "stdin": String::from_utf8_lossy(stdin),
        "stdin_sha256": hex,
    });
    std::fs::write(format!(".fake-claude/{}.json", std::process::id()), rec.to_string())
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    let model = arg_value(&args, "--model").unwrap_or_default();
    let Some(name) = model.strip_prefix("fake:") else {
        eprintln!("fake-claude: --model must be fake:<scenario> (e.g. fake:success or fake:crash), got {model:?}");
        std::process::exit(2);
    };
    // Fails whenever asked to resume a session; otherwise behaves like `success`.
    let name = if name == "resume_breaks" {
        if args.iter().any(|a| a == "--resume") {
            emit(
                &json!({"type": "result", "subtype": "error_during_execution", "is_error": true,
                         "result": "No conversation found with session ID", "session_id": "gone"})
                .to_string(),
            );
            std::process::exit(1);
        }
        "success"
    } else {
        name
    };
    let Some(script) = scenario(name) else {
        eprintln!("fake-claude: unknown scenario {name:?}");
        std::process::exit(2);
    };

    let steer_mode = args.iter().any(|a| a == "--replay-user-messages");
    if arg_value(&args, "--input-format").as_deref() == Some("stream-json") && !steer_mode {
        chat(&args);
    }
    let mut stdin = Vec::new();
    let steered: Arc<Mutex<Vec<String>>> = Arc::default();
    let stdin_closed = Arc::new(AtomicBool::new(false));
    let replay = Arc::new(AtomicBool::new(true));
    if steer_mode {
        let mut first = String::new();
        let _ = std::io::stdin().lock().read_line(&mut first);
        let brief: Value = serde_json::from_str(&first).unwrap_or(Value::Null);
        stdin = brief
            .pointer("/message/content")
            .and_then(Value::as_str)
            .unwrap_or("")
            .as_bytes()
            .to_vec();
        let (steered, closed, replay) = (steered.clone(), stdin_closed.clone(), replay.clone());
        std::thread::spawn(move || {
            for line in std::io::stdin().lock().lines() {
                let Ok(line) = line else { break };
                let Ok(mut msg) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                let text = msg
                    .pointer("/message/content")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                if replay.load(Ordering::SeqCst) {
                    msg["isReplay"] = true.into();
                    msg["session_id"] = "fake-session".into();
                    emit(&msg.to_string());
                }
                steered.lock().unwrap().push(text);
            }
            closed.store(true, Ordering::SeqCst);
        });
    } else {
        let _ = std::io::stdin().read_to_end(&mut stdin);
    }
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

    let mut emitted_result = false;
    for line in script.lines().filter(|l| !l.trim().is_empty()) {
        let step: Value = serde_json::from_str(line).unwrap_or_else(|e| panic!("bad scenario line {line}: {e}"));
        if let Some(ev) = step.get("emit") {
            emitted_result |= ev["type"] == "result";
            emit(&ev.to_string());
        } else if step.get("no_replay").is_some() {
            replay.store(false, Ordering::SeqCst);
        } else if let Some(n) = step.get("wait_steer").and_then(Value::as_u64) {
            while (steered.lock().unwrap().len() as u64) < n {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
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
        } else if let Some(call) = step.get("mcp_call") {
            let text = mcp_call(&args, call["name"].as_str().unwrap_or(""), call["arguments"].clone());
            emit_tool_pair(call["name"].as_str().unwrap_or(""), &text);
        } else if let Some(path) = step.get("request_sudo").and_then(Value::as_str) {
            // The task's description is the command; the answer goes into a file.
            let briefing = String::from_utf8_lossy(&stdin);
            let command = briefing
                .split_once("\nTask id: ")
                .and_then(|(_, task)| task.split("\n\n").nth(2))
                .expect("a description in the briefing");
            let arguments = json!({"command": command, "reason": "the test needs it"});
            let text = mcp_call(&args, "request_sudo", arguments);
            std::fs::write(path, &text).expect("write the answer");
            emit_tool_pair("request_sudo", &text);
        } else if let Some(f) = step.get("write_file") {
            // Relative to the working directory, which is the task folder.
            let path = f["path"].as_str().expect("write_file path");
            std::fs::write(path, f["content"].as_str().unwrap_or("")).expect("write_file");
        } else if let Some(req) = step.get("permission") {
            // What the CLI does before a tool call no rule decided: ask the permission-prompt tool.
            let tool = arg_value(&args, "--permission-prompt-tool").unwrap_or_default();
            let name = tool.rsplit("__").next().unwrap_or("").to_owned();
            let text = mcp_call(&args, &name, req.clone());
            let decision: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
            emit_tool_pair("permission", &text);
            if decision["behavior"] != "allow" {
                std::future::pending::<()>().await;
            }
        } else if step.get("comment").is_none() {
            panic!("unknown scenario step: {line}");
        }
    }
    if steer_mode && emitted_result {
        // Like the CLI: what came in during the run gets its own turn, until stdin closes.
        let mut answered = 0;
        loop {
            let closed = stdin_closed.load(Ordering::SeqCst);
            let messages = steered.lock().unwrap().clone();
            for text in &messages[answered..] {
                let last = text.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("");
                let reply = format!("Seen: {last}");
                emit(&json!({"type": "assistant", "message": {"role": "assistant", "content": [{"type": "text", "text": reply}]}, "session_id": "fake-session"}).to_string());
                emit(&json!({"type": "result", "subtype": "success", "is_error": false, "result": reply, "session_id": "fake-session",
                             "total_cost_usd": 0.001, "usage": {"input_tokens": 3, "output_tokens": 2}}).to_string());
            }
            answered = messages.len();
            if closed {
                let _ = std::fs::write(
                    format!(".fake-claude/{}.steer", std::process::id()),
                    json!({"steered": messages}).to_string(),
                );
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
    std::process::exit(0);
}
