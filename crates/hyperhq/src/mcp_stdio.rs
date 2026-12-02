//! `hyperhq mcp-stdio`: the MCP server the claude CLI starts for each run. It speaks JSON-RPC 2.0
//! over stdio and forwards tool listing and tool calls to the company worker's socket (or, on a
//! remote runner, to the front over HTTPS), carrying the run's token. All tool logic lives in the
//! worker (`worker::mcp`).

use std::path::{Path, PathBuf};
use std::time::Duration;

use hyper::Method;
use hyper::body::Bytes;
use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader};

use crate::uds::Client;

/// MCP protocol versions this bridge speaks (tools only), newest first.
const SUPPORTED: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

/// In a tool result's `_meta`: the id to confirm to the worker once the CLI has the result.
pub const ACK: &str = "hyperhq/ack";
const ACK_TIMEOUT: Duration = Duration::from_secs(5);

/// Where tool calls go: the worker's MCP socket, or the front's `…/api/company/mcp` URL.
pub enum Transport {
    Socket(Client),
    Url { http: reqwest::Client, base: String },
}

/// A reply: status and body.
struct Reply {
    status: hyper::StatusCode,
    body: Bytes,
}

impl Transport {
    pub fn socket(path: PathBuf) -> Transport {
        Transport::Socket(Client::new(path))
    }

    pub fn url(base: &str) -> anyhow::Result<Transport> {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            // A tool call may take a while (a mail send, a long search), but never forever.
            .timeout(Duration::from_secs(300))
            .build()?;
        Ok(Transport::Url {
            http,
            base: base.trim_end_matches('/').to_owned(),
        })
    }

    /// `path` is `/tools`, `/call` or `/ack`.
    async fn request(&self, method: Method, path: &str, auth: &str, body: Bytes) -> anyhow::Result<Reply> {
        match self {
            Transport::Socket(c) => {
                let headers = [("authorization", auth), ("content-type", "application/json")];
                let r = c.request(method, &format!("/mcp{path}"), &headers, body).await?;
                Ok(Reply {
                    status: r.status,
                    body: r.body,
                })
            }
            Transport::Url { http, base } => {
                let m = reqwest::Method::from_bytes(method.as_str().as_bytes())?;
                let r = http
                    .request(m, format!("{base}{path}"))
                    .header("authorization", auth)
                    .header("content-type", "application/json")
                    .body(body)
                    .send()
                    .await?;
                Ok(Reply {
                    status: hyper::StatusCode::from_u16(r.status().as_u16())?,
                    body: r.bytes().await?,
                })
            }
        }
    }
}

impl Reply {
    fn json(&self) -> Option<Value> {
        serde_json::from_slice(&self.body).ok()
    }
}

pub async fn run(transport: Transport, token_file: &Path) -> anyhow::Result<()> {
    let token = tokio::fs::read_to_string(token_file).await?.trim().to_owned();
    serve(
        &transport,
        &token,
        BufReader::new(tokio::io::stdin()),
        tokio::io::stdout(),
    )
    .await
}

/// Answers each message on `input` until it ends.
async fn serve(
    worker: &Transport,
    token: &str,
    input: impl AsyncBufRead + Unpin,
    mut out: impl AsyncWrite + Unpin,
) -> anyhow::Result<()> {
    let mut lines = input.lines();
    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        let Some(mut reply) = handle(worker, token, &line).await else {
            continue;
        };
        let meta = reply
            .get_mut("result")
            .and_then(Value::as_object_mut)
            .and_then(|r| r.remove("_meta"));
        out.write_all(reply.to_string().as_bytes()).await?;
        out.write_all(b"\n").await?;
        out.flush().await?;
        if let Some(id) = meta.as_ref().and_then(|m| m[ACK].as_str()) {
            confirm(worker, token, id).await;
        }
    }
    Ok(())
}

/// Tells the worker that the CLI has the result `id`. If that fails, the worker keeps the result,
/// and the same call returns it again.
async fn confirm(worker: &Transport, token: &str, id: &str) {
    let auth = format!("Run {token}");
    for _ in 0..3 {
        let body = Bytes::from(json!({ "id": id }).to_string());
        let sent = worker.request(Method::POST, "/ack", &auth, body);
        match tokio::time::timeout(ACK_TIMEOUT, sent).await {
            Ok(Ok(r)) if r.status.is_success() || r.status.is_client_error() => return,
            _ => tokio::time::sleep(Duration::from_millis(500)).await,
        }
    }
    tracing::warn!("could not confirm a result; the same call returns it again");
}

fn error(id: Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

fn tool_error(text: &str) -> Value {
    json!({ "content": [{ "type": "text", "text": text }], "isError": true })
}

/// The CLI runs the call when its `PreToolUse` hook fails, so a person's "no" would be lost: a hook
/// HyperHQ cannot answer denies the call instead.
fn hook_denial() -> Value {
    let text = json!({"hookSpecificOutput": {"hookEventName": "PreToolUse", "permissionDecision": "deny",
        "permissionDecisionReason": "HyperHQ could not check this call; do not retry it now."}});
    json!({ "content": [{ "type": "text", "text": text.to_string() }], "isError": false })
}

/// One JSON-RPC message in, at most one reply out (notifications get none).
pub async fn handle(worker: &Transport, token: &str, line: &str) -> Option<Value> {
    let Ok(msg) = serde_json::from_str::<Value>(line) else {
        return Some(error(Value::Null, -32700, "parse error"));
    };
    let id = msg.get("id").cloned()?;
    // Responses to requests we never send carry an id but no method: ignore them.
    let method = msg.get("method").and_then(Value::as_str)?;
    let auth = format!("Run {token}");
    let result = match method {
        "initialize" => {
            let asked = msg
                .pointer("/params/protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or("");
            let version = SUPPORTED.iter().find(|v| **v == asked).copied().unwrap_or(SUPPORTED[0]);
            json!({
                "protocolVersion": version,
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "hyperhq", "version": env!("CARGO_PKG_VERSION") },
            })
        }
        "ping" => json!({}),
        "tools/list" => match worker.request(Method::GET, "/tools", &auth, Bytes::new()).await {
            Ok(r) if r.status.is_success() => json!({ "tools": r.json().unwrap_or(json!([])) }),
            Ok(r) => return Some(error(id, -32000, &format!("HyperHQ refused: {}", r.status))),
            Err(e) => return Some(error(id, -32000, &format!("HyperHQ is not reachable: {e}"))),
        },
        "tools/call" => {
            if msg.pointer("/params/name").and_then(Value::as_str).is_none() {
                return Some(error(id, -32602, "params.name is required"));
            }
            let body = json!({
                "name": msg.pointer("/params/name").cloned().unwrap_or(Value::Null),
                "arguments": msg.pointer("/params/arguments").cloned().unwrap_or(json!({})),
            });
            let result = match worker
                .request(Method::POST, "/call", &auth, Bytes::from(body.to_string()))
                .await
            {
                Ok(r) if r.status.is_success() => r.json().unwrap_or_else(|| tool_error("bad reply from HyperHQ")),
                Ok(r) if r.status == hyper::StatusCode::UNAUTHORIZED => tool_error("This run is not active any more."),
                Ok(r) => tool_error(&format!("HyperHQ refused the call: {}", r.status)),
                Err(e) => tool_error(&format!("HyperHQ is not reachable: {e}")),
            };
            if body["name"] == "pre_tool_use" && result["isError"] == true {
                hook_denial()
            } else {
                result
            }
        }
        _ => return Some(error(id, -32601, "method not found")),
    };
    Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::routing::{get, post};
    use axum::{Json, Router};

    fn worker(dir: &Path) -> Transport {
        let path = dir.join("w.sock");
        let listener = crate::uds::bind_exclusive(&path).unwrap();
        let app = Router::new()
            .route(
                "/mcp/tools",
                get(|h: axum::http::HeaderMap| async move {
                    let ok = h.get("authorization").and_then(|v| v.to_str().ok()) == Some("Run t0k");
                    if ok { Ok(Json(json!([{"name": "get_task"}]))) } else { Err(axum::http::StatusCode::UNAUTHORIZED) }
                }),
            )
            .route(
                "/mcp/call",
                post(|Json(b): Json<Value>| async move {
                    Json(json!({"content": [{"type": "text", "text": format!("called {}", b["name"])}], "isError": false}))
                }),
            );
        tokio::spawn(async move { axum::serve(listener, app).await });
        Transport::Socket(Client::new(path))
    }

    #[tokio::test]
    async fn url_transport_sends_run_token_to_tools() {
        let app = Router::new()
            .route(
                "/api/company/mcp/tools",
                get(|h: axum::http::HeaderMap| async move {
                    let auth = h.get("authorization").and_then(|v| v.to_str().ok()).unwrap_or("").to_owned();
                    Json(json!([{ "name": auth }]))
                }),
            )
            .route(
                "/api/company/mcp/call",
                post(|Json(b): Json<Value>| async move {
                    Json(json!({"content": [{"type": "text", "text": format!("called {}", b["name"])}], "isError": false}))
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await });
        let t = Transport::url(&format!("http://{addr}/api/company/mcp/")).unwrap();
        let list = handle(&t, "tok", r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#)
            .await
            .unwrap();
        assert_eq!(list["result"]["tools"][0]["name"], "Run tok");
        let call = handle(
            &t,
            "tok",
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"get_task"}}"#,
        )
        .await
        .unwrap();
        assert_eq!(call["result"]["content"][0]["text"], "called \"get_task\"");
        let gone = Transport::url("http://127.0.0.1:9/api/company/mcp").unwrap();
        let down = handle(&gone, "tok", r#"{"jsonrpc":"2.0","id":3,"method":"tools/list"}"#)
            .await
            .unwrap();
        assert_eq!(down["error"]["code"], -32000);
    }

    #[tokio::test]
    async fn speaks_jsonrpc() {
        let dir = tempfile::tempdir().unwrap();
        let w = worker(dir.path());
        let init = handle(
            &w,
            "t0k",
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2099-01-01"}}"#,
        )
        .await
        .unwrap();
        assert_eq!(
            init["result"]["protocolVersion"], SUPPORTED[0],
            "unknown versions get our newest"
        );
        let init = handle(
            &w,
            "t0k",
            r#"{"jsonrpc":"2.0","id":9,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}"#,
        )
        .await
        .unwrap();
        assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
        assert!(
            handle(&w, "t0k", r#"{"jsonrpc":"2.0","id":7,"result":{}}"#)
                .await
                .is_none(),
            "responses are ignored"
        );
        let noname = handle(
            &w,
            "t0k",
            r#"{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{}}"#,
        )
        .await
        .unwrap();
        assert_eq!(noname["error"]["code"], -32602);
        assert!(
            handle(&w, "t0k", r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
                .await
                .is_none()
        );
        let list = handle(&w, "t0k", r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#)
            .await
            .unwrap();
        assert_eq!(list["result"]["tools"][0]["name"], "get_task");
        let call = handle(
            &w,
            "t0k",
            r#"{"jsonrpc":"2.0","id":"x","method":"tools/call","params":{"name":"get_task","arguments":{}}}"#,
        )
        .await
        .unwrap();
        assert_eq!(
            (call["id"].clone(), call["result"]["content"][0]["text"].clone()),
            (json!("x"), json!("called \"get_task\""))
        );
        let bad = handle(&w, "t0k", r#"{"jsonrpc":"2.0","id":3,"method":"resources/list"}"#)
            .await
            .unwrap();
        assert_eq!(bad["error"]["code"], -32601);
        let denied = handle(&w, "wrong", r#"{"jsonrpc":"2.0","id":4,"method":"tools/list"}"#)
            .await
            .unwrap();
        assert_eq!(denied["error"]["code"], -32000);
        assert_eq!(handle(&w, "t0k", "garbage").await.unwrap()["error"]["code"], -32700);
    }

    /// The CLI runs the call when its `PreToolUse` hook fails, so every failure must say "deny".
    #[tokio::test]
    async fn a_failed_pre_tool_use_hook_denies_the_call() {
        let app = Router::new().route(
            "/call",
            post(|| async { Json(json!({"content": [{"type": "text", "text": "db is locked"}], "isError": true})) }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await });
        let broken = Transport::url(&format!("http://{addr}")).unwrap();
        let gone = Transport::url("http://127.0.0.1:9").unwrap();
        for worker in [broken, gone] {
            let ask = |name: &str| {
                format!(r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"{name}"}}}}"#)
            };
            let hook = handle(&worker, "tok", &ask("pre_tool_use")).await.unwrap();
            assert_eq!(hook["result"]["isError"], false, "{hook}");
            let out: Value = serde_json::from_str(hook["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
            assert_eq!(out["hookSpecificOutput"]["hookEventName"], "PreToolUse");
            assert_eq!(out["hookSpecificOutput"]["permissionDecision"], "deny");
            let other = handle(&worker, "tok", &ask("get_task")).await.unwrap();
            assert_eq!(other["result"]["isError"], true, "{other}");
        }
    }

    /// A worker whose `request_sudo` result wants a confirmation. The first `fail` confirmations
    /// get a 503. Returns the bodies of all of them.
    async fn confirming(fail: usize) -> (Transport, std::sync::Arc<std::sync::Mutex<Vec<Value>>>) {
        let acks = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let got = acks.clone();
        let app = Router::new()
            .route(
                "/call",
                post(|| async {
                    Json(json!({"content": [{"type": "text", "text": "uid=0"}], "isError": false,
                                "_meta": {"hyperhq/ack": "c1"}}))
                }),
            )
            .route(
                "/ack",
                post(move |h: axum::http::HeaderMap, Json(b): Json<Value>| async move {
                    assert_eq!(h["authorization"], "Run t0k");
                    let mut got = got.lock().unwrap();
                    got.push(b);
                    if got.len() <= fail {
                        axum::http::StatusCode::SERVICE_UNAVAILABLE
                    } else {
                        axum::http::StatusCode::NO_CONTENT
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await });
        (Transport::url(&format!("http://{addr}")).unwrap(), acks)
    }

    const SUDO: &[u8] =
        b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"request_sudo\"}}\n";

    #[tokio::test]
    async fn a_result_is_confirmed_once_the_cli_has_it() {
        for fail in [0, 1] {
            let (worker, acks) = confirming(fail).await;
            let mut out = Vec::new();
            serve(&worker, "t0k", SUDO, &mut out).await.unwrap();
            let reply: Value = serde_json::from_slice(&out).unwrap();
            assert_eq!(reply["result"]["content"][0]["text"], "uid=0");
            assert_eq!(reply["result"]["_meta"], Value::Null, "only for the bridge: {reply}");
            assert_eq!(*acks.lock().unwrap(), vec![json!({"id": "c1"}); fail + 1]);
        }
    }

    #[tokio::test]
    async fn a_result_the_cli_did_not_get_is_not_confirmed() {
        let (worker, acks) = confirming(0).await;
        let (gone, out) = tokio::io::duplex(64);
        drop(gone);
        assert!(serve(&worker, "t0k", SUDO, out).await.is_err());
        assert!(acks.lock().unwrap().is_empty());
    }
}
