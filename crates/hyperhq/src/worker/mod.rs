//! A company worker: owns one company's database and runs its agents.

pub mod agents;
pub mod api;
pub mod approvals;
pub mod artifacts;
pub mod audit;
pub mod authz;
pub mod chat;
pub mod chat_timings;
pub mod connectors;
pub mod credentials;
pub mod departments;
pub mod documents;
pub mod domain;
pub mod files;
pub mod gates;
pub mod grants;
pub mod hosts;
pub mod hypergate;
pub mod mail;
pub mod mcp;
pub mod nextcloud;
pub mod notes;
pub mod notify;
pub mod place;
pub mod project_removal;
pub mod ratelimit;
pub mod remote;
pub mod routines;
pub mod runners;
pub mod scheduler;
pub mod search;
pub mod secrets;
pub mod skills;
pub mod store;
pub mod sudo;
pub mod templates;
pub mod usage;
pub mod workspace;

use std::sync::Arc;
use std::time::Duration;

use crate::adapter::claude::PinnedCli;
use crate::config::{Config, validate_slug};
use crate::db::{COMPANY_MIGRATIONS, Db, open};
use crate::run::sandbox::SandboxMode;
use crate::uds::{self, Client};
use scheduler::{Scheduler, SchedulerConfig};

/// An agent's shared Cargo build directory is emptied above this size (checked hourly): Cargo keeps
/// the output of every branch and dependency version it ever built.
const CARGO_TARGET_MAX_BYTES: u64 = 20_000_000_000;

/// Variables a run may inherit from the worker's own environment. Everything else is dropped.
const PASS_ENV: &[&str] = &[
    "PATH",
    "HOME",
    "LANG",
    "LC_ALL",
    "USER",
    "LOGNAME",
    "CLAUDE_CONFIG_DIR",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "ANTHROPIC_API_KEY",
];

pub async fn run(cfg: Config, slug: String, shutdown: impl Future<Output = ()> + Send + 'static) -> anyhow::Result<()> {
    let watchdog_usec = std::env::var("WATCHDOG_USEC").ok().and_then(|v| v.parse().ok());
    // Configuration errors end here; what fails further down may heal and is retried by systemd.
    if let Err(e) = validate_slug(&slug)
        .and_then(|()| cfg.check_sandbox())
        .and_then(|()| crate::sdnotify::check_tick(cfg.tick_ms, watchdog_usec).map_err(anyhow::Error::msg))
        .and_then(|()| uds::check_path_len(&cfg.worker_socket(&slug)))
        .and_then(|()| uds::check_path_len(&cfg.worker_mcp_socket(&slug)))
    {
        crate::config::exit(e);
    }
    let db = Db::new(open(&cfg.company_db(&slug), COMPANY_MIGRATIONS)?);
    let listener = uds::bind_exclusive(&cfg.worker_socket(&slug))?;
    let mcp_listener = uds::bind_exclusive(&cfg.worker_mcp_socket(&slug))?;
    let exe = std::env::current_exe()?;
    let front = Client::new(cfg.front_socket());
    let cli = Arc::new(PinnedCli::new(cfg.claude_bin.clone()));
    let sched = Scheduler::new(
        db,
        SchedulerConfig {
            limits: cfg.limits.clone(),
            tasks_dir: cfg.company_dir(&slug).join("tasks"),
            env: PASS_ENV
                .iter()
                .filter_map(|k| std::env::var(k).ok().map(|v| ((*k).to_owned(), v)))
                .collect(),
            minute: Duration::from_millis(cfg.limit_minute_ms),
            sigint_grace: Duration::from_secs(20),
            sigterm_grace: Duration::from_secs(10),
            secrets: Some(scheduler::SecretSetup {
                vault: Arc::new(secrets::Vault::open(&cfg.company_dir(&slug).join("secret.key"))?),
                root: {
                    use std::os::unix::fs::DirBuilderExt;
                    let root = cfg.company_dir(&slug).join("run-secrets");
                    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&root)?;
                    root
                },
            }),
            chat_idle: Duration::from_secs(600),
            mcp: Some(scheduler::McpSetup {
                exe: exe.clone(),
                socket: cfg.worker_mcp_socket(&slug),
            }),
            allow_unsandboxed_runners: cfg.dev,
            sandbox: match cfg.sandbox {
                SandboxMode::Off => {
                    tracing::warn!(company = %slug, "sandbox is off: agents of this company are not isolated from each other");
                    None
                }
                SandboxMode::Bwrap => Some(scheduler::SandboxSetup {
                    bwrap: cfg.bwrap_path.clone(),
                    // Pinned CLI versions live under data_dir/cli; the fallback may live elsewhere.
                    ro_paths: safe_ro_paths(
                        [
                            Some(exe.clone()),
                            Some(cfg.data_dir.join("cli")),
                            cli_install_dir(&cfg.claude_bin),
                        ]
                        .into_iter()
                        .flatten()
                        .collect(),
                        &cfg.company_dir(&slug),
                    ),
                }),
            },
        },
        cli.clone(),
    );
    if let Some(v) = sched.vault().cloned() {
        sched.db().call(move |c| credentials::migrate_legacy(&v, c)).await?;
    }
    if let Err(e) = sched.index_existing_results().await {
        tracing::warn!("indexing existing result files for search failed: {e:#}");
    }
    if let Err(e) = sched.relocate_kept_results().await {
        tracing::warn!("moving kept results to their tasks' projects failed: {e:#}");
    }
    let recovered = sched.recover_on_start().await?;
    if recovered > 0 {
        tracing::warn!(recovered, "requeued runs interrupted by the last stop");
    }
    crate::sdnotify::ready().map_err(|e| anyhow::anyhow!("ready notify failed: {e}"))?;
    let state = Arc::new(api::WorkerState::new(slug.clone(), sched.clone()));
    tokio::spawn(gates::poll_loop(state.sched.clone()));
    tokio::spawn(hosts::probe_loop(state.sched.clone()));
    tokio::spawn(crate::db::snapshot_loop(
        cfg.company_db(&slug),
        cfg.company_dir(&slug).join("snapshots"),
        "company",
    ));
    tokio::spawn(nextcloud::sync_loop(state.clone()));
    tokio::spawn(notify::drain_loop(
        state.sched.db().clone(),
        front.clone(),
        slug.clone(),
    ));
    tokio::spawn(learn_from_front(front, slug.clone(), state.clone(), cli));
    tokio::spawn(sched.clone().run_loop(Duration::from_millis(cfg.tick_ms)));
    let (cleaner, days, keep) = (sched.clone(), cfg.task_cleanup_days, cfg.protocol_keep_days);
    tokio::spawn(async move {
        let mut gate = std::collections::HashMap::new();
        loop {
            cleaner.clean_task_folders(days, &mut gate).await;
            cleaner.clean_chat_folders(days).await;
            cleaner.clean_cargo_targets(CARGO_TARGET_MAX_BYTES).await;
            if keep > 0 {
                let before = crate::db::now_ms() - i64::from(keep) * 86_400_000;
                loop {
                    match cleaner
                        .db()
                        .call(move |c| store::prune_protocols(c, before, 5_000))
                        .await
                    {
                        Ok(0) => break,
                        Ok(_) => tokio::task::yield_now().await,
                        Err(e) => {
                            tracing::warn!("removing old run protocols failed: {e:#}");
                            break;
                        }
                    }
                }
            }
            tokio::time::sleep(Duration::from_secs(3600)).await;
        }
    });

    let mcp_app = api::mcp_router(state.clone());
    let app = api::router(state);
    tracing::info!(company = %slug, "worker listening");
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    let server = axum::serve(listener, app).with_graceful_shutdown(async {
        let _ = rx.await;
    });
    let server = tokio::spawn(async move { server.await });
    let mcp_server = tokio::spawn(async move { axum::serve(mcp_listener, mcp_app).await });
    shutdown.await;
    tracing::info!(company = %slug, drain_secs = cfg.drain_secs, "stopping: no new runs; running ones may finish");
    sched.shutdown(Duration::from_secs(cfg.drain_secs)).await;
    let _ = tx.send(());
    let _ = server.await;
    mcp_server.abort();
    let _ = std::fs::remove_file(cfg.worker_socket(&slug));
    let _ = std::fs::remove_file(cfg.worker_mcp_socket(&slug));
    Ok(())
}

/// Drops read-only mounts that contain the company's directory (company.db, secret.key, other
/// runs' secrets), e.g. a fallback CLI installed under the data dir. Paths are compared resolved.
fn safe_ro_paths(paths: Vec<std::path::PathBuf>, company_dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let real = |p: &std::path::Path| p.canonicalize().unwrap_or_else(|_| p.to_owned());
    let company = real(company_dir);
    paths
        .into_iter()
        .filter(|p| {
            let inside = company.starts_with(real(p));
            if inside {
                tracing::warn!(path = %p.display(), "not mounted into runs: it contains the company's data");
            }
            !inside
        })
        .collect()
}

/// The directory a run must be able to read to start the CLI: for `<prefix>/bin/claude` the whole
/// prefix (npm installs keep the code under `<prefix>/lib`).
fn cli_install_dir(bin: &std::path::Path) -> Option<std::path::PathBuf> {
    let path = if bin.components().count() > 1 {
        bin.to_owned()
    } else {
        std::env::var_os("PATH").and_then(|p| std::env::split_paths(&p).map(|d| d.join(bin)).find(|c| c.exists()))?
    };
    path.parent()?.parent().map(|p| p.to_owned())
}

/// Learns the front's key hash and the CLI this company uses from the front; refreshes every
/// minute. Logs at most every 10 minutes while the front does not answer.
async fn learn_from_front(front: Client, slug: String, state: Arc<api::WorkerState>, cli: Arc<PinnedCli>) {
    let sched = state.sched.clone();
    let mut last_log: Option<tokio::time::Instant> = None;
    loop {
        match front.get(&format!("/internal/companies/{slug}/link")).await {
            Ok(r) if r.status.is_success() => {
                if let Ok(v) = r.json::<serde_json::Value>() {
                    state.set_front_hash(v["front_auth_hash"].as_str().map(str::to_owned));
                    cli.set_active(v["cli_path"].as_str().map(std::path::PathBuf::from));
                    sched.poke();
                    // Keep in step with the front (CLI activations, restarts) without hammering it.
                    tokio::time::sleep(Duration::from_secs(60)).await;
                    continue;
                }
            }
            res => {
                if last_log.is_none_or(|t| t.elapsed() > Duration::from_secs(600)) {
                    let why = match res {
                        Ok(r) => format!("status {}", r.status),
                        Err(e) => format!("{e:#}"),
                    };
                    tracing::warn!(company = %slug, "front not answering the company lookup ({why}); retrying");
                    last_log = Some(tokio::time::Instant::now());
                }
            }
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ro_paths_never_expose_the_company_dir() {
        let d = tempfile::tempdir().unwrap();
        let data = d.path().join("data");
        let company = data.join("companies/lab");
        let (cli, usr) = (data.join("cli"), d.path().join("usr"));
        for p in [&company, &cli, &usr] {
            std::fs::create_dir_all(p).unwrap();
        }
        let kept = safe_ro_paths(
            vec![
                data.clone(),
                company.clone(),
                cli.clone(),
                usr.clone(),
                d.path().to_owned(),
            ],
            &company,
        );
        assert_eq!(kept, [cli, usr]);
    }
}
