//! HyperGate (§8.11): `server_read`, `server_run` and `server_session` go to the gate named
//! `hypergate` over version 2 of `docs/approval-gate-interface.md`. The call waits like
//! `request_sudo`; without a final state in time the task is parked in the gate machinery
//! (`gates::poll_loop`). A session's private key stays here (`key_secret`); the agent gets an
//! `ssh -F` line (`session_ssh`).

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};

use super::api::{ApiError, ApiResult, WorkerState, db, task_or_404};
use super::audit::Who;
use super::gates::{self, Gate};
use super::hosts::{self, Host};
use super::mcp::RunCaller;
use super::scheduler::Scheduler;
use super::secrets::Vault;
use super::store;
use crate::db::now_ms;
use crate::run::outcome::StopReason;

pub const GATE: &str = "hypergate";
/// The credential kind of an approved session.
pub const SESSION: &str = "ssh-session";
/// The local copy of what runs (`gate_requests.detail`); the gate always gets all of it.
const DETAIL_MAX: usize = 4000;
/// How long a decided answer the agent never got is handed out again to the same call; later the
/// call is a new request.
const REUSE_MS: i64 = 15 * 60_000;
/// How long past the wait a call holds its request from the poll loop: longer than the last
/// submit or state call (15 s client timeout) that starts before the deadline.
const HOLD_EXTRA: Duration = Duration::from_secs(30);

/// The v2 fields of `server_read`.
pub fn read_fields(args: &Value) -> ApiResult<Value> {
    let name = text(args, "name").ok_or_else(|| ApiError::BadRequest("`name` is required".into()))?;
    let mut fields = json!({"kind": "read", "name": name});
    match args.get("args") {
        None | Some(Value::Null) => {}
        Some(a) if a.as_object().is_some_and(|o| o.values().all(Value::is_string)) => fields["args"] = a.clone(),
        Some(_) => return Err(ApiError::BadRequest("`args` maps names to text values".into())),
    }
    Ok(fields)
}

/// The v2 fields of `server_run`: exactly one of `command`, `script` or `routine`. A routine is
/// free, so it takes no free text: its `reason` is not sent.
pub fn run_fields(args: &Value) -> ApiResult<Value> {
    let reason = || text(args, "reason").ok_or_else(|| ApiError::BadRequest("`reason` is required".into()));
    match (text(args, "command"), text(args, "script"), text(args, "routine")) {
        (None, None, Some(r)) => Ok(json!({"kind": "routine", "name": r})),
        (Some(c), None, None) => Ok(json!({"kind": "command", "command": c, "reason": reason()?})),
        (None, Some(s), None) => Ok(json!({"kind": "command", "script": s, "reason": reason()?})),
        _ => Err(ApiError::BadRequest(
            "Give exactly one of `command`, `script` or `routine`.".into(),
        )),
    }
}

/// The v2 fields of `server_session`; `request` adds the public key.
pub fn session_fields(args: &Value) -> ApiResult<Value> {
    let reason = text(args, "reason").ok_or_else(|| ApiError::BadRequest("`reason` is required".into()))?;
    let minutes = match args.get("minutes") {
        None | Some(Value::Null) => 30,
        Some(m) => m
            .as_u64()
            .filter(|m| (1..=120).contains(m))
            .ok_or_else(|| ApiError::BadRequest("`minutes` is a whole number from 1 to 120".into()))?,
    };
    Ok(json!({"kind": "session", "minutes": minutes, "reason": reason}))
}

/// The secret holding the private key of session request `id`: worker-only
/// (`gates::is_gate_secret`), gone with the credential or at once without one.
pub fn key_secret(id: &str) -> String {
    format!("gate-key:{id}")
}

/// The longest a session's key and credential are kept, whatever the gate says: 120 minutes and
/// some slack for the gate's clock (`gates::apply`).
pub const SESSION_MAX_MS: i64 = 130 * 60_000;

/// What HyperGate hands out for an approved session (`credential.value`). Its `name` is not used:
/// the ssh alias is the target the agent asked for.
#[derive(Deserialize)]
struct SessionCredential {
    user: String,
    host: String,
    port: u16,
    host_key: String,
}

/// Writes the ssh files of approved session `req` into `<private>/hg-<id>/` and returns the line
/// the agent runs commands with: `ssh -F '<cfg>' <target>`. Only while the target is still one of
/// the agent's servers. The gate's values go into an ssh config, so anything but the expected
/// shapes is refused before a file is written.
pub fn session_ssh(
    c: &Connection,
    vault: &Vault,
    req: &gates::Request,
    private: &Path,
    who: Who,
) -> anyhow::Result<String> {
    ensure!(req.expires_ms.is_some_and(|e| e > now_ms()), "the session has ended");
    let cred = vault
        .read(c, &gates::credential_secret(&req.id), who)?
        .context("the session has ended")?;
    let body: Option<String> = c.query_row("SELECT body FROM gate_requests WHERE id=?1", [&req.id], |r| r.get(0))?;
    let target = body
        .as_deref()
        .and_then(|b| serde_json::from_str::<Value>(b).ok())
        .and_then(|b| b["target"].as_str().map(str::to_owned))
        .context("the request names no server")?;
    // The alias is an argument of `ssh`: never an option.
    ensure!(
        hosts::valid_label(&target) && !target.starts_with('-'),
        "strange server name {target:?}"
    );
    ensure!(
        servers(c, &req.agent_id)?.contains(&target),
        "{target} is no longer one of your servers"
    );
    let s: SessionCredential = serde_json::from_str(&cred).context("HyperGate's session credential is malformed")?;
    let hex8 = |h: &str| h.len() == 8 && h.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    ensure!(
        s.user.strip_prefix("hg-s-").is_some_and(hex8),
        "HyperGate sent a strange user"
    );
    ensure!(
        !s.host.is_empty()
            && !s.host.starts_with('-')
            && s.host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b':' | b'-')),
        "HyperGate sent a strange host"
    );
    ensure!(s.port != 0, "HyperGate sent port 0");
    ensure!(
        s.host_key.strip_prefix("ssh-ed25519 ").is_some_and(|k| {
            !k.is_empty()
                && k.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
        }),
        "HyperGate sent a strange host key"
    );
    let key = vault
        .read(c, &key_secret(&req.id), who)?
        .context("the session's key is gone")?;
    let host = Host {
        name: target.clone(),
        target: Some(format!("{}@{}", s.user, s.host)),
        port: s.port,
        public_key: None,
        host_keys: vec![s.host_key],
        labels: vec![],
        max_runs: 1,
        paused: false,
    };
    // Made when the run starts and dropped when it ends: never made again here, with a key in it.
    ensure!(private.is_dir(), "this run has ended");
    // The run can write its private dir and could plant a link at `hg-<id>`. The files are made in
    // a sibling no run sees; whatever is at `hg-<id>` is removed first (`remove_dir_all` removes a
    // link, not what it points to), and the rename fails rather than write through anything
    // planted since (a link or file: ENOTDIR, a filled dir: ENOTEMPTY).
    let dir = private.join(format!("hg-{}", req.id));
    let stage = private.with_file_name(format!("hg-stage-{}", crate::db::new_id()));
    let moved = (|| {
        let cfg = hosts::write_ssh_files(&stage, &dir, &[(target.clone(), host, key)])?;
        let _ = std::fs::remove_dir_all(&dir).or_else(|_| std::fs::remove_file(&dir));
        std::fs::rename(&stage, &dir)?;
        anyhow::Ok(cfg)
    })();
    if moved.is_err() {
        let _ = std::fs::remove_dir_all(&stage);
    }
    Ok(format!("{} {target}", hosts::ssh_command(&moved?)))
}

/// What the agent learns of an approved session (`session` in the answer and in `get_approval`);
/// `None` for anything else.
/// `private` is `None` for a run that may not use a session: on a runner (the files are on the
/// server) or not on its own task (`RunCaller::may_use_servers`).
pub fn session_answer(
    c: &Connection,
    vault: Option<&Vault>,
    req: &gates::Request,
    private: Option<&Path>,
    who: Who,
) -> Option<Value> {
    if req.state != "approved" || req.credential_kind.as_deref() != Some(SESSION) {
        return None;
    }
    let ssh = private
        .context("only a run on the server that works on its own task can use a session")
        .and_then(|p| Ok((vault.context("this worker has no secret store")?, p)))
        .and_then(|(v, p)| session_ssh(c, v, req, p, who));
    Some(match ssh {
        Ok(ssh) => json!({
            "ssh": ssh, "expires_ms": req.expires_ms,
            "note": format!("A user with full sudo (in effect root) until expires_ms. Run one command per call: {ssh} '<command>' \
                     (there is no interactive shell; every command is logged). Never print the key files."),
        }),
        Err(e) => json!({"error": format!("{e:#}")}),
    })
}

fn text(args: &Value, key: &str) -> Option<String> {
    args.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
}

/// `action` and `detail` of the local row: `<kind> on <target>` and what runs.
fn describe(target: &str, f: &Value) -> (String, String) {
    let kind = f["kind"].as_str().unwrap_or_default();
    let name = f["name"].as_str().unwrap_or_default();
    let detail = match (kind, f["command"].as_str(), f["script"].as_str()) {
        (_, Some(c), _) => c.to_owned(),
        (_, _, Some(s)) => format!("script, {} bytes", s.len()),
        ("read", ..) if f.get("args").is_some() => format!("{name} {}", f["args"]),
        ("session", ..) => format!("{} minutes with full sudo (in effect root)", f["minutes"]),
        _ => name.to_owned(),
    };
    let mut end = detail.len().min(DETAIL_MAX);
    while !detail.is_char_boundary(end) {
        end -= 1;
    }
    (format!("{kind} on {target}"), detail[..end].to_owned())
}

/// The agent's `servers`, read only where they matter.
pub fn servers(c: &Connection, agent_id: &str) -> anyhow::Result<Vec<String>> {
    Ok(super::agents::doc_of(c, agent_id)?
        .map(|d| d.front.servers)
        .unwrap_or_default())
}

/// What a call finds for its request.
enum Found {
    /// Decided, and the agent does not have it yet: handed out again, nothing is sent.
    Decided(String, Value),
    /// Sent or to be sent: `gate_id` is `None` until the gate has taken it.
    Waiting {
        id: String,
        body: Value,
        gate_id: Option<String>,
    },
}

/// Submits `fields` for `target` and waits for the outcome, like `request_sudo`. The same call
/// again, until its answer is delivered (`delivered`), picks up the same request: a request id
/// reaches the gate once, and what it asks for runs at most once. A session gets a fresh key pair
/// with its request (kept only if the call makes a new one): the gate gets the public half.
pub async fn request(st: &WorkerState, caller: &RunCaller, target: String, fields: Value) -> ApiResult<Value> {
    let session = fields["kind"] == "session";
    // A runner's run could not use the ssh files, which are on the server (as for `hosts:`).
    if !caller.may_use_servers() || (session && caller.runner.is_some()) {
        return Err(ApiError::Forbidden);
    }
    let (action, detail) = describe(&target, &fields);
    // serde_json sorts keys: equal calls give equal keys.
    let key = json!({"target": target, "fields": fields}).to_string();
    let held = now_ms() + (st.sudo_wait + HOLD_EXTRA).as_millis() as i64;
    let pair = if session {
        let tmp = st.sched.run_private_dir(&format!("keygen-{}", crate::db::new_id()));
        let (private, public) = hosts::generate_key(Path::new("ssh-keygen"), &tmp, "hyperhq-session")
            .await
            .map_err(ApiError::Internal)?;
        // The gate takes exactly `ssh-ed25519 <key>`, without the comment.
        Some((private, public.split_whitespace().take(2).collect::<Vec<_>>().join(" ")))
    } else {
        None
    };
    let private_dir = st.sched.run_private_dir(&caller.run_id);
    let (c2, vault, company, a2) = (
        caller.clone(),
        st.sched.vault().cloned(),
        st.company.clone(),
        action.clone(),
    );
    let (gate, token, found) = db(st, move |c| {
        if !servers(c, &c2.agent_id)?.contains(&target) {
            return Err(ApiError::Forbidden);
        }
        let gate = gates::get(c, GATE)?
            .ok_or_else(|| ApiError::BadRequest(format!("no approval gate named {GATE} is set up")))?;
        let token = gates::token(c, vault.as_deref(), &gate).map_err(|e| ApiError::BadRequest(format!("{e:#}")))?;
        let tx = c.transaction()?;
        let mut old: Option<(String, String, String, String, Option<i64>)> = tx
            .query_row(
                "SELECT id, state, gate_id, body, decided_ms FROM gate_requests
                 WHERE gate=?1 AND agent_id=?2 AND task_id=?3 AND key=?4 ORDER BY created_ms DESC LIMIT 1",
                params![GATE, c2.agent_id, c2.task_id, key],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?;
        // An old answer is stale: the same call runs again.
        if let Some((id, .., Some(decided))) = &old
            && *decided < now_ms() - REUSE_MS
        {
            tx.execute("UPDATE gate_requests SET key=NULL WHERE id=?1", [id])?;
            old = None;
        }
        let found = match old {
            Some((id, state, ..)) if state != "pending" => {
                let v = answer(&tx, vault.as_deref(), &id, &private_dir, c2.actor().who())?;
                Found::Decided(id, v)
            }
            Some((id, _, gate_id, body, _)) => {
                tx.execute(
                    "UPDATE gate_requests SET held_until_ms=?2 WHERE id=?1",
                    params![id, held],
                )?;
                Found::Waiting {
                    id,
                    body: serde_json::from_str(&body).map_err(anyhow::Error::from)?,
                    gate_id: Some(gate_id).filter(|g| !g.is_empty()),
                }
            }
            None => {
                let title = task_or_404(&tx, &c2.task_id)?.title;
                let id = gates::insert(&tx, GATE, &c2.task_id, &c2.agent_id, &a2, &detail)
                    .map_err(|e| ApiError::BadRequest(format!("{e:#}")))?;
                let mut body = fields;
                body["request_id"] = json!(id);
                body["target"] = json!(target);
                body["company"] = json!(company);
                body["agent"] = json!(c2.agent_name);
                body["task"] = json!({"id": c2.task_id, "title": title});
                if let Some((private, public)) = pair {
                    let v = vault
                        .as_deref()
                        .ok_or_else(|| ApiError::BadRequest("this worker has no secret store".into()))?;
                    v.put(&tx, &key_secret(&id), &private, Who::SYSTEM)?;
                    body["public_key"] = json!(public);
                }
                tx.execute(
                    "UPDATE gate_requests SET held_until_ms=?2, key=?3, body=?4 WHERE id=?1",
                    params![id, held, key, body.to_string()],
                )?;
                Found::Waiting {
                    id,
                    body,
                    gate_id: None,
                }
            }
        };
        tx.commit()?;
        Ok((gate, token, found))
    })
    .await?;
    let (id, body, gate_id) = match found {
        Found::Decided(id, v) => return Ok(json!({"text": v, "ack": id})),
        Found::Waiting { id, body, gate_id } => (id, body, gate_id),
    };
    // A task of its own: a dropped connection must not leave the request half sent or half parked.
    let job = Sent {
        sched: st.sched.clone(),
        caller: caller.clone(),
        gate,
        token,
        id,
        body,
        gate_id,
        action,
    };
    tokio::spawn(job.run(st.sudo_wait)).await.map_err(anyhow::Error::from)?
}

/// The answer to a decided request, as the tool returns it; an approved session's ssh files are
/// written into `private`, the asking run's private dir.
fn answer(c: &Connection, vault: Option<&Vault>, id: &str, private: &Path, who: Who) -> anyhow::Result<Value> {
    let (state, reason, result): (String, Option<String>, Option<String>) = c.query_row(
        "SELECT state, reason, result FROM gate_requests WHERE id=?1",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    let r: Option<gates::GateResult> = result.as_deref().map(serde_json::from_str).transpose()?;
    let r = r.as_ref();
    let mut v = json!({
        "state": state, "reason": reason,
        "exit_code": r.and_then(|r| r.exit_code), "output": r.map(|r| r.output.as_str()),
        "truncated": r.is_some_and(|r| r.truncated),
    });
    if let Some(req) = gates::get_request(c, id)?
        && let Some(s) = session_answer(c, vault, &req, Some(private), who)
    {
        v["session"] = s;
    }
    Ok(v)
}

/// The agent has the answer to `id` (`mcp-stdio` confirmed it, or `get_approval` showed it): the
/// output is dropped, and the same call is a new request from now on.
pub fn delivered(c: &Connection, agent_id: &str, task_id: &str, id: &str) -> anyhow::Result<()> {
    c.execute(
        "UPDATE gate_requests SET key=NULL, result=NULL
         WHERE id=?1 AND agent_id=?2 AND task_id=?3 AND gate=?4 AND state<>'pending'",
        params![id, agent_id, task_id, GATE],
    )?;
    Ok(())
}

/// No call waits for `id` any more: the task is blocked until the gate decides (whose final state
/// then wakes the agent), and the inbox says where to decide. Only a pending request.
pub fn park(c: &Connection, id: &str, run: Option<&str>, who: Who) -> anyhow::Result<()> {
    let n = c.execute(
        "UPDATE gate_requests SET held_until_ms=0 WHERE id=?1 AND state='pending'",
        [id],
    )?;
    if n == 0 {
        return Ok(());
    }
    let (task, agent, action, closed): (String, String, String, bool) = c.query_row(
        "SELECT g.task_id, a.name, g.action, t.status IN ('done', 'cancelled')
         FROM gate_requests g JOIN agents a ON a.id=g.agent_id JOIN tasks t ON t.id=g.task_id WHERE g.id=?1",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )?;
    if !closed {
        store::set_task_status(c, who, &task, "blocked")?;
    }
    store::upsert_inbox_ref(
        c,
        "gate",
        Some(&task),
        run,
        None,
        &format!("{agent} waits for HyperGate: {action}. Decide in HyperGate's Telegram bot."),
    )
}

struct Sent {
    sched: Arc<Scheduler>,
    caller: RunCaller,
    gate: Gate,
    token: String,
    id: String,
    body: Value,
    gate_id: Option<String>,
    action: String,
}

enum Step {
    Wait,
    Final(Value),
    Ended,
    Parked,
}

impl Sent {
    async fn run(mut self, limit: Duration) -> ApiResult<Value> {
        // From before the submit: the whole call stays within `mcp-stdio`'s 300 s.
        let deadline = tokio::time::Instant::now() + limit;
        loop {
            let late = tokio::time::Instant::now() >= deadline;
            let mut seen = None;
            // Past the deadline nothing is asked: the hold covers the wait and one last call only.
            if !late {
                match &self.gate_id {
                    None => match gates::submit_body(&self.gate, &self.token, &self.body).await {
                        Ok(Ok(gate_id)) => {
                            let (me, id, g) = (self.caller.clone(), self.id.clone(), gate_id.clone());
                            self.sched
                                .db()
                                .call(move |c| gates::taken(c, &id, &g, me.actor().who()))
                                .await?;
                            self.gate_id = Some(gate_id);
                            continue;
                        }
                        Ok(Err(refusal)) => {
                            let (id, task) = (self.id.clone(), self.caller.task_id.clone());
                            self.sched
                                .db()
                                .call(move |c| {
                                    c.execute("DELETE FROM gate_requests WHERE id=?1 AND state='pending'", [&id])?;
                                    super::secrets::delete(c, &key_secret(&id), Who::SYSTEM)?;
                                    gates::settle_inbox(c, &task)
                                })
                                .await?;
                            return Err(ApiError::BadRequest(format!(
                                "HyperGate refused the request: {refusal}"
                            )));
                        }
                        // No answer: sent again with the same id, which the gate takes once.
                        Err(_) => {}
                    },
                    // Not known or not reachable counts as not final yet.
                    Some(g) => seen = gates::state(&self.gate, &self.token, g).await.ok().flatten(),
                }
            }
            let stopping = self.sched.is_stopping(&self.caller.run_id);
            let (me, id) = (self.caller.clone(), self.id.clone());
            let (vault, private) = (
                self.sched.vault().cloned(),
                self.sched.run_private_dir(&self.caller.run_id),
            );
            let step = self
                .sched
                .db()
                .call(move |c| step(c, vault.as_deref(), &private, &me, &id, seen, late, stopping))
                .await?;
            match step {
                Step::Wait => {}
                // Kept until `mcp-stdio` confirms the CLI has it (`delivered`).
                Step::Final(v) => return Ok(json!({"text": v, "ack": self.id})),
                Step::Ended => return Err(ApiError::Unauthorized),
                Step::Parked => {
                    self.sched
                        .stop_run_soon(self.caller.run_id.clone(), StopReason::WaitingHuman);
                    let message = format!(
                        "No decision yet on {}. Stop now: this run ends and you are woken with the decision; read the \
                         result with get_approval. Do not send the request again.",
                        self.action
                    );
                    return Ok(json!({"text": {"request_id": self.id, "message": message}}));
                }
            }
            let next = deadline.min(tokio::time::Instant::now() + Duration::from_secs(1));
            tokio::time::sleep_until(next).await;
        }
    }
}

/// Moves a waiting request on, in one transaction. Both ends act only on a row that is still
/// pending: the poll loop may apply the same final state once the hold has run out.
#[allow(clippy::too_many_arguments)]
fn step(
    c: &mut Connection,
    vault: Option<&Vault>,
    private: &Path,
    caller: &RunCaller,
    id: &str,
    s: Option<gates::State>,
    late: bool,
    stopping: bool,
) -> anyhow::Result<Step> {
    let tx = c.transaction()?;
    let alive = !stopping
        && tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM runs WHERE id=?1 AND status='running')",
            [&caller.run_id],
            |r| r.get::<_, bool>(0),
        )?;
    let out = match s.filter(|s| gates::FINAL.contains(&s.state.as_str())) {
        _ if !alive => {
            park(&tx, id, Some(&caller.run_id), caller.actor().who())?;
            Step::Ended
        }
        Some(s) => {
            // Recorded like the poll loop does (comment, inbox, audit, a credential); its wake is
            // not needed: this call hands the answer over.
            if let Some(req) = gates::get_request(&tx, id)? {
                gates::apply(&tx, vault, &req, &s)?;
            }
            Step::Final(answer(&tx, vault, id, private, caller.actor().who())?)
        }
        None if late => {
            park(&tx, id, Some(&caller.run_id), caller.actor().who())?;
            Step::Parked
        }
        None => Step::Wait,
    };
    tx.commit()?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use crate::run::outcome::StopReason;
    use crate::worker::gates;
    use crate::worker::mcp::tests::{
        Fx, add_admin, call, fx_with, helper_run, human, notified_refs, queued_triggers, task_status, text,
    };
    use axum::Router;
    use axum::body::Body;
    use axum::extract::Path;
    use axum::http::Request;
    use axum::routing::{get, post};
    use http_body_util::BodyExt;
    use rusqlite::params;
    use serde_json::{Value, json};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    use tower::ServiceExt;

    /// A v2 gate: records every submit, answers it with the next of `answers` (then `201`), and
    /// every `GET` with `state`.
    struct FakeGate {
        seen: Arc<Mutex<Vec<Value>>>,
        state: Arc<Mutex<Value>>,
        answers: Arc<Mutex<Vec<(u16, Value)>>>,
    }

    async fn fake_gate(state: Value) -> (String, FakeGate) {
        let g = FakeGate {
            seen: Arc::default(),
            state: Arc::new(Mutex::new(state)),
            answers: Arc::default(),
        };
        let (s1, s2, a1) = (g.seen.clone(), g.state.clone(), g.answers.clone());
        let app = Router::new()
            .route(
                "/v1/requests",
                post(move |axum::Json(b): axum::Json<Value>| {
                    let (s, a) = (s1.clone(), a1.clone());
                    async move {
                        s.lock().unwrap().push(b);
                        let mut a = a.lock().unwrap();
                        let (code, body) = if a.is_empty() {
                            (201, json!({"gate_id": "g1", "state": "pending"}))
                        } else {
                            a.remove(0)
                        };
                        (axum::http::StatusCode::from_u16(code).unwrap(), axum::Json(body))
                    }
                }),
            )
            .route(
                "/v1/requests/{id}",
                get(move |Path(_id): Path<String>| {
                    let s = s2.clone();
                    async move { axum::Json(s.lock().unwrap().clone()) }
                }),
            );
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(l, app).await });
        (url, g)
    }

    const PENDING: &str = r#"{"state": "pending", "decidable_elsewhere": false}"#;

    fn approved(output: &str) -> Value {
        json!({"state": "approved", "reason": null, "decidable_elsewhere": false,
               "result": {"exit_code": 0, "output": output, "truncated": false}})
    }

    /// Registers the gate `hypergate` and gives `lead` the server `web01`.
    async fn setup(fx: &Fx, state: Value) -> FakeGate {
        // Made by `process_setup` when the run starts.
        std::fs::create_dir_all(fx.st.sched.run_private_dir(&fx.run)).unwrap();
        let (url, g) = fake_gate(state).await;
        add_admin(fx).await;
        human(fx, "PUT", "/secrets/HYPERGATE_TOKEN", json!({"value": "t0ken"})).await;
        human(
            fx,
            "PUT",
            "/gates/hypergate",
            json!({"name": "hypergate", "url": url, "token_secret": "HYPERGATE_TOKEN"}),
        )
        .await;
        g
    }

    async fn give_servers(fx: &Fx, agent: &'static str, servers: &[&str]) {
        let servers: Vec<String> = servers.iter().map(|s| s.to_string()).collect();
        fx.st
            .sched
            .db()
            .call(move |c| {
                let id: String = c.query_row("SELECT id FROM agents WHERE name=?1", [agent], |r| r.get(0))?;
                let mut doc = crate::worker::agents::doc_of(c, &id)?.unwrap();
                doc.front.servers = servers;
                c.execute(
                    "UPDATE agents SET front=?2 WHERE id=?1",
                    params![id, serde_json::to_string(&doc.front)?],
                )?;
                Ok(())
            })
            .await
            .unwrap();
    }

    async fn tools(fx: &Fx, token: &str) -> Vec<Value> {
        let req = Request::builder()
            .uri("/mcp/tools")
            .header("authorization", format!("Run {token}"))
            .body(Body::empty())
            .unwrap();
        let resp = fx.app.clone().oneshot(req).await.unwrap();
        let v: Value = serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
        v.as_array().unwrap().clone()
    }

    async fn tool_names(fx: &Fx, token: &str) -> Vec<String> {
        tools(fx, token)
            .await
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_owned())
            .collect()
    }

    async fn one<T: rusqlite::types::FromSql + Send + 'static>(fx: &Fx, sql: &'static str) -> T {
        fx.st
            .sched
            .db()
            .call(move |c| Ok(c.query_row(sql, [], |r| r.get(0))?))
            .await
            .unwrap()
    }

    fn has_server_tools(names: &[String]) -> bool {
        names.iter().any(|n| n == "server_read" || n == "server_run")
    }

    #[tokio::test]
    async fn server_tools_need_the_server() {
        let fx = fx_with(Duration::from_secs(30)).await;
        let seen = setup(&fx, approved("ok")).await.seen;
        assert!(!has_server_tools(&tool_names(&fx, &fx.token).await));
        let (_, v) = call(
            &fx,
            &fx.token,
            "server_read",
            json!({"target": "web01", "name": "disk"}),
        )
        .await;
        assert_eq!(v["isError"], true, "{v}");

        give_servers(&fx, "lead", &["web01"]).await;
        let names = tool_names(&fx, &fx.token).await;
        assert!(names.contains(&"server_read".to_owned()) && names.contains(&"server_run".to_owned()));
        for t in tools(&fx, &fx.token).await.iter().filter(|t| t["name"] == "server_run") {
            assert_eq!(
                t["inputSchema"]["properties"]["target"]["enum"],
                json!(["web01"]),
                "{t}"
            );
        }
        let (_, v) = call(&fx, &fx.token, "server_read", json!({"target": "db01", "name": "disk"})).await;
        assert_eq!(v["isError"], true, "another target: {v}");

        // A reviewer is not the assignee: a later decision could not wake it.
        give_servers(&fx, "helper", &["web01"]).await;
        let reviewer = helper_run(&fx, "review").await;
        assert!(!has_server_tools(&tool_names(&fx, &reviewer).await));
        let (_, v) = call(
            &fx,
            &reviewer,
            "server_read",
            json!({"target": "web01", "name": "disk"}),
        )
        .await;
        assert_eq!(v["isError"], true, "{v}");
        assert!(seen.lock().unwrap().is_empty(), "nothing was submitted");
    }

    #[tokio::test]
    async fn a_quick_answer_comes_back_in_the_call() {
        let fx = fx_with(Duration::from_secs(30)).await;
        let seen = setup(&fx, approved("Filesystem 42%")).await.seen;
        give_servers(&fx, "lead", &["web01"]).await;
        let (_, v) = call(
            &fx,
            &fx.token,
            "server_read",
            json!({"target": "web01", "name": "unit-logs", "args": {"unit": "nginx", "since": "1h"}}),
        )
        .await;
        assert_eq!(v["isError"], false, "{v}");
        let out: Value = serde_json::from_str(&text(&v)).unwrap();
        assert_eq!(out["state"], "approved");
        assert_eq!(out["exit_code"], 0);
        assert_eq!(out["output"], "Filesystem 42%");
        let body = seen.lock().unwrap()[0].clone();
        assert_eq!(body["kind"], "read");
        assert_eq!(body["target"], "web01");
        assert_eq!(body["name"], "unit-logs");
        assert_eq!(body["args"]["unit"], "nginx");
        assert_eq!(body["company"], "lab");
        assert_eq!(body["agent"], "lead");
        assert_eq!(body["task"]["id"], fx.task.as_str());
        assert!(body["request_id"].is_string());
        for absent in ["command", "script", "reason", "action", "detail"] {
            assert!(body.get(absent).is_none(), "{absent}: {body}");
        }
        assert!(v["_meta"][crate::mcp_stdio::ACK].is_string(), "{v}");
        assert_eq!(one::<i64>(&fx, "SELECT COUNT(*) FROM inbox WHERE kind='gate'").await, 0);
        assert_ne!(task_status(&fx).await, "blocked");
    }

    #[tokio::test]
    async fn server_run_takes_one_of_command_script_or_routine() {
        let fx = fx_with(Duration::from_secs(30)).await;
        let seen = setup(&fx, approved("done")).await.seen;
        give_servers(&fx, "lead", &["web01"]).await;
        for bad in [
            json!({"target": "web01", "reason": "r"}),
            json!({"target": "web01", "command": "id", "script": "id\n", "reason": "r"}),
            json!({"target": "web01", "command": "id", "routine": "restart-nginx", "reason": "r"}),
            json!({"target": "web01", "command": "id"}),
            json!({"target": "web01", "script": "id\n"}),
        ] {
            let (_, v) = call(&fx, &fx.token, "server_run", bad.clone()).await;
            assert_eq!(v["isError"], true, "{bad}: {v}");
        }
        assert!(seen.lock().unwrap().is_empty());
        for good in [
            json!({"target": "web01", "routine": "restart-nginx", "reason": "ignored"}),
            json!({"target": "web01", "command": "systemctl restart nginx", "reason": "stuck"}),
            json!({"target": "web01", "script": "set -e\napt-get update\n", "reason": "updates"}),
        ] {
            let (_, v) = call(&fx, &fx.token, "server_run", good.clone()).await;
            assert_eq!(v["isError"], false, "{good}: {v}");
        }
        let seen = seen.lock().unwrap().clone();
        assert_eq!(seen[0]["kind"], "routine");
        assert_eq!(seen[0]["name"], "restart-nginx");
        assert!(seen[0].get("reason").is_none(), "a free action takes no free text");
        assert_eq!(seen[1]["kind"], "command");
        assert_eq!(seen[1]["command"], "systemctl restart nginx");
        assert_eq!(seen[1]["reason"], "stuck");
        assert!(seen[1].get("script").is_none());
        assert_eq!(seen[2]["kind"], "command");
        assert_eq!(seen[2]["script"], "set -e\napt-get update\n");
        assert!(seen[2].get("command").is_none());
    }

    #[tokio::test]
    async fn no_decision_parks_the_task() {
        let fx = fx_with(Duration::from_secs(1)).await;
        let state = setup(&fx, serde_json::from_str(PENDING).unwrap()).await.state;
        give_servers(&fx, "lead", &["web01"]).await;
        let mut stopped = fx.st.sched.watch_stop(&fx.run).await;
        let (_, v) = call(
            &fx,
            &fx.token,
            "server_run",
            json!({"target": "web01", "command": "systemctl restart nginx", "reason": "stuck"}),
        )
        .await;
        assert_eq!(v["isError"], false, "{v}");
        let parked: Value = serde_json::from_str(&text(&v)).unwrap();
        assert!(parked["message"].as_str().unwrap().contains("No decision yet"), "{v}");
        assert_eq!(task_status(&fx).await, "blocked");
        assert_eq!(
            notified_refs(&fx, "gate").await,
            [None],
            "no buttons: HyperGate decides"
        );
        let end = tokio::time::timeout(Duration::from_secs(5), stopped.wait_for(Option::is_some)).await;
        assert_eq!(*end.unwrap().unwrap(), Some(StopReason::WaitingHuman));
        assert_eq!(one::<i64>(&fx, "SELECT held_until_ms FROM gate_requests").await, 0);
        assert_eq!(
            one::<String>(&fx, "SELECT detail FROM gate_requests").await,
            "systemctl restart nginx"
        );

        // The poll loop's turn: the owner said yes in HyperGate's bot.
        *state.lock().unwrap() = approved("restarted");
        let req = fx
            .st
            .sched
            .db()
            .call(|c| gates::requests(c, true))
            .await
            .unwrap()
            .remove(0);
        gates::refresh(&fx.st.sched, req).await.unwrap();
        assert!(queued_triggers(&fx).await.contains(&"approval".to_owned()), "woken");
        assert_eq!(
            one::<i64>(
                &fx,
                "SELECT COUNT(*) FROM inbox WHERE kind='gate' AND resolved_ms IS NULL"
            )
            .await,
            0
        );
        let (_, v) = call(
            &fx,
            &fx.token,
            "get_approval",
            json!({"request_id": parked["request_id"]}),
        )
        .await;
        let out: Value = serde_json::from_str(&text(&v)).unwrap();
        assert_eq!(out["state"], "approved", "{out}");
        assert_eq!(out["result"]["output"], "restarted", "{out}");
        assert_eq!(out["result"]["exit_code"], 0);
        assert!(
            one::<Option<String>>(&fx, "SELECT result FROM gate_requests")
                .await
                .is_some(),
            "kept until the CLI has it"
        );
        ack(&fx, &v).await;
        assert_eq!(
            one::<Option<String>>(&fx, "SELECT result FROM gate_requests").await,
            None,
            "delivered"
        );
    }

    #[tokio::test]
    async fn a_run_that_ends_leaves_the_request_to_the_poll_loop() {
        let fx = fx_with(Duration::from_secs(30)).await;
        setup(&fx, serde_json::from_str(PENDING).unwrap()).await;
        give_servers(&fx, "lead", &["web01"]).await;
        let (app_fx, token) = (&fx, fx.token.clone());
        let asking = call(
            app_fx,
            &token,
            "server_run",
            json!({"target": "web01", "command": "id", "reason": "r"}),
        );
        let ending = async {
            // Sent and held: the poll loop leaves it to the waiting call.
            for _ in 0..50 {
                if one::<i64>(&fx, "SELECT COUNT(*) FROM gate_requests WHERE gate_id<>''").await == 1 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            let pending = fx.st.sched.db().call(|c| gates::requests(c, true)).await.unwrap();
            assert!(pending.is_empty(), "held rows are not polled");
            let run = fx.run.clone();
            fx.st
                .sched
                .db()
                .call(move |c| Ok(c.execute("UPDATE runs SET status='finished' WHERE id=?1", [run])?))
                .await
                .unwrap();
        };
        let ((_, v), ()) = tokio::join!(asking, ending);
        assert_eq!(v["isError"], true, "{v}");
        assert_eq!(one::<i64>(&fx, "SELECT held_until_ms FROM gate_requests").await, 0);
        let pending = fx.st.sched.db().call(|c| gates::requests(c, true)).await.unwrap();
        assert_eq!(pending.len(), 1, "the poll loop takes it over");
        assert_eq!(
            task_status(&fx).await,
            "blocked",
            "parked like a call that waited too long"
        );
        assert_eq!(open_gate_items(&fx).await, 1);
    }

    async fn open_gate_items(fx: &Fx) -> i64 {
        one(
            fx,
            "SELECT COUNT(*) FROM inbox WHERE kind='gate' AND resolved_ms IS NULL",
        )
        .await
    }

    /// `mcp-stdio` confirms that the CLI has the result.
    async fn ack(fx: &Fx, v: &Value) {
        let id = v["_meta"][crate::mcp_stdio::ACK].as_str().unwrap();
        let req = Request::builder()
            .method("POST")
            .uri("/mcp/ack")
            .header("content-type", "application/json")
            .header("authorization", format!("Run {}", fx.token))
            .body(Body::from(json!({"id": id}).to_string()))
            .unwrap();
        let s = fx.app.clone().oneshot(req).await.unwrap().status();
        assert_eq!(s, axum::http::StatusCode::NO_CONTENT);
    }

    const DISK: &str = r#"{"target": "web01", "name": "disk"}"#;

    #[tokio::test]
    async fn an_answer_is_kept_until_the_cli_has_it() {
        let fx = fx_with(Duration::from_secs(30)).await;
        let seen = setup(&fx, approved("42%")).await.seen;
        give_servers(&fx, "lead", &["web01"]).await;
        let args: Value = serde_json::from_str(DISK).unwrap();
        let (_, first) = call(&fx, &fx.token, "server_read", args.clone()).await;
        let (_, again) = call(&fx, &fx.token, "server_read", args.clone()).await;
        assert_eq!(text(&again), text(&first), "{again}");
        assert_eq!(
            seen.lock().unwrap().len(),
            1,
            "a lost answer is handed out, never run again"
        );
        ack(&fx, &again).await;
        assert_eq!(
            one::<Option<String>>(&fx, "SELECT result FROM gate_requests").await,
            None
        );
        let (_, v) = call(&fx, &fx.token, "server_read", args).await;
        assert_eq!(v["isError"], false, "{v}");
        assert_eq!(
            seen.lock().unwrap().len(),
            2,
            "once delivered, the same call asks again"
        );
    }

    #[tokio::test]
    async fn a_stopped_gate_refuses_and_nothing_is_sent_again() {
        let fx = fx_with(Duration::from_secs(30)).await;
        let g = setup(&fx, approved("42%")).await;
        g.answers
            .lock()
            .unwrap()
            .push((503, json!({"error": "HyperGate is stopped"})));
        give_servers(&fx, "lead", &["web01"]).await;
        let (_, v) = call(&fx, &fx.token, "server_read", serde_json::from_str(DISK).unwrap()).await;
        assert_eq!(v["isError"], true, "{v}");
        assert!(text(&v).contains("HyperGate is stopped"), "{v}");
        assert_eq!(g.seen.lock().unwrap().len(), 1, "no replay after a resume");
        assert_eq!(one::<i64>(&fx, "SELECT COUNT(*) FROM gate_requests").await, 0);
    }

    /// Points the gate `hypergate` at `url`.
    async fn point_gate(fx: &Fx, url: &str) {
        let (s, _) = human(
            fx,
            "PUT",
            "/gates/hypergate",
            json!({"name": "hypergate", "url": url, "token_secret": "HYPERGATE_TOKEN"}),
        )
        .await;
        assert_eq!(s, axum::http::StatusCode::NO_CONTENT);
    }

    #[tokio::test]
    async fn an_old_undelivered_answer_is_not_handed_out_again() {
        let fx = fx_with(Duration::from_secs(30)).await;
        let seen = setup(&fx, approved("42%")).await.seen;
        give_servers(&fx, "lead", &["web01"]).await;
        let args: Value = serde_json::from_str(DISK).unwrap();
        call(&fx, &fx.token, "server_read", args.clone()).await;
        fx.st
            .sched
            .db()
            .call(|c| Ok(c.execute("UPDATE gate_requests SET decided_ms=decided_ms-16*60000", [])?))
            .await
            .unwrap();
        let (_, v) = call(&fx, &fx.token, "server_read", args).await;
        assert_eq!(v["isError"], false, "{v}");
        assert_eq!(seen.lock().unwrap().len(), 2, "asked again");
        assert_eq!(
            one::<i64>(&fx, "SELECT COUNT(*) FROM gate_requests WHERE key IS NOT NULL").await,
            1,
            "only the new request is found by the next call"
        );
    }

    #[tokio::test]
    async fn a_refusal_removes_the_request() {
        let fx = fx_with(Duration::from_secs(30)).await;
        let g = setup(&fx, approved("42%")).await;
        g.answers
            .lock()
            .unwrap()
            .push((400, json!({"error": "unit not listed"})));
        give_servers(&fx, "lead", &["web01"]).await;
        let (_, v) = call(&fx, &fx.token, "server_read", serde_json::from_str(DISK).unwrap()).await;
        assert_eq!(v["isError"], true, "{v}");
        assert!(text(&v).contains("unit not listed"), "{v}");
        assert_eq!(one::<i64>(&fx, "SELECT COUNT(*) FROM gate_requests").await, 0);
    }

    #[tokio::test]
    async fn a_request_the_gate_never_got_is_sent_by_the_poll_loop() {
        let fx = fx_with(Duration::from_secs(1)).await;
        let g = setup(&fx, serde_json::from_str(PENDING).unwrap()).await;
        let url: String = one(&fx, "SELECT url FROM gates WHERE name='hypergate'").await;
        // Nobody listens there: whether the gate got it is unknown.
        let dead = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            format!("http://{}", l.local_addr().unwrap())
        };
        point_gate(&fx, &dead).await;
        give_servers(&fx, "lead", &["web01"]).await;
        let (_, v) = call(
            &fx,
            &fx.token,
            "server_run",
            json!({"target": "web01", "command": "id", "reason": "r"}),
        )
        .await;
        assert!(text(&v).contains("No decision yet"), "{v}");
        assert_eq!(task_status(&fx).await, "blocked");
        fx.st
            .sched
            .db()
            .call(|c| gates::housekeeping(c, None, crate::db::now_ms() + 6 * 60_000))
            .await
            .unwrap();
        assert_eq!(
            one::<String>(&fx, "SELECT gate_id FROM gate_requests").await,
            "",
            "kept: it can still be sent"
        );
        point_gate(&fx, &url).await;
        *g.state.lock().unwrap() = approved("uid=0");
        for _ in 0..2 {
            let req = fx
                .st
                .sched
                .db()
                .call(|c| gates::requests(c, true))
                .await
                .unwrap()
                .remove(0);
            gates::refresh(&fx.st.sched, req).await.unwrap();
        }
        let seen = g.seen.lock().unwrap().clone();
        assert!(seen.iter().all(|b| b["request_id"] == seen[0]["request_id"]));
        assert!(queued_triggers(&fx).await.contains(&"approval".to_owned()), "woken");
    }

    #[tokio::test]
    async fn a_hold_that_ran_out_is_parked() {
        // The worker stopped while a call waited.
        let fx = fx_with(Duration::from_secs(30)).await;
        let task = fx.task.clone();
        fx.st
            .sched
            .db()
            .call(move |c| {
                let agent: String = c.query_row("SELECT id FROM agents WHERE name='lead'", [], |r| r.get(0))?;
                let id = gates::insert(c, super::GATE, &task, &agent, "command on web01", "id")?;
                c.execute(
                    "UPDATE gate_requests SET gate_id='g1', held_until_ms=1 WHERE id=?1",
                    [id],
                )?;
                gates::housekeeping(c, None, crate::db::now_ms())
            })
            .await
            .unwrap();
        assert_eq!(task_status(&fx).await, "blocked");
        assert_eq!(open_gate_items(&fx).await, 1);
        assert_eq!(one::<i64>(&fx, "SELECT held_until_ms FROM gate_requests").await, 0);
    }

    #[tokio::test]
    async fn a_call_after_parking_waits_for_the_same_request() {
        let fx = fx_with(Duration::from_secs(1)).await;
        let g = setup(&fx, serde_json::from_str(PENDING).unwrap()).await;
        give_servers(&fx, "lead", &["web01"]).await;
        let args = json!({"target": "web01", "command": "id", "reason": "r"});
        call(&fx, &fx.token, "server_run", args.clone()).await;
        assert_eq!(open_gate_items(&fx).await, 1);
        // A new run of the agent on the task (a person took the block off).
        let (token, hash) = crate::auth::new_token();
        let (run, task) = (fx.run.clone(), fx.task.clone());
        fx.st
            .sched
            .db()
            .call(move |c| {
                c.execute("UPDATE runs SET status='finished' WHERE id=?1", [run])?;
                c.execute("UPDATE tasks SET status='in_progress' WHERE id=?1", [&task])?;
                let lead: String = c.query_row("SELECT id FROM agents WHERE name='lead'", [], |r| r.get(0))?;
                let run = crate::worker::store::enqueue_run(c, &lead, &task, "comment", 1, 0)?.unwrap();
                crate::worker::store::mark_running(c, &run)?;
                Ok(c.execute("UPDATE runs SET token_hash=?2 WHERE id=?1", params![run, hash])?)
            })
            .await
            .unwrap();
        *g.state.lock().unwrap() = approved("uid=0");
        let (_, v) = call(&fx, &token, "server_run", args).await;
        let out: Value = serde_json::from_str(&text(&v)).unwrap();
        assert_eq!(out["output"], "uid=0", "{v}");
        assert_eq!(g.seen.lock().unwrap().len(), 1, "not sent again");
        assert_eq!(open_gate_items(&fx).await, 0, "the inbox item is settled");
    }

    /// `server_session` makes its key with `ssh-keygen` from `PATH`, as the code runs it. Without
    /// one the test is skipped, except on CI, where it fails.
    fn no_keygen() -> bool {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let found = std::env::split_paths(&path).any(|d| d.join("ssh-keygen").is_file());
        assert!(found || std::env::var_os("CI").is_none(), "no ssh-keygen on PATH");
        if !found {
            eprintln!("skipped: no ssh-keygen on PATH");
        }
        !found
    }

    const HOST_KEY: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl";

    fn session(cred: Value, expires_ms: i64) -> Value {
        json!({"state": "approved", "reason": null, "decidable_elsewhere": false,
               "credential": {"kind": "ssh-session", "value": cred.to_string(), "expires_ms": expires_ms}})
    }

    fn cred() -> Value {
        // The gate's `name` is not used: the alias is the requested target.
        json!({"name": "-oProxyCommand=x", "user": "hg-s-0a1b2c3d", "host": "192.0.2.7", "port": 22, "host_key": HOST_KEY})
    }

    fn approved_session() -> Value {
        session(cred(), crate::db::now_ms() + 30 * 60_000)
    }

    /// The config file of an `ssh -F '<cfg>' web01` line.
    fn config_of(ssh: &str) -> std::path::PathBuf {
        let cfg = ssh
            .strip_prefix("ssh -F '")
            .and_then(|s| s.strip_suffix("' web01"))
            .unwrap_or_else(|| panic!("{ssh}"));
        cfg.into()
    }

    async fn key_secrets(fx: &Fx) -> i64 {
        one(fx, "SELECT COUNT(*) FROM secrets WHERE name LIKE 'gate-key:%'").await
    }

    #[tokio::test]
    async fn a_session_hands_over_ssh_not_the_key() {
        if no_keygen() {
            return;
        }
        let fx = fx_with(Duration::from_secs(30)).await;
        // Whatever the gate says, HyperHQ keeps the key no longer than a session can last.
        let seen = setup(&fx, session(cred(), crate::db::now_ms() + 10 * 86_400_000))
            .await
            .seen;
        give_servers(&fx, "lead", &["web01"]).await;
        assert!(tool_names(&fx, &fx.token).await.contains(&"server_session".to_owned()));
        for bad in [
            json!({"target": "web01", "minutes": 0, "reason": "r"}),
            json!({"target": "web01", "minutes": 121, "reason": "r"}),
            json!({"target": "web01", "minutes": "10", "reason": "r"}),
            json!({"target": "web01"}),
        ] {
            let (_, v) = call(&fx, &fx.token, "server_session", bad.clone()).await;
            assert_eq!(v["isError"], true, "{bad}: {v}");
        }
        assert!(seen.lock().unwrap().is_empty());

        let (_, v) = call(
            &fx,
            &fx.token,
            "server_session",
            json!({"target": "web01", "minutes": 10, "reason": "nginx loops"}),
        )
        .await;
        assert_eq!(v["isError"], false, "{v}");
        let t = text(&v);
        assert!(!t.contains("PRIVATE KEY"), "{t}");
        let out: Value = serde_json::from_str(&t).unwrap();
        assert_eq!(out["state"], "approved", "{out}");
        assert!(out["session"]["note"].as_str().unwrap().contains("root"), "{out}");
        let cfg = config_of(out["session"]["ssh"].as_str().unwrap());
        let config = std::fs::read_to_string(&cfg).unwrap();
        assert!(config.contains("User hg-s-0a1b2c3d"), "{config}");
        assert!(config.contains("HostName 192.0.2.7"), "{config}");
        let dir = cfg.parent().unwrap();
        assert!(dir.file_name().unwrap().to_str().unwrap().starts_with("hg-"), "{dir:?}");
        use std::os::unix::fs::PermissionsExt;
        let key = dir.join("key-web01");
        assert_eq!(std::fs::metadata(&key).unwrap().permissions().mode() & 0o777, 0o600);
        assert!(std::fs::read_to_string(&key).unwrap().contains("PRIVATE KEY"));
        assert!(
            std::fs::read_to_string(dir.join("known_hosts"))
                .unwrap()
                .contains(HOST_KEY)
        );

        let body = seen.lock().unwrap()[0].clone();
        assert_eq!(body["kind"], "session");
        assert_eq!(body["minutes"], 10);
        assert_eq!(body["reason"], "nginx loops");
        let public = body["public_key"].as_str().unwrap();
        let b64 = public.strip_prefix("ssh-ed25519 ").unwrap();
        assert!(
            b64.len() == 68 && b64.chars().all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '/'),
            "only the two fields the gate takes: {public}"
        );
        assert!(!body.to_string().contains("PRIVATE KEY"));
        assert_eq!(key_secrets(&fx).await, 1, "kept with the credential");
        let expires: i64 = one(&fx, "SELECT expires_ms FROM gate_requests").await;
        assert!(expires <= crate::db::now_ms() + 130 * 60_000, "capped");
        assert_eq!(out["session"]["expires_ms"], expires);
    }

    #[tokio::test]
    async fn get_approval_after_parking_writes_the_ssh_dir() {
        if no_keygen() {
            return;
        }
        let fx = fx_with(Duration::from_secs(1)).await;
        let g = setup(&fx, serde_json::from_str(PENDING).unwrap()).await;
        give_servers(&fx, "lead", &["web01"]).await;
        let args = json!({"target": "web01", "reason": "nginx loops"});
        let (_, v) = call(&fx, &fx.token, "server_session", args.clone()).await;
        let parked: Value = serde_json::from_str(&text(&v)).unwrap();
        assert!(parked["message"].as_str().unwrap().contains("No decision yet"), "{v}");
        assert_eq!(g.seen.lock().unwrap()[0]["minutes"], 30, "the default");
        // The same call again picks up the same request and its key.
        call(&fx, &fx.token, "server_session", args).await;
        assert_eq!(g.seen.lock().unwrap().len(), 1, "not sent again");
        assert_eq!(key_secrets(&fx).await, 1);

        *g.state.lock().unwrap() = approved_session();
        let req = fx
            .st
            .sched
            .db()
            .call(|c| gates::requests(c, true))
            .await
            .unwrap()
            .remove(0);
        gates::refresh(&fx.st.sched, req).await.unwrap();
        // The run can write its private dir: a link planted at the ssh dir's name is not followed.
        let outside = tempfile::tempdir().unwrap();
        let private = fx.st.sched.run_private_dir(&fx.run);
        std::fs::create_dir_all(&private).unwrap();
        let planted = private.join(format!("hg-{}", parked["request_id"].as_str().unwrap()));
        std::os::unix::fs::symlink(outside.path(), &planted).unwrap();
        let (_, v) = call(
            &fx,
            &fx.token,
            "get_approval",
            json!({"request_id": parked["request_id"]}),
        )
        .await;
        assert_eq!(
            std::fs::read_dir(outside.path()).unwrap().count(),
            0,
            "nothing written through the link"
        );
        assert!(
            std::fs::symlink_metadata(&planted).unwrap().is_dir(),
            "a real dir in its place"
        );
        assert!(!text(&v).contains("PRIVATE KEY"), "{v}");
        let out: Value = serde_json::from_str(&text(&v)).unwrap();
        assert_eq!(out["state"], "approved", "{out}");
        assert!(out.get("credential").is_none(), "no raw credential file: {out}");
        let cfg = config_of(out["session"]["ssh"].as_str().unwrap());
        assert!(std::fs::read_to_string(cfg).unwrap().contains("User hg-s-0a1b2c3d"));
    }

    /// An approved session request for `target` with credential `value`, made ready by hand, and
    /// what `session_ssh` makes of it in `private`.
    async fn session_ssh_of(fx: &Fx, value: String, target: &str, private: &std::path::Path) -> anyhow::Result<String> {
        let (task, vault, private) = (
            fx.task.clone(),
            fx.st.sched.vault().cloned().unwrap(),
            private.to_owned(),
        );
        let body = json!({"kind": "session", "target": target}).to_string();
        fx.st
            .sched
            .db()
            .call(move |c| {
                let who = crate::worker::audit::Who::SYSTEM;
                let agent: String = c.query_row("SELECT id FROM agents WHERE name='lead'", [], |r| r.get(0))?;
                let id = gates::insert(c, super::GATE, &task, &agent, "session on web01", "30 minutes")?;
                c.execute(
                    "UPDATE gate_requests SET state='approved', credential_kind='ssh-session', expires_ms=?2, body=?3
                     WHERE id=?1",
                    params![id, crate::db::now_ms() + 3_600_000, body],
                )?;
                vault.put(c, &gates::credential_secret(&id), &value, who)?;
                vault.put(c, &super::key_secret(&id), "KEY", who)?;
                let req = gates::get_request(c, &id)?.unwrap();
                Ok(super::session_ssh(c, &vault, &req, &private, who))
            })
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn strange_values_write_nothing() {
        let fx = fx_with(Duration::from_secs(30)).await;
        // `-v` is no server name an editor can set, but a target must never become an ssh option.
        give_servers(&fx, "lead", &["web01", "-v"]).await;
        let private = fx.st.sched.run_private_dir(&fx.run);
        std::fs::create_dir_all(&private).unwrap();
        for (field, value) in [
            ("user", json!("root")),
            ("user", json!("hg-s-0A1B2C3D")),
            ("host", json!("a\nProxyCommand x")),
            ("host", json!("-oProxyCommand=x")),
            ("host", json!("")),
            ("port", json!(0)),
            ("host_key", json!(format!("{HOST_KEY}\n@cert-authority * {HOST_KEY}"))),
            ("host_key", json!(format!("ssh-rsa {}", &HOST_KEY[12..]))),
        ] {
            let mut c = cred();
            c[field] = value;
            let r = session_ssh_of(&fx, c.to_string(), "web01", &private).await;
            assert!(r.is_err(), "{c}");
        }
        assert!(session_ssh_of(&fx, cred().to_string(), "-v", &private).await.is_err());
        assert!(
            session_ssh_of(&fx, cred().to_string(), "db01", &private).await.is_err(),
            "not one of the agent's servers"
        );
        let stages = |p: &std::path::Path| {
            std::fs::read_dir(p.parent().unwrap())
                .unwrap()
                .filter(|e| {
                    e.as_ref()
                        .unwrap()
                        .file_name()
                        .to_string_lossy()
                        .starts_with("hg-stage-")
                })
                .count()
        };
        assert_eq!(std::fs::read_dir(&private).unwrap().count(), 0, "nothing written");
        assert_eq!(stages(&private), 0);

        // A run that has ended: its private dir is not made again with a key in it.
        let gone = private.with_file_name("ended-run");
        assert!(session_ssh_of(&fx, cred().to_string(), "web01", &gone).await.is_err());
        assert!(!gone.exists());
        assert_eq!(stages(&private), 0);

        // The expected values do write, under the requested target's name.
        let ssh = session_ssh_of(&fx, cred().to_string(), "web01", &private)
            .await
            .unwrap();
        assert!(config_of(&ssh).exists(), "{ssh}");
        assert!(config_of(&ssh).with_file_name("key-web01").exists());
    }

    #[tokio::test]
    async fn get_approval_hands_a_session_only_to_runs_that_may_ask() {
        if no_keygen() {
            return;
        }
        let fx = fx_with(Duration::from_secs(1)).await;
        let g = setup(&fx, serde_json::from_str(PENDING).unwrap()).await;
        give_servers(&fx, "lead", &["web01"]).await;
        let (_, v) = call(
            &fx,
            &fx.token,
            "server_session",
            json!({"target": "web01", "reason": "r"}),
        )
        .await;
        let parked: Value = serde_json::from_str(&text(&v)).unwrap();
        let id = parked["request_id"].clone();
        *g.state.lock().unwrap() = approved_session();
        let req = fx
            .st
            .sched
            .db()
            .call(|c| gates::requests(c, true))
            .await
            .unwrap()
            .remove(0);
        gates::refresh(&fx.st.sched, req).await.unwrap();

        // The server was taken from the agent.
        give_servers(&fx, "lead", &[]).await;
        let (_, v) = call(&fx, &fx.token, "get_approval", json!({"request_id": id})).await;
        let out: Value = serde_json::from_str(&text(&v)).unwrap();
        assert!(out["session"]["error"].is_string(), "{out}");
        assert!(out["session"].get("ssh").is_none(), "{out}");
        let private = fx.st.sched.run_private_dir(&fx.run);
        assert_eq!(std::fs::read_dir(&private).unwrap().count(), 0, "nothing written");

        // The same run as a mention run (it reads the trigger on every call).
        give_servers(&fx, "lead", &["web01"]).await;
        async fn trigger(fx: &Fx, t: &'static str) {
            let run = fx.run.clone();
            fx.st
                .sched
                .db()
                .call(move |c| Ok(c.execute("UPDATE runs SET trigger=?2 WHERE id=?1", params![run, t])?))
                .await
                .unwrap();
        }
        trigger(&fx, "mention").await;
        let (_, v) = call(&fx, &fx.token, "get_approval", json!({"request_id": id})).await;
        let out: Value = serde_json::from_str(&text(&v)).unwrap();
        assert!(out["session"]["error"].is_string(), "{out}");
        assert_eq!(std::fs::read_dir(&private).unwrap().count(), 0, "nothing written");
        trigger(&fx, "assignment").await;

        // The asking run itself still gets it.
        let (_, v) = call(&fx, &fx.token, "get_approval", json!({"request_id": id})).await;
        let out: Value = serde_json::from_str(&text(&v)).unwrap();
        assert!(config_of(out["session"]["ssh"].as_str().unwrap()).exists(), "{out}");
    }

    #[tokio::test]
    async fn the_key_goes_with_the_request() {
        if no_keygen() {
            return;
        }
        let fx = fx_with(Duration::from_secs(1)).await;
        let g = setup(&fx, approved_session()).await;
        give_servers(&fx, "lead", &["web01"]).await;
        async fn refresh(fx: &Fx) {
            let req = fx
                .st
                .sched
                .db()
                .call(|c| gates::requests(c, true))
                .await
                .unwrap()
                .remove(0);
            gates::refresh(&fx.st.sched, req).await.unwrap();
        }

        // Approved: kept until the credential expires, then gone with it.
        let (_, v) = call(
            &fx,
            &fx.token,
            "server_session",
            json!({"target": "web01", "reason": "a"}),
        )
        .await;
        assert_eq!(v["isError"], false, "{v}");
        assert_eq!(key_secrets(&fx).await, 1);
        let vault = fx.st.sched.vault().cloned();
        fx.st
            .sched
            .db()
            .call(move |c| gates::housekeeping(c, vault.as_deref(), crate::db::now_ms() + 31 * 60_000))
            .await
            .unwrap();
        assert_eq!(key_secrets(&fx).await, 0);
        assert_eq!(
            one::<i64>(&fx, "SELECT COUNT(*) FROM secrets WHERE name LIKE 'gate:%'").await,
            0
        );

        // Refused by the gate.
        g.answers
            .lock()
            .unwrap()
            .push((400, json!({"error": "sessions are off"})));
        let (_, v) = call(
            &fx,
            &fx.token,
            "server_session",
            json!({"target": "web01", "reason": "b"}),
        )
        .await;
        assert!(text(&v).contains("sessions are off"), "{v}");
        assert_eq!(key_secrets(&fx).await, 0, "gone with the refused request");

        // Denied after parking.
        *g.state.lock().unwrap() = serde_json::from_str(PENDING).unwrap();
        call(
            &fx,
            &fx.token,
            "server_session",
            json!({"target": "web01", "reason": "c"}),
        )
        .await;
        assert_eq!(key_secrets(&fx).await, 1);
        *g.state.lock().unwrap() = json!({"state": "denied", "reason": "no"});
        refresh(&fx).await;
        assert_eq!(key_secrets(&fx).await, 0, "gone at once on denied");

        // Expired without a decision (this run is stopping by now: the call ends, the request stays).
        *g.state.lock().unwrap() = serde_json::from_str(PENDING).unwrap();
        call(
            &fx,
            &fx.token,
            "server_session",
            json!({"target": "web01", "reason": "d"}),
        )
        .await;
        assert_eq!(key_secrets(&fx).await, 1);
        *g.state.lock().unwrap() = json!({"state": "expired"});
        refresh(&fx).await;
        assert_eq!(key_secrets(&fx).await, 0, "gone at once on expired");
    }

    #[tokio::test]
    async fn a_runner_run_gets_no_session() {
        let fx = fx_with(Duration::from_secs(30)).await;
        let seen = setup(&fx, approved_session()).await.seen;
        give_servers(&fx, "lead", &["web01"]).await;
        let run = fx.run.clone();
        fx.st
            .sched
            .db()
            .call(move |c| Ok(c.execute("UPDATE runs SET runner='mac' WHERE id=?1", [run])?))
            .await
            .unwrap();
        let names = tool_names(&fx, &fx.token).await;
        assert!(names.contains(&"server_run".to_owned()), "{names:?}");
        assert!(!names.contains(&"server_session".to_owned()), "{names:?}");
        let (_, v) = call(
            &fx,
            &fx.token,
            "server_session",
            json!({"target": "web01", "reason": "r"}),
        )
        .await;
        assert_eq!(v["isError"], true, "{v}");
        assert!(seen.lock().unwrap().is_empty(), "nothing was submitted");
        assert_eq!(one::<i64>(&fx, "SELECT COUNT(*) FROM gate_requests").await, 0);
    }

    #[tokio::test]
    async fn no_agent_and_no_person_reaches_the_key() {
        let fx = fx_with(Duration::from_secs(30)).await;
        add_admin(&fx).await;
        for name in ["gate-key:x", "gate:x"] {
            let only = fx
                .st
                .sched
                .db()
                .call(move |c| crate::worker::secrets::worker_only(c, name))
                .await
                .unwrap();
            assert!(only, "{name}");
            let (s, _) = human(&fx, "PUT", &format!("/secrets/{name}"), json!({"value": "v"})).await;
            assert_eq!(s, axum::http::StatusCode::BAD_REQUEST, "{name}");
            let (s, _) = human(&fx, "DELETE", &format!("/secrets/{name}"), Value::Null).await;
            assert_eq!(s, axum::http::StatusCode::BAD_REQUEST, "{name}");
            let (s, v) = human(
                &fx,
                "PUT",
                "/gates/evil",
                json!({"name": "evil", "url": "http://127.0.0.1:1", "token_secret": name}),
            )
            .await;
            assert_eq!(s, axum::http::StatusCode::BAD_REQUEST, "{name} is no gate token");
            assert!(v.to_string().contains("reserved"), "{v}");
        }
    }

    #[tokio::test]
    async fn request_approval_never_reaches_hypergate() {
        let fx = fx_with(Duration::from_secs(30)).await;
        let seen = setup(&fx, approved("ok")).await.seen;
        for args in [
            json!({"action": "ssh:web01", "detail": "d"}),
            json!({"action": "ssh:web01", "detail": "d", "gate": "hypergate"}),
        ] {
            let (_, v) = call(&fx, &fx.token, "request_approval", args).await;
            assert!(text(&v).contains("no such approval gate"), "{v}");
        }
        assert!(seen.lock().unwrap().is_empty());
        let (url, _) = gates::tests::fake_gate().await;
        human(&fx, "PUT", "/secrets/TORWART_TOKEN", json!({"value": "t0ken"})).await;
        human(
            &fx,
            "PUT",
            "/gates/torwart",
            json!({"name": "torwart", "url": url, "token_secret": "TORWART_TOKEN"}),
        )
        .await;
        let (_, v) = call(
            &fx,
            &fx.token,
            "request_approval",
            json!({"action": "ssh:web01", "detail": "d"}),
        )
        .await;
        assert_eq!(v["isError"], false, "the only other gate needs no name: {v}");
    }
}
