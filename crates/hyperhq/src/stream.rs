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
        /// (message id, budget tokens so far) from `message.usage`; one message streams as
        /// several events, so callers keep the largest value per id.
        usage: Option<(String, i64)>,
    },
    /// Ids of tool_result blocks, each closing a tool_use.
    User {
        tool_results: Vec<String>,
    },
    /// A user message without tool results: with `--replay-user-messages`, the CLI's echo of a
    /// message HyperHQ wrote to its stdin (`uuid` as sent, if the CLI keeps it; `text` its content).
    UserText {
        uuid: Option<String>,
        text: Option<String>,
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
    /// Per-model usage of the whole run, subagents included.
    pub model_usage: Option<Value>,
}

impl ResultEvent {
    /// Tokens that count against budgets: input, output and cache writes over every model
    /// (subagents included, spec §6.7). Cache reads are left out: cheap, and they dwarf the rest.
    pub fn budget_tokens(&self) -> i64 {
        let n = |v: &Value, k: &str| v.get(k).and_then(Value::as_i64).unwrap_or(0);
        match self
            .model_usage
            .as_ref()
            .and_then(Value::as_object)
            .filter(|m| !m.is_empty())
        {
            Some(models) => models
                .values()
                .map(|m| n(m, "inputTokens") + n(m, "outputTokens") + n(m, "cacheCreationInputTokens"))
                .sum(),
            None => self.usage.as_ref().map_or(0, |u| {
                n(u, "input_tokens") + n(u, "output_tokens") + n(u, "cache_creation_input_tokens")
            }),
        }
    }

    /// The model that used the most tokens in this run.
    pub fn main_model(&self) -> Option<String> {
        let models = self.model_usage.as_ref()?.as_object()?;
        models
            .iter()
            .max_by_key(|(_, m)| m.get("outputTokens").and_then(Value::as_i64).unwrap_or(0))
            .map(|(k, _)| k.clone())
    }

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

/// The text of a user message: a plain string, or its text blocks joined.
fn user_text(v: &Value) -> Option<String> {
    match v.pointer("/message/content")? {
        Value::String(s) => Some(s.clone()),
        Value::Array(blocks) => {
            let texts: Vec<&str> = blocks
                .iter()
                .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
                .filter_map(|b| b.get("text").and_then(Value::as_str))
                .collect();
            (!texts.is_empty()).then(|| texts.concat())
        }
        _ => None,
    }
}

/// Parse one stdout line. Never panics; anything unexpected is `Unknown`.
pub fn parse_line(line: &[u8]) -> StreamEvent {
    if line.len() > MAX_EVENT_BYTES {
        return salvage(&line[..MAX_EVENT_BYTES]);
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
        // A retry is the CLI riding out a short 429 on its own; a real limit arrives as a
        // `rate_limit_event` that is not allowed, or as an assistant `error: rate_limit`.
        (Some("system"), Some("api_retry")) => StreamEvent::RateLimit {
            limited: false,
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
            usage: v
                .pointer("/message/id")
                .and_then(Value::as_str)
                .zip(v.pointer("/message/usage"))
                .map(|(id, u)| {
                    let n = |k: &str| u.get(k).and_then(Value::as_i64).unwrap_or(0);
                    (
                        id.to_owned(),
                        n("input_tokens") + n("output_tokens") + n("cache_creation_input_tokens"),
                    )
                }),
        },
        (Some("user"), _) => {
            let tool_results = content_ids(&v, "tool_result", "tool_use_id");
            if tool_results.is_empty() {
                StreamEvent::UserText {
                    uuid: str_field(&v, "uuid"),
                    text: user_text(&v),
                }
            } else {
                StreamEvent::User { tool_results }
            }
        }
        (Some("result"), _) => StreamEvent::Result(ResultEvent {
            subtype: str_field(&v, "subtype").unwrap_or_default(),
            is_error: v.get("is_error").and_then(Value::as_bool).unwrap_or(true),
            text: str_field(&v, "result"),
            usage: v.get("usage").cloned(),
            total_cost_usd: v.get("total_cost_usd").and_then(Value::as_f64),
            session_id: str_field(&v, "session_id"),
            model_usage: v.get("modelUsage").cloned(),
        }),
        _ => StreamEvent::Unknown,
    }
}

/// What a cut-off line still tells, read from its first megabyte: the tool calls a huge tool
/// result closes (else the silence timer would stay paused for the rest of the run), and whether a
/// huge final result succeeded (else it would count as a crash). The CLI writes compact JSON with
/// these fields before the large ones.
fn salvage(head: &[u8]) -> StreamEvent {
    let s = String::from_utf8_lossy(head);
    let upto = |n: usize| {
        let mut n = n.min(s.len());
        while !s.is_char_boundary(n) {
            n -= 1;
        }
        &s[..n]
    };
    let start = upto(200);
    let quoted = |key: &str| -> Vec<String> {
        let pat = format!("\"{key}\":\"");
        s.match_indices(&pat)
            .filter_map(|(i, _)| s[i + pat.len()..].split('"').next().map(str::to_owned))
            .collect()
    };
    if start.contains("\"type\":\"user\"") {
        return StreamEvent::User {
            tool_results: quoted("tool_use_id"),
        };
    }
    if start.contains("\"type\":\"result\"") {
        return StreamEvent::Result(ResultEvent {
            subtype: quoted("subtype").into_iter().next().unwrap_or_default(),
            is_error: !upto(4096).contains("\"is_error\":false"),
            text: None,
            usage: None,
            total_cost_usd: None,
            session_id: None,
            model_usage: None,
        });
    }
    StreamEvent::Unknown
}

/// What a run has done so far, from its stream: budget tokens and the last tool call.
#[derive(Debug, Default, Clone)]
pub struct Progress {
    /// Budget tokens per message id: one message streams as several events, so the largest counts.
    per_message: std::collections::HashMap<String, i64>,
    pub tokens: i64,
    /// "Bash(df -h)": the newest tool call, its input cut short.
    pub tool: Option<String>,
}

impl Progress {
    pub fn see(&mut self, line: &[u8], ev: &StreamEvent) {
        let StreamEvent::Assistant { tool_uses, usage, .. } = ev else {
            return;
        };
        if let Some((id, n)) = usage {
            let e = self.per_message.entry(id.clone()).or_insert(0);
            *e = (*e).max(*n);
            self.tokens = self.per_message.values().sum();
        }
        if !tool_uses.is_empty() {
            self.tool = last_tool(line).or(self.tool.take());
        }
    }
}

/// The last tool_use block of an assistant line, read like the run protocol does (`web/src/events.ts`).
fn last_tool(line: &[u8]) -> Option<String> {
    let v: Value = serde_json::from_slice(line).ok()?;
    let b = v
        .pointer("/message/content")?
        .as_array()?
        .iter()
        .rfind(|b| b.get("type").and_then(Value::as_str) == Some("tool_use"))?;
    tool_summary(b, 60)
}

/// "Bash(df -h)": a tool_use block's name and the first line of its main input, cut at `max` chars.
fn tool_summary(b: &Value, max: usize) -> Option<String> {
    let name = b.get("name").and_then(Value::as_str)?;
    let input = ["command", "file_path", "pattern", "url", "query", "description"]
        .iter()
        .find_map(|k| b.pointer(&format!("/input/{k}")).and_then(Value::as_str))
        .map(|s| s.lines().next().unwrap_or("").trim());
    Some(match input {
        Some(i) if !i.is_empty() => {
            let cut: String = i.chars().take(max).collect();
            format!("{name}({cut}{})", if cut.len() < i.len() { "…" } else { "" })
        }
        _ => name.to_owned(),
    })
}

/// One thing an agent did on its way to an answer, as a person reads it in a chat.
#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    /// Text the agent wrote between tool calls (the last one is usually its answer).
    Text(String),
    /// A tool call, summarised like the dashboard's last tool.
    Tool(String),
}

/// Longest text step kept; the rest is cut (the answer itself comes whole from `result`).
const STEP_TEXT_CHARS: usize = 4000;

/// The text and tool_use blocks of an assistant line, in order. Only displayed, never interpreted.
pub fn steps(line: &[u8]) -> Vec<Step> {
    let Ok(v) = serde_json::from_slice::<Value>(line) else {
        return Vec::new();
    };
    if v.get("type").and_then(Value::as_str) != Some("assistant") {
        return Vec::new();
    }
    let Some(blocks) = v.pointer("/message/content").and_then(Value::as_array) else {
        return Vec::new();
    };
    blocks
        .iter()
        .filter_map(|b| match b.get("type").and_then(Value::as_str) {
            Some("text") => {
                let t = b.get("text").and_then(Value::as_str)?.trim();
                if t.is_empty() {
                    return None;
                }
                let mut cut: String = t.chars().take(STEP_TEXT_CHARS).collect();
                if cut.len() < t.len() {
                    cut.push('…');
                }
                Some(Step::Text(cut))
            }
            Some("tool_use") => tool_summary(b, 160).map(Step::Tool),
            _ => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_counts_each_message_once_and_keeps_the_last_tool() {
        let mut p = Progress::default();
        let lines = [
            r#"{"type":"assistant","message":{"id":"m1","usage":{"input_tokens":3,"output_tokens":1,"cache_read_input_tokens":500}}}"#,
            r#"{"type":"assistant","message":{"id":"m1","usage":{"input_tokens":3,"output_tokens":7},"content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"df -h\nmore"}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":"ok"}]}}"#,
            r#"{"type":"assistant","message":{"id":"m2","usage":{"input_tokens":5,"output_tokens":5,"cache_creation_input_tokens":10},"content":[{"type":"text","text":"hi"}]}}"#,
        ];
        for l in lines {
            p.see(l.as_bytes(), &parse_line(l.as_bytes()));
        }
        // m1 at its largest (10) plus m2 (20); cache reads do not count.
        assert_eq!(p.tokens, 30);
        assert_eq!(p.tool.as_deref(), Some("Bash(df -h)"));
        let long = format!(
            r#"{{"type":"assistant","message":{{"id":"m3","content":[{{"type":"tool_use","id":"t2","name":"Read","input":{{"file_path":"{}"}}}},{{"type":"tool_use","id":"t3","name":"TodoWrite","input":{{}}}}]}}}}"#,
            "x".repeat(80)
        );
        p.see(long.as_bytes(), &parse_line(long.as_bytes()));
        assert_eq!(p.tool.as_deref(), Some("TodoWrite"));
    }

    #[test]
    fn steps_are_the_text_and_tool_blocks_of_assistant_lines() {
        let line = r#"{"type":"assistant","message":{"id":"m1","content":[{"type":"thinking","thinking":"hm"},{"type":"text","text":"  Let me look.  "},{"type":"tool_use","id":"t1","name":"Grep","input":{"pattern":"fn main","path":"src"}},{"type":"text","text":" "}]}}"#;
        assert_eq!(
            steps(line.as_bytes()),
            vec![Step::Text("Let me look.".into()), Step::Tool("Grep(fn main)".into())]
        );
        let result = r#"{"type":"result","subtype":"success","result":"done"}"#;
        assert!(steps(result.as_bytes()).is_empty());
        assert!(steps(b"not json").is_empty());
        let long = format!(
            r#"{{"type":"assistant","message":{{"content":[{{"type":"text","text":"{}"}}]}}}}"#,
            "ä".repeat(5000)
        );
        let got = steps(long.as_bytes());
        let [Step::Text(t)] = got.as_slice() else {
            panic!("one text step: {got:?}")
        };
        assert_eq!(t.chars().count(), STEP_TEXT_CHARS + 1);
        assert!(t.ends_with('…'));
    }

    #[test]
    fn steps_read_the_real_cli_stream() {
        let all: Vec<Step> = include_str!("../../fake-claude/fixtures/real/tool_call.jsonl")
            .lines()
            .flat_map(|l| steps(l.as_bytes()))
            .collect();
        assert!(all.contains(&Step::Tool("Bash(echo hi)".into())), "{all:?}");
    }

    #[test]
    fn progress_reads_the_real_cli_stream() {
        let mut p = Progress::default();
        for l in include_str!("../../fake-claude/fixtures/real/tool_call.jsonl").lines() {
            p.see(l.as_bytes(), &parse_line(l.as_bytes()));
        }
        assert!(p.tokens > 0, "{}", p.tokens);
        assert_eq!(p.tool.as_deref(), Some("Bash(echo hi)"));
    }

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
        // input 2 + output 4 + cache writes 19991 (cache reads of 24079 do not count).
        assert_eq!(r.budget_tokens(), 19_997);
        assert_eq!(r.main_model().as_deref(), Some("claude-haiku-5-5"));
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
        // An aborted turn's result reports no usage, but the streamed message does.
        let aborted = events(include_str!("../../fake-claude/fixtures/real/sigint_midturn.jsonl"));
        assert_eq!(last_result(&aborted).budget_tokens(), 0);
        assert!(
            aborted
                .iter()
                .any(|e| matches!(e, StreamEvent::Assistant { usage: Some((_, n)), .. } if *n > 0))
        );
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
    fn a_replayed_user_message_keeps_its_uuid_and_text() {
        let ev = parse_line(
            br#"{"type":"user","message":{"role":"user","content":"hi"},"uuid":"u1","isReplay":true,"session_id":"s"}"#,
        );
        assert_eq!(
            ev,
            StreamEvent::UserText {
                uuid: Some("u1".into()),
                text: Some("hi".into())
            }
        );
        let blocks = parse_line(
            br#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"a"},{"type":"text","text":"b"}]}}"#,
        );
        assert_eq!(
            blocks,
            StreamEvent::UserText {
                uuid: None,
                text: Some("ab".into())
            }
        );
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
        // Cut-off lines still close their tool calls and report a successful result.
        let huge = "x".repeat(2 << 20);
        let user = format!(
            r#"{{"type":"user","message":{{"role":"user","content":[{{"tool_use_id":"toolu_1","type":"tool_result","content":"{huge}"}}]}}}}"#
        );
        assert_eq!(
            parse_line(user.as_bytes()),
            StreamEvent::User {
                tool_results: vec!["toolu_1".into()]
            }
        );
        let result = format!(r#"{{"type":"result","subtype":"success","is_error":false,"result":"{huge}"}}"#);
        assert!(matches!(parse_line(result.as_bytes()), StreamEvent::Result(r) if r.is_success()));
        let umlauts = format!(r#"{{"type":"user","x":"{}"}}"#, "ü".repeat(1 << 20));
        assert!(
            matches!(parse_line(umlauts.as_bytes()), StreamEvent::User { .. }),
            "cut inside a character"
        );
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
        // The CLI retries on its own: stopping the run and pausing the credential for one 429
        // held up every run of the company for 15 minutes.
        let ev = parse_line(br#"{"type":"system","subtype":"api_retry","error":"rate_limit","error_status":429}"#);
        assert_eq!(
            ev,
            StreamEvent::RateLimit {
                limited: false,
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
