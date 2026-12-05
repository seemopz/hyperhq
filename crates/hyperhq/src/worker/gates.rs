//! External approval gates (spec §7), version 1 of `docs/approval-gate-interface.md`. A request is
//! submitted to the gate, polled until it is final, and its outcome (with any short-lived
//! credential, kept encrypted) wakes the asking agent.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use anyhow::{Context, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::audit::Who;
use super::scheduler::Scheduler;
use super::secrets::Vault;
use super::store;
use crate::db::{new_id, now_ms};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Gate {
    pub name: String,
    pub url: String,
    pub token_secret: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Request {
    pub id: String,
    pub gate: String,
    pub gate_id: String,
    pub task_id: String,
    pub agent_id: String,
    pub action: String,
    pub detail: String,
    pub state: String,
    pub reason: Option<String>,
    pub decidable: bool,
    pub credential_kind: Option<String>,
    pub expires_ms: Option<i64>,
    pub created_ms: i64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Credential {
    pub kind: String,
    pub value: String,
    pub expires_ms: i64,
}

/// What a command or read printed (interface v2); `exit_code` is null when it is unknown.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GateResult {
    pub exit_code: Option<i32>,
    pub output: String,
    pub truncated: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct State {
    pub state: String,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub decidable_elsewhere: bool,
    #[serde(default)]
    pub credential: Option<Credential>,
    #[serde(default)]
    pub result: Option<GateResult>,
}

pub const FINAL: &[&str] = &["approved", "denied", "expired"];

pub fn validate(g: &Gate) -> anyhow::Result<()> {
    ensure!(
        (1..=40).contains(&g.name.len())
            && g.name
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'),
        "gate names use a-z, 0-9 and -"
    );
    ensure!(
        g.url.starts_with("https://") || g.url.starts_with("http://"),
        "the gate URL must be http(s)"
    );
    ensure!(
        super::secrets::valid_name(&g.token_secret),
        "token_secret names a company secret"
    );
    ensure!(
        !super::secrets::WORKER_ONLY_SECRETS.contains(&g.token_secret.as_str())
            && !super::hosts::is_key_secret(&g.token_secret)
            && !super::runners::is_password_secret(&g.token_secret)
            && !is_gate_secret(&g.token_secret),
        "that secret is reserved for another purpose"
    );
    Ok(())
}

pub fn save(c: &Connection, g: &Gate) -> anyhow::Result<()> {
    validate(g)?;
    c.execute(
        "INSERT INTO gates(name, url, token_secret, updated_ms) VALUES(?1, ?2, ?3, ?4)
         ON CONFLICT(name) DO UPDATE SET url=?2, token_secret=?3, updated_ms=?4",
        params![g.name, g.url.trim_end_matches('/'), g.token_secret, now_ms()],
    )?;
    Ok(())
}

pub fn get(c: &Connection, name: &str) -> anyhow::Result<Option<Gate>> {
    Ok(
        c.query_row("SELECT name, url, token_secret FROM gates WHERE name=?1", [name], |r| {
            Ok(Gate {
                name: r.get(0)?,
                url: r.get(1)?,
                token_secret: r.get(2)?,
            })
        })
        .optional()?,
    )
}

pub fn list(c: &Connection) -> anyhow::Result<Vec<Gate>> {
    let names: Vec<String> = c
        .prepare("SELECT name FROM gates ORDER BY name")?
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    Ok(names.iter().filter_map(|n| get(c, n).ok().flatten()).collect())
}

pub fn delete(c: &Connection, name: &str) -> anyhow::Result<bool> {
    Ok(c.execute("DELETE FROM gates WHERE name=?1", [name])? > 0)
}

const COLUMNS: &str = "id, gate, gate_id, task_id, agent_id, action, detail, state, reason, decidable, \
                       credential_kind, expires_ms, created_ms";

fn row(r: &rusqlite::Row) -> rusqlite::Result<Request> {
    Ok(Request {
        id: r.get(0)?,
        gate: r.get(1)?,
        gate_id: r.get(2)?,
        task_id: r.get(3)?,
        agent_id: r.get(4)?,
        action: r.get(5)?,
        detail: r.get(6)?,
        state: r.get(7)?,
        reason: r.get(8)?,
        decidable: r.get(9)?,
        credential_kind: r.get(10)?,
        expires_ms: r.get(11)?,
        created_ms: r.get(12)?,
    })
}

pub fn get_request(c: &Connection, id: &str) -> anyhow::Result<Option<Request>> {
    Ok(
        c.query_row(&format!("SELECT {COLUMNS} FROM gate_requests WHERE id=?1"), [id], row)
            .optional()?,
    )
}

pub fn requests(c: &Connection, pending_only: bool) -> anyhow::Result<Vec<Request>> {
    // Pending ones are all polled, except those a call still waits for (`hypergate`); the list for
    // people shows the latest 200.
    let sql = if pending_only {
        format!(
            "SELECT {COLUMNS} FROM gate_requests WHERE state='pending' AND held_until_ms<={} ORDER BY created_ms",
            now_ms()
        )
    } else {
        format!("SELECT {COLUMNS} FROM gate_requests ORDER BY state='pending' DESC, created_ms DESC LIMIT 200")
    };
    let mut q = c.prepare(&sql)?;
    Ok(q.query_map([], row)?.collect::<Result<_, _>>()?)
}

/// The secret holding a request's credential.
pub fn credential_secret(id: &str) -> String {
    format!("gate:{id}")
}

/// Whether `name` is a request's credential or a HyperGate session's private key
/// (`hypergate::key_secret`): kept by the worker, never set, removed or read by anyone else.
pub fn is_gate_secret(name: &str) -> bool {
    name.starts_with("gate:") || name.starts_with("gate-key:")
}

fn http() -> &'static reqwest::Client {
    static C: OnceLock<reqwest::Client> = OnceLock::new();
    C.get_or_init(|| {
        reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("http client")
    })
}

async fn error_of(r: reqwest::Response) -> String {
    let status = r.status();
    let body: serde_json::Value = r.json().await.unwrap_or_default();
    body["error"]
        .as_str()
        .map_or_else(|| format!("gate answered {status}"), str::to_owned)
}

pub struct Submission<'a> {
    pub request_id: &'a str,
    pub company: &'a str,
    pub agent: &'a str,
    pub task_id: &'a str,
    pub task_title: &'a str,
    pub action: &'a str,
    pub detail: &'a str,
}

pub async fn submit(g: &Gate, token: &str, s: &Submission<'_>) -> anyhow::Result<String> {
    let body = json!({
        "request_id": s.request_id, "company": s.company, "agent": s.agent,
        "task": {"id": s.task_id, "title": s.task_title}, "action": s.action, "detail": s.detail,
    });
    submit_body(g, token, &body).await?.map_err(anyhow::Error::msg)
}

/// Submits any request body (v1 or v2): `Ok(Ok(gate_id))` when taken, `Ok(Err(error))` when the
/// gate answered anything else (a stopped HyperGate answers 503: sending it again later would run
/// it after the owner resumes). `Err`: no answer, so it is not known whether the gate has it.
pub async fn submit_body(g: &Gate, token: &str, body: &serde_json::Value) -> anyhow::Result<Result<String, String>> {
    let r = http()
        .post(format!("{}/v1/requests", g.url))
        .bearer_auth(token)
        .json(body)
        .send()
        .await
        .with_context(|| format!("gate {} unreachable", g.name))?;
    if !r.status().is_success() {
        return Ok(Err(error_of(r).await));
    }
    let v: serde_json::Value = r.json().await?;
    Ok(Ok(v["gate_id"]
        .as_str()
        .map(str::to_owned)
        .context("the gate sent no gate_id")?))
}

/// The gate took request `id`, perhaps on a later try: its id is kept and the request audited once.
pub fn taken(c: &Connection, id: &str, gate_id: &str, who: Who) -> anyhow::Result<()> {
    let n = c.execute(
        "UPDATE gate_requests SET gate_id=?2 WHERE id=?1 AND gate_id=''",
        params![id, gate_id],
    )?;
    if n > 0 {
        let (gate, action): (String, String) =
            c.query_row("SELECT gate, action FROM gate_requests WHERE id=?1", [id], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?;
        super::audit::record(c, who, "gate.request", id, &json!({"gate": gate, "action": action}))?;
    }
    Ok(())
}

/// Resolves the task's gate inbox item once none of its requests is pending.
pub fn settle_inbox(c: &Connection, task_id: &str) -> anyhow::Result<()> {
    c.execute(
        "UPDATE inbox SET resolved_ms=?2 WHERE task_id=?1 AND kind='gate' AND resolved_ms IS NULL
           AND NOT EXISTS(SELECT 1 FROM gate_requests WHERE task_id=?1 AND state='pending')",
        params![task_id, now_ms()],
    )?;
    Ok(())
}

/// The request's state; `None` if the gate does not know it (404).
pub async fn state(g: &Gate, token: &str, gate_id: &str) -> anyhow::Result<Option<State>> {
    let r = http()
        .get(format!("{}/v1/requests/{gate_id}", g.url))
        .bearer_auth(token)
        .send()
        .await?;
    if r.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    ensure!(r.status().is_success(), "{}", error_of(r).await);
    Ok(Some(r.json().await?))
}

pub async fn decide(
    g: &Gate,
    token: &str,
    gate_id: &str,
    approve: bool,
    by: &str,
    reason: Option<&str>,
) -> anyhow::Result<()> {
    let r = http()
        .post(format!("{}/v1/requests/{gate_id}/decision", g.url))
        .bearer_auth(token)
        .json(&json!({"approve": approve, "by": by, "reason": reason}))
        .send()
        .await?;
    ensure!(r.status().is_success(), "{}", error_of(r).await);
    Ok(())
}

pub fn token(c: &Connection, vault: Option<&Vault>, g: &Gate) -> anyhow::Result<String> {
    vault
        .context("this worker has no secret store")?
        .read(c, &g.token_secret, Who::SYSTEM)?
        .with_context(|| format!("secret {} (token of gate {}) is missing", g.token_secret, g.name))
}

pub fn insert(
    c: &Connection,
    gate: &str,
    task: &str,
    agent: &str,
    action: &str,
    detail: &str,
) -> anyhow::Result<String> {
    ensure!(
        !action.trim().is_empty() && action.len() <= 200,
        "an action of up to 200 characters"
    );
    ensure!(detail.len() <= 4000, "the detail is longer than 4000 characters");
    let id = new_id();
    c.execute(
        "INSERT INTO gate_requests(id, gate, gate_id, task_id, agent_id, action, detail, created_ms)
         VALUES(?1, ?2, '', ?3, ?4, ?5, ?6, ?7)",
        params![id, gate, task, agent, action, detail, now_ms()],
    )?;
    Ok(id)
}

/// Records what the gate says. A final state stores the credential, resolves the inbox item and
/// returns the (agent, task) to wake; anything else only refreshes `decidable`.
pub fn apply(
    c: &Connection,
    vault: Option<&Vault>,
    req: &Request,
    s: &State,
) -> anyhow::Result<Option<(String, String)>> {
    if !FINAL.contains(&s.state.as_str()) {
        c.execute(
            "UPDATE gate_requests SET decidable=?2 WHERE id=?1",
            params![req.id, s.decidable_elsewhere],
        )?;
        return Ok(None);
    }
    let cred = s.credential.as_ref().filter(|_| s.state == "approved");
    // A session lasts at most 120 minutes: its key is not kept longer, whatever the gate says.
    let expires = cred.map(|x| match x.kind.as_str() {
        super::hypergate::SESSION => x.expires_ms.min(now_ms() + super::hypergate::SESSION_MAX_MS),
        _ => x.expires_ms,
    });
    if let (Some(cr), Some(v)) = (cred, vault) {
        v.put(c, &credential_secret(&req.id), &cr.value, Who::SYSTEM)?;
    }
    let n = c.execute(
        "UPDATE gate_requests SET state=?2, reason=?3, credential_kind=?4, expires_ms=?5, decided_ms=?6, result=?7
         WHERE id=?1 AND state='pending'",
        params![
            req.id,
            s.state,
            s.reason,
            cred.map(|x| &x.kind),
            expires,
            now_ms(),
            s.result.as_ref().map(serde_json::to_string).transpose()?
        ],
    )?;
    if n == 0 {
        return Ok(None);
    }
    // A session's private key is of no use without its credential (denied, expired).
    if cred.is_none() {
        super::secrets::delete(c, &super::hypergate::key_secret(&req.id), Who::SYSTEM)?;
    }
    let note = match &s.reason {
        Some(r) => format!("Gate {}: {} {} ({r})", req.gate, req.action, s.state),
        None => format!("Gate {}: {} {}", req.gate, req.action, s.state),
    };
    store::insert_comment(c, &req.task_id, "system", None, &note)?;
    settle_inbox(c, &req.task_id)?;
    super::audit::record(c, Who::SYSTEM, "gate.final", &req.id, &json!({"state": s.state}))?;
    Ok(Some((req.agent_id.clone(), req.task_id.clone())))
}

/// Asks the gate for the state of one request and applies it.
/// No decision after this long ends a request as expired, so a task never waits forever.
const MAX_PENDING_MS: i64 = 7 * 24 * 3_600_000;

/// Ends a request without the gate (removed gate, forgotten request, too old) and wakes the agent.
async fn expire(sched: &Arc<Scheduler>, req: Request, why: &str) -> anyhow::Result<()> {
    let s = State {
        state: "expired".into(),
        reason: Some(why.into()),
        decidable_elsewhere: false,
        credential: None,
        result: None,
    };
    let wake = sched
        .db()
        .call(move |c| {
            let tx = c.transaction()?;
            let w = apply(&tx, None, &req, &s)?;
            tx.commit()?;
            Ok(w)
        })
        .await?;
    if let Some((agent, task)) = wake {
        sched.enqueue(&agent, &task, "approval").await?;
    }
    Ok(())
}

/// Asks the gate for the state of one request and applies it.
pub async fn refresh(sched: &Arc<Scheduler>, req: Request) -> anyhow::Result<()> {
    if now_ms() - req.created_ms > MAX_PENDING_MS {
        return expire(sched, req, "no decision within 7 days").await;
    }
    if req.gate_id.is_empty() {
        return resubmit(sched, req).await;
    }
    let vault = sched.vault().cloned();
    let (v2, gname) = (vault.clone(), req.gate.clone());
    let found = sched
        .db()
        .call(move |c| {
            let Some(g) = get(c, &gname)? else { return Ok(None) };
            let t = token(c, v2.as_deref(), &g)?;
            Ok(Some((g, t)))
        })
        .await?;
    let Some((gate, token)) = found else {
        return expire(sched, req, "the gate was removed").await;
    };
    let Some(s) = state(&gate, &token, &req.gate_id).await? else {
        return expire(sched, req, "the gate no longer knows this request").await;
    };
    let wake = sched
        .db()
        .call(move |c| {
            let tx = c.transaction()?;
            let w = apply(&tx, vault.as_deref(), &req, &s)?;
            tx.commit()?;
            Ok(w)
        })
        .await?;
    if let Some((agent, task)) = wake {
        sched.enqueue(&agent, &task, "approval").await?;
    }
    Ok(())
}

/// A request with a stored body that the gate may not have (HyperGate): sent again with the same
/// id, which the gate takes once. A v1 request has no body; `request_approval` is still sending it.
async fn resubmit(sched: &Arc<Scheduler>, req: Request) -> anyhow::Result<()> {
    let (vault, gname, id) = (sched.vault().cloned(), req.gate.clone(), req.id.clone());
    let found = sched
        .db()
        .call(move |c| {
            let body: Option<String> = c
                .query_row("SELECT body FROM gate_requests WHERE id=?1", [&id], |r| r.get(0))
                .optional()?
                .flatten();
            let Some(body) = body else { return Ok(None) };
            let gate = get(c, &gname)?;
            let token = gate.as_ref().map(|g| token(c, vault.as_deref(), g)).transpose()?;
            Ok(Some((body, gate.zip(token))))
        })
        .await?;
    let Some((body, gate)) = found else { return Ok(()) };
    let Some((gate, token)) = gate else {
        return expire(sched, req, "the gate was removed").await;
    };
    match submit_body(&gate, &token, &serde_json::from_str(&body)?).await? {
        Ok(gate_id) => sched.db().call(move |c| taken(c, &req.id, &gate_id, Who::SYSTEM)).await,
        Err(refusal) => expire(sched, req, &format!("the gate refused it: {refusal}")).await,
    }
}

/// Requests that never reached their gate (the worker stopped in between) and cannot be sent
/// again, and credentials past their expiry, are removed. A HyperGate request whose waiting call
/// is gone (its hold ran out) is parked.
pub(super) fn housekeeping(c: &Connection, vault: Option<&Vault>, now: i64) -> anyhow::Result<()> {
    c.execute(
        "DELETE FROM gate_requests WHERE gate_id='' AND state='pending' AND body IS NULL AND created_ms<?1",
        [now - 5 * 60_000],
    )?;
    let stale: Vec<String> = c
        .prepare("SELECT id FROM gate_requests WHERE state='pending' AND held_until_ms BETWEEN 1 AND ?1")?
        .query_map([now], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    for id in stale {
        super::hypergate::park(c, &id, None, Who::SYSTEM)?;
    }
    let expired: Vec<String> = c
        .prepare("SELECT id FROM gate_requests WHERE credential_kind IS NOT NULL AND expires_ms<?1")?
        .query_map([now], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    for id in expired {
        if vault.is_some() {
            super::secrets::delete(c, &credential_secret(&id), Who::SYSTEM)?;
        }
        super::secrets::delete(c, &super::hypergate::key_secret(&id), Who::SYSTEM)?;
        c.execute("UPDATE gate_requests SET credential_kind=NULL WHERE id=?1", [&id])?;
    }
    Ok(())
}

/// Polls pending requests every 10 s; a gate that does not answer is logged at most every 10 min.
pub async fn poll_loop(sched: Arc<Scheduler>) {
    let mut last_log: Option<tokio::time::Instant> = None;
    loop {
        tokio::time::sleep(Duration::from_secs(10)).await;
        let vault = sched.vault().cloned();
        let _ = sched
            .db()
            .call(move |c| housekeeping(c, vault.as_deref(), now_ms()))
            .await;
        let pending = sched.db().call(|c| requests(c, true)).await.unwrap_or_default();
        for req in pending {
            if let Err(e) = refresh(&sched, req).await
                && last_log.is_none_or(|t| t.elapsed() > Duration::from_secs(600))
            {
                tracing::warn!("approval gate: {e:#}");
                last_log = Some(tokio::time::Instant::now());
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use axum::Router;
    use axum::extract::Path;
    use axum::routing::{get, post};
    use std::sync::Mutex;

    /// A fake gate: approves with a credential once told to (through `decision`), and records it.
    pub async fn fake_gate() -> (String, Arc<Mutex<Vec<serde_json::Value>>>) {
        let seen: Arc<Mutex<Vec<serde_json::Value>>> = Arc::default();
        let (s1, s2) = (seen.clone(), seen.clone());
        let app = Router::new()
            .route(
                "/v1/requests",
                post(move |axum::Json(b): axum::Json<serde_json::Value>| {
                    let s = s1.clone();
                    async move {
                        s.lock().unwrap().push(b);
                        (axum::http::StatusCode::CREATED, axum::Json(json!({"gate_id": "g1", "state": "pending"})))
                    }
                }),
            )
            .route(
                "/v1/requests/{id}",
                get(move |Path(_id): Path<String>| {
                    let s = s2.clone();
                    async move {
                        let decided = s.lock().unwrap().iter().any(|v| v.get("approve").is_some());
                        axum::Json(if decided {
                            json!({"state": "approved", "credential": {"kind": "token", "value": "short-lived", "expires_ms": i64::MAX}})
                        } else {
                            json!({"state": "pending", "decidable_elsewhere": true})
                        })
                    }
                }),
            )
            .route(
                "/v1/requests/{id}/decision",
                post({
                    let s = seen.clone();
                    move |axum::Json(b): axum::Json<serde_json::Value>| {
                        let s = s.clone();
                        async move {
                            s.lock().unwrap().push(b);
                            axum::http::StatusCode::NO_CONTENT
                        }
                    }
                }),
            );
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(l, app).await });
        (url, seen)
    }

    #[test]
    fn housekeeping_drops_unsent_requests_and_expired_credentials() {
        let dir = tempfile::tempdir().unwrap();
        let vault = Vault::open(&dir.path().join("k")).unwrap();
        let c = crate::db::open_memory(crate::db::COMPANY_MIGRATIONS).unwrap();
        c.pragma_update(None, "foreign_keys", "off").unwrap();
        let unsent = insert(&c, "torwart", "t1", "a1", "ssh:x", "d").unwrap();
        let sent = insert(&c, "torwart", "t1", "a1", "ssh:y", "d").unwrap();
        c.execute("UPDATE gate_requests SET gate_id='g1' WHERE id=?1", [&sent])
            .unwrap();
        let req = get_request(&c, &sent).unwrap().unwrap();
        let approved = State {
            state: "approved".into(),
            reason: None,
            decidable_elsewhere: false,
            credential: Some(Credential {
                kind: "token".into(),
                value: "short-lived".into(),
                expires_ms: 1_000,
            }),
            result: None,
        };
        assert!(apply(&c, Some(&vault), &req, &approved).unwrap().is_some());
        let secret = credential_secret(&sent);
        assert!(vault.read(&c, &secret, Who::SYSTEM).unwrap().is_some());

        housekeeping(&c, Some(&vault), now_ms() + 6 * 60_000).unwrap();
        assert!(get_request(&c, &unsent).unwrap().is_none(), "never reached its gate");
        let req = get_request(&c, &sent).unwrap().unwrap();
        assert_eq!(req.state, "approved", "the decision stays");
        assert_eq!(req.credential_kind, None);
        assert_eq!(
            vault.read(&c, &secret, Who::SYSTEM).unwrap(),
            None,
            "expired credential removed"
        );
    }

    #[test]
    fn gates_are_validated() {
        let g = Gate {
            name: "torwart".into(),
            url: "https://torwart.example.org".into(),
            token_secret: "TORWART_TOKEN".into(),
        };
        assert!(validate(&g).is_ok());
        assert!(
            validate(&Gate {
                url: "ftp://x".into(),
                ..g.clone()
            })
            .is_err()
        );
        assert!(
            validate(&Gate {
                name: "Tor Wart".into(),
                ..g.clone()
            })
            .is_err()
        );
        assert!(
            validate(&Gate {
                token_secret: "HOST_KEY_MAC".into(),
                ..g
            })
            .is_err(),
            "a remote host's key is no gate token"
        );
    }

    #[test]
    fn a_runner_password_is_no_gate_token() {
        let mut g: Gate = serde_json::from_value(serde_json::json!({
            "name": "ci", "url": "https://ci.example.org/check", "token_secret": "RUNNER_PASSWORD_MAC"
        }))
        .unwrap();
        assert!(validate(&g).unwrap_err().to_string().contains("reserved"));
        g.token_secret = "CI_TOKEN".into();
        assert!(validate(&g).is_ok());
    }
}
