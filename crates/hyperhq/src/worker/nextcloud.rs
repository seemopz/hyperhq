//! Nextcloud Deck mirror (spec §4): each mapped project's tasks appear as cards on a Deck board
//! and the other way round. HyperHQ is the source of truth: when both sides changed since the
//! last pass, HyperHQ's version wins and Deck's is kept as a comment plus an inbox item, so no
//! edit is lost silently. Agents never wait on Nextcloud; the mirror runs in its own loop.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use anyhow::{Context, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::api::{TaskUpdate, WorkerState, create_task_as, update_task_as};
use super::authz::{Actor, ActorKind, Object, visible};
use super::store::{self, NewTask};
use crate::db::now_ms;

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
            // An unknown status would make every pass fail on the first card in that stack.
            if let Some(bad) = m.stacks.keys().find(|k| !super::api::STATUSES.contains(&k.as_str())) {
                anyhow::bail!("{bad:?} is not a task status ({})", super::api::STATUSES.join(", "));
            }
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
    /// Kept as people set them in Deck: HyperHQ owns title, description and stack only.
    #[serde(default)]
    order: i64,
    #[serde(default)]
    duedate: Option<String>,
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

    /// Replaces the card's text; its due date and position stay as they are (the API replaces every
    /// field, so they are sent back unchanged).
    /// `order`: the card's position, its own unless it just moved to another stack.
    async fn update(
        &self,
        board: i64,
        stack: i64,
        card: &Card,
        order: i64,
        title: &str,
        description: &str,
    ) -> anyhow::Result<Card> {
        // `owner` is not documented for updates but older Deck versions require it.
        let body = json!({"title": deck_title(title), "type": "plain", "order": order, "description": description,
                          "duedate": card.duedate, "owner": self.user});
        self.send(
            self.req(
                reqwest::Method::PUT,
                &format!("/boards/{board}/stacks/{stack}/cards/{}", card.id),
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
    task_fingerprint: String,
    card_fingerprint: String,
}

fn card_fingerprint(card: &Card, stack: i64) -> String {
    let desc = card.description.clone().unwrap_or_default();
    crate::auth::sha256_hex(&format!("{}\u{0}{desc}\u{0}{stack}", card.title))
}

/// What the mirror shows of a task; a different fingerprint means it changed in HyperHQ.
fn fingerprint(title: &str, description: &str, status: &str) -> String {
    crate::auth::sha256_hex(&format!("{title}\u{0}{description}\u{0}{status}"))
}

fn links(c: &Connection, board: i64) -> anyhow::Result<Vec<Link>> {
    let mut q =
        c.prepare("SELECT task_id, card_id, task_fingerprint, card_fingerprint FROM deck_cards WHERE board_id=?1")?;
    Ok(q.query_map([board], |r| {
        Ok(Link {
            task_id: r.get(0)?,
            card_id: r.get(1)?,
            task_fingerprint: r.get(2)?,
            card_fingerprint: r.get(3)?,
        })
    })?
    .collect::<Result<_, _>>()?)
}

/// Records a card as matching the task state `fp` (what was pushed or pulled), never the task's
/// current row: an edit made during the pass must still count as a change next time.
async fn save_link(
    st: &WorkerState,
    task: &str,
    fp: String,
    board: i64,
    card: &Card,
    stack: i64,
) -> anyhow::Result<()> {
    let (t, cid, modified) = (task.to_owned(), card.id, card.last_modified);
    let card_fp = card_fingerprint(card, stack);
    st.sched
        .db()
        .call(move |c| {
            let updated: i64 = c.query_row("SELECT updated_ms FROM tasks WHERE id=?1", [&t], |r| r.get(0))?;
            c.execute(
                "INSERT INTO deck_cards(task_id, board_id, card_id, stack_id, card_modified, task_updated_ms,
                   task_fingerprint, card_fingerprint)
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT(task_id) DO UPDATE SET card_id=?3, stack_id=?4, card_modified=?5, task_updated_ms=?6,
                   task_fingerprint=?7, card_fingerprint=?8",
                params![t, board, cid, stack, modified, updated, fp, card_fp],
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
    card: &Card,
    from: i64,
) -> anyhow::Result<()> {
    let to = stack_for(map, &task.status);
    // Moved to another stack, the card goes to its end (where `move_to` put it); else it stays put.
    let order = if to != from {
        deck.move_to(map.board_id, from, card.id, to).await?;
        999
    } else {
        card.order
    };
    let card = deck
        .update(map.board_id, to, card, order, &task.title, &task.description)
        .await?;
    let fp = fingerprint(&task.title, &task.description, &task.status);
    save_link(st, &task.id, fp, map.board_id, &card, to).await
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
        .filter(|t| !t.held && visible(&mirror_actor(), &Object::task(t)))
        .map(|t| (t.id.clone(), t))
        .collect();
    let mut changed = 0;
    let mut linked_tasks = std::collections::HashSet::new();
    for l in known {
        linked_tasks.insert(l.task_id.clone());
        // Taken out first: a linked card is never "new", even when its task is held or not listed.
        let card = cards.remove(&l.card_id);
        let Some(task) = tasks.get(&l.task_id) else { continue };
        let Some((card, stack)) = card else {
            // The card is gone in Deck; HyperHQ keeps the task and gives it a new card if still open.
            let t = l.task_id.clone();
            st.sched
                .db()
                .call(move |c| Ok(c.execute("DELETE FROM deck_cards WHERE task_id=?1", [t])?))
                .await?;
            linked_tasks.remove(&l.task_id);
            continue;
        };
        let deck_changed = card_fingerprint(&card, stack) != l.card_fingerprint;
        let ours_changed = fingerprint(&task.title, &task.description, &task.status) != l.task_fingerprint;
        match (deck_changed, ours_changed) {
            (true, false) => {
                // Someone may have edited the task since this pass read it: then both changed,
                // which the next pass handles as a conflict instead of Deck overwriting the edit.
                let (t, before) = (task.id.clone(), l.task_fingerprint.clone());
                let unchanged = st
                    .sched
                    .db()
                    .call(move |c| {
                        let now = store::get_task(c, &t)?;
                        Ok(now.is_some_and(|n| fingerprint(&n.title, &n.description, &n.status) == before))
                    })
                    .await?;
                if !unchanged {
                    continue;
                }
                let u = TaskUpdate {
                    title: Some(card.title.clone()).filter(|t| *t != task.title && !t.trim().is_empty()),
                    description: Some(card.description.clone().unwrap_or_default()).filter(|d| *d != task.description),
                    // Only a move to another stack changes the status: statuses without a stack of
                    // their own (or sharing one) must survive an edit of the card's text.
                    status: (stack != stack_for(map, &task.status))
                        .then(|| status_for(map, stack))
                        .flatten()
                        .filter(|s| *s != task.status),
                    ..Default::default()
                };
                let fp = fingerprint(
                    u.title.as_deref().unwrap_or(&task.title),
                    u.description.as_deref().unwrap_or(&task.description),
                    u.status.as_deref().unwrap_or(&task.status),
                );
                update_task_as(st, mirror_actor(), task.id.clone(), u)
                    .await
                    .map_err(|e| anyhow::anyhow!("{e:?}"))?;
                save_link(st, &task.id, fp, map.board_id, &card, stack).await?;
                changed += 1;
            }
            (true, true) => {
                // Both sides changed: HyperHQ wins, Deck's version is kept where people see it.
                let note = format!(
                    "Nextcloud Deck had a different version of this card, replaced by HyperHQ's:\n\nTitle: {}\nStack: {}\n\n{}",
                    card.title,
                    status_for(map, stack).unwrap_or_else(|| stack.to_string()),
                    card.description.clone().unwrap_or_default()
                );
                let t = task.id.clone();
                st.sched
                    .db()
                    .call(move |c| {
                        store::insert_comment(c, &t, "system", Some("nextcloud"), &note)?;
                        store::upsert_inbox(c, "sync_conflict", Some(&t), None, "A task and its Deck card both changed; HyperHQ's version was kept, Deck's is in the thread.")
                    })
                    .await?;
                push(st, deck, map, task, &card, stack).await?;
                changed += 1;
            }
            (false, true) => {
                push(st, deck, map, task, &card, stack).await?;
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
        let fp = fingerprint(&task.title, &task.description, &task.status);
        save_link(st, &task.id, fp, map.board_id, &card, stack).await?;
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
        let mut status = t.status.clone();
        if let Some(s) = status_for(map, stack).filter(|s| s != "open") {
            status = s.clone();
            let u = TaskUpdate {
                status: Some(s),
                ..Default::default()
            };
            update_task_as(st, mirror_actor(), t.id.clone(), u)
                .await
                .map_err(|e| anyhow::anyhow!("{e:?}"))?;
        }
        let fp = fingerprint(&t.title, &t.description, &status);
        save_link(st, &t.id, fp, map.board_id, &card, stack).await?;
        changed += 1;
    }
    Ok(changed)
}

// ---- files ↔ documents (WebDAV) -----------------------------------------------------------------

pub fn set_folder(c: &Connection, project: Option<&str>, path: Option<&str>) -> anyhow::Result<()> {
    let key = project.unwrap_or("");
    match path {
        Some(p) => {
            let p = p.trim().trim_matches('/');
            ensure!(
                !p.is_empty() && !p.split('/').any(|s| s == ".." || s == "." || s.is_empty()),
                "a folder path like HyperHQ/Docs"
            );
            c.execute(
                "INSERT INTO nextcloud_folders(project_id, path) VALUES(?1, ?2) ON CONFLICT(project_id) DO UPDATE SET path=?2",
                params![key, p],
            )?;
        }
        None => {
            c.execute("DELETE FROM nextcloud_folders WHERE project_id=?1", [key])?;
        }
    }
    Ok(())
}

pub fn folders(c: &Connection) -> anyhow::Result<Vec<(Option<String>, String)>> {
    let mut q = c.prepare("SELECT project_id, path FROM nextcloud_folders ORDER BY project_id")?;
    Ok(q.query_map([], |r| {
        let p: String = r.get(0)?;
        Ok(((!p.is_empty()).then_some(p), r.get(1)?))
    })?
    .collect::<Result<_, _>>()?)
}

type Mirrored = (Vec<(String, BoardMap)>, Vec<(Option<String>, String)>);

/// What a pass syncs: the mappings of projects that are not archived (those keep theirs).
fn mirrored(c: &Connection) -> anyhow::Result<Mirrored> {
    let (mut boards, mut folders) = (boards(c)?, folders(c)?);
    let archived: Vec<String> = c
        .prepare("SELECT id FROM projects WHERE archived_ms IS NOT NULL")?
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    boards.retain(|(p, _)| !archived.contains(p));
    folders.retain(|(p, _)| p.as_ref().is_none_or(|p| !archived.contains(p)));
    Ok((boards, folders))
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = (b[i] == b'%' && i + 3 <= b.len())
            .then(|| std::str::from_utf8(&b[i + 1..i + 3]).ok())
            .flatten()
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        match hex {
            Some(v) => {
                out.push(v);
                i += 3;
            }
            None => {
                out.push(b[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn encode_segment(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// A document title as a file name: no path separators, control characters or leading dots.
fn file_name(title: &str) -> String {
    let clean: String = title
        .chars()
        .map(|c| {
            if c == '/' || c == '\\' || c.is_control() {
                '-'
            } else {
                c
            }
        })
        .collect();
    format!("{}.md", clean.trim().trim_start_matches('.'))
}

/// The text of every `<…:tag>` element in `xml`, in order (enough for Nextcloud's PROPFIND).
fn elements<'a>(xml: &'a str, tag: &str) -> Vec<&'a str> {
    let mut out = Vec::new();
    let open = format!(":{tag}>");
    let mut rest = xml;
    while let Some(i) = rest.find(&open) {
        let after = &rest[i + open.len()..];
        // `</d:tag>` matches too; only opening tags start a value.
        let closing = rest[..i].rfind('<').is_some_and(|lt| rest[lt + 1..].starts_with('/'));
        if closing {
            rest = after;
            continue;
        }
        let Some(end) = after.find("</") else { break };
        out.push(&after[..end]);
        rest = &after[end..];
    }
    out
}

impl Deck {
    fn dav(&self, folder: &str, file: Option<&str>) -> String {
        let mut p: Vec<String> = folder.split('/').map(encode_segment).collect();
        if let Some(f) = file {
            p.push(encode_segment(f));
        }
        format!(
            "{}/remote.php/dav/files/{}/{}",
            self.base,
            encode_segment(&self.user),
            p.join("/")
        )
    }

    fn dav_req(&self, method: &str, url: &str) -> reqwest::RequestBuilder {
        http()
            .request(
                reqwest::Method::from_bytes(method.as_bytes()).expect("valid method"),
                url,
            )
            .basic_auth(&self.user, Some(&self.password))
    }

    /// Markdown files directly in `folder`: name → etag. Creates the folder if it is missing.
    async fn files(&self, folder: &str) -> anyhow::Result<HashMap<String, String>> {
        let body = r#"<?xml version="1.0"?><d:propfind xmlns:d="DAV:"><d:prop><d:getetag/><d:resourcetype/></d:prop></d:propfind>"#;
        let url = self.dav(folder, None);
        let r = self
            .dav_req("PROPFIND", &url)
            .header("Depth", "1")
            .body(body)
            .send()
            .await?;
        if r.status() == reqwest::StatusCode::NOT_FOUND {
            let made = self.dav_req("MKCOL", &url).send().await?;
            ensure!(
                made.status().is_success(),
                "creating {folder} in Nextcloud: {}",
                made.status()
            );
            return Ok(HashMap::new());
        }
        ensure!(
            r.status().as_u16() == 207,
            "Nextcloud answered {} for {folder}",
            r.status()
        );
        let xml = r.text().await?;
        let mut out = HashMap::new();
        for resp in xml.split(":response>").filter(|r| r.contains(":href>")) {
            let href = elements(resp, "href").first().copied().unwrap_or_default();
            let name = percent_decode(href.trim_end_matches('/').rsplit('/').next().unwrap_or_default());
            if !resp.contains(":collection") && name.ends_with(".md") {
                let etag = elements(resp, "getetag")
                    .first()
                    .map(|e| e.replace("&quot;", "\""))
                    .unwrap_or_default();
                out.insert(name, etag);
            }
        }
        Ok(out)
    }

    async fn read_file(&self, folder: &str, name: &str) -> anyhow::Result<String> {
        let r = self.dav_req("GET", &self.dav(folder, Some(name))).send().await?;
        ensure!(r.status().is_success(), "reading {name}: {}", r.status());
        let text = r.text().await?;
        ensure!(
            text.len() <= super::documents::MAX_BODY,
            "{name} is larger than a document may be"
        );
        Ok(text)
    }

    /// Writes a file only if it is still as this pass saw it (`Some(etag)`) or still missing
    /// (`None`), so an edit made in Nextcloud meanwhile is never overwritten. Returns the new etag
    /// ("" if Nextcloud sent none), or `None` when the file changed: the next pass sees it.
    async fn write_file(
        &self,
        folder: &str,
        name: &str,
        text: &str,
        seen: Option<&str>,
    ) -> anyhow::Result<Option<String>> {
        let req = self
            .dav_req("PUT", &self.dav(folder, Some(name)))
            .header("content-type", "text/markdown; charset=utf-8");
        let req = match seen {
            Some(etag) if !etag.is_empty() => req.header("If-Match", etag),
            Some(_) => req,
            None => req.header("If-None-Match", "*"),
        };
        let r = req.body(text.to_owned()).send().await?;
        if r.status() == reqwest::StatusCode::PRECONDITION_FAILED {
            return Ok(None);
        }
        ensure!(r.status().is_success(), "writing {name}: {}", r.status());
        Ok(Some(
            r.headers()
                .get("etag")
                .or_else(|| r.headers().get("oc-etag"))
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default()
                .to_owned(),
        ))
    }
}

struct FileLink {
    document_id: String,
    path: String,
    etag: String,
    doc_revision: i64,
}

fn mirror_who() -> super::audit::Who<'static> {
    super::audit::Who {
        kind: "system",
        id: "nextcloud",
    }
}

/// Records a file as matching revision `rev` of the document (the one written or read), never the
/// current one: an edit made during the pass must still count as a change next time.
async fn save_file_link(st: &WorkerState, doc: &str, rev: i64, path: &str, etag: &str) -> anyhow::Result<()> {
    let (d, p, e) = (doc.to_owned(), path.to_owned(), etag.to_owned());
    st.sched
        .db()
        .call(move |c| {
            c.execute(
                "INSERT INTO doc_files(document_id, path, etag, doc_revision) VALUES(?1, ?2, ?3, ?4)
                 ON CONFLICT(document_id) DO UPDATE SET path=?2, etag=?3, doc_revision=?4",
                params![d, p, e, rev],
            )?;
            Ok(())
        })
        .await
}

fn doc_err(e: super::documents::DocError) -> anyhow::Error {
    anyhow::anyhow!("{e:?}")
}

/// One pass over one folder. Returns how many documents or files changed.
async fn sync_folder(st: &WorkerState, deck: &Deck, project: Option<&str>, folder: &str) -> anyhow::Result<usize> {
    let mut files = deck.files(folder).await?;
    let (p, prefix) = (project.map(str::to_owned), format!("{folder}/"));
    let (docs, links) = st
        .sched
        .db()
        .call(move |c| {
            let docs: Vec<super::documents::Document> = super::documents::list(c)?
                .into_iter()
                .filter(|d| d.project_id == p && visible(&mirror_actor(), &Object::Document { project: p.as_deref() }))
                .filter_map(|d| super::documents::get(c, &d.id).ok().flatten())
                .collect();
            let mut q = c.prepare(
                "SELECT document_id, path, etag, doc_revision FROM doc_files WHERE substr(path, 1, length(?1))=?1",
            )?;
            let links: Vec<FileLink> = q
                .query_map([&prefix], |r| {
                    Ok(FileLink {
                        document_id: r.get(0)?,
                        path: r.get(1)?,
                        etag: r.get(2)?,
                        doc_revision: r.get(3)?,
                    })
                })?
                .collect::<Result<_, _>>()?;
            Ok((docs, links))
        })
        .await?;
    let docs: HashMap<String, super::documents::Document> = docs.into_iter().map(|d| (d.id.clone(), d)).collect();
    let mut linked = std::collections::HashSet::new();
    let mut changed = 0;
    for l in links {
        let Some(doc) = docs.get(&l.document_id) else { continue };
        let name = l.path.rsplit('/').next().unwrap_or_default().to_owned();
        let Some(etag) = files.remove(&name) else {
            // The file is gone: HyperHQ keeps the document and writes it out again.
            let d = l.document_id.clone();
            st.sched
                .db()
                .call(move |c| Ok(c.execute("DELETE FROM doc_files WHERE document_id=?1", [d])?))
                .await?;
            continue;
        };
        linked.insert(doc.id.clone());
        let file_changed = etag != l.etag;
        let ours_changed = doc.revision != l.doc_revision;
        match (file_changed, ours_changed) {
            (true, false) => {
                let text = deck.read_file(folder, &name).await?;
                let (id, rev) = (doc.id.clone(), doc.revision);
                // A person's edit since this pass read the page wins the race: the next pass sees
                // both sides changed and keeps both texts.
                let updated = st
                    .sched
                    .db()
                    .call(
                        move |c| match super::documents::update(c, &id, None, &text, rev, mirror_who()) {
                            Ok(d) => Ok(Some(d)),
                            Err(super::documents::DocError::Conflict { .. }) => Ok(None),
                            Err(e) => Err(doc_err(e)),
                        },
                    )
                    .await?;
                let Some(updated) = updated else { continue };
                save_file_link(st, &doc.id, updated.revision, &l.path, &etag).await?;
                changed += 1;
            }
            (true, true) => {
                // Both changed: HyperHQ's text goes to the file, Nextcloud's becomes its own page.
                let theirs = deck.read_file(folder, &name).await?;
                let copy = format!("{} (Nextcloud copy {})", doc.title, now_ms());
                let (proj, title) = (project.map(str::to_owned), doc.title.clone());
                st.sched
                    .db()
                    .call(move |c| {
                        super::documents::create(c, proj.as_deref(), &copy, &theirs, mirror_who()).map_err(doc_err)?;
                        let msg = format!(
                            "{title:?} changed in HyperHQ and in Nextcloud; Nextcloud's text was saved as {copy:?}."
                        );
                        store::upsert_inbox(c, "sync_conflict", None, None, &msg)
                    })
                    .await?;
                let Some(new) = deck.write_file(folder, &name, &doc.body, Some(&etag)).await? else {
                    continue;
                };
                save_file_link(st, &doc.id, doc.revision, &l.path, &new).await?;
                changed += 1;
            }
            (false, true) => {
                let Some(new) = deck.write_file(folder, &name, &doc.body, Some(&etag)).await? else {
                    continue;
                };
                save_file_link(st, &doc.id, doc.revision, &l.path, &new).await?;
                changed += 1;
            }
            (false, false) => {}
        }
    }
    for doc in docs.values().filter(|d| !linked.contains(&d.id)) {
        let name = file_name(&doc.title);
        if files.remove(&name).is_some() {
            // A file of that name exists but is not linked: link it as matching no revision and no
            // etag, so both changed next pass: HyperHQ's text wins and the file's is kept as a copy.
            save_file_link(st, &doc.id, 0, &format!("{folder}/{name}"), "").await?;
            continue;
        }
        let Some(etag) = deck.write_file(folder, &name, &doc.body, None).await? else {
            continue;
        };
        save_file_link(st, &doc.id, doc.revision, &format!("{folder}/{name}"), &etag).await?;
        changed += 1;
    }
    for (name, etag) in files {
        let text = deck.read_file(folder, &name).await?;
        let (title, proj) = (name.trim_end_matches(".md").to_owned(), project.map(str::to_owned));
        let created = st
            .sched
            .db()
            .call(move |c| super::documents::create(c, proj.as_deref(), &title, &text, mirror_who()).map_err(doc_err))
            .await;
        // A title taken by another page stays unmirrored rather than overwriting it.
        if let Ok(d) = created {
            save_file_link(st, &d.id, d.revision, &format!("{folder}/{name}"), &etag).await?;
            changed += 1;
        }
    }
    Ok(changed)
}

static PASS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Waits for a running pass to end and keeps the next one from starting while held: for whoever
/// removes what a pass may be writing (a project's tasks, documents and mappings).
pub async fn hold_passes() -> tokio::sync::MutexGuard<'static, ()> {
    PASS.lock().await
}

/// One pass over every mapped board and folder; `Ok(None)` when the mirror is not set up.
/// Passes run one at a time: two reading the same state would each create the same card or task.
pub async fn sync(st: &WorkerState) -> anyhow::Result<Option<usize>> {
    let _pass = hold_passes().await;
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
            let (boards, folders) = mirrored(c)?;
            Ok(Some((cfg, pw, boards, folders)))
        })
        .await?;
    let Some((cfg, password, boards, folders)) = setup else {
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
    for (project, folder) in folders {
        total += sync_folder(st, &deck, project.as_deref(), &folder)
            .await
            .with_context(|| format!("Nextcloud folder {folder}"))?;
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
                    // Like Deck: an update replaces every field it names.
                    for k in ["title", "description", "duedate", "order"] {
                        card[k] = b[k].clone();
                    }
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

    /// An in-memory WebDAV folder tree for user `hq`: path → (text, etag number).
    pub async fn fake_dav() -> (String, Arc<Mutex<HashMap<String, (String, u32)>>>) {
        let files: Arc<Mutex<HashMap<String, (String, u32)>>> = Arc::default();
        let f = files.clone();
        let app = Router::new().route(
            "/remote.php/dav/files/hq/{*rest}",
            axum::routing::any(move |method: axum::http::Method, headers: axum::http::HeaderMap, Path(rest): Path<String>, body: String| {
                let f = f.clone();
                async move {
                    use axum::response::IntoResponse;
                    let path = percent_decode(&rest);
                    let mut files = f.lock().unwrap();
                    match method.as_str() {
                        "PROPFIND" => {
                            let mut xml = String::from(r#"<?xml version="1.0"?><d:multistatus xmlns:d="DAV:">"#);
                            xml.push_str(&format!("<d:response><d:href>/remote.php/dav/files/hq/{rest}/</d:href><d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop></d:propstat></d:response>"));
                            for (p, (_, e)) in files.iter().filter(|(p, _)| p.starts_with(&format!("{path}/"))) {
                                let name = p.rsplit('/').next().unwrap();
                                xml.push_str(&format!("<d:response><d:href>/remote.php/dav/files/hq/{rest}/{}</d:href><d:propstat><d:prop><d:getetag>&quot;e{e}&quot;</d:getetag><d:resourcetype/></d:prop></d:propstat></d:response>", encode_segment(name)));
                            }
                            xml.push_str("</d:multistatus>");
                            (axum::http::StatusCode::MULTI_STATUS, xml).into_response()
                        }
                        "GET" => match files.get(&path) {
                            Some((t, _)) => t.clone().into_response(),
                            None => axum::http::StatusCode::NOT_FOUND.into_response(),
                        },
                        "PUT" => {
                            // Like Nextcloud: If-Match and If-None-Match are honoured.
                            let current = files.get(&path).map(|(_, e)| format!("\"e{e}\""));
                            let h = |k: &str| headers.get(k).and_then(|v| v.to_str().ok());
                            if h("if-match").is_some_and(|m| Some(m) != current.as_deref())
                                || (h("if-none-match") == Some("*") && current.is_some())
                            {
                                return axum::http::StatusCode::PRECONDITION_FAILED.into_response();
                            }
                            let n = files.get(&path).map_or(1, |(_, e)| e + 1);
                            files.insert(path, (body, n));
                            ([("etag", format!("\"e{n}\""))], axum::http::StatusCode::CREATED).into_response()
                        }
                        _ => axum::http::StatusCode::CREATED.into_response(),
                    }
                }
            }),
        );
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(l, app).await });
        (url, files)
    }

    #[tokio::test]
    async fn file_writes_never_overwrite_an_edit_made_in_nextcloud() {
        let (url, files) = fake_dav().await;
        let deck = Deck {
            base: url,
            user: "hq".into(),
            password: "pw".into(),
        };
        let first = deck.write_file("docs", "a.md", "one", None).await.unwrap().unwrap();
        assert_eq!(
            deck.write_file("docs", "a.md", "again", None).await.unwrap(),
            None,
            "a file created meanwhile is not replaced"
        );
        // Someone edits the file in Nextcloud after this pass listed it.
        files.lock().unwrap().insert("docs/a.md".into(), ("theirs".into(), 7));
        assert_eq!(
            deck.write_file("docs", "a.md", "ours", Some(&first)).await.unwrap(),
            None
        );
        assert_eq!(files.lock().unwrap()["docs/a.md"].0, "theirs");
        let theirs = "\"e7\"";
        assert!(
            deck.write_file("docs", "a.md", "ours", Some(theirs))
                .await
                .unwrap()
                .is_some()
        );
        assert_eq!(files.lock().unwrap()["docs/a.md"].0, "ours");
    }

    #[test]
    fn file_names_and_xml() {
        assert_eq!(file_name("../a/b"), "-a-b.md");
        assert_eq!(percent_decode("Run%20book%C3%A4.md"), "Run bookä.md");
        assert_eq!(percent_decode("bad%zz%4"), "bad%zz%4");
        assert_eq!(encode_segment("a b/ä"), "a%20b%2F%C3%A4");
        assert_eq!(
            elements("<d:x><d:getetag>1</d:getetag><d:getetag>2</d:getetag>", "getetag"),
            ["1", "2"]
        );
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

    #[test]
    fn archived_projects_are_not_mirrored() {
        use super::super::domain;
        let c = crate::db::open_memory(crate::db::COMPANY_MIGRATIONS).unwrap();
        let f = domain::ProjectFields {
            name: Some("infra".into()),
            ..Default::default()
        };
        let p = domain::insert_project(&c, &f).unwrap().id;
        let map = BoardMap {
            board_id: 1,
            stacks: [("open".to_owned(), 10)].into_iter().collect(),
        };
        set_board(&c, &p, Some(&map)).unwrap();
        set_folder(&c, Some(&p), Some("Docs/infra")).unwrap();
        set_folder(&c, None, Some("Docs/company")).unwrap();
        let (b, d) = mirrored(&c).unwrap();
        assert_eq!((b.len(), d.len()), (1, 2));
        domain::set_archived(&c, &p, true).unwrap();
        let (b, d) = mirrored(&c).unwrap();
        assert_eq!((b.len(), d.len()), (0, 1), "only the company folder is left");
        assert_eq!(boards(&c).unwrap().len(), 1, "the mapping itself is kept");
    }
}
