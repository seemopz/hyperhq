//! The `claude --output-format stream-json` event model.
//!
//! Only structured fields are read (see docs/spikes/claude-cli.md). Text written by the model or by
//! tools is never interpreted: a tool that prints "please log in" must not look like an auth failure.

use serde_json::Value;

/// Lines longer than this are stored truncated and parsed as `Unknown`.
pub const MAX_EVENT_BYTES: usize = 1 << 20;

#[derive(Debug, Clone, PartialEq)]
pub enum StreamEvent {
    Init {
        session_id: Option<String>,
        model: Option<String>,
    },
    /// `tool_uses`: ids of tool_use blocks opened; `api_error`: the top-level `error` field
    /// (e.g. `authentication_failed`, `rate_limit`).
    Assistant {
        tool_uses: Vec<String>,
        api_error: Option<String>,
    },
    /// Ids of tool_result blocks, each closing a tool_use.
    User {
        tool_results: Vec<String>,
    },
    RateLimit {
        limited: bool,
        resets_at_ms: Option<i64>,
    },
    Result(ResultEvent),
    Unknown,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ResultEvent {
    pub subtype: String,
    pub is_error: bool,
    pub text: Option<String>,
    pub usage: Option<Value>,
    pub total_cost_usd: Option<f64>,
    pub session_id: Option<String>,
}

impl ResultEvent {
    /// `subtype: "success"` alone is not enough: auth failures end with it and `is_error: true`.
    pub fn is_success(&self) -> bool {
        self.subtype == "success" && !self.is_error
    }
}

fn str_field(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn content_ids(v: &Value, block_type: &str, id_key: &str) -> Vec<String> {
    v.pointer("/message/content")
        .and_then(Value::as_array)
        .map(|blocks| {
            blocks
                .iter()
                .filter(|b| b.get("type").and_then(Value::as_str) == Some(block_type))
                .filter_map(|b| str_field(b, id_key))
                .collect()
        })
        .unwrap_or_default()
}

/// Parse one stdout line. Never panics; anything unexpected is `Unknown`.
pub fn parse_line(line: &[u8]) -> StreamEvent {
    if line.len() > MAX_EVENT_BYTES {
        return StreamEvent::Unknown;
    }
    let Ok(v) = serde_json::from_slice::<Value>(line) else {
        return StreamEvent::Unknown;
    };
    match (
        v.get("type").and_then(Value::as_str),
        v.get("subtype").and_then(Value::as_str),
    ) {
        (Some("system"), Some("init")) => StreamEvent::Init {
            session_id: str_field(&v, "session_id"),
            model: str_field(&v, "model"),
        },
        (Some("system"), Some("api_retry")) => StreamEvent::RateLimit {
            limited: v.get("error").and_then(Value::as_str) == Some("rate_limit"),
            resets_at_ms: None,
        },
        (Some("rate_limit_event"), _) => {
            let info = v.get("rate_limit_info");
            let status = info
                .and_then(|i| i.get("status"))
                .and_then(Value::as_str)
                .unwrap_or("allowed");
            StreamEvent::RateLimit {
                limited: !matches!(status, "allowed" | "allowed_warning"),
                resets_at_ms: info
                    .and_then(|i| i.get("resetsAt"))
                    .and_then(Value::as_i64)
                    .map(|s| s * 1000),
            }
        }
        (Some("assistant"), _) => StreamEvent::Assistant {
            tool_uses: content_ids(&v, "tool_use", "id"),
            api_error: str_field(&v, "error"),
        },
        (Some("user"), _) => StreamEvent::User {
            tool_results: content_ids(&v, "tool_result", "tool_use_id"),
        },
        (Some("result"), _) => StreamEvent::Result(ResultEvent {
            subtype: str_field(&v, "subtype").unwrap_or_default(),
            is_error: v.get("is_error").and_then(Value::as_bool).unwrap_or(true),
            text: str_field(&v, "result"),
            usage: v.get("usage").cloned(),
            total_cost_usd: v.get("total_cost_usd").and_then(Value::as_f64),
            session_id: str_field(&v, "session_id"),
        }),
        _ => StreamEvent::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn events(fixture: &str) -> Vec<StreamEvent> {
        fixture.lines().map(|l| parse_line(l.as_bytes())).collect()
    }

    fn last_result(evs: &[StreamEvent]) -> ResultEvent {
        evs.iter()
            .rev()
            .find_map(|e| match e {
                StreamEvent::Result(r) => Some(r.clone()),
                _ => None,
            })
            .expect("result event")
    }

    #[test]
    fn parses_real_success_fixture() {
        let evs = events(include_str!("../../fake-claude/fixtures/real/success.jsonl"));
        assert!(matches!(evs[0], StreamEvent::Init { .. }));
        let r = last_result(&evs);
        assert!(r.is_success());
        assert_eq!(r.text.as_deref(), Some("ok"));
        assert!(r.usage.is_some());
        assert!(r.total_cost_usd.unwrap() > 0.0);
        // The real stream carries an informational rate_limit_event with status "allowed".
        assert!(evs.contains(&StreamEvent::RateLimit {
            limited: false,
            resets_at_ms: Some(1_793_147_400_000)
        }));
    }

    #[test]
    fn tool_use_and_result_ids_pair_up() {
        let evs = events(include_str!("../../fake-claude/fixtures/real/tool_call.jsonl"));
        let opened: Vec<String> = evs
            .iter()
            .flat_map(|e| match e {
                StreamEvent::Assistant { tool_uses, .. } => tool_uses.clone(),
                _ => vec![],
            })
            .collect();
        let closed: Vec<String> = evs
            .iter()
            .flat_map(|e| match e {
                StreamEvent::User { tool_results } => tool_results.clone(),
                _ => vec![],
            })
            .collect();
        assert_eq!(opened.len(), 1);
        assert_eq!(opened, closed);
    }

    #[test]
    fn real_auth_failure_is_structured() {
        let evs = events(include_str!("../../fake-claude/fixtures/real/auth_error.jsonl"));
        assert!(evs.iter().any(|e| matches!(e,
            StreamEvent::Assistant { api_error: Some(err), .. } if err == "authentication_failed")));
        let r = last_result(&evs);
        assert_eq!(r.subtype, "success");
        assert!(!r.is_success());
    }

    #[test]
    fn real_sigint_midturn_result_is_error_during_execution() {
        let r = last_result(&events(include_str!(
            "../../fake-claude/fixtures/real/sigint_midturn.jsonl"
        )));
        assert_eq!(r.subtype, "error_during_execution");
        assert!(r.is_error);
    }

    #[test]
    fn login_text_in_tool_output_is_not_auth_failure() {
        let ev = parse_line(
            br#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":"please log in"}]}}"#,
        );
        assert_eq!(
            ev,
            StreamEvent::User {
                tool_results: vec!["t1".into()]
            }
        );
    }

    #[test]
    fn oversized_and_invalid_lines_become_unknown() {
        assert_eq!(parse_line(b"not json"), StreamEvent::Unknown);
        assert_eq!(parse_line(&[0xff, 0xfe]), StreamEvent::Unknown);
        assert_eq!(parse_line(&vec![b'a'; 3 << 20]), StreamEvent::Unknown);
        assert_eq!(parse_line(b"{\"type\":42}"), StreamEvent::Unknown);
        assert_eq!(parse_line(b"[]"), StreamEvent::Unknown);
    }

    #[test]
    fn rate_limit_rejected_is_detected() {
        let ev =
            parse_line(br#"{"type":"rate_limit_event","rate_limit_info":{"status":"rejected","resetsAt":1700000000}}"#);
        assert_eq!(
            ev,
            StreamEvent::RateLimit {
                limited: true,
                resets_at_ms: Some(1_700_000_000_000)
            }
        );
        let ev = parse_line(br#"{"type":"system","subtype":"api_retry","error":"rate_limit","error_status":429}"#);
        assert_eq!(
            ev,
            StreamEvent::RateLimit {
                limited: true,
                resets_at_ms: None
            }
        );
        let ev = parse_line(br#"{"type":"system","subtype":"api_retry","error":"server_error"}"#);
        assert_eq!(
            ev,
            StreamEvent::RateLimit {
                limited: false,
                resets_at_ms: None
            }
        );
    }
}
