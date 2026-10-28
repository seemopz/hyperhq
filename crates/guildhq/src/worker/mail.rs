//! Agents' mail (spec §7, hard lock): an agent only ever writes a draft; a person sends it. The
//! SMTP access lives in company secrets (`MAIL_SMTP_URL`, `MAIL_FROM`) that runs never receive.

use anyhow::{Context, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;

use crate::db::{new_id, now_ms};

const MAX_RECIPIENTS: usize = 20;
const MAX_BODY: usize = 256 * 1024;

#[derive(Debug, Clone, Serialize)]
pub struct Mail {
    pub id: String,
    pub task_id: String,
    pub agent_id: String,
    pub to: Vec<String>,
    pub subject: String,
    pub body: String,
    pub status: String,
    pub error: Option<String>,
    pub created_ms: i64,
}

pub fn draft(
    c: &Connection,
    task: &str,
    agent: &str,
    to: &[String],
    subject: &str,
    body: &str,
) -> anyhow::Result<Mail> {
    ensure!(
        !to.is_empty() && to.len() <= MAX_RECIPIENTS,
        "1 to {MAX_RECIPIENTS} recipients"
    );
    for a in to {
        a.parse::<lettre::Address>()
            .with_context(|| format!("{a:?} is not an e-mail address"))?;
    }
    ensure!(
        !subject.trim().is_empty() && subject.len() <= 300,
        "a subject of up to 300 characters"
    );
    ensure!(!subject.contains(['\r', '\n']), "the subject is one line");
    ensure!(body.len() <= MAX_BODY, "the text is longer than 256 KiB");
    let m = Mail {
        id: new_id(),
        task_id: task.to_owned(),
        agent_id: agent.to_owned(),
        to: to.to_vec(),
        subject: subject.to_owned(),
        body: body.to_owned(),
        status: "draft".into(),
        error: None,
        created_ms: now_ms(),
    };
    c.execute(
        "INSERT INTO mails(id, task_id, agent_id, recipients, subject, body, created_ms) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![m.id, m.task_id, m.agent_id, serde_json::to_string(&m.to)?, m.subject, m.body, m.created_ms],
    )?;
    Ok(m)
}

fn row(r: &rusqlite::Row) -> rusqlite::Result<Mail> {
    let to: String = r.get(3)?;
    Ok(Mail {
        id: r.get(0)?,
        task_id: r.get(1)?,
        agent_id: r.get(2)?,
        to: serde_json::from_str(&to).unwrap_or_default(),
        subject: r.get(4)?,
        body: r.get(5)?,
        status: r.get(6)?,
        error: r.get(7)?,
        created_ms: r.get(8)?,
    })
}

const COLUMNS: &str = "id, task_id, agent_id, recipients, subject, body, status, error, created_ms";

pub fn get(c: &Connection, id: &str) -> anyhow::Result<Option<Mail>> {
    Ok(
        c.query_row(&format!("SELECT {COLUMNS} FROM mails WHERE id=?1"), [id], row)
            .optional()?,
    )
}

pub fn list(c: &Connection) -> anyhow::Result<Vec<Mail>> {
    let mut q = c.prepare(&format!(
        "SELECT {COLUMNS} FROM mails ORDER BY status='draft' DESC, created_ms DESC LIMIT 200"
    ))?;
    Ok(q.query_map([], row)?.collect::<Result<_, _>>()?)
}

/// Moves a draft on; false if it was decided already (two people clicking at once).
pub fn decide(c: &Connection, id: &str, status: &str, by: &str, error: Option<&str>) -> anyhow::Result<bool> {
    Ok(c.execute(
        "UPDATE mails SET status=?2, decided_by=?3, error=?4, decided_ms=?5 WHERE id=?1 AND status IN ('draft', 'sending')",
        params![id, status, by, error, now_ms()],
    )? > 0)
}

/// After a crash between claiming and sending, nobody knows whether the mail went out: it goes
/// back to a draft with a warning, for a person to check before sending again.
pub fn recover(c: &Connection) -> anyhow::Result<usize> {
    Ok(c.execute(
        "UPDATE mails SET status='draft', error='Sending was interrupted; check whether it went out before sending again.'
         WHERE status='sending'",
        [],
    )?)
}

/// Sends over SMTP. The URL needs TLS (`smtps://…` or `?tls=required`) outside tests.
pub async fn send(smtp_url: &str, from: &str, m: &Mail) -> anyhow::Result<()> {
    use lettre::AsyncTransport;
    ensure!(
        cfg!(test) || smtp_url.starts_with("smtps://") || smtp_url.contains("tls=required"),
        "MAIL_SMTP_URL must use TLS (smtps://… or ?tls=required)"
    );
    let transport = lettre::AsyncSmtpTransport::<lettre::Tokio1Executor>::from_url(smtp_url)
        .context("MAIL_SMTP_URL is not a valid SMTP URL")?
        .timeout(Some(std::time::Duration::from_secs(30)))
        .build();
    let mut b = lettre::Message::builder()
        .from(from.parse().context("MAIL_FROM is not a mailbox")?)
        .subject(m.subject.clone());
    for to in &m.to {
        b = b.to(to.parse()?);
    }
    transport.send(b.body(m.body.clone())?).await?;
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::db::{COMPANY_MIGRATIONS, open_memory};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    /// A minimal SMTP server that accepts one session and returns what it received.
    pub async fn fake_smtp() -> (String, tokio::task::JoinHandle<String>) {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("smtp://127.0.0.1:{}", l.local_addr().unwrap().port());
        let h = tokio::spawn(async move {
            let (s, _) = l.accept().await.unwrap();
            let (r, mut w) = s.into_split();
            let mut lines = BufReader::new(r).lines();
            let mut seen = String::new();
            w.write_all(b"220 fake\r\n").await.unwrap();
            let mut data = false;
            while let Ok(Some(line)) = lines.next_line().await {
                seen.push_str(&line);
                seen.push('\n');
                let reply: &[u8] = if data {
                    if line == "." {
                        data = false;
                        b"250 ok\r\n"
                    } else {
                        continue;
                    }
                } else if line.starts_with("EHLO") {
                    b"250 fake\r\n"
                } else if line == "DATA" {
                    data = true;
                    b"354 go\r\n"
                } else if line == "QUIT" {
                    w.write_all(b"221 bye\r\n").await.unwrap();
                    break;
                } else {
                    b"250 ok\r\n"
                };
                w.write_all(reply).await.unwrap();
            }
            seen
        });
        (url, h)
    }

    #[test]
    fn drafts_are_checked() {
        let c = open_memory(COMPANY_MIGRATIONS).unwrap();
        let a = store_agent(&c);
        let t = crate::worker::store::insert_simple_task(&c, "t", "d", Some(&a))
            .unwrap()
            .id;
        assert!(draft(&c, &t, &a, &["not-an-address".into()], "s", "b").is_err());
        assert!(draft(&c, &t, &a, &["x@example.org".into()], "two\nlines", "b").is_err());
        let m = draft(&c, &t, &a, &["x@example.org".into()], "Offer", "Hello").unwrap();
        assert!(decide(&c, &m.id, "discarded", "u", None).unwrap());
        assert!(!decide(&c, &m.id, "sent", "u", None).unwrap(), "decided once");
    }

    fn store_agent(c: &Connection) -> String {
        crate::worker::store::insert_agent(c, "a", "m", "medium", "p", &Default::default())
            .unwrap()
            .id
    }

    #[tokio::test]
    async fn a_draft_goes_out_over_smtp() {
        let (url, server) = fake_smtp().await;
        let m = Mail {
            id: "m1".into(),
            task_id: "t".into(),
            agent_id: "a".into(),
            to: vec!["kim@example.org".into()],
            subject: "Offer".into(),
            body: "Hello Kim".into(),
            status: "draft".into(),
            error: None,
            created_ms: 0,
        };
        send(&url, "GuildHQ <hq@example.org>", &m).await.unwrap();
        let seen = server.await.unwrap();
        assert!(seen.contains("RCPT TO:<kim@example.org>"), "{seen}");
        assert!(seen.contains("Hello Kim"));
    }
}
