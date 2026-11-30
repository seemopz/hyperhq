//! After a run (macOS): shuts down the simulators the run booted and ends the processes it left
//! behind, also those outside its process group and its sandbox (apps it opened).
//!
//! Only with `cleanup = true` in `runner.toml`, which `hyperhq mac setup` writes in the VM. On a
//! developer's Mac it would end their programs: tests use it only with a made-up process list that
//! names nothing but processes they started.
//!
//! What ran before each run is noted on disk. When no run is active, the oldest note covers all
//! of them. A run can kill the runner and every tool used here (SIGKILL leaves the sandbox), so a
//! cleanup that did not finish never counts as done: the notes stay, and the runner takes no work
//! until one succeeds.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use anyhow::Context;
use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid;
use serde::{Deserialize, Serialize};

/// Nothing tells the client when the owner closes the screen, so the marker runs out.
const MARKER_AGE: Duration = Duration::from_secs(8 * 3600);
const TOOL_TIMEOUT: Duration = Duration::from_secs(10);
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(30);
/// A run can kill the tool while it works.
const TRIES: usize = 5;
/// A process can start another one when it is told to end.
const ROUNDS: usize = 5;
/// From SIGTERM in the first round to SIGKILL in the next.
const GRACE: Duration = Duration::from_secs(2);
const KILL_WAIT: Duration = Duration::from_millis(300);

/// One process, as `hyperhq-procs` prints it. Pid and start time together name it, because pids
/// are reused.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
struct Proc {
    pid: i32,
    ppid: i32,
    uid: u32,
    start: String,
    /// The program's real path, from the kernel.
    path: Option<String>,
}

type Ids = HashSet<(i32, String)>;

/// What ran when a run began.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Baseline {
    at: SystemTime,
    procs: Ids,
    /// Booted simulators; `None` when they could not be listed. The processes of a simulator are
    /// ended like any others then.
    booted: Option<HashSet<String>>,
}

/// The UDIDs in `simctl list devices booted -j`.
fn parse_booted(text: &str) -> Option<HashSet<String>> {
    let list: serde_json::Value = serde_json::from_str(text).ok()?;
    let devices = list["devices"]
        .as_object()?
        .values()
        .filter_map(|d| d.as_array())
        .flatten();
    Some(
        devices
            .filter(|d| d["state"] == "Booted")
            .filter_map(|d| d["udid"].as_str())
            // They become arguments: nothing that could be an option.
            .filter(|u| u.len() == 36 && u.chars().all(|c| c.is_ascii_hexdigit() || c == '-') && !u.starts_with('-'))
            .map(str::to_owned)
            .collect(),
    )
}

/// Folders and programs of Apple's that launchd starts for `admin` at any time (recorded on the
/// VM). Ending one by mistake does no harm: launchd starts it again.
const SERVICES: &[&str] = &[
    "/System/Library/",
    "/System/iOSSupport/System/Library/",
    "/System/Cryptexes/",
    "/System/Volumes/Preboot/Cryptexes/",
    "/Library/Apple/System/Library/",
    "/Library/Developer/PrivateFrameworks/",
    "/usr/libexec/",
    "/usr/sbin/cfprefsd",
    "/usr/sbin/distnoted",
    "/usr/sbin/universalaccessd",
    "/usr/sbin/usernoted",
];

// shortcut: a program of Apple's in these folders that runs scripts and is not named here is
// kept; add it when one turns up. With SIP off, a run may also be able to load code into a
// service program (not tried).
fn is_service(p: &Proc) -> bool {
    let Some(path) = &p.path else { return false };
    let file = path.rsplit('/').next().unwrap_or_default();
    // The widgets of Apple's apps; the apps themselves are something a run opened.
    let widget = path.starts_with("/System/Applications/") && path.contains(".appex/Contents/MacOS/");
    p.ppid == 1
        && (widget || SERVICES.iter().any(|s| path.starts_with(s)))
        && !path.starts_with("/System/Library/CoreServices/Applications/")
        && !path.contains("/bin/")
        && !["jsc", "tclsh", "wish"].iter().any(|s| file.starts_with(s))
}

/// The processes of `uid` to end, seen by the runner `me`: those that were not there `before`,
/// but not the runner's own family, the client's sessions or Apple's services.
// shortcut: a process that logs in over SSH (with a key it added) hides below sshd.
fn leftovers(before: &Ids, now: &[Proc], me: i32, uid: u32) -> Vec<Proc> {
    let by_pid: HashMap<i32, &Proc> = now.iter().map(|p| (p.pid, p)).collect();
    let is_old = |p: &Proc| before.contains(&(p.pid, p.start.clone()));
    // A process and its parents, up to but not including launchd. `take`: no endless loop, even
    // if pids were reused while the list was made.
    let line = |pid: i32| {
        std::iter::successors(by_pid.get(&pid).copied(), |p| by_pid.get(&p.ppid).copied())
            .take_while(|p| p.pid > 1)
            .take(now.len())
    };
    let own: HashSet<i32> = line(me).map(|p| p.pid).collect();
    let is_agent = |p: &Proc| {
        let path = p.path.as_deref().unwrap_or_default();
        let sshd = p.uid == 0 && ["/usr/sbin/sshd", "/usr/libexec/sshd-session"].contains(&path);
        let guest_agent = is_old(p)
            && path.ends_with("/tart-guest-agent")
            && ["/opt/homebrew/Cellar/tart-guest-agent/", "/usr/local/hyperhq/"]
                .iter()
                .any(|dir| path.starts_with(dir));
        sshd || guest_agent
    };
    now.iter()
        .filter(|p| p.uid == uid && p.pid > 1 && !is_old(p) && !own.contains(&p.pid))
        .filter(|p| !is_service(p))
        .filter(|p| !line(p.pid).any(|a| a.pid == me || is_agent(a)))
        .cloned()
        .collect()
}

/// A command a person approved, or a process of one: any user's below root's helper, which is the
/// runner's own program (`exe`). A run cannot fake the helper: it would need to be root.
fn helper_command<'a>(now: &'a [Proc], exe: &str) -> Option<&'a Proc> {
    let by_pid: HashMap<i32, &Proc> = now.iter().map(|p| (p.pid, p)).collect();
    now.iter().find(|p| {
        // Its parents; `take`: no endless loop (see `leftovers`).
        std::iter::successors(by_pid.get(&p.ppid), |a| by_pid.get(&a.ppid))
            .take(now.len())
            .any(|a| a.uid == 0 && a.path.as_deref() == Some(exe))
    })
}

/// What the owner's marker and its folder look like.
#[derive(Debug, Clone, Copy)]
struct Marker {
    /// A regular file, not a link, that belongs to root.
    roots_file: bool,
    /// Its folder belongs to root and nobody else can write it. Otherwise another user could put
    /// one of root's files there.
    roots_folder: bool,
    set: SystemTime,
}

impl Marker {
    fn read(path: &Path) -> Option<Marker> {
        use std::os::unix::fs::MetadataExt;
        let file = std::fs::symlink_metadata(path).ok()?;
        let folder = std::fs::symlink_metadata(path.parent()?).ok()?;
        Some(Marker {
            roots_file: file.is_file() && file.uid() == 0,
            roots_folder: folder.is_dir() && folder.uid() == 0 && folder.mode() & 0o022 == 0,
            set: file.modified().ok()?,
        })
    }

    /// Whether the owner used the VM during a run that began at `began`.
    fn protects(&self, began: SystemTime) -> bool {
        self.roots_file && self.roots_folder && self.set + MARKER_AGE > began
    }
}

/// The output of a tool that succeeded.
async fn output(program: &Path, args: &[&str], timeout: Duration) -> anyhow::Result<Vec<u8>> {
    let mut c = tokio::process::Command::new(program);
    c.args(args).stdin(std::process::Stdio::null()).kill_on_drop(true);
    let out = tokio::time::timeout(timeout, c.output())
        .await
        .with_context(|| format!("{} took longer than {timeout:?}", program.display()))?
        .with_context(|| format!("starting {}", program.display()))?;
    anyhow::ensure!(
        out.status.success(),
        "{} failed ({}): {}",
        program.display(),
        out.status,
        String::from_utf8_lossy(&out.stderr).trim()
    );
    Ok(out.stdout)
}

pub(super) struct Cleanup {
    /// The notes, `<home>/hyperhq/baselines`; runs cannot write there.
    notes: PathBuf,
    /// `hyperhq-procs` (`mac/procs`), root-owned next to the runner.
    procs: PathBuf,
    simctl: PathBuf,
    /// The runner's own program by its real path; the root helper is the same one.
    exe: String,
    /// Set by `hyperhq mac open` while the owner uses the VM: nothing is ended then.
    marker: PathBuf,
    launcher: Option<i32>,
}

impl Cleanup {
    pub(super) fn new(data: &Path, exe: &Path, launcher: Option<i32>) -> Cleanup {
        Cleanup {
            notes: data.join("baselines"),
            procs: exe.with_file_name("hyperhq-procs"),
            // CoreSimulator's own: the one in the PATH asks `xcrun` (see `git_path`).
            simctl: "/Library/Developer/PrivateFrameworks/CoreSimulator.framework/Versions/A/Resources/bin/simctl"
                .into(),
            exe: exe
                .canonicalize()
                .unwrap_or_else(|_| exe.to_owned())
                .display()
                .to_string(),
            marker: "/usr/local/hyperhq/in-use".into(),
            launcher,
        }
    }

    /// Every process. Never an incomplete list: it has launchd and the runner itself.
    async fn processes(&self) -> anyhow::Result<Vec<Proc>> {
        let me = std::process::id() as i32;
        let list = async || {
            let list: Vec<Proc> = serde_json::from_slice(&output(&self.procs, &[], TOOL_TIMEOUT).await?)?;
            anyhow::ensure!(
                [1, me].iter().all(|pid| list.iter().any(|p| p.pid == *pid)),
                "the process list is not complete"
            );
            Ok(list)
        };
        let mut result = list().await;
        for _ in 1..TRIES {
            if result.is_ok() {
                break;
            }
            result = list().await;
        }
        result.context("listing the processes")
    }

    /// Every process, unless an approved command runs: only the helper ends those, and the
    /// cleanup must neither kill one halfway nor count as done before its end. The server stops
    /// it once the run's exit was reported, which does not wait for the cleanup.
    async fn idle_processes(&self) -> anyhow::Result<Vec<Proc>> {
        let now = self.processes().await?;
        if let Some(p) = helper_command(&now, &self.exe) {
            anyhow::bail!("an approved command is still running (pid {})", p.pid);
        }
        Ok(now)
    }

    async fn booted(&self) -> Option<HashSet<String>> {
        let out = output(&self.simctl, &["list", "devices", "booted", "-j"], TOOL_TIMEOUT).await;
        parse_booted(&String::from_utf8_lossy(&out.ok()?))
    }

    /// Notes what runs before run `run` starts.
    pub(super) async fn note(&self, run: &str) -> anyhow::Result<()> {
        let booted = self.booted().await;
        let procs = self.processes().await?;
        let base = Baseline {
            at: SystemTime::now(),
            procs: procs.into_iter().map(|p| (p.pid, p.start)).collect(),
            booted,
        };
        super::job::private_dir(&self.notes)?;
        super::job::write_private(&self.notes.join(run), &serde_json::to_vec(&base)?)?;
        Ok(())
    }

    /// Run `run` never started.
    pub(super) fn forget(&self, run: &str) {
        let _ = std::fs::remove_file(self.notes.join(run));
    }

    /// The oldest note: it covers the younger ones. A damaged one is of a run that never started
    /// (the runner ended while writing it).
    fn oldest(&self) -> anyhow::Result<Option<Baseline>> {
        let mut oldest: Option<Baseline> = None;
        let entries = match std::fs::read_dir(&self.notes) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e).context("reading the notes"),
        };
        for entry in entries {
            let path = entry?.path();
            match serde_json::from_slice::<Baseline>(&std::fs::read(&path)?) {
                Ok(base) if oldest.as_ref().is_none_or(|o| base.at < o.at) => oldest = Some(base),
                Ok(_) => {}
                Err(e) => tracing::warn!(note = %path.display(), "a damaged note is skipped: {e}"),
            }
        }
        Ok(oldest)
    }

    fn done(&self) -> anyhow::Result<()> {
        std::fs::remove_dir_all(&self.notes).context("removing the notes")
    }

    fn in_use(&self, base: &Baseline) -> bool {
        Marker::read(&self.marker).is_some_and(|m| m.protects(base.at))
    }

    /// Cleans up after all noted runs. Only call it while no run is active. An error means that
    /// something may still run; the notes stay for the next try.
    pub(super) async fn clean(&self) -> anyhow::Result<()> {
        let Some(base) = self.oldest()? else {
            // Nothing to end, but a command can have started after the notes were deleted.
            return self.idle_processes().await.map(drop);
        };
        let now = self.idle_processes().await?;
        if !now
            .iter()
            .any(|p| p.pid == 1 && base.procs.contains(&(1, p.start.clone())))
        {
            tracing::info!("the machine started again since the run: nothing to clean up");
            return self.done();
        }
        if !self.in_use(&base)
            && let (Some(before), Some(now)) = (&base.booted, self.booted().await)
        {
            for udid in now.difference(before) {
                if self.in_use(&base) {
                    break;
                }
                tracing::info!(%udid, "shutting down a simulator a run booted");
                if let Err(e) = output(&self.simctl, &["shutdown", udid], SHUTDOWN_TIMEOUT).await {
                    // Its processes are ended below.
                    tracing::warn!(%udid, "shutting down the simulator failed: {e:#}");
                }
            }
        }
        let (me, uid) = (std::process::id() as i32, nix::unistd::getuid().as_raw());
        for round in 0..ROUNDS {
            let left = leftovers(&base.procs, &self.idle_processes().await?, me, uid);
            if left.is_empty() {
                return self.done();
            }
            if self.in_use(&base) {
                for p in &left {
                    tracing::info!(pid = p.pid, path = ?p.path, "left running: the owner uses this machine");
                }
                return self.done();
            }
            // After the list was made: a launcher that started later is not in it. With the
            // launcher gone, a new one and its runner would look like leftovers.
            anyhow::ensure!(
                self.launcher.is_none_or(|pid| nix::unistd::getppid().as_raw() == pid),
                "the launcher is gone"
            );
            let (sig, wait) = match round {
                0 => (Signal::SIGTERM, GRACE),
                _ => (Signal::SIGKILL, KILL_WAIT),
            };
            for p in &left {
                tracing::info!(pid = p.pid, path = ?p.path, %sig, "ending a process a run left behind");
                let _ = kill(Pid::from_raw(p.pid), sig);
            }
            tokio::time::sleep(wait).await;
        }
        let left = leftovers(&base.procs, &self.idle_processes().await?, me, uid);
        match left.first() {
            None => self.done(),
            Some(p) => anyhow::bail!(
                "{} processes keep running, the first is {:?} (pid {})",
                left.len(),
                p.path.as_deref().unwrap_or("?"),
                p.pid
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BEFORE: &str = "100.5";
    const DURING: &str = "900.5";
    const RUNNER: i32 = 872;

    /// Processes as (pid, parent, uid, start, real path).
    type Row = (i32, i32, u32, &'static str, &'static str);

    const GUEST_AGENT: &str = "/opt/homebrew/Cellar/tart-guest-agent/0.15.0/bin/tart-guest-agent";
    const HELPER: &str = "/usr/local/hyperhq/bin/hyperhq";
    /// Only in made-up lists; root's processes are never signalled.
    const HELPER_PID: i32 = 2_000_000_000;
    const LAUNCHER: &str = "/Library/HyperHQ/HyperHQ Runner.app/Contents/MacOS/launcher";

    /// Recorded on the VM (macOS 27.2) before a run; the runner is a stand-in there. The start
    /// times are made up.
    const OLD: &[Row] = &[
        (1, 0, 0, BEFORE, "/sbin/launchd"),
        (326, 1, 0, BEFORE, GUEST_AGENT),
        (752, 1, 501, BEFORE, GUEST_AGENT),
        (869, 1, 501, BEFORE, LAUNCHER),
        (RUNNER, 869, 501, BEFORE, "/usr/local/hyperhq-spike/bin/child"),
    ];

    /// Recorded on the VM while a sandboxed run opened apps and left processes running.
    const LEFT: &[Row] = &[
        (
            1437,
            1,
            501,
            DURING,
            "/Users/admin/hyperhq/tasks/t1/Counter.app/Contents/MacOS/Counter",
        ),
        (
            1439,
            1,
            501,
            DURING,
            "/System/Applications/TextEdit.app/Contents/MacOS/TextEdit",
        ),
        (
            1441,
            1,
            501,
            DURING,
            "/System/Applications/Utilities/Terminal.app/Contents/MacOS/Terminal",
        ),
        // `ps` shows this one as /usr/libexec/fakeservice.
        (1442, 1, 501, DURING, "/bin/sleep"),
        (1443, 1, 501, DURING, "/usr/bin/ruby"),
        (1444, 1, 501, DURING, "/usr/bin/perl"),
        (1445, 1, 501, DURING, "/usr/bin/osascript"),
        (
            1446,
            1,
            501,
            DURING,
            "/System/Volumes/Preboot/Cryptexes/OS/System/Library/Frameworks/JavaScriptCore.framework/Versions/A/Helpers/jsc",
        ),
        // Terminal's shell; root's `login` in between is not ours to end.
        (1457, 1455, 501, DURING, "/bin/zsh"),
    ];

    /// Recorded there as well (the widget was there before the run): the guest agent's child
    /// (`tart exec`), root's, and what launchd starts of Apple's at any time.
    const KEPT: &[Row] = &[
        (1455, 1441, 0, DURING, "/usr/bin/login"),
        (1395, 752, 501, DURING, "/bin/sleep"),
        (1392, 1, 501, DURING, "/usr/libexec/backgroundassets.user"),
        (
            1453,
            1,
            501,
            DURING,
            "/System/Library/PrivateFrameworks/CascadeSets.framework/Versions/A/XPCServices/SetStoreUpdateService.xpc/Contents/MacOS/SetStoreUpdateService",
        ),
        (
            1048,
            1,
            501,
            DURING,
            "/Library/Developer/PrivateFrameworks/CoreDevice.framework/Versions/A/XPCServices/CoreDeviceService.xpc/Contents/MacOS/CoreDeviceService",
        ),
        (
            1054,
            1,
            501,
            DURING,
            "/Library/Apple/System/Library/PrivateFrameworks/RemotePairing.framework/Versions/A/XPCServices/remotepairingd.xpc/Contents/MacOS/remotepairingd",
        ),
        (
            1060,
            1,
            501,
            DURING,
            "/System/Applications/Weather.app/Contents/PlugIns/WeatherWidget.appex/Contents/MacOS/WeatherWidget",
        ),
    ];

    fn procs(rows: &[&[Row]]) -> Vec<Proc> {
        rows.concat()
            .iter()
            .map(|r| Proc {
                pid: r.0,
                ppid: r.1,
                uid: r.2,
                start: r.3.into(),
                path: (!r.4.is_empty()).then(|| r.4.into()),
            })
            .collect()
    }

    fn before() -> Ids {
        OLD.iter().map(|r| (r.0, r.3.to_owned())).collect()
    }

    /// The pids that end when only `rows` run, seen by the runner `me`.
    fn ends_for(me: i32, rows: &[&[Row]]) -> Vec<i32> {
        let mut pids: Vec<i32> = leftovers(&before(), &procs(rows), me, 501)
            .iter()
            .map(|p| p.pid)
            .collect();
        pids.sort();
        pids
    }

    /// The pids that end when `extra` runs next to what was there before the run.
    fn ends(extra: &[&[Row]]) -> Vec<i32> {
        ends_for(RUNNER, &[&[OLD], extra].concat())
    }

    #[test]
    fn a_run_s_leftovers_end_and_nothing_else_does() {
        let left: Vec<i32> = LEFT.iter().map(|r| r.0).collect();
        assert_eq!(ends(&[LEFT, KEPT]), left);
        assert!(ends(&[KEPT]).is_empty());
        assert!(ends(&[]).is_empty());
    }

    #[test]
    fn a_service_is_started_by_launchd_and_takes_no_script() {
        let rows: &[Row] = &[
            // A child of something a run left is not launchd's, wherever its program lies.
            (2000, 1442, 501, DURING, "/usr/libexec/x"),
            (
                2001,
                1,
                501,
                DURING,
                "/System/Library/Frameworks/Ruby.framework/Versions/2.6/usr/bin/ruby",
            ),
            (
                2002,
                1,
                501,
                DURING,
                "/System/Library/Frameworks/Tcl.framework/Versions/8.5/tclsh8.5",
            ),
            (
                2003,
                1,
                501,
                DURING,
                "/System/Library/CoreServices/Applications/Feedback Assistant.app/Contents/MacOS/Feedback",
            ),
            (2004, 1, 501, DURING, "/usr/sbin/screencapture"),
            // No path: it just ended, or it is not known to be a service.
            (2005, 1, 501, DURING, ""),
            (
                2006,
                1,
                501,
                DURING,
                "/Users/admin/x/System/Applications/W.appex/Contents/MacOS/W",
            ),
            (2010, 1, 501, DURING, "/usr/sbin/cfprefsd"),
            (
                2011,
                1,
                501,
                DURING,
                "/System/Library/CoreServices/Dock.app/Contents/MacOS/Dock",
            ),
        ];
        assert_eq!(ends(&[rows]), [2000, 2001, 2002, 2003, 2004, 2005, 2006]);
    }

    #[test]
    fn only_the_real_agents_and_the_runner_s_own_family_are_kept() {
        let rows: &[Row] = &[
            // A child of the runner, and an SSH session with its shell.
            (2000, RUNNER, 501, DURING, "/usr/local/hyperhq/bin/hyperhq-procs"),
            (2001, 1, 0, DURING, "/usr/libexec/sshd-session"),
            (2002, 2001, 501, DURING, "/usr/libexec/sshd-session"),
            (2003, 2002, 501, DURING, "/bin/zsh"),
            // Not root's sshd, another program of root's, and a guest agent that came during
            // the run: they protect nothing.
            (2010, 1, 501, DURING, "/usr/sbin/sshd"),
            (2011, 2010, 501, DURING, "/bin/zsh"),
            (2012, 1, 0, DURING, "/usr/bin/login"),
            (2013, 2012, 501, DURING, "/bin/zsh"),
            (2014, 1, 501, DURING, GUEST_AGENT),
            (2015, 2014, 501, DURING, "/bin/zsh"),
        ];
        assert_eq!(ends(&[rows]), [2010, 2011, 2013, 2014, 2015]);
    }

    /// The pid of the approved command found when only `rows` run.
    fn command(rows: &[Row]) -> Option<i32> {
        helper_command(&procs(&[OLD, rows]), HELPER).map(|p| p.pid)
    }

    #[test]
    fn only_roots_helper_counts() {
        let helper = (2000, 1, 0, BEFORE, HELPER);
        // Root's command, the runner's user's, and one below a shell.
        assert_eq!(command(&[helper, (2001, 2000, 0, DURING, "/bin/sh")]), Some(2001));
        assert_eq!(command(&[helper, (2001, 2000, 501, DURING, "/bin/sh")]), Some(2001));
        let deep = [
            (2002, 2001, 501, DURING, "/usr/bin/ruby"),
            helper,
            (2001, 2000, 501, DURING, "/bin/sh"),
        ];
        assert_eq!(command(&deep), Some(2002));
        assert_eq!(command(&[helper]), None, "without a command");
        assert_eq!(command(&[]), None);
        for not_it in [
            (2000, 1, 501, BEFORE, HELPER),
            (2000, 1, 0, BEFORE, "/Users/admin/hyperhq"),
            (2000, 1, 0, BEFORE, ""),
        ] {
            assert_eq!(
                command(&[not_it, (2001, 2000, 501, DURING, "/bin/sh")]),
                None,
                "{not_it:?}"
            );
        }
        // The runner's own children are not below root's helper.
        let runner: Row = (RUNNER, 1, 501, DURING, HELPER);
        assert_eq!(command(&[runner, (2001, RUNNER, 501, DURING, "/bin/sh")]), None);
    }

    #[test]
    fn what_brew_leaves_behind_is_ended() {
        let rows: &[Row] = &[
            (2000, 1, 0, BEFORE, HELPER),
            (2001, 1, 501, DURING, "/opt/homebrew/opt/redis/bin/redis-server"),
            (2002, 1, 0, DURING, "/opt/homebrew/opt/dnsmasq/sbin/dnsmasq"),
        ];
        assert_eq!(command(rows), None);
        assert_eq!(ends(&[rows]), [2001], "root's stays");
    }

    #[test]
    fn an_old_guest_agent_at_another_path_protects_nothing() {
        let mut old = OLD.to_vec();
        old[2].4 = "/Users/admin/tart-guest-agent";
        let child: &[Row] = &[(2000, 752, 501, DURING, "/bin/zsh")];
        assert_eq!(ends_for(RUNNER, &[&old, child]), [2000]);
    }

    #[test]
    fn a_restarted_launcher_and_runner_never_end_themselves() {
        // A run killed both; the new runner cleans up with the old note.
        let rows: &[Row] = &[
            (3000, 1, 501, DURING, LAUNCHER),
            (3001, 3000, 501, DURING, "/usr/local/hyperhq/bin/hyperhq"),
            (3002, 3001, 501, DURING, "/usr/local/hyperhq/bin/hyperhq-procs"),
            (3003, 1, 501, DURING, "/bin/sleep"),
        ];
        assert_eq!(ends_for(3001, &[&OLD[..3], rows]), [3003]);
    }

    #[test]
    fn a_reused_pid_is_new() {
        let reused: &[Row] = &[
            (RUNNER, 1, 501, BEFORE, "/usr/local/hyperhq/bin/hyperhq"),
            (869, 1, 501, DURING, "/bin/sleep"),
        ];
        assert_eq!(ends_for(RUNNER, &[&OLD[..3], reused]), [869]);
    }

    #[test]
    fn only_booted_simulators_with_a_plain_id_are_read() {
        let udid = "D6C006DF-1CEF-4EB4-823D-EE547D0E18E4";
        let json = format!(
            r#"{{"devices":{{"tvOS-27-2":[],"iOS-27-2":[{{"udid":"{udid}","state":"Booted"}},{{"udid":"--all","state":"Booted"}},{{"udid":"E6C006DF-1CEF-4EB4-823D-EE547D0E18E4","state":"Shutdown"}}]}}}}"#
        );
        assert_eq!(parse_booted(&json).unwrap(), HashSet::from([udid.to_owned()]));
        assert!(parse_booted("no json").is_none());
    }

    #[test]
    fn only_a_fresh_marker_of_root_s_protects() {
        let began = SystemTime::now();
        let hour = Duration::from_secs(3600);
        let m = Marker {
            roots_file: true,
            roots_folder: true,
            set: began - hour,
        };
        assert!(m.protects(began));
        assert!(Marker { set: began + hour, ..m }.protects(began), "set during the run");
        assert!(
            !Marker {
                set: began - 9 * hour,
                ..m
            }
            .protects(began),
            "run out"
        );
        assert!(!Marker { roots_file: false, ..m }.protects(began));
        assert!(
            !Marker {
                roots_folder: false,
                ..m
            }
            .protects(began)
        );
    }

    #[test]
    fn a_marker_this_user_made_does_not_count() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("in-use");
        assert!(Marker::read(&path).is_none(), "no marker");
        std::fs::write(&path, "").unwrap();
        if !nix::unistd::geteuid().is_root() {
            let m = Marker::read(&path).unwrap();
            assert!(!m.roots_file && !m.roots_folder);
        }
        // A link to root's file is not root's file; neither is a folder.
        let link = d.path().join("link");
        std::os::unix::fs::symlink("/etc/hosts", &link).unwrap();
        assert!(!Marker::read(&link).unwrap().roots_file);
        assert!(!Marker::read(Path::new("/usr/bin")).unwrap().roots_file);
        let env = Marker::read(Path::new("/usr/bin/env")).unwrap();
        assert!(env.roots_file && env.roots_folder, "{env:?}");
    }

    /// A cleanup whose process list names only launchd, this test and the processes it started
    /// with `start`: nothing else can be signalled. Its `simctl` is a script too.
    struct Scene {
        dir: tempfile::TempDir,
        cleanup: Cleanup,
    }

    impl Scene {
        fn new() -> Scene {
            let dir = tempfile::tempdir().unwrap();
            let d = dir.path();
            let (me, parent, uid) = (std::process::id(), nix::unistd::getppid(), nix::unistd::getuid());
            std::fs::write(d.join("boot"), "1.0").unwrap();
            std::fs::create_dir(d.join("started")).unwrap();
            // Lists the started processes that still run.
            let list = format!(
                r#"#!/bin/sh
cd '{d}'
if [ -e broken ]; then kill -9 $$; fi
echo x >> listed
printf '[{{"pid":1,"ppid":0,"uid":0,"start":"%s"}},' "$(cat boot)"
printf '{{"pid":{me},"ppid":{parent},"uid":{uid},"start":"1.0"}}'
parent=1
if [ -e helper ]; then
  parent={HELPER_PID}
  printf ',{{"pid":{HELPER_PID},"ppid":1,"uid":0,"start":"1.0","path":"{HELPER}"}}'
fi
for f in started/*; do
  pid=${{f#started/}}
  if [ "$pid" != '*' ] && kill -0 "$pid" 2>/dev/null; then
    printf ',{{"pid":%s,"ppid":%s,"uid":{uid},"start":"2.0","path":"/bin/sleep"}}' "$pid" "$parent"
  fi
done
echo ']'
"#,
                d = d.display()
            );
            let simctl = format!(
                r#"#!/bin/sh
cd '{d}'
echo "$*" >> simctl.log
if [ "$1" = list ]; then
  if [ -e booted ]; then state=Booted; else state=Shutdown; fi
  echo "{{\"devices\":{{\"iOS\":[{{\"udid\":\"{UDID}\",\"state\":\"$state\"}}]}}}}"
fi
"#,
                d = d.display()
            );
            for (name, script) in [("procs", list), ("simctl", simctl)] {
                use std::os::unix::fs::PermissionsExt;
                std::fs::write(d.join(name), script).unwrap();
                std::fs::set_permissions(d.join(name), std::fs::Permissions::from_mode(0o755)).unwrap();
            }
            let cleanup = Cleanup {
                notes: d.join("baselines"),
                procs: d.join("procs"),
                simctl: d.join("simctl"),
                exe: HELPER.into(),
                marker: d.join("in-use"),
                launcher: None,
            };
            Scene { dir, cleanup }
        }

        /// Starts `script` as a process with init as its parent, which reaps it.
        fn start(&self, script: &str) -> i32 {
            let started = self.dir.path().join("started");
            let out = std::process::Command::new("/bin/sh")
                .args([
                    "-c",
                    "/bin/sh -c \"$1\" >/dev/null 2>&1 </dev/null & echo $!",
                    "sh",
                    script,
                ])
                .env("STARTED", &started)
                .output()
                .unwrap();
            let pid = String::from_utf8(out.stdout).unwrap().trim().to_owned();
            std::fs::write(started.join(&pid), "").unwrap();
            // A trap has to be set before the signal comes.
            std::thread::sleep(Duration::from_millis(300));
            pid.parse().unwrap()
        }

        fn started(&self) -> Vec<i32> {
            std::fs::read_dir(self.dir.path().join("started"))
                .unwrap()
                .map(|e| e.unwrap().file_name().to_str().unwrap().parse().unwrap())
                .collect()
        }

        fn touch(&self, name: &str) {
            std::fs::write(self.dir.path().join(name), "").unwrap();
        }

        fn simctl_log(&self) -> String {
            std::fs::read_to_string(self.dir.path().join("simctl.log")).unwrap_or_default()
        }

        fn notes(&self) -> usize {
            std::fs::read_dir(&self.cleanup.notes).map_or(0, |d| d.count())
        }
    }

    impl Drop for Scene {
        fn drop(&mut self) {
            for pid in self.started() {
                // Still one of ours, not a reused pid.
                let ps = std::process::Command::new("/bin/ps")
                    .args(["-o", "command=", "-p", &pid.to_string()])
                    .output();
                if ps.is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("sleep 47")) {
                    let _ = kill(Pid::from_raw(pid), Signal::SIGKILL);
                }
            }
        }
    }

    const UDID: &str = "D6C006DF-1CEF-4EB4-823D-EE547D0E18E4";

    fn alive(pid: i32) -> bool {
        kill(Pid::from_raw(pid), None).is_ok()
    }

    #[tokio::test]
    async fn what_a_run_left_ends_and_what_was_there_stays() {
        let s = Scene::new();
        assert!(s.cleanup.clean().await.is_ok(), "nothing noted, nothing to do");
        let old = s.start("exec sleep 47");
        s.cleanup.note("r1").await.unwrap();
        s.touch("booted");
        let gentle = s.start("exec sleep 47");
        let stubborn = s.start("trap '' TERM; exec sleep 47");
        // A later note covers less: the oldest one counts.
        s.cleanup.note("r2").await.unwrap();
        std::fs::write(s.cleanup.notes.join("r3"), "damaged").unwrap();
        s.cleanup.clean().await.unwrap();
        assert!(!alive(gentle) && !alive(stubborn));
        assert!(alive(old), "it was there before the run");
        assert_eq!(s.notes(), 0);
        let log = s.simctl_log();
        assert_eq!(log.matches("shutdown").count(), 1, "{log}");
        assert!(log.contains(&format!("shutdown {UDID}\n")), "{log}");
    }

    #[tokio::test]
    async fn a_process_that_starts_another_when_told_to_end_does_not_escape() {
        let s = Scene::new();
        s.cleanup.note("r1").await.unwrap();
        s.start("trap 'sleep 47 & : > \"$STARTED/$!\"; exit 0' TERM; while :; do sleep 0.1; done # sleep 47");
        s.cleanup.clean().await.unwrap();
        let started = s.started();
        assert_eq!(started.len(), 2, "it did start another one");
        assert!(!started.into_iter().any(alive));
    }

    #[tokio::test]
    async fn a_cleanup_whose_tool_is_killed_is_not_done() {
        let s = Scene::new();
        s.cleanup.note("r1").await.unwrap();
        let left = s.start("exec sleep 47");
        s.touch("broken");
        let e = s.cleanup.clean().await.unwrap_err();
        assert!(format!("{e:#}").contains("listing the processes"), "{e:#}");
        assert!(alive(left));
        assert_eq!(s.notes(), 1, "the note stays for the next try");
        assert!(s.cleanup.note("r2").await.is_err(), "and no run starts without one");
        std::fs::remove_file(s.dir.path().join("broken")).unwrap();
        s.cleanup.clean().await.unwrap();
        assert!(!alive(left));
        assert_eq!(s.notes(), 0);
    }

    #[tokio::test]
    async fn nothing_ends_when_the_launcher_is_gone() {
        let mut s = Scene::new();
        s.cleanup.note("r1").await.unwrap();
        let left = s.start("exec sleep 47");
        // No process has this pid as its parent.
        s.cleanup.launcher = Some(i32::MAX);
        let e = s.cleanup.clean().await.unwrap_err();
        assert!(e.to_string().contains("launcher"), "{e}");
        assert!(alive(left), "the next runner does it");
        assert_eq!(s.notes(), 1);
    }

    #[tokio::test]
    async fn after_a_reboot_nothing_ends() {
        let s = Scene::new();
        s.cleanup.note("r1").await.unwrap();
        s.touch("booted");
        let new = s.start("exec sleep 47");
        std::fs::write(s.dir.path().join("boot"), "5.0").unwrap();
        s.cleanup.clean().await.unwrap();
        assert!(alive(new), "everything is new after a reboot");
        assert!(!s.simctl_log().contains("shutdown"));
        assert_eq!(s.notes(), 0);
    }

    #[tokio::test]
    async fn nothing_ends_while_the_owner_uses_the_machine() {
        let mut s = Scene::new();
        // Tests cannot make root's files: this one is root's, and the note is as old.
        s.cleanup.marker = "/usr/bin/env".into();
        let set = std::fs::metadata("/usr/bin/env").unwrap().modified().unwrap();
        s.cleanup.note("r1").await.unwrap();
        let note = s.cleanup.notes.join("r1");
        let mut base: Baseline = serde_json::from_slice(&std::fs::read(&note).unwrap()).unwrap();
        base.at = set;
        std::fs::write(&note, serde_json::to_vec(&base).unwrap()).unwrap();
        s.touch("booted");
        let window = s.start("exec sleep 47");
        s.cleanup.clean().await.unwrap();
        assert!(alive(window));
        assert!(!s.simctl_log().contains("shutdown"));
        assert_eq!(s.notes(), 0, "what runs now counts as the owner's");
    }

    #[tokio::test]
    async fn an_approved_command_blocks_the_cleanup() {
        let mut s = Scene::new();
        s.cleanup.note("r1").await.unwrap();
        s.touch("booted");
        s.touch("helper");
        let command = s.start("exec sleep 47");
        for marker in ["/nonexistent", "/usr/bin/env"] {
            // Also while the owner's marker is set (root's file; the note is made as old).
            s.cleanup.marker = marker.into();
            if let Ok(set) = std::fs::metadata(marker).and_then(|m| m.modified()) {
                let note = s.cleanup.notes.join("r1");
                let mut base: Baseline = serde_json::from_slice(&std::fs::read(&note).unwrap()).unwrap();
                base.at = set;
                std::fs::write(&note, serde_json::to_vec(&base).unwrap()).unwrap();
            }
            let e = s.cleanup.clean().await.unwrap_err();
            assert!(e.to_string().contains("an approved command is still running"), "{e}");
            assert!(alive(command));
            assert_eq!(s.notes(), 1, "the note stays for the next try");
        }
        assert!(!s.simctl_log().contains("shutdown"), "the command may use it");
        // The helper is gone and what its command left is not.
        s.cleanup.marker = "/nonexistent".into();
        std::fs::remove_file(s.dir.path().join("helper")).unwrap();
        s.cleanup.clean().await.unwrap();
        assert!(!alive(command));
        assert_eq!(s.notes(), 0);
    }

    #[tokio::test]
    async fn an_approved_command_blocks_the_cleanup_without_notes_too() {
        // It started after the cleanup had deleted them.
        let s = Scene::new();
        s.touch("helper");
        let command = s.start("exec sleep 47");
        for _ in 0..2 {
            let e = s.cleanup.clean().await.unwrap_err();
            assert!(e.to_string().contains("an approved command is still running"), "{e}");
        }
        assert!(alive(command));
        std::fs::remove_file(s.dir.path().join("helper")).unwrap();
        s.cleanup.clean().await.unwrap();
        assert!(alive(command), "without a note there is nothing to end");
    }

    /// The real tool, read only: nothing here is signalled.
    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn the_real_tool_is_not_fooled() {
        use std::os::unix::process::CommandExt;
        let s = Scene::new();
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../mac/procs/build.sh");
        let out = std::process::Command::new("/bin/sh")
            .arg(source)
            .arg(s.dir.path())
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        let cleanup = Cleanup::new(s.dir.path(), &s.dir.path().join("hyperhq"), None);
        let mut faked = std::process::Command::new("/bin/sleep")
            .arg0("/usr/libexec/fakeservice")
            .arg("47")
            .spawn()
            .unwrap();
        // A name that would be a row of its own in `ps`. Scripts show their interpreter, so it
        // has to be a program: a copy of the tool's own folder has one.
        let named = s.dir.path().join("\n1 0 0 a b c d e");
        std::fs::copy(s.dir.path().join("hyperhq-procs"), &named).unwrap();
        let first = cleanup.processes().await;
        let second = cleanup.processes().await;
        let pid = faked.id() as i32;
        faked.kill().unwrap();
        faked.wait().unwrap();
        let (first, second) = (first.unwrap(), second.unwrap());
        let of = |list: &[Proc], pid: i32| list.iter().find(|p| p.pid == pid).unwrap().clone();
        let p = of(&first, pid);
        assert_eq!(p.path.as_deref(), Some("/bin/sleep"), "its real path");
        assert_eq!(
            (p.ppid, p.uid),
            (std::process::id() as i32, nix::unistd::getuid().as_raw())
        );
        assert_eq!(p, of(&second, pid), "the same process has the same start time");
        assert_eq!(of(&first, 1).path.as_deref(), Some("/sbin/launchd"), "root's as well");
        let own: Vec<Proc> = serde_json::from_slice(&output(&named, &[], TOOL_TIMEOUT).await.unwrap()).unwrap();
        let name = named.canonicalize().unwrap();
        assert!(own.iter().any(|p| p.path.as_deref() == name.to_str()), "the whole name");
        assert_eq!(own.iter().filter(|p| p.pid == 1).count(), 1);
    }
}
