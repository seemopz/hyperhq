//! Nextcloud Deck mirror (spec §4): each mapped project's tasks appear as cards on a Deck board
//! and the other way round. GuildHQ is the source of truth: when both sides changed since the
//! last pass, GuildHQ's version wins and Deck's is kept as a comment plus an inbox item, so no
//! edit is lost silently. Agents never wait on Nextcloud; the mirror runs in its own loop.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use anyhow::{Context, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::api::{TaskUpdate, WorkerState, create_task_as, update_task_as};
use super::authz::{Actor, ActorKind};
use super::store::{self, NewTask};

/// The app password lives in this company secret, which runs never receive.
pub const PASSWORD_SECRET: &str = "NEXTCLOUD_MIRROR_PASSWORD";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// e.g. `https://cloud.example.org`
    pub url: String,
    pub user: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BoardMap {
    pub board_id: i64,
    /// Task status → Deck stack id. `open` is required; unmapped statuses use the `open` stack.
    pub stacks: BTreeMap<String, i64>,
}

pub fn config(c: &Connection) -> anyhow::Result<Option<Config>> {
    Ok(
        c.query_row("SELECT url, user FROM nextcloud_config WHERE id=1", [], |r| {
            Ok(Config {
                url: r.get(0)?,
                user: r.get(1)?,
            })
        })
        .optional()?,
    )
}

pub fn set_config(c: &Connection, cfg: Option<&Config>) -> anyhow::Result<()> {
    match cfg {
        Some(k) => {
            ensure!(
                k.url.starts_with("https://") || cfg!(test),
                "the Nextcloud URL must use https"
            );
            ensure!(!k.user.trim().is_empty(), "a Nextcloud user is required");
            c.execute(
                "INSERT INTO nextcloud_config(id, url, user) VALUES(1, ?1, ?2)
                 ON CONFLICT(id) DO UPDATE SET url=?1, user=?2",
                params![k.url.trim_end_matches('/'), k.user],
            )?;
        }
        None => {
            c.execute("DELETE FROM nextcloud_config", [])?;
        }
    }
    Ok(())
}

pub fn set_board(c: &Connection, project: &str, map: Option<&BoardMap>) -> anyhow::Result<()> {
    match map {
        Some(m) => {
            ensure!(m.stacks.contains_key("open"), "map at least the open status to a stack");
            c.execute(
                "INSERT INTO deck_boards(project_id, board_id, stacks) VALUES(?1, ?2, ?3)
                 ON CONFLICT(project_id) DO UPDATE SET board_id=?2, stacks=?3",
                params![project, m.board_id, serde_json::to_string(&m.stacks)?],
            )?;
        }
        None => {
            c.execute(
                "DELETE FROM deck_cards WHERE task_id IN (SELECT id FROM tasks WHERE project_id=?1)",
                [project],
            )?;
            c.execute("DELETE FROM deck_boards WHERE project_id=?1", [project])?;
        }
    }
    Ok(())
}

pub fn boards(c: &Connection) -> anyhow::Result<Vec<(String, BoardMap)>> {
    let mut q = c.prepare("SELECT project_id, board_id, stacks FROM deck_boards ORDER BY project_id")?;
    let rows: Vec<(String, i64, String)> = q
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<Result<_, _>>()?;
    Ok(rows
        .into_iter()
        .filter_map(|(p, b, s)| {
            Some((
                p,
                BoardMap {
                    board_id: b,
                    stacks: serde_json::from_str(&s).ok()?,
                },
            ))
        })
        .collect())
}

// ---- Deck REST API (v1.0) ----------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize)]
struct Card {
    id: i64,
    title: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(rename = "lastModified", default)]
    last_modified: i64,
    #[serde(default)]
    archived: bool,
    #[serde(rename = "deletedAt", default)]
    deleted_at: i64,
}

#[derive(Debug, Deserialize)]
struct Stack {
    id: i64,
    #[serde(default)]
    cards: Option<Vec<Card>>,
}

struct Deck {
    base: String,
    user: String,
    password: String,
}

fn http() -> &'static reqwest::Client {
    static C: OnceLock<reqwest::Client> = OnceLock::new();
    C.get_or_init(|| {
        reqwest::Client::builder()
            .timeout(Duration::from_secs(20))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("http client")
    })
}

impl Deck {
    fn req(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        http()
            .request(method, format!("{}/index.php/apps/deck/api/v1.0{path}", self.base))
            .basic_auth(&self.user, Some(&self.password))
            .header("OCS-APIRequest", "true")
    }

    async fn send<T: serde::de::DeserializeOwned>(&self, rb: reqwest::RequestBuilder) -> anyhow::Result<T> {
        let r = rb.send().await.context("Nextcloud unreachable")?;
        ensure!(r.status().is_success(), "Nextcloud answered {}", r.status());
        Ok(r.json().await?)
    }

    /// Live cards by id, with the stack each is in.
    async fn cards(&self, board: i64) -> anyhow::Result<HashMap<i64, (Card, i64)>> {
        let stacks: Vec<Stack> = self
            .send(self.req(reqwest::Method::GET, &format!("/boards/{board}/stacks")))
            .await?;
        Ok(stacks
            .into_iter()
            .flat_map(|s| s.cards.unwrap_or_default().into_iter().map(move |c| (s.id, c)))
            .filter(|(_, c)| !c.archived && c.deleted_at == 0)
            .map(|(s, c)| (c.id, (c, s)))
            .collect())
    }

    async fn create(&self, board: i64, stack: i64, title: &str, description: &str) -> anyhow::Result<Card> {
        let body = json!({"title": deck_title(title), "type": "plain", "order": 999, "description": description});
        self.send(
            self.req(reqwest::Method::POST, &format!("/boards/{board}/stacks/{stack}/cards"))
                .json(&body),
        )
        .await
    }

    async fn update(&self, board: i64, stack: i64, card: i64, title: &str, description: &str) -> anyhow::Result<Card> {
        // `owner` is not documented for updates but older Deck versions require it.
        let body = json!({"title": deck_title(title), "type": "plain", "order": 999, "description": description,
                          "duedate": null, "owner": self.user});
        self.send(
            self.req(
                reqwest::Method::PUT,
                &format!("/boards/{board}/stacks/{stack}/cards/{card}"),
            )
            .json(&body),
        )
        .await
    }

    async fn move_to(&self, board: i64, from: i64, card: i64, to: i64) -> anyhow::Result<()> {
        let r = self
            .req(
                reqwest::Method::PUT,
                &format!("/boards/{board}/stacks/{from}/cards/{card}/reorder"),
            )
            .json(&json!({"order": 999, "stackId": to}))
            .send()
            .await?;
        ensure!(r.status().is_success(), "Nextcloud answered {}", r.status());
        Ok(())
    }
}

/// Deck titles hold at most 255 characters.
fn deck_title(t: &str) -> String {
    t.chars().take(255).collect()
}

fn stack_for(map: &BoardMap, status: &str) -> i64 {
    map.stacks
        .get(status)
        .or_else(|| map.stacks.get("open"))
        .copied()
        .unwrap_or_default()
}

fn status_for(map: &BoardMap, stack: i64) -> Option<String> {
    map.stacks.iter().find(|(_, s)| **s == stack).map(|(k, _)| k.clone())
}

fn mirror_actor() -> Actor {
    Actor {
        kind: ActorKind::System,
        id: "nextcloud".into(),
        name: "Nextcloud Deck".into(),
        role: None,
        scopes: Vec::new(),
    }
}

struct Link {
    task_id: String,
    card_id: i64,
    stack_id: i64,
    card_modified: i64,
    task_updated_ms: i64,
}

fn links(c: &Connection, board: i64) -> anyhow::Result<Vec<Link>> {
    let mut q = c.prepare(
        "SELECT task_id, card_id, stack_id, card_modified, task_updated_ms FROM deck_cards WHERE board_id=?1",
    )?;
    Ok(q.query_map([board], |r| {
        Ok(Link {
            task_id: r.get(0)?,
            card_id: r.get(1)?,
            stack_id: r.get(2)?,
            card_modified: r.get(3)?,
            task_updated_ms: r.get(4)?,
        })
    })?
    .collect::<Result<_, _>>()?)
}

async fn save_link(st: &WorkerState, task: &str, board: i64, card: &Card, stack: i64) -> anyhow::Result<()> {
    let (t, cid, modified) = (task.to_owned(), card.id, card.last_modified);
    st.sched
        .db()
        .call(move |c| {
            let updated: i64 = c.query_row("SELECT updated_ms FROM tasks WHERE id=?1", [&t], |r| r.get(0))?;
            c.execute(
                "INSERT INTO deck_cards(task_id, board_id, card_id, stack_id, card_modified, task_updated_ms)
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(task_id) DO UPDATE SET card_id=?3, stack_id=?4, card_modified=?5, task_updated_ms=?6",
                params![t, board, cid, stack, modified, updated],
            )?;
            Ok(())
        })
        .await
}

/// Writes the task to its card (text and stack) and records the result.
async fn push(
    st: &WorkerState,
    deck: &Deck,
    map: &BoardMap,
    task: &store::Task,
    card_id: i64,
    from: i64,
) -> anyhow::Result<()> {
    let to = stack_for(map, &task.status);
    if to != from {
        deck.move_to(map.board_id, from, card_id, to).await?;
    }
    let card = deck
        .update(map.board_id, to, card_id, &task.title, &task.description)
        .await?;
    save_link(st, &task.id, map.board_id, &card, to).await
}

/// One pass over one board. Returns how many cards or tasks changed.
async fn sync_board(st: &WorkerState, deck: &Deck, project: &str, map: &BoardMap) -> anyhow::Result<usize> {
    let mut cards = deck.cards(map.board_id).await?;
    let (p, b) = (project.to_owned(), map.board_id);
    let (tasks, known) = st
        .sched
        .db()
        .call(move |c| Ok((store::list_tasks(c, Some(&p))?, links(c, b)?)))
        .await?;
    let tasks: HashMap<String, store::Task> = tasks
        .into_iter()
        .filter(|t| !t.held)
        .map(|t| (t.id.clone(), t))
        .collect();
    let mut changed = 0;
    let mut linked_tasks = std::collections::HashSet::new();
    for l in known {
        linked_tasks.insert(l.task_id.clone());
        let Some(task) = tasks.get(&l.task_id) else { continue };
        let Some((card, stack)) = cards.remove(&l.card_id) else {
            // The card is gone in Deck; GuildHQ keeps the task and gives it a new card if still open.
            let t = l.task_id.clone();
            st.sched
                .db()
                .call(move |c| Ok(c.execute("DELETE FROM deck_cards WHERE task_id=?1", [t])?))
                .await?;
            linked_tasks.remove(&l.task_id);
            continue;
        };
        let deck_changed = card.last_modified > l.card_modified || stack != l.stack_id;
        let ours_changed = task.updated_ms > l.task_updated_ms;
        match (deck_changed, ours_changed) {
            (true, false) => {
                let u = TaskUpdate {
                    title: Some(card.title.clone()).filter(|t| *t != task.title && !t.trim().is_empty()),
                    description: Some(card.description.clone().unwrap_or_default()).filter(|d| *d != task.description),
                    status: status_for(map, stack).filter(|s| *s != task.status),
                    ..Default::default()
                };
                update_task_as(st, mirror_actor(), task.id.clone(), u)
                    .await
                    .map_err(|e| anyhow::anyhow!("{e:?}"))?;
                save_link(st, &task.id, map.board_id, &card, stack).await?;
                changed += 1;
            }
            (true, true) => {
                // Both sides changed: GuildHQ wins, Deck's version is kept where people see it.
                let note = format!(
                    "Nextcloud Deck had a different version of this card, replaced by GuildHQ's:\n\nTitle: {}\nStack: {}\n\n{}",
                    card.title,
                    status_for(map, stack).unwrap_or_else(|| stack.to_string()),
                    card.description.clone().unwrap_or_default()
                );
                let t = task.id.clone();
                st.sched
                    .db()
                    .call(move |c| {
                        store::insert_comment(c, &t, "system", Some("nextcloud"), &note)?;
                        store::upsert_inbox(c, "sync_conflict", Some(&t), None, "A task and its Deck card both changed; GuildHQ's version was kept, Deck's is in the thread.")
                    })
                    .await?;
                push(st, deck, map, task, card.id, stack).await?;
                changed += 1;
            }
            (false, true) => {
                push(st, deck, map, task, card.id, stack).await?;
                changed += 1;
            }
            (false, false) => {}
        }
    }
    // New tasks get cards (finished ones only if they had one).
    for task in tasks.values() {
        if linked_tasks.contains(&task.id) || matches!(task.status.as_str(), "done" | "cancelled") {
            continue;
        }
        let stack = stack_for(map, &task.status);
        let card = deck.create(map.board_id, stack, &task.title, &task.description).await?;
        save_link(st, &task.id, map.board_id, &card, stack).await?;
        changed += 1;
    }
    // New cards become tasks.
    for (card, stack) in cards.into_values() {
        let n = NewTask {
            title: card.title.clone(),
            description: card.description.clone().unwrap_or_default(),
            project_id: Some(project.to_owned()),
            ..Default::default()
        };
        let t = create_task_as(st, mirror_actor(), n)
            .await
            .map_err(|e| anyhow::anyhow!("{e:?}"))?;
        if let Some(s) = status_for(map, stack).filter(|s| s != "open") {
            let u = TaskUpdate {
                status: Some(s),
                ..Default::default()
            };
            update_task_as(st, mirror_actor(), t.id.clone(), u)
                .await
                .map_err(|e| anyhow::anyhow!("{e:?}"))?;
        }
        save_link(st, &t.id, map.board_id, &card, stack).await?;
        changed += 1;
    }
    Ok(changed)
}

/// One pass over every mapped board; `Ok(None)` when the mirror is not set up.
pub async fn sync(st: &WorkerState) -> anyhow::Result<Option<usize>> {
    let vault = st.sched.vault().cloned();
    let setup = st
        .sched
        .db()
        .call(move |c| {
            let Some(cfg) = config(c)? else { return Ok(None) };
            let pw = vault
                .as_deref()
                .and_then(|v| v.read(c, PASSWORD_SECRET, super::audit::Who::SYSTEM).transpose())
                .transpose()?
                .with_context(|| format!("set the company secret {PASSWORD_SECRET}"))?;
            Ok(Some((cfg, pw, boards(c)?)))
        })
        .await?;
    let Some((cfg, password, boards)) = setup else {
        return Ok(None);
    };
    let deck = Deck {
        base: cfg.url,
        user: cfg.user,
        password,
    };
    let mut total = 0;
    for (project, map) in boards {
        total += sync_board(st, &deck, &project, &map)
            .await
            .with_context(|| format!("Deck board {} (project {project})", map.board_id))?;
    }
    Ok(Some(total))
}

/// Mirrors every minute; trouble is logged at most every 10 minutes and never blocks agents.
pub async fn sync_loop(st: Arc<WorkerState>) {
    let mut last_log: Option<tokio::time::Instant> = None;
    loop {
        tokio::time::sleep(Duration::from_secs(60)).await;
        if let Err(e) = sync(&st).await
            && last_log.is_none_or(|t| t.elapsed() > Duration::from_secs(600))
        {
            tracing::warn!(company = %st.company, "Nextcloud mirror: {e:#}");
            last_log = Some(tokio::time::Instant::now());
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use axum::Router;
    use axum::extract::{Path, State};
    use axum::routing::{get, post, put};
    use std::sync::Mutex;

    #[derive(Default)]
    pub struct FakeDeck {
        /// (stack, card json)
        pub cards: Vec<(i64, serde_json::Value)>,
        pub next: i64,
    }

    type Shared = Arc<Mutex<FakeDeck>>;

    /// An in-memory Deck board 1 with stacks 10 (open), 20 (in progress), 30 (done).
    pub async fn fake_deck() -> (String, Shared) {
        let deck: Shared = Arc::new(Mutex::new(FakeDeck {
            cards: vec![],
            next: 100,
        }));
        let base = "/index.php/apps/deck/api/v1.0/boards/{b}/stacks";
        let app = Router::new()
            .route(
                base,
                get(|State(d): State<Shared>| async move {
                    let d = d.lock().unwrap();
                    let stacks: Vec<serde_json::Value> = [10, 20, 30]
                        .iter()
                        .map(|s| json!({"id": s, "cards": d.cards.iter().filter(|(st, _)| st == s).map(|(_, c)| c.clone()).collect::<Vec<_>>()}))
                        .collect();
                    axum::Json(stacks)
                }),
            )
            .route(
                &format!("{base}/{{s}}/cards"),
                post(|State(d): State<Shared>, Path((_b, s)): Path<(i64, i64)>, axum::Json(b): axum::Json<serde_json::Value>| async move {
                    let mut d = d.lock().unwrap();
                    d.next += 1;
                    let card = json!({"id": d.next, "title": b["title"], "description": b["description"], "lastModified": 1000 + d.next, "archived": false, "deletedAt": 0});
                    d.cards.push((s, card.clone()));
                    axum::Json(card)
                }),
            )
            .route(
                &format!("{base}/{{s}}/cards/{{c}}"),
                put(|State(d): State<Shared>, Path((_b, _s, c)): Path<(i64, i64, i64)>, axum::Json(b): axum::Json<serde_json::Value>| async move {
                    let mut d = d.lock().unwrap();
                    let card = d.cards.iter_mut().find(|(_, x)| x["id"] == c).map(|(_, x)| x).unwrap();
                    card["title"] = b["title"].clone();
                    card["description"] = b["description"].clone();
                    card["lastModified"] = json!(card["lastModified"].as_i64().unwrap() + 1);
                    axum::Json(card.clone())
                }),
            )
            .route(
                &format!("{base}/{{s}}/cards/{{c}}/reorder"),
                put(|State(d): State<Shared>, Path((_b, _s, c)): Path<(i64, i64, i64)>, axum::Json(b): axum::Json<serde_json::Value>| async move {
                    let mut d = d.lock().unwrap();
                    let e = d.cards.iter_mut().find(|(_, x)| x["id"] == c).unwrap();
                    e.0 = b["stackId"].as_i64().unwrap();
                    axum::Json(json!([]))
                }),
            )
            .with_state(deck.clone());
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(l, app).await });
        (url, deck)
    }

    #[test]
    fn statuses_and_stacks_map_both_ways() {
        let map = BoardMap {
            board_id: 1,
            stacks: BTreeMap::from([("open".into(), 10), ("done".into(), 30)]),
        };
        assert_eq!(
            stack_for(&map, "blocked"),
            10,
            "unmapped statuses sit in the open stack"
        );
        assert_eq!(status_for(&map, 30).as_deref(), Some("done"));
        assert_eq!(status_for(&map, 99), None);
        assert_eq!(deck_title(&"x".repeat(300)).len(), 255);
    }
}
