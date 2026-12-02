//! Remote runners (mac remote runner design 2026-11-20): machines, first a macOS VM on the
//! owner's Mac, where a runner program dials out to HyperHQ and runs agents' CLIs itself. An admin
//! creates a runner and gets a one-time pairing code; the runner trades it (with the VM's
//! password, which goes to the vault) for its own token and then polls for work. Its root helper
//! has a second token, valid only on `runner/root/*` (see `sudo`).

use anyhow::ensure;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::audit::Who;
use super::hosts::valid_label;
use super::secrets::Vault;
use crate::auth::{new_token, sha256_hex};
use crate::db::now_ms;

/// The runner protocol version this server speaks; it also takes the one before.
pub const PROTOCOL: u32 = 1;
/// A pairing code works once, for this long.
pub const CODE_TTL_MS: i64 = 15 * 60_000;
/// A runner that polled within this time is online.
pub const ONLINE_MS: i64 = 60_000;

fn one() -> u32 {
    1
}

/// What an admin sets for a runner.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    #[serde(default)]
    pub labels: Vec<String>,
    #[serde(default = "one")]
    pub max_runs: u32,
    #[serde(default)]
    pub paused: bool,
    /// "Agents may sudo": `request_sudo` asks nobody. Only one run at a time fits then.
    #[serde(default)]
    pub sudo: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Runner {
    pub name: String,
    pub labels: Vec<String>,
    /// As set; `room` is what counts.
    pub max_runs: u32,
    pub paused: bool,
    pub sudo: bool,
    /// What the runner reported in its last poll.
    pub state: Option<Value>,
    pub last_poll_ms: Option<i64>,
    /// When its root helper last polled.
    pub root_last_poll_ms: Option<i64>,
    /// Whether a pairing went through (it has a token).
    pub paired: bool,
    /// Its root helper still runs the command of a run that is over, until its next poll.
    pub stopping_command: bool,
}

impl Runner {
    /// A runner's name counts as one of its labels.
    pub fn has_label(&self, l: &str) -> bool {
        self.name == l || self.labels.iter().any(|x| x == l)
    }

    /// How many runs may be here at once.
    pub fn room(&self) -> u32 {
        // Root's commands reach every run here.
        if self.sudo { 1 } else { self.max_runs }
    }

    pub fn online(&self, now: i64) -> bool {
        self.last_poll_ms.is_some_and(|t| now - t <= ONLINE_MS)
    }
}

pub fn validate(name: &str, s: &Settings) -> anyhow::Result<()> {
    ensure!(
        valid_label(name),
        "runner names use a-z, 0-9 and -, up to 32 characters"
    );
    for l in &s.labels {
        ensure!(valid_label(l), "labels use a-z, 0-9 and -, up to 32 characters ({l:?})");
    }
    ensure!(s.max_runs >= 1, "a runner needs room for at least one run");
    Ok(())
}

/// The vault secret holding the runner VM's password (for Screen Sharing; never given to a run).
pub fn password_secret(name: &str) -> String {
    format!("RUNNER_PASSWORD_{}", name.to_ascii_uppercase())
}

pub fn is_password_secret(name: &str) -> bool {
    name.starts_with("RUNNER_PASSWORD_")
}

fn secret_of(kind: &str, slug: &str) -> (String, String) {
    let plain = format!("ghq_{kind}_{slug}_{}", new_token().0);
    let hash = sha256_hex(&plain);
    (plain, hash)
}

/// Adds a runner; returns its pairing code (shown once).
pub fn create(c: &Connection, name: &str, s: &Settings, slug: &str) -> anyhow::Result<String> {
    validate(name, s)?;
    let (code, hash) = secret_of("rp", slug);
    let now = now_ms();
    c.execute(
        "INSERT INTO runners(name, labels, max_runs, paused, code_hash, code_expires_ms, created_ms, sudo)
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            name,
            serde_json::to_string(&s.labels)?,
            s.max_runs,
            s.paused,
            hash,
            now + CODE_TTL_MS,
            now,
            s.sudo
        ],
    )?;
    Ok(code)
}

/// A fresh pairing code (after a reset); pairing with it replaces the token and the password.
pub fn new_code(c: &Connection, name: &str, slug: &str) -> anyhow::Result<String> {
    let (code, hash) = secret_of("rp", slug);
    let n = c.execute(
        "UPDATE runners SET code_hash=?2, code_expires_ms=?3 WHERE name=?1",
        params![name, hash, now_ms() + CODE_TTL_MS],
    )?;
    ensure!(n == 1, "no runner named {name}");
    Ok(code)
}

pub fn set(c: &Connection, name: &str, s: &Settings) -> anyhow::Result<bool> {
    validate(name, s)?;
    Ok(c.execute(
        "UPDATE runners SET labels=?2, max_runs=?3, paused=?4, sudo=?5 WHERE name=?1",
        params![name, serde_json::to_string(&s.labels)?, s.max_runs, s.paused, s.sudo],
    )? == 1)
}

fn row(r: &rusqlite::Row) -> rusqlite::Result<Runner> {
    let labels: String = r.get(1)?;
    let state: Option<String> = r.get(4)?;
    Ok(Runner {
        name: r.get(0)?,
        labels: serde_json::from_str(&labels).unwrap_or_default(),
        max_runs: r.get(2)?,
        paused: r.get(3)?,
        state: state.and_then(|s| serde_json::from_str(&s).ok()),
        last_poll_ms: r.get(5)?,
        paired: r.get(6)?,
        root_last_poll_ms: r.get(7)?,
        sudo: r.get(8)?,
        stopping_command: r.get(9)?,
    })
}

const COLUMNS: &str =
    "name, labels, max_runs, paused, state, last_poll_ms, token_hash IS NOT NULL, root_last_poll_ms, sudo,
     EXISTS(SELECT 1 FROM sudo_commands s JOIN runs r ON r.id=s.run_id
            WHERE s.runner=runners.name AND s.state='running' AND r.status<>'running')";

pub fn get(c: &Connection, name: &str) -> anyhow::Result<Option<Runner>> {
    Ok(
        c.query_row(&format!("SELECT {COLUMNS} FROM runners WHERE name=?1"), [name], row)
            .optional()?,
    )
}

pub fn list(c: &Connection) -> anyhow::Result<Vec<Runner>> {
    Ok(c.prepare(&format!("SELECT {COLUMNS} FROM runners ORDER BY name"))?
        .query_map([], row)?
        .collect::<Result<_, _>>()?)
}

/// Removes the runner, its password and its task bindings; its tokens stop working at once, and
/// commands waiting for its root helper are closed.
pub fn delete(c: &Connection, name: &str, who: Who) -> anyhow::Result<bool> {
    super::sudo::close_open(
        c,
        name,
        "The runner was removed. If this command had already started, it may have run.",
    )?;
    super::secrets::delete(c, &password_secret(name), who)?;
    c.execute("DELETE FROM task_runners WHERE runner=?1", [name])?;
    Ok(c.execute("DELETE FROM runners WHERE name=?1", [name])? > 0)
}

/// What a pairing hands out, once: only the tokens' hashes are kept.
pub struct Paired {
    pub name: String,
    pub token: String,
    /// The root helper's own token.
    pub root_token: String,
}

/// Trades a valid pairing code for the runner's tokens (one use, within `CODE_TTL_MS`) and keeps
/// the VM password in the vault. `None` for a wrong, used or expired code.
pub fn pair(
    c: &Connection,
    vault: &Vault,
    code: &str,
    password: &str,
    slug: &str,
    now: i64,
) -> anyhow::Result<Option<Paired>> {
    let (token, hash) = secret_of("rk", slug);
    let (root_token, root_hash) = secret_of("rr", slug);
    // One statement: two racing calls with the same code cannot both get a token.
    let name: Option<String> = c
        .query_row(
            "UPDATE runners SET token_hash=?2, root_token_hash=?4, root_last_poll_ms=NULL,
                    code_hash=NULL, code_expires_ms=NULL
             WHERE code_hash=?1 AND code_expires_ms>=?3 RETURNING name",
            params![sha256_hex(code), hash, now, root_hash],
            |r| r.get(0),
        )
        .optional()?;
    let Some(name) = name else { return Ok(None) };
    vault.put(c, &password_secret(&name), password, Who::SYSTEM)?;
    super::sudo::close_open(
        c,
        &name,
        "The runner was paired again. If this command had already started, it may have run on the old one.",
    )?;
    Ok(Some(Paired {
        name,
        token,
        root_token,
    }))
}

/// The runner's VM is new: its tasks start again from origin, wherever they run next.
pub fn unbind_tasks(c: &Connection, name: &str) -> anyhow::Result<()> {
    // Only unfinished tasks are told: a binding outlives its task.
    let tasks: Vec<String> = c
        .prepare(
            "SELECT r.task_id FROM task_runners r JOIN tasks t ON t.id=r.task_id
             WHERE r.runner=?1 AND t.status NOT IN ('done', 'cancelled')",
        )?
        .query_map([name], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    for task in &tasks {
        let message = format!(
            "Runner {name} was set up anew. What this task had only in the old VM is gone; its next run starts from origin."
        );
        super::store::upsert_inbox(c, "runner_reset", Some(task), None, &message)?;
    }
    c.execute("DELETE FROM task_runners WHERE runner=?1", [name])?;
    Ok(())
}

/// The runner a token belongs to.
pub fn by_token(c: &Connection, token: &str) -> anyhow::Result<Option<String>> {
    Ok(c.query_row(
        "SELECT name FROM runners WHERE token_hash=?1",
        [sha256_hex(token)],
        |r| r.get(0),
    )
    .optional()?)
}

/// The runner a root helper's token belongs to.
pub fn by_root_token(c: &Connection, token: &str) -> anyhow::Result<Option<String>> {
    Ok(c.query_row(
        "SELECT name FROM runners WHERE root_token_hash=?1",
        [sha256_hex(token)],
        |r| r.get(0),
    )
    .optional()?)
}

/// Whether `name`'s root helper polled within `ONLINE_MS`.
pub fn root_online(c: &Connection, name: &str, now: i64) -> anyhow::Result<bool> {
    let last: Option<i64> = c
        .query_row("SELECT root_last_poll_ms FROM runners WHERE name=?1", [name], |r| {
            r.get(0)
        })
        .optional()?
        .flatten();
    Ok(last.is_some_and(|t| now - t <= ONLINE_MS))
}

pub fn record_root_poll(c: &Connection, name: &str, now: i64) -> anyhow::Result<()> {
    c.execute(
        "UPDATE runners SET root_last_poll_ms=?2 WHERE name=?1",
        params![name, now],
    )?;
    Ok(())
}

pub fn record_poll(c: &Connection, name: &str, state: &Value, now: i64) -> anyhow::Result<()> {
    c.execute(
        "UPDATE runners SET state=?2, last_poll_ms=?3 WHERE name=?1",
        params![name, state.to_string(), now],
    )?;
    Ok(())
}

/// Whether a runner speaking `reported` may work with a server speaking `ours`: the same version or
/// the one before, so a server release does not stop the Macs until they are upgraded.
pub fn in_window_of(ours: u32, reported: u32) -> bool {
    reported == ours || reported + 1 == ours
}

pub fn in_window(reported: u32) -> bool {
    in_window_of(PROTOCOL, reported)
}

/// Whether runs may go to `r` now; `Err` says why not (shown as the queue reason).
/// `allow_unsandboxed`: the worker runs with `dev = true`, where a runner without its sandbox is
/// fine (tests, a developer's machine); otherwise such a runner never gets work.
pub fn usable(r: &Runner, now: i64, allow_unsandboxed: bool, pinned: Option<&str>) -> Result<(), String> {
    if !r.paired {
        return Err(format!("runner {} is not paired yet", r.name));
    }
    if r.paused {
        return Err(format!("runner {} is paused", r.name));
    }
    if !r.online(now) {
        return Err(format!("runner {} is offline", r.name));
    }
    // Only while the helper polls: one that is gone must not hold the runner for good.
    if r.stopping_command && r.root_last_poll_ms.is_some_and(|t| now - t <= ONLINE_MS) {
        return Err(format!("runner {} is still stopping an approved command", r.name));
    }
    let state = r.state.clone().unwrap_or_default();
    if state["home"].as_str().is_none_or(str::is_empty) {
        return Err(format!("runner {} did not report its home folder", r.name));
    }
    let protocol = state["protocol"].as_u64().and_then(|p| u32::try_from(p).ok());
    if !protocol.is_some_and(in_window) {
        return Err(format!(
            "runner {} speaks protocol {}, this server {PROTOCOL}: upgrade it with hyperhq mac upgrade",
            r.name,
            protocol.map_or("?".into(), |p| p.to_string())
        ));
    }
    if state["sandbox"]["ok"] != Value::Bool(true) && !allow_unsandboxed {
        return Err(format!("runner {} has no working sandbox", r.name));
    }
    // Also in dev: the runner starts nothing until its cleanup after a run succeeded.
    if let Some(why) = state["blocked"].as_str() {
        let why: String = why.chars().take(300).collect();
        return Err(format!("runner {} takes no new work: {why}", r.name));
    }
    // The runner does not install CLIs itself (a run could change what later runs execute).
    if let Some(v) = pinned
        && state["cli_fixed"] != Value::Bool(true)
        && !state["cli_versions"]
            .as_array()
            .is_some_and(|l| l.iter().any(|x| x == v))
    {
        return Err(format!(
            "runner {} lacks CLI {v}: hyperhq mac upgrade installs it",
            r.name
        ));
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::db::{COMPANY_MIGRATIONS, open_memory};
    use crate::worker::secrets::Vault;

    fn settings(labels: &[&str]) -> Settings {
        Settings {
            labels: labels.iter().map(|s| s.to_string()).collect(),
            max_runs: 1,
            paused: false,
            sudo: false,
        }
    }

    #[test]
    fn validate_names_labels_and_max_runs() {
        assert!(validate("mac-air", &settings(&["xcode"])).is_ok());
        for bad in ["Mac", "", "x_y"] {
            assert!(validate(bad, &settings(&[])).is_err(), "{bad:?}");
        }
        assert!(validate("mac", &settings(&["x_y"])).is_err());
        let mut s = settings(&[]);
        s.max_runs = 0;
        assert!(validate("mac", &s).is_err());
    }

    #[test]
    fn create_pair_once_within_the_ttl() {
        let dir = tempfile::tempdir().unwrap();
        let c = open_memory(COMPANY_MIGRATIONS).unwrap();
        let vault = Vault::open(&dir.path().join("k")).unwrap();
        let code = create(&c, "mac", &settings(&["xcode"]), "lab").unwrap();
        assert!(code.starts_with("ghq_rp_lab_"), "{code}");
        assert!(create(&c, "mac", &settings(&[]), "lab").is_err(), "names are unique");
        let now = now_ms();
        let Paired { name, token, .. } = pair(&c, &vault, &code, "pw", "lab", now).unwrap().unwrap();
        assert_eq!(name, "mac");
        assert!(token.starts_with("ghq_rk_lab_"), "{token}");
        assert_eq!(by_token(&c, &token).unwrap().as_deref(), Some("mac"));
        assert_eq!(by_token(&c, &code).unwrap(), None, "a code is no token");
        assert_eq!(
            vault.read(&c, &password_secret("mac"), Who::SYSTEM).unwrap().as_deref(),
            Some("pw")
        );
        assert!(crate::worker::secrets::worker_only(&c, &password_secret("mac")).unwrap());
        assert!(get(&c, "mac").unwrap().unwrap().paired);
        assert!(
            pair(&c, &vault, &code, "pw", "lab", now).unwrap().is_none(),
            "used once"
        );

        let late = new_code(&c, "mac", "lab").unwrap();
        assert!(
            pair(&c, &vault, &late, "pw", "lab", now_ms() + CODE_TTL_MS + 1_000)
                .unwrap()
                .is_none(),
            "expired"
        );
        let again = new_code(&c, "mac", "lab").unwrap();
        let token2 = pair(&c, &vault, &again, "pw2", "lab", now_ms()).unwrap().unwrap().token;
        assert_eq!(by_token(&c, &token).unwrap(), None, "a new pairing ends the old token");
        assert_eq!(by_token(&c, &token2).unwrap().as_deref(), Some("mac"));
        assert!(new_code(&c, "nope", "lab").is_err());
    }

    #[test]
    fn pair_gives_two_tokens_and_a_new_pairing_ends_both() {
        let dir = tempfile::tempdir().unwrap();
        let c = open_memory(COMPANY_MIGRATIONS).unwrap();
        let vault = Vault::open(&dir.path().join("k")).unwrap();
        let code = create(&c, "mac", &settings(&[]), "lab").unwrap();
        let old = pair(&c, &vault, &code, "pw", "lab", now_ms()).unwrap().unwrap();
        assert!(old.root_token.starts_with("ghq_rr_lab_"), "{}", old.root_token);
        assert_eq!(by_root_token(&c, &old.root_token).unwrap().as_deref(), Some("mac"));
        assert_eq!(
            by_root_token(&c, &old.token).unwrap(),
            None,
            "the runner token is not root's"
        );
        assert_eq!(
            by_token(&c, &old.root_token).unwrap(),
            None,
            "root's is not the runner's"
        );
        let code = new_code(&c, "mac", "lab").unwrap();
        let new = pair(&c, &vault, &code, "pw", "lab", now_ms()).unwrap().unwrap();
        assert_eq!(by_token(&c, &old.token).unwrap(), None);
        assert_eq!(by_root_token(&c, &old.root_token).unwrap(), None);
        assert_eq!(by_root_token(&c, &new.root_token).unwrap().as_deref(), Some("mac"));
        assert!(delete(&c, "mac", Who::SYSTEM).unwrap());
        assert_eq!(by_root_token(&c, &new.root_token).unwrap(), None);
    }

    #[test]
    fn pairing_again_and_deleting_close_open_commands() {
        let dir = tempfile::tempdir().unwrap();
        let c = open_memory(COMPANY_MIGRATIONS).unwrap();
        let vault = Vault::open(&dir.path().join("k")).unwrap();
        let agent = crate::worker::store::insert_agent(&c, "ios", "m", "medium", "p", &Default::default())
            .unwrap()
            .id;
        let t = crate::worker::store::insert_simple_task(&c, "t", "d", Some(&agent))
            .unwrap()
            .id;
        let add = |id: &str, runner: &str, state: &str| {
            c.execute(
                "INSERT INTO approvals(id, task_id, agent_id, key, tool_name, input, status, created_ms)
                 VALUES(?1, ?2, ?3, ?1, 'request_sudo', '{}', 'pending', 1)",
                params![id, t, agent],
            )
            .unwrap();
            c.execute(
                "INSERT INTO sudo_commands(id, runner, run_id, command, reason, run_as, state, created_ms)
                 VALUES(?1, ?2, 'r', 'id', 'why', 'root', ?3, 1)",
                params![id, runner, state],
            )
            .unwrap();
        };
        let read = |id: &str| -> (String, Option<String>, bool) {
            c.query_row(
                "SELECT state, note, finished_ms IS NOT NULL FROM sudo_commands WHERE id=?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap()
        };
        create(&c, "mac", &settings(&[]), "lab").unwrap();
        for state in ["asked", "parked", "ready", "running", "done"] {
            add(state, "mac", state);
        }
        add("other", "other", "ready");
        let code = new_code(&c, "mac", "lab").unwrap();
        pair(&c, &vault, &code, "pw", "lab", now_ms()).unwrap().unwrap();
        for state in ["asked", "parked", "ready", "running"] {
            let (now, note, finished) = read(state);
            assert_eq!(now, "done", "{state}");
            assert!(note.unwrap().contains("paired again") && finished, "{state}");
        }
        assert_eq!(
            read("done"),
            ("done".into(), None, false),
            "a finished one keeps its result"
        );
        assert_eq!(read("other").0, "ready", "another runner's stays");
        let pending: i64 = c
            .query_row(
                "SELECT COUNT(*) FROM approvals WHERE status='pending' AND id IN ('asked', 'parked')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(pending, 0, "nobody can say yes to a closed one");
        let woken: i64 = c
            .query_row(
                "SELECT COUNT(*) FROM runs WHERE trigger='approval' AND status='queued'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(woken, 1, "no decision will wake the agent of the parked one");

        add("late", "mac", "ready");
        add("started", "mac", "running");
        assert!(delete(&c, "mac", Who::SYSTEM).unwrap());
        for id in ["late", "started"] {
            let (state, note, _) = read(id);
            let note = note.unwrap();
            assert_eq!(state, "done");
            assert!(note.contains("removed") && note.contains("may have run"), "{note}");
        }
    }

    #[test]
    fn record_poll_and_online() {
        let c = open_memory(COMPANY_MIGRATIONS).unwrap();
        create(&c, "mac", &settings(&[]), "lab").unwrap();
        let now = now_ms();
        assert!(!get(&c, "mac").unwrap().unwrap().online(now));
        record_poll(&c, "mac", &serde_json::json!({"vm_ip": "192.168.64.2"}), now).unwrap();
        let r = get(&c, "mac").unwrap().unwrap();
        assert!(r.online(now) && !r.online(now + ONLINE_MS + 1));
        assert_eq!(r.state.as_ref().unwrap()["vm_ip"], "192.168.64.2");
        assert!(r.has_label("mac"));
    }

    #[test]
    fn delete_removes_secret_and_bindings() {
        let dir = tempfile::tempdir().unwrap();
        let c = open_memory(COMPANY_MIGRATIONS).unwrap();
        let vault = Vault::open(&dir.path().join("k")).unwrap();
        let code = create(&c, "mac", &settings(&[]), "lab").unwrap();
        pair(&c, &vault, &code, "pw", "lab", now_ms()).unwrap().unwrap();
        let t = crate::worker::store::insert_simple_task(&c, "t", "d", None).unwrap().id;
        c.execute("INSERT INTO task_runners(task_id, runner) VALUES(?1, 'mac')", [&t])
            .unwrap();
        assert!(delete(&c, "mac", Who::SYSTEM).unwrap());
        assert!(get(&c, "mac").unwrap().is_none() && list(&c).unwrap().is_empty());
        assert_eq!(vault.read(&c, &password_secret("mac"), Who::SYSTEM).unwrap(), None);
        let n: i64 = c
            .query_row("SELECT COUNT(*) FROM task_runners", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0);
        assert!(!delete(&c, "mac", Who::SYSTEM).unwrap());
    }

    pub(crate) fn ready(name: &str, labels: &[&str], now: i64) -> Runner {
        Runner {
            stopping_command: false,
            name: name.into(),
            labels: labels.iter().map(|s| s.to_string()).collect(),
            max_runs: 1,
            paused: false,
            sudo: false,
            state: Some(serde_json::json!({"protocol": PROTOCOL, "home": "/Users/admin", "sandbox": {"ok": true}})),
            last_poll_ms: Some(now),
            root_last_poll_ms: None,
            paired: true,
        }
    }

    #[test]
    fn in_window_takes_own_and_previous_only() {
        assert!(in_window(PROTOCOL) && in_window(PROTOCOL - 1));
        assert!(!in_window(PROTOCOL + 1));
        assert!(!in_window_of(3, 1) && in_window_of(3, 2) && in_window_of(3, 3));
    }

    #[test]
    fn usable_says_why_not() {
        let now = now_ms();
        let ok = ready("mac", &[], now);
        assert_eq!(usable(&ok, now, false, None), Ok(()));
        let why = |f: &dyn Fn(&mut Runner), allow: bool| {
            let mut r = ok.clone();
            f(&mut r);
            usable(&r, now, allow, None).unwrap_err()
        };
        assert!(why(&|r| r.paired = false, false).contains("not paired"));
        assert!(why(&|r| r.paused = true, false).contains("paused"));
        assert!(why(&|r| r.last_poll_ms = Some(now - ONLINE_MS - 1), false).contains("offline"));
        assert!(why(&|r| r.state.as_mut().unwrap()["home"] = Value::Null, false).contains("home"));
        assert!(
            why(
                &|r| r.state.as_mut().unwrap()["protocol"] = serde_json::json!(PROTOCOL + 1),
                false
            )
            .contains("protocol")
        );
        let unsandboxed = |r: &mut Runner| r.state.as_mut().unwrap()["sandbox"]["ok"] = serde_json::json!(false);
        assert!(why(&unsandboxed, false).contains("sandbox"));
        let blocked = |r: &mut Runner| {
            r.state.as_mut().unwrap()["blocked"] = serde_json::json!(format!("it {}", "x".repeat(1000)))
        };
        for allow in [false, true] {
            let why = why(&blocked, allow);
            assert!(why.contains("takes no new work: it xxx"), "{why}");
            assert!(why.len() < 400, "the text comes from the runner");
        }
        let mut r = ok.clone();
        unsandboxed(&mut r);
        assert_eq!(
            usable(&r, now, true, None),
            Ok(()),
            "dev workers take unsandboxed runners"
        );
    }

    #[test]
    fn usable_waits_for_the_pinned_cli() {
        let now = now_ms();
        let mut r = ready("mac", &[], now);
        r.state.as_mut().unwrap()["cli_versions"] = serde_json::json!(["2.1.311"]);
        let why = usable(&r, now, false, Some("2.1.312")).unwrap_err();
        assert!(why.contains("lacks CLI 2.1.312"), "{why}");
        r.state.as_mut().unwrap()["cli_versions"] = serde_json::json!(["2.1.311", "2.1.312"]);
        assert_eq!(usable(&r, now, false, Some("2.1.312")), Ok(()));
        r.state.as_mut().unwrap()["cli_versions"] = serde_json::json!([]);
        r.state.as_mut().unwrap()["cli_fixed"] = serde_json::json!(true);
        assert_eq!(
            usable(&r, now, false, Some("2.1.312")),
            Ok(()),
            "a runner told which CLI to use"
        );
        assert_eq!(
            usable(&ready("mac", &[], now), now, false, None),
            Ok(()),
            "nothing pinned"
        );
    }
}
