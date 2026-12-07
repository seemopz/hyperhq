//! How long people wait for chat answers (`hyperhq admin chat-timings`), read from what chat runs
//! already store: the person's messages, the run's protocol lines with the time each arrived, and
//! the figures the CLI puts on every `result` line (`ttft_ms`, `duration_ms`, `num_turns`). Runs
//! since migration 044 add when their process started (`spawned_ms`) and their effort.
//!
//! One answer is one `result` line. It answers the person's earliest message not yet answered
//! that was sent before the CLI began the turn (its `system/init` line); later messages wait for
//! the next turn, so their wait includes the queue.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use rusqlite::{Connection, OpenFlags, params};
use serde_json::Value;

/// How long before its run row a message counts as the one that started the process (it is
/// stored just before the row).
const SLACK_MS: i64 = 5_000;

#[derive(Debug, Clone, PartialEq)]
pub struct Turn {
    pub run_id: String,
    pub agent: String,
    pub effort: Option<String>,
    pub model: Option<String>,
    /// The first answer of a fresh process: the process was started for this message.
    pub cold: bool,
    /// The person's message this answer is the first reply to.
    pub sent_ms: i64,
    /// The process started, after the setup (cold answers of runs since migration 044).
    pub spawned_ms: Option<i64>,
    /// The CLI began the turn (its `init` line).
    pub begun_ms: Option<i64>,
    /// The answer arrived (the `result` line).
    pub answer_ms: i64,
    /// The CLI's own figures for the turn.
    pub ttft_ms: Option<i64>,
    pub duration_ms: Option<i64>,
    /// Model calls in the turn (more than one: the agent used tools).
    pub calls: Option<i64>,
    pub output_tokens: Option<i64>,
}

impl Turn {
    /// The message → the answer: what the person waits.
    pub fn wait(&self) -> i64 {
        self.answer_ms - self.sent_ms
    }

    /// The message → the CLI begins the turn (cold: setup and CLI start; warm: the queue).
    pub fn start(&self) -> Option<i64> {
        self.begun_ms.map(|b| b - self.sent_ms)
    }

    /// The message → the process started (cold answers only).
    pub fn setup(&self) -> Option<i64> {
        self.spawned_ms.filter(|_| self.cold).map(|s| s - self.sent_ms)
    }

    /// The turn after its first token: what word-by-word output could show earlier (all of it for
    /// an answer without tools).
    pub fn rest(&self) -> Option<i64> {
        Some(self.duration_ms? - self.ttft_ms?).filter(|r| *r >= 0)
    }
}

struct Run {
    id: String,
    chat_id: String,
    agent: String,
    effort: Option<String>,
    model: Option<String>,
    started_ms: i64,
    spawned_ms: Option<i64>,
}

/// The answers of chat runs started since `since_ms`, oldest first.
pub fn turns(c: &Connection, since_ms: i64) -> anyhow::Result<Vec<Turn>> {
    let runs: Vec<Run> = c
        .prepare(
            "SELECT r.id, r.chat_id, a.name, r.effort, r.model, r.started_ms, r.spawned_ms
             FROM runs r JOIN agents a ON a.id=r.agent_id
             WHERE r.kind='chat' AND r.chat_id IS NOT NULL AND r.started_ms>=?1
             ORDER BY r.started_ms, r.id",
        )?
        .query_map([since_ms], |r| {
            Ok(Run {
                id: r.get(0)?,
                chat_id: r.get(1)?,
                agent: r.get(2)?,
                effort: r.get(3)?,
                model: r.get(4)?,
                started_ms: r.get(5)?,
                spawned_ms: r.get(6)?,
            })
        })?
        .collect::<Result<_, _>>()?;
    let mut out = Vec::new();
    for run in runs {
        let lines: Vec<(i64, String)> = c
            .prepare(
                "SELECT ts_ms, event FROM run_events
                 WHERE run_id=?1 AND json_valid(event) AND json_extract(event, '$.type') IN ('system', 'result')
                 ORDER BY seq",
            )?
            .query_map([&run.id], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?;
        let Some(last) = lines.last().map(|l| l.0) else {
            continue;
        };
        let sent: Vec<i64> = c
            .prepare(
                "SELECT created_ms FROM chat_messages
                 WHERE chat_id=?1 AND role='user' AND created_ms BETWEEN ?2 AND ?3 ORDER BY created_ms, id",
            )?
            .query_map(params![run.chat_id, run.started_ms - SLACK_MS, last], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        pair(&run, &lines, &sent, &mut out);
    }
    Ok(out)
}

/// Matches the run's answers to the messages they reply to.
fn pair(run: &Run, lines: &[(i64, String)], sent: &[i64], out: &mut Vec<Turn>) {
    let (mut next, mut begun, mut answers) = (0usize, None, 0usize);
    for (at, line) in lines {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let num = |k: &str| v.get(k).and_then(Value::as_i64);
        match v.get("type").and_then(Value::as_str) {
            Some("system") if v.get("subtype").and_then(Value::as_str) == Some("init") => {
                begun.get_or_insert(*at);
            }
            Some("result") => {
                let duration = num("duration_ms");
                // Without an `init` line the turn began `duration_ms` before its result.
                let began = begun.take().or(duration.map(|d| at - d)).unwrap_or(*at);
                let first = next;
                while next < sent.len() && sent[next] <= began {
                    next += 1;
                }
                if next > first {
                    out.push(Turn {
                        run_id: run.id.clone(),
                        agent: run.agent.clone(),
                        effort: run.effort.clone(),
                        model: run.model.clone(),
                        cold: answers == 0,
                        sent_ms: sent[first],
                        spawned_ms: run.spawned_ms,
                        begun_ms: Some(began).filter(|b| b != at),
                        answer_ms: *at,
                        ttft_ms: num("ttft_ms"),
                        duration_ms: duration,
                        calls: num("num_turns"),
                        output_tokens: v.pointer("/usage/output_tokens").and_then(Value::as_i64),
                    });
                }
                answers += 1;
            }
            _ => {}
        }
    }
}

/// The value at percentile `p` (nearest rank) of `v`, sorted in place.
fn percentile(v: &mut [i64], p: usize) -> Option<i64> {
    if v.is_empty() {
        return None;
    }
    v.sort_unstable();
    let rank = (p * v.len()).div_ceil(100).max(1);
    Some(v[rank - 1])
}

fn secs(ms: Option<i64>) -> String {
    ms.map_or("-".into(), |ms| format!("{:.1}s", ms as f64 / 1000.0))
}

fn row(out: &mut String, label: &str, turns: &[&Turn]) {
    let col = |f: &dyn Fn(&Turn) -> Option<i64>, p: usize| {
        let mut v: Vec<i64> = turns.iter().filter_map(|t| f(t)).collect();
        secs(percentile(&mut v, p))
    };
    let _ = writeln!(
        out,
        "{label:<36} {:>7} {:>8} {:>8} {:>9} {:>9} {:>8} {:>8}",
        turns.len(),
        col(&|t| Some(t.wait()), 50),
        col(&|t| Some(t.wait()), 90),
        col(&Turn::start, 50),
        col(&Turn::setup, 50),
        col(&|t| t.ttft_ms, 50),
        col(&Turn::rest, 50),
    );
}

/// The summary: medians and 90th percentiles over all answers, cold and warm ones, and per
/// agent with its effort and model; with `each`, one line per answer after it.
pub fn report(turns: &[Turn], days: u32, each: bool) -> String {
    let mut out = String::new();
    let runs: std::collections::HashSet<&str> = turns.iter().map(|t| t.run_id.as_str()).collect();
    let _ = writeln!(
        out,
        "Chat answers in the last {days} days: {} in {} processes\n",
        turns.len(),
        runs.len()
    );
    if turns.is_empty() {
        return out;
    }
    let _ = writeln!(
        out,
        "{:<36} {:>7} {:>8} {:>8} {:>9} {:>9} {:>8} {:>8}",
        "", "answers", "wait p50", "wait p90", "start p50", "setup p50", "ttft p50", "rest p50"
    );
    let all: Vec<&Turn> = turns.iter().collect();
    row(&mut out, "all", &all);
    let (cold, warm): (Vec<&Turn>, Vec<&Turn>) = all.iter().partition(|t| t.cold);
    row(&mut out, "cold (process started for it)", &cold);
    row(&mut out, "warm (process already running)", &warm);
    let mut by_agent: BTreeMap<String, Vec<&Turn>> = BTreeMap::new();
    for t in turns {
        let key = format!(
            "@{} {} {}",
            t.agent,
            t.effort.as_deref().unwrap_or("?"),
            t.model.as_deref().unwrap_or("?")
        );
        by_agent.entry(key).or_default().push(t);
    }
    for (key, ts) in &by_agent {
        row(&mut out, key, ts);
    }
    out.push_str(
        "\nwait:  the message → the answer (what the person waits)\n\
         start: the message → the CLI begins the turn (cold: setup and CLI start; warm: queue)\n\
         setup: the message → the process started (cold, runs since this version only)\n\
         ttft:  the CLI's time to the turn's first token\n\
         rest:  the turn after its first token (word-by-word output could show it earlier)\n\
         effort ? = run from before this version\n",
    );
    if each {
        out.push_str("\nwhen (UTC)\tagent\teffort\tmodel\tcold\twait\tstart\tsetup\tttft\trest\tcalls\tout tokens\n");
        for t in turns {
            let when = chrono::DateTime::from_timestamp_millis(t.sent_ms)
                .map_or_else(String::new, |d| d.format("%Y-%m-%d %H:%M:%S").to_string());
            let _ = writeln!(
                out,
                "{when}\t@{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
                t.agent,
                t.effort.as_deref().unwrap_or("?"),
                t.model.as_deref().unwrap_or("?"),
                if t.cold { "cold" } else { "warm" },
                secs(Some(t.wait())),
                secs(t.start()),
                secs(t.setup()),
                secs(t.ttft_ms),
                secs(t.rest()),
                t.calls.map_or("-".into(), |n| n.to_string()),
                t.output_tokens.map_or("-".into(), |n| n.to_string()),
            );
        }
    }
    out
}

/// `hyperhq admin chat-timings`: opens the company database read-only (the worker keeps running).
pub fn admin(cfg: &crate::config::Config, company: &str, days: u32, each: bool) -> anyhow::Result<String> {
    crate::config::validate_slug(company)?;
    let path = cfg.company_db(company);
    let c = Connection::open_with_flags(
        &path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| anyhow::anyhow!("opening {}: {e}", path.display()))?;
    c.busy_timeout(std::time::Duration::from_secs(5))?;
    let version: usize = c.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))? as usize;
    anyhow::ensure!(
        version >= crate::db::COMPANY_MIGRATIONS.len(),
        "the company database is older than this binary; restart its worker first"
    );
    let since = crate::db::now_ms() - i64::from(days) * 86_400_000;
    Ok(report(&turns(&c, since)?, days, each))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{COMPANY_MIGRATIONS, open_memory};

    fn db() -> Connection {
        let c = open_memory(COMPANY_MIGRATIONS).unwrap();
        c.execute_batch(
            "INSERT INTO agents(id, name, model, effort, prompt, config, created_ms, department_id)
               SELECT 'a', 'nova', 'm', 'high', '', '{}', 0, id FROM departments LIMIT 1;
             INSERT INTO chats(id, agent_id, created_by, created_ms, updated_ms) VALUES('c', 'a', 'u', 0, 0);",
        )
        .unwrap();
        c
    }

    fn run(c: &Connection, id: &str, started: i64, spawned: Option<i64>, effort: Option<&str>) {
        c.execute(
            "INSERT INTO runs(id, agent_id, kind, trigger, status, attempt, not_before_ms, started_ms, created_ms,
                              chat_id, spawned_ms, effort, model)
             VALUES(?1, 'a', 'chat', 'chat', 'finished', 1, 0, ?2, ?2, 'c', ?3, ?4, 'claude-x')",
            params![id, started, spawned, effort],
        )
        .unwrap();
    }

    fn msg(c: &Connection, at: i64) {
        c.execute(
            "INSERT INTO chat_messages(id, chat_id, role, author_id, body, created_ms) VALUES(?1, 'c', 'user', 'u', 'hi', ?2)",
            params![crate::db::new_id(), at],
        )
        .unwrap();
    }

    fn line(c: &Connection, run: &str, seq: i64, at: i64, event: &str) {
        crate::worker::store::insert_event(c, run, seq as u64, at, event).unwrap();
    }

    const INIT: &str = r#"{"type":"system","subtype":"init","session_id":"s"}"#;

    fn result(ttft: i64, duration: i64) -> String {
        format!(
            r#"{{"type":"result","subtype":"success","is_error":false,"result":"ok","ttft_ms":{ttft},"duration_ms":{duration},"num_turns":1,"usage":{{"output_tokens":7}}}}"#
        )
    }

    #[test]
    fn answers_pair_with_their_messages() {
        let c = db();
        // Cold: the message at 1000, the process at 3000, the CLI's turn at 6000, the answer at 9000.
        msg(&c, 1_000);
        run(&c, "r1", 1_001, Some(3_000), Some("high"));
        line(&c, "r1", 1, 6_000, INIT);
        line(
            &c,
            "r1",
            2,
            7_000,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"x"}]}}"#,
        );
        line(&c, "r1", 3, 9_000, &result(2_000, 3_000));
        // Warm: two messages, the second sent while the first is answered, so it waits for it.
        msg(&c, 20_000);
        line(&c, "r1", 4, 20_010, INIT);
        msg(&c, 21_000);
        line(&c, "r1", 5, 24_000, &result(1_000, 4_000));
        line(&c, "r1", 6, 24_010, INIT);
        line(&c, "r1", 7, 26_000, &result(500, 2_000));
        // A line cut off by the cap is skipped, not an error.
        line(&c, "r1", 8, 26_500, r#"{"type":"result","#);

        let t = turns(&c, 0).unwrap();
        assert_eq!(t.len(), 3);
        assert!(t[0].cold && !t[1].cold && !t[2].cold);
        assert_eq!(
            (t[0].wait(), t[0].start(), t[0].setup(), t[0].ttft_ms, t[0].rest()),
            (8_000, Some(5_000), Some(2_000), Some(2_000), Some(1_000))
        );
        assert_eq!(
            (t[0].effort.as_deref(), t[0].model.as_deref()),
            (Some("high"), Some("claude-x"))
        );
        assert_eq!((t[0].calls, t[0].output_tokens), (Some(1), Some(7)));
        assert_eq!((t[1].sent_ms, t[1].wait(), t[1].setup()), (20_000, 4_000, None));
        assert_eq!((t[2].sent_ms, t[2].wait(), t[2].start()), (21_000, 5_000, Some(3_010)));
        assert!(
            turns(&c, 2_000).unwrap().is_empty(),
            "runs started before `since` are left out"
        );
    }

    #[test]
    fn older_runs_without_init_or_spawn_still_count() {
        let c = db();
        msg(&c, 100);
        msg(&c, 900); // a message the run's process never saw: before its slack
        run(&c, "old", 10_000, None, None);
        msg(&c, 9_000);
        line(&c, "old", 1, 15_000, &result(1_000, 4_000));
        // An answer nothing asked for (the history line of a resumed process) is not a turn.
        line(&c, "old", 2, 16_000, &result(100, 200));
        let t = turns(&c, 0).unwrap();
        assert_eq!(t.len(), 1);
        assert_eq!((t[0].sent_ms, t[0].start(), t[0].setup()), (9_000, Some(2_000), None));
        assert_eq!(t[0].effort, None);
    }

    #[test]
    fn report_groups_cold_warm_and_agents() {
        let t = |cold: bool, wait: i64, effort: Option<&str>| Turn {
            run_id: if cold { "r1" } else { "r2" }.into(),
            agent: "nova".into(),
            effort: effort.map(Into::into),
            model: Some("claude-x".into()),
            cold,
            sent_ms: 0,
            spawned_ms: cold.then_some(1_500),
            begun_ms: Some(2_000),
            answer_ms: wait,
            ttft_ms: Some(1_000),
            duration_ms: Some(1_500),
            calls: Some(1),
            output_tokens: Some(5),
        };
        let turns = [
            t(true, 9_000, Some("high")),
            t(false, 3_000, Some("high")),
            t(false, 4_000, None),
        ];
        let r = report(&turns, 7, true);
        assert!(
            r.starts_with("Chat answers in the last 7 days: 3 in 2 processes\n"),
            "{r}"
        );
        let line = |label: &str| {
            r.lines()
                .find(|l| l.starts_with(label))
                .unwrap()
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        };
        assert_eq!(line("all "), "all 3 4.0s 9.0s 2.0s 1.5s 1.0s 0.5s");
        assert_eq!(
            line("cold "),
            "cold (process started for it) 1 9.0s 9.0s 2.0s 1.5s 1.0s 0.5s"
        );
        assert_eq!(
            line("warm "),
            "warm (process already running) 2 3.0s 4.0s 2.0s - 1.0s 0.5s"
        );
        assert_eq!(
            line("@nova high"),
            "@nova high claude-x 2 3.0s 9.0s 2.0s 1.5s 1.0s 0.5s"
        );
        assert_eq!(line("@nova ?"), "@nova ? claude-x 1 4.0s 4.0s 2.0s - 1.0s 0.5s");
        assert!(
            r.contains("1970-01-01 00:00:00\t@nova\thigh\tclaude-x\tcold\t9.0s\t2.0s\t1.5s\t1.0s\t0.5s\t1\t5\n"),
            "{r}"
        );
        assert_eq!(
            report(&[], 7, true),
            "Chat answers in the last 7 days: 0 in 0 processes\n\n"
        );
    }

    #[test]
    fn percentile_is_nearest_rank() {
        assert_eq!(percentile(&mut [], 50), None);
        assert_eq!(percentile(&mut [5], 90), Some(5));
        assert_eq!(percentile(&mut [4, 1, 3, 2], 50), Some(2));
        assert_eq!(percentile(&mut (1..=10).collect::<Vec<_>>(), 90), Some(9));
    }
}
