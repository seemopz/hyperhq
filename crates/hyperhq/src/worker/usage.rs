//! Usage and budgets (spec §13, org model §8): tokens and API-equivalent cost per run, monthly
//! limits per agent, project, department and company; warn at 80 %, stop starting runs at 100 %.

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

use super::store;

/// Days since 1970-01-01 for a civil date (Howard Hinnant's algorithm).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// (year, month, day) of a Unix-ms timestamp, UTC.
pub fn civil(ms: i64) -> (i64, i64, i64) {
    let z = ms.div_euclid(86_400_000) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// (year, month) of a Unix-ms timestamp, UTC.
pub fn year_month(ms: i64) -> (i64, i64) {
    let (y, m, _) = civil(ms);
    (y, m)
}

/// `2026-10-28 13:05 UTC`: how people and agents read a moment.
pub fn utc_minute(ms: i64) -> String {
    let (y, m, d) = civil(ms);
    let min = ms.div_euclid(60_000).rem_euclid(1440);
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02} UTC", min / 60, min % 60)
}

/// [start, end) of the UTC month `(y, m)` in Unix ms.
pub fn month_range(y: i64, m: i64) -> (i64, i64) {
    let start = days_from_civil(y, m, 1) * 86_400_000;
    let (ny, nm) = if m == 12 { (y + 1, 1) } else { (y, m + 1) };
    (start, days_from_civil(ny, nm, 1) * 86_400_000)
}

/// Parses `YYYY-MM`.
pub fn parse_month(s: &str) -> Option<(i64, i64)> {
    let (y, m) = s.split_once('-')?;
    let (y, m) = (y.parse().ok()?, m.parse().ok()?);
    (1970..=9999).contains(&y).then_some(())?;
    (1..=12).contains(&m).then_some((y, m))
}

#[derive(Debug, Clone, PartialEq)]
pub struct Limit {
    pub scope: &'static str,
    pub id: String,
    pub monthly_tokens: i64,
}

/// The project and department that pay for a run of `agent` on `task`. A chat has no task: no
/// project, and its agent's department pays. Work on a task is paid by the task's department,
/// which asked for it.
fn payers(c: &Connection, agent: &str, task: Option<&str>) -> anyhow::Result<(Option<String>, Option<String>)> {
    Ok(match task.map(|t| store::get_task(c, t)).transpose()?.flatten() {
        Some(t) => (t.project_id, Some(t.department_id)),
        None => (None, store::get_agent(c, agent)?.map(|a| a.department_id)),
    })
}

/// The budgets that apply to a run of `agent` on `task`.
pub fn limits_for(c: &Connection, agent: &str, task: Option<&str>) -> anyhow::Result<Vec<Limit>> {
    let mut out = Vec::new();
    if let Some(doc) = super::agents::doc_of(c, agent)?
        && let Some(t) = doc.front.budget.and_then(|b| b.monthly_tokens)
    {
        out.push(Limit {
            scope: "agent",
            id: agent.to_owned(),
            monthly_tokens: t as i64,
        });
    }
    let (project, department) = payers(c, agent, task)?;
    let budget = |scope: &str, id: &str| -> anyhow::Result<Option<i64>> {
        Ok(c.query_row(
            "SELECT monthly_tokens FROM budgets WHERE scope=?1 AND scope_id=?2",
            params![scope, id],
            |r| r.get(0),
        )
        .optional()?)
    };
    if let Some(p) = project
        && let Some(t) = budget("project", &p)?
    {
        out.push(Limit {
            scope: "project",
            id: p,
            monthly_tokens: t,
        });
    }
    if let Some(d) = department
        && let Some(t) = budget("department", &d)?
    {
        out.push(Limit {
            scope: "department",
            id: d,
            monthly_tokens: t,
        });
    }
    if let Some(t) = budget("company", "company")? {
        out.push(Limit {
            scope: "company",
            id: "company".into(),
            monthly_tokens: t,
        });
    }
    Ok(out)
}

/// Tokens spent in `[from, to)` within a budget's scope.
pub fn spent(c: &Connection, l: &Limit, from: i64, to: i64) -> anyhow::Result<i64> {
    let sql = match l.scope {
        "agent" => "SELECT COALESCE(SUM(tokens),0) FROM runs WHERE agent_id=?1 AND ended_ms>=?2 AND ended_ms<?3",
        "project" => {
            "SELECT COALESCE(SUM(r.tokens),0) FROM runs r JOIN tasks t ON t.id=r.task_id
             WHERE t.project_id=?1 AND r.ended_ms>=?2 AND r.ended_ms<?3"
        }
        "department" => {
            "SELECT COALESCE(SUM(tokens),0) FROM runs WHERE department_id=?1 AND ended_ms>=?2 AND ended_ms<?3"
        }
        _ => "SELECT COALESCE(SUM(tokens),0) FROM runs WHERE ?1 IS NOT NULL AND ended_ms>=?2 AND ended_ms<?3",
    };
    Ok(c.query_row(sql, params![l.id, from, to], |r| r.get(0))?)
}

/// Files an inbox item once (ever) for `kind`; month and scope are part of the kind.
fn notify_once(c: &Connection, kind: &str, message: &str) -> anyhow::Result<()> {
    let seen: bool = c.query_row("SELECT EXISTS(SELECT 1 FROM inbox WHERE kind=?1)", [kind], |r| r.get(0))?;
    if !seen {
        store::upsert_inbox(c, kind, None, None, message)?;
    }
    Ok(())
}

/// The budget's scope as people know it: by name, not by id.
fn describe(c: &Connection, l: &Limit) -> anyhow::Result<String> {
    let table = match l.scope {
        "agent" => "agents",
        "project" => "projects",
        "department" => "departments",
        _ => return Ok("the company".into()),
    };
    let name: Option<String> = c
        .query_row(&format!("SELECT name FROM {table} WHERE id=?1"), [&l.id], |r| r.get(0))
        .optional()?;
    Ok(format!("{} {}", l.scope, name.unwrap_or_else(|| l.id.clone())))
}

/// Why a run must not start now (a budget is used up), if so. Files one notice per scope and month.
pub fn exhausted(c: &Connection, agent: &str, task: Option<&str>, now: i64) -> anyhow::Result<Option<String>> {
    let (y, m) = year_month(now);
    let (from, to) = month_range(y, m);
    for l in limits_for(c, agent, task)? {
        if spent(c, &l, from, to)? >= l.monthly_tokens {
            let why = format!(
                "The monthly token budget of {} is used up; runs wait until next month or a higher budget.",
                describe(c, &l)?
            );
            notify_once(c, &format!("budget_exhausted:{}:{}:{y:04}-{m:02}", l.scope, l.id), &why)?;
            return Ok(Some(why));
        }
    }
    // No budget stops this run (raised, removed, a new month): notices about the budgets it
    // falls under are out of date. Deleted, dismissed ones too, so a second exhaustion is filed
    // again (`notify_once` looks at every row).
    let (project, department) = payers(c, agent, task)?;
    let scopes = [
        ("agent", Some(agent.to_owned())),
        ("project", project),
        ("department", department),
        ("company", Some("company".to_owned())),
    ];
    for (scope, id) in scopes {
        if let Some(id) = id {
            c.execute(
                "DELETE FROM inbox WHERE substr(kind, 1, length(?1))=?1",
                [format!("budget_exhausted:{scope}:{id}:")],
            )?;
        }
    }
    Ok(None)
}

/// After a run: one warning per scope and month once 80 % are used.
pub fn warn_if_close(c: &Connection, agent: &str, task: Option<&str>, now: i64) -> anyhow::Result<()> {
    let (y, m) = year_month(now);
    let (from, to) = month_range(y, m);
    for l in limits_for(c, agent, task)? {
        let used = spent(c, &l, from, to)?;
        // A budget of 0 saved before validation refused it must not divide by zero here.
        if l.monthly_tokens > 0 && used * 100 >= l.monthly_tokens * 80 {
            let msg = format!(
                "{} has used {} % of its monthly token budget ({used} of {}).",
                describe(c, &l)?,
                used * 100 / l.monthly_tokens,
                l.monthly_tokens
            );
            notify_once(c, &format!("budget_warning:{}:{}:{y:04}-{m:02}", l.scope, l.id), &msg)?;
        }
    }
    Ok(())
}

/// Totals for a month: company, per agent, per project, per department, per model, per credential;
/// plus the budgets.
pub fn report(c: &Connection, y: i64, m: i64) -> anyhow::Result<Value> {
    let (from, to) = month_range(y, m);
    let group = |sql: &str| -> anyhow::Result<Vec<Value>> {
        let mut q = c.prepare(sql)?;
        let rows = q
            .query_map(params![from, to], |r| {
                Ok(
                    json!({"key": r.get::<_, Option<String>>(0)?, "name": r.get::<_, Option<String>>(1)?,
                          "tokens": r.get::<_, i64>(2)?, "cost_usd": r.get::<_, f64>(3)?, "runs": r.get::<_, i64>(4)?}),
                )
            })?
            .collect::<Result<_, _>>()?;
        Ok(rows)
    };
    let sum = "COALESCE(SUM(r.tokens),0), COALESCE(SUM(r.cost_usd),0.0), COUNT(*)";
    let window = "r.ended_ms>=?1 AND r.ended_ms<?2";
    let total = group(&format!("SELECT NULL, NULL, {sum} FROM runs r WHERE {window}"))?;
    let agents = group(&format!(
        "SELECT r.agent_id, a.name, {sum} FROM runs r JOIN agents a ON a.id=r.agent_id WHERE {window} GROUP BY r.agent_id ORDER BY 3 DESC"
    ))?;
    let projects = group(&format!(
        "SELECT t.project_id, p.name, {sum} FROM runs r JOIN tasks t ON t.id=r.task_id LEFT JOIN projects p ON p.id=t.project_id
         WHERE {window} GROUP BY t.project_id ORDER BY 3 DESC"
    ))?;
    let departments = group(&format!(
        "SELECT r.department_id, d.name, {sum} FROM runs r LEFT JOIN departments d ON d.id=r.department_id
         WHERE {window} GROUP BY r.department_id ORDER BY 3 DESC"
    ))?;
    // Runs that ended before the CLI named a model (an auth failure, say) form a NULL row, so models add up to the total.
    let models = group(&format!(
        "SELECT r.model, r.model, {sum} FROM runs r WHERE {window} GROUP BY r.model ORDER BY 3 DESC"
    ))?;
    // Labels only, never values. The CLI's own login is a subscription without a row; runs
    // without a credential (dev, fake) or with a removed one share the NULL row.
    let credentials = group(&format!(
        "SELECT CASE WHEN r.credential='login' THEN 'login' ELSE cr.id END,
                CASE WHEN r.credential='login' THEN 'the CLI''s own login (subscription)'
                     ELSE cr.label || CASE cr.kind WHEN 'api_key' THEN ' (API key)' ELSE ' (subscription)' END END,
                {sum}
         FROM runs r LEFT JOIN credentials cr ON cr.id=r.credential WHERE {window} GROUP BY 1 ORDER BY 3 DESC"
    ))?;
    let mut budgets = Vec::new();
    let mut q = c.prepare(
        "SELECT b.scope, b.scope_id, b.monthly_tokens, COALESCE(p.name, d.name) FROM budgets b
         LEFT JOIN projects p ON b.scope='project' AND p.id=b.scope_id
         LEFT JOIN departments d ON b.scope='department' AND d.id=b.scope_id ORDER BY b.scope, b.scope_id",
    )?;
    let rows: Vec<(String, String, i64, Option<String>)> = q
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<Result<_, _>>()?;
    for (scope, id, limit, name) in rows {
        let l = Limit {
            scope: match scope.as_str() {
                "project" => "project",
                "department" => "department",
                _ => "company",
            },
            id: id.clone(),
            monthly_tokens: limit,
        };
        budgets.push(
            json!({"scope": scope, "id": id, "name": name, "monthly_tokens": limit, "used": spent(c, &l, from, to)?}),
        );
    }
    for a in store::list_agents(c)? {
        if let Some(Some(t)) = super::agents::doc_of(c, &a.id)?.map(|d| d.front.budget.and_then(|b| b.monthly_tokens)) {
            let l = Limit {
                scope: "agent",
                id: a.id.clone(),
                monthly_tokens: t as i64,
            };
            budgets.push(json!({"scope": "agent", "id": a.id, "name": a.name, "monthly_tokens": t, "used": spent(c, &l, from, to)?}));
        }
    }
    Ok(json!({
        "month": format!("{y:04}-{m:02}"),
        "total": total.into_iter().next(),
        "agents": agents,
        "projects": projects,
        "departments": departments,
        "models": models,
        "credentials": credentials,
        "budgets": budgets,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{COMPANY_MIGRATIONS, open_memory};

    #[test]
    fn calendar_math() {
        assert_eq!(year_month(0), (1970, 1));
        assert_eq!(month_range(1970, 1), (0, 31 * 86_400_000));
        let (s, e) = month_range(2024, 2);
        assert_eq!((e - s) / 86_400_000, 29, "leap February");
        assert_eq!(year_month(s), (2024, 2));
        assert_eq!(year_month(e - 1), (2024, 2));
        assert_eq!(year_month(e), (2024, 3));
        assert_eq!(month_range(2026, 12).1, month_range(2027, 1).0);
        assert_eq!(parse_month("2026-10"), Some((2026, 10)));
        assert_eq!(parse_month("2026-13"), None);
        assert_eq!(parse_month("x"), None);
    }

    fn run_with_tokens(c: &Connection, agent: &str, task: &str, tokens: i64, ended: i64) {
        let id = store::enqueue_run(c, agent, task, "x", 1, 0).unwrap().unwrap();
        store::mark_running(c, &id).unwrap();
        c.execute(
            "UPDATE runs SET status='finished', outcome='success', tokens=?2, cost_usd=0.5, model='m', ended_ms=?3 WHERE id=?1",
            params![id, tokens, ended],
        )
        .unwrap();
    }

    #[test]
    fn moments_read_as_utc_minutes() {
        assert_eq!(utc_minute(1_793_869_200_000), "2026-11-05 09:00 UTC");
        assert_eq!(utc_minute(0), "1970-01-01 00:00 UTC");
        assert_eq!(
            utc_minute(month_range(2028, 2).1 - 60_000),
            "2028-02-29 23:59 UTC",
            "leap day"
        );
    }

    #[test]
    fn budgets_warn_then_stop() {
        let c = open_memory(COMPANY_MIGRATIONS).unwrap();
        let doc = super::super::agents::parse("---\nname: a\nmodel: m\nbudget: {monthly_tokens: 1000}\n---\n").unwrap();
        let a = super::super::agents::save(&c, None, &doc, super::super::audit::Who::SYSTEM)
            .unwrap()
            .id;
        let t = store::insert_simple_task(&c, "t", "d", Some(&a)).unwrap().id;
        let now = month_range(2026, 10).0 + 1000;
        run_with_tokens(&c, &a, &t, 700, now);
        run_with_tokens(&c, &a, &t, 999_999, month_range(2026, 9).0 + 5); // last month: ignored
        warn_if_close(&c, &a, Some(&t), now).unwrap();
        assert!(store::open_inbox(&c).unwrap().is_empty(), "70 % is fine");
        run_with_tokens(&c, &a, &t, 150, now);
        warn_if_close(&c, &a, Some(&t), now).unwrap();
        warn_if_close(&c, &a, Some(&t), now).unwrap();
        let inbox = store::open_inbox(&c).unwrap();
        assert_eq!(inbox.len(), 1, "one warning per month");
        assert!(inbox[0].kind.starts_with("budget_warning:agent:"));
        assert!(inbox[0].message.starts_with("agent a has used"), "{}", inbox[0].message);
        assert_eq!(exhausted(&c, &a, Some(&t), now).unwrap(), None);
        run_with_tokens(&c, &a, &t, 200, now);
        assert!(exhausted(&c, &a, Some(&t), now).unwrap().is_some());
        assert!(
            exhausted(&c, &a, Some(&t), month_range(2026, 11).0).unwrap().is_none(),
            "a new month starts fresh"
        );
        c.execute(
            "INSERT INTO budgets(scope, scope_id, monthly_tokens) VALUES('company','company', 10)",
            [],
        )
        .unwrap();
        // A run that failed before the CLI named a model still counts under the models.
        run_with_tokens(&c, &a, &t, 0, now);
        c.execute("UPDATE runs SET model=NULL WHERE tokens=0", []).unwrap();
        let r = report(&c, 2026, 10).unwrap();
        assert_eq!(r["total"]["tokens"], 1050);
        let models = r["models"].as_array().unwrap();
        assert_eq!(
            models.iter().map(|m| m["runs"].as_i64().unwrap()).sum::<i64>(),
            r["total"]["runs"].as_i64().unwrap()
        );
        assert!(models.iter().any(|m| m["key"].is_null()), "{models:?}");
        assert_eq!(r["agents"][0]["name"], "a");
        assert_eq!(r["budgets"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn usage_by_credential_adds_up_to_the_total() {
        let c = open_memory(COMPANY_MIGRATIONS).unwrap();
        c.execute_batch(
            "INSERT INTO credentials(id, department_id, kind, label, position, created_ms)
             VALUES('k1', NULL, 'api_key', 'API key 1', 0, 1), ('s1', NULL, 'subscription', 'Subscription', 1, 1);",
        )
        .unwrap();
        let cfg = store::AgentConfig::default();
        let a = store::insert_agent(&c, "a", "m", "low", "p", &cfg).unwrap().id;
        let t = store::insert_simple_task(&c, "t", "", Some(&a)).unwrap().id;
        let now = month_range(2026, 11).0 + 1000;
        for (tokens, cred) in [
            (100, Some("k1")),
            (200, Some("s1")),
            (300, Some("login")),
            (40, None),
            (5, Some("gone")),
        ] {
            run_with_tokens(&c, &a, &t, tokens, now);
            c.execute("UPDATE runs SET credential=?1 WHERE tokens=?2", params![cred, tokens])
                .unwrap();
        }
        let r = report(&c, 2026, 11).unwrap();
        let rows = r["credentials"].as_array().unwrap();
        let row = |key: Value| rows.iter().find(|x| x["key"] == key).unwrap();
        assert_eq!(row(json!("k1"))["name"], "API key 1 (API key)");
        assert_eq!(row(json!("s1"))["name"], "Subscription (subscription)");
        assert_eq!(row(json!("login"))["tokens"], 300);
        assert_eq!(row(Value::Null)["tokens"], 45, "none and removed share one row");
        assert_eq!(rows.len(), 4);
        assert_eq!(
            rows.iter().map(|x| x["tokens"].as_i64().unwrap()).sum::<i64>(),
            r["total"]["tokens"].as_i64().unwrap()
        );
    }

    #[test]
    fn department_budget_counts_the_tasks_department() {
        let c = open_memory(COMPANY_MIGRATIONS).unwrap();
        c.execute_batch(
            "INSERT INTO departments(id, name, created_ms) VALUES('ops', 'Ops', 1);
             INSERT INTO budgets(scope, scope_id, monthly_tokens) VALUES('department', 'ops', 100), ('department', 'general', 100);",
        )
        .unwrap();
        // An agent of General works on a task of Ops: Ops asked for it, Ops pays.
        let cfg = store::AgentConfig::default();
        let a = store::insert_agent(&c, "a", "m", "low", "p", &cfg).unwrap().id;
        let theirs = store::insert_simple_task(&c, "theirs", "", Some(&a)).unwrap().id;
        let own = store::insert_simple_task(&c, "own", "", Some(&a)).unwrap().id;
        c.execute("UPDATE tasks SET department_id='ops' WHERE id=?1", [&theirs])
            .unwrap();
        let now = month_range(2026, 10).0 + 1000;
        run_with_tokens(&c, &a, &theirs, 100, now);
        let why = exhausted(&c, &a, Some(&theirs), now).unwrap().unwrap();
        assert!(why.contains("department Ops"), "{why}");
        assert_eq!(exhausted(&c, &a, Some(&own), now).unwrap(), None);
        assert_eq!(
            exhausted(&c, &a, None, now).unwrap(),
            None,
            "a chat: the agent's department"
        );
        let r = report(&c, 2026, 10).unwrap();
        assert_eq!(r["departments"][0]["name"], "Ops");
        assert_eq!(r["departments"][0]["tokens"], 100);
        let used = |id: &str| {
            let b = r["budgets"].as_array().unwrap().iter().find(|b| b["id"] == id).unwrap();
            (b["name"].clone(), b["used"].clone())
        };
        assert_eq!(used("ops"), (json!("Ops"), json!(100)));
        assert_eq!(used("general"), (json!("General"), json!(0)));
    }
}
