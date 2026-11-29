//! After a run (macOS): shuts down the simulators the run booted and ends the processes it left
//! behind, also those outside its process group and its sandbox (apps it opened).
//!
//! Only with `cleanup = true` in `runner.toml`, which `hyperhq mac setup` writes in the VM. On a
//! developer's Mac it would end their programs, so no test turns it on.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};

/// Set by `hyperhq mac open` while the owner uses the VM: nothing is ended then.
const MARKER: &str = "/usr/local/hyperhq/in-use";
/// Nothing tells the client when the owner closes the screen, so the marker runs out.
const MARKER_AGE: Duration = Duration::from_secs(8 * 3600);

/// One process. Pid and start time together name it, because pids are reused.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Proc {
    pid: i32,
    ppid: i32,
    uid: u32,
    start: String,
    /// The kernel's name for it (`ucomm`). Unlike `comm`, a program cannot choose it.
    name: String,
}

/// What ran when the run began.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Baseline {
    at: SystemTime,
    procs: HashSet<(i32, String)>,
    /// Booted simulators; `None` when they could not be listed.
    booted: Option<HashSet<String>>,
}

/// The output of `ps -axo pid=,ppid=,uid=,lstart=,ucomm=`.
fn parse_ps(text: &str) -> Vec<Proc> {
    text.lines()
        .filter_map(|line| {
            let f: Vec<&str> = line.split_whitespace().collect();
            Some(Proc {
                pid: f.first()?.parse().ok()?,
                ppid: f.get(1)?.parse().ok()?,
                uid: f.get(2)?.parse().ok()?,
                start: f.get(3..8)?.join(" "),
                name: f.get(8..)?.join(" "),
            })
        })
        .collect()
}

/// Each process's program, from `lsof -d txt -Fpn`: the first file of a process is its program,
/// the others are libraries. The kernel names it, so the program cannot fake it as it can `comm`.
fn parse_lsof(text: &str) -> HashMap<i32, PathBuf> {
    let mut paths = HashMap::new();
    let mut pid = None;
    for line in text.lines() {
        if let Some(p) = line.strip_prefix('p') {
            pid = p.parse().ok();
        } else if let (Some(path), Some(pid)) = (line.strip_prefix('n'), pid) {
            paths.entry(pid).or_insert_with(|| path.into());
        }
    }
    paths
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
// kept; add it when one turns up.
fn is_service(p: &Proc, path: Option<&PathBuf>) -> bool {
    let Some(path) = path.and_then(|p| p.to_str()) else {
        return false;
    };
    let file = path.rsplit('/').next().unwrap_or_default();
    p.ppid == 1
        && SERVICES.iter().any(|s| path.starts_with(s))
        && !path.starts_with("/System/Library/CoreServices/Applications/")
        && !path.contains("/bin/")
        && !["jsc", "tclsh", "wish"].iter().any(|s| file.starts_with(s))
}

/// The processes of `uid` to end after a run, seen by the runner `me`: the new ones, but not the
/// runner's own family, the client's sessions or Apple's services.
// shortcut: a process that logs in over SSH (with a key it added) hides below sshd.
fn leftovers<'a>(
    before: &HashSet<(i32, String)>,
    now: &'a [Proc],
    paths: &HashMap<i32, PathBuf>,
    me: i32,
    uid: u32,
) -> Vec<&'a Proc> {
    let by_pid: HashMap<i32, &Proc> = now.iter().map(|p| (p.pid, p)).collect();
    let is_old = |p: &Proc| before.contains(&(p.pid, p.start.clone()));
    // Another launchd: the machine started again, and everything is new. No path for the runner
    // itself: lsof failed, and every service would look like a leftover.
    if !by_pid.get(&1).is_some_and(|p| is_old(p)) || !paths.contains_key(&me) {
        return Vec::new();
    }
    // A process and its parents, up to but not including launchd.
    let line = |pid: i32| {
        std::iter::successors(by_pid.get(&pid).copied(), |p| by_pid.get(&p.ppid).copied())
            .take_while(|p| p.pid > 1)
            // Two snapshots can never make a loop, but a reused pid in one could.
            .take(now.len())
    };
    let own: HashSet<i32> = line(me).map(|p| p.pid).collect();
    let is_agent = |p: &Proc| {
        let sshd = p.uid == 0 && ["sshd", "sshd-session"].contains(&p.name.as_str());
        let guest_agent = p.name == "tart-guest-agent"
            && is_old(p)
            && paths.get(&p.pid).is_some_and(|path| {
                path.starts_with("/opt/homebrew/Cellar/tart-guest-agent") || path.starts_with("/usr/local/hyperhq")
            });
        sshd || guest_agent
    };
    now.iter()
        .filter(|p| p.uid == uid && p.pid > 1 && !is_old(p) && !own.contains(&p.pid))
        .filter(|p| !is_service(p, paths.get(&p.pid)))
        .filter(|p| !line(p.pid).any(|a| a.pid == me || is_agent(a)))
        .collect()
}

/// What the marker and its folder look like.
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

/// CoreSimulator's own `simctl`: the one in the PATH asks `xcrun` (see `git_path`).
const SIMCTL: &str = "/Library/Developer/PrivateFrameworks/CoreSimulator.framework/Versions/A/Resources/bin/simctl";
const TOOL_TIMEOUT: Duration = Duration::from_secs(10);
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(30);
/// From SIGTERM to SIGKILL.
const GRACE: Duration = Duration::from_secs(2);

/// The tool's output, whatever its exit code (lsof's is 1 when a process is gone meanwhile).
async fn output(program: &str, args: &[&str], timeout: Duration) -> Option<String> {
    let mut c = tokio::process::Command::new(program);
    c.args(args)
        // `started` in mod.rs reads the same times.
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    let out = tokio::time::timeout(timeout, c.output()).await.ok()?.ok()?;
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

async fn processes() -> Vec<Proc> {
    let args = ["-axo", "pid=,ppid=,uid=,lstart=,ucomm="];
    parse_ps(&output("/bin/ps", &args, TOOL_TIMEOUT).await.unwrap_or_default())
}

async fn booted() -> Option<HashSet<String>> {
    let args = ["list", "devices", "booted", "-j"];
    parse_booted(&output(SIMCTL, &args, TOOL_TIMEOUT).await?)
}

fn file(data: &Path, run: &str) -> PathBuf {
    data.join("baselines").join(run)
}

/// Notes what runs before a run starts, also on disk (where runs cannot write): a run can kill
/// the runner, and then the next one cleans up (`after_restart`).
pub(super) async fn before_run(data: &Path, run: &str) -> anyhow::Result<Baseline> {
    let booted = booted().await;
    let procs: HashSet<_> = processes().await.into_iter().map(|p| (p.pid, p.start)).collect();
    anyhow::ensure!(!procs.is_empty(), "ps listed no processes");
    let base = Baseline {
        at: SystemTime::now(),
        procs,
        booted,
    };
    super::job::private_dir(&data.join("baselines"))?;
    super::job::write_private(&file(data, run), &serde_json::to_vec(&base)?)?;
    Ok(base)
}

/// The run never started.
pub(super) fn forget(data: &Path, run: &str) {
    let _ = std::fs::remove_file(file(data, run));
}

/// Cleans up after a run. `keep` says why nothing may be ended now: then it is only logged.
/// `quick`: the runner is stopping and has no time to shut simulators down.
pub(super) async fn after_run(data: &Path, run: &str, base: &Baseline, keep: Option<&str>, quick: bool) {
    let marker = Marker::read(Path::new(MARKER)).filter(|m| m.protects(base.at));
    let keep = keep.or(marker.map(|_| "the owner uses this machine"));
    clean(run, base, keep, quick).await;
    forget(data, run);
}

/// Cleans up after the runs an earlier runner did not finish. The oldest baseline covers the
/// others.
pub(super) async fn after_restart(data: &Path) {
    let mut found: Vec<(Baseline, String)> = std::fs::read_dir(data.join("baselines"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let base = serde_json::from_slice(&std::fs::read(e.path()).ok()?).ok()?;
            Some((base, e.file_name().to_string_lossy().into_owned()))
        })
        .collect();
    found.sort_by_key(|(base, _)| base.at);
    if let Some((base, run)) = found.first() {
        after_run(data, run, base, None, false).await;
    }
    let _ = std::fs::remove_dir_all(data.join("baselines"));
}

async fn clean(run: &str, base: &Baseline, keep: Option<&str>, quick: bool) {
    // Before anything else: after a reboot (another launchd) the baseline says nothing.
    if !processes()
        .await
        .into_iter()
        .any(|p| p.pid == 1 && base.procs.contains(&(p.pid, p.start)))
    {
        tracing::info!(%run, "the machine started again since the run began: nothing to clean up");
        return;
    }
    if !quick && let (Some(before), Some(now)) = (&base.booted, booted().await) {
        for udid in now.difference(before) {
            match keep {
                Some(why) => tracing::info!(%run, %udid, "left a simulator running: {why}"),
                None => {
                    tracing::info!(%run, %udid, "shutting down a simulator the run booted");
                    output(SIMCTL, &["shutdown", udid], SHUTDOWN_TIMEOUT).await;
                }
            }
        }
    }
    let now = processes().await;
    let uid = nix::unistd::getuid().as_raw();
    let args = ["-nP", "-a", "-d", "txt", "-u", &uid.to_string(), "-Fpn"];
    let paths = parse_lsof(&output("/usr/sbin/lsof", &args, TOOL_TIMEOUT).await.unwrap_or_default());
    let left = leftovers(&base.procs, &now, &paths, std::process::id() as i32, uid);
    for p in &left {
        let path = paths.get(&p.pid);
        match keep {
            Some(why) => tracing::info!(%run, pid = p.pid, name = %p.name, ?path, "left a process running: {why}"),
            None => tracing::info!(%run, pid = p.pid, name = %p.name, ?path, "ending a process the run left behind"),
        }
    }
    if keep.is_none() {
        end(&left).await;
    }
}

/// SIGTERM, then SIGKILL. Only to processes that are still the same.
async fn end(procs: &[&Proc]) {
    use nix::sys::signal::{Signal, kill};
    for (sig, wait) in [(Signal::SIGTERM, GRACE), (Signal::SIGKILL, Duration::ZERO)] {
        let same: HashSet<(i32, String)> = processes().await.into_iter().map(|p| (p.pid, p.start)).collect();
        let alive: Vec<_> = procs
            .iter()
            .filter(|p| same.contains(&(p.pid, p.start.clone())))
            .collect();
        if alive.is_empty() {
            return;
        }
        for p in alive {
            let _ = kill(nix::unistd::Pid::from_raw(p.pid), sig);
        }
        tokio::time::sleep(wait).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOOT: &str = "Sun Nov 29 14:20:20 2026";
    const BEFORE: &str = "Sun Nov 29 14:21:26 2026";
    const DURING: &str = "Sun Nov 29 14:27:50 2026";
    const RUNNER: i32 = 872;

    /// Processes as (pid, parent, uid, start, ucomm, real path).
    type Row = (i32, i32, u32, &'static str, &'static str, &'static str);

    /// Recorded on the VM (macOS 27.2) before a run; the runner is a stand-in there.
    const OLD: &[Row] = &[
        (1, 0, 0, BOOT, "launchd", ""),
        (326, 1, 0, BOOT, "tart-guest-agent", ""),
        (
            752,
            1,
            501,
            BEFORE,
            "tart-guest-agent",
            "/opt/homebrew/Cellar/tart-guest-agent/0.15.0/bin/tart-guest-agent",
        ),
        (
            869,
            1,
            501,
            BEFORE,
            "launcher",
            "/Library/HyperHQ/HyperHQ Runner.app/Contents/MacOS/launcher",
        ),
        (RUNNER, 869, 501, BEFORE, "child", "/usr/local/hyperhq-spike/bin/child"),
    ];

    /// Recorded on the VM while a sandboxed run opened apps and left processes running.
    const LEFT: &[Row] = &[
        (
            1437,
            1,
            501,
            DURING,
            "Counter",
            "/Users/admin/hyperhq/tasks/t1/Counter.app/Contents/MacOS/Counter",
        ),
        (
            1439,
            1,
            501,
            DURING,
            "TextEdit",
            "/System/Applications/TextEdit.app/Contents/MacOS/TextEdit",
        ),
        (
            1441,
            1,
            501,
            DURING,
            "Terminal",
            "/System/Applications/Utilities/Terminal.app/Contents/MacOS/Terminal",
        ),
        // `ps -o comm` shows this one as /usr/libexec/fakeservice.
        (1442, 1, 501, DURING, "sleep", "/bin/sleep"),
        (1443, 1, 501, DURING, "ruby", "/usr/bin/ruby"),
        (1444, 1, 501, DURING, "perl", "/usr/bin/perl"),
        (1445, 1, 501, DURING, "osascript", "/usr/bin/osascript"),
        (
            1446,
            1,
            501,
            DURING,
            "jsc",
            "/System/Volumes/Preboot/Cryptexes/OS/System/Library/Frameworks/JavaScriptCore.framework/Versions/A/Helpers/jsc",
        ),
        // Terminal's shell; root's `login` in between is not ours to end.
        (1457, 1455, 501, DURING, "zsh", "/bin/zsh"),
    ];

    /// Recorded there as well, new and to be kept: root's, the guest agent's child (`tart exec`)
    /// and Apple's own services, which launchd starts all the time.
    const KEPT: &[Row] = &[
        (1455, 1441, 0, DURING, "login", ""),
        (1395, 752, 501, DURING, "sleep", "/bin/sleep"),
        (
            1392,
            1,
            501,
            DURING,
            "backgroundassets",
            "/usr/libexec/backgroundassets.user",
        ),
        (
            1453,
            1,
            501,
            DURING,
            "SetStoreUpdateSe",
            "/System/Library/PrivateFrameworks/CascadeSets.framework/Versions/A/XPCServices/SetStoreUpdateService.xpc/Contents/MacOS/SetStoreUpdateService",
        ),
        (
            1048,
            1,
            501,
            DURING,
            "CoreDeviceServic",
            "/Library/Developer/PrivateFrameworks/CoreDevice.framework/Versions/A/XPCServices/CoreDeviceService.xpc/Contents/MacOS/CoreDeviceService",
        ),
        (
            1054,
            1,
            501,
            DURING,
            "remotepairingd",
            "/Library/Apple/System/Library/PrivateFrameworks/RemotePairing.framework/Versions/A/XPCServices/remotepairingd.xpc/Contents/MacOS/remotepairingd",
        ),
    ];

    fn scene(rows: &[&[Row]]) -> (Vec<Proc>, HashMap<i32, PathBuf>) {
        let rows: Vec<Row> = rows.concat();
        let procs = rows
            .iter()
            .map(|r| Proc {
                pid: r.0,
                ppid: r.1,
                uid: r.2,
                start: r.3.into(),
                name: r.4.into(),
            })
            .collect();
        let paths = rows
            .iter()
            .filter(|r| !r.5.is_empty())
            .map(|r| (r.0, r.5.into()))
            .collect();
        (procs, paths)
    }

    fn before() -> HashSet<(i32, String)> {
        OLD.iter().map(|r| (r.0, r.3.to_owned())).collect()
    }

    /// The pids to end when `extra` runs next to what was there before the run.
    fn ends(extra: &[&[Row]]) -> Vec<i32> {
        let (now, paths) = scene(&[&[OLD], extra].concat());
        let mut pids: Vec<i32> = leftovers(&before(), &now, &paths, RUNNER, 501)
            .iter()
            .map(|p| p.pid)
            .collect();
        pids.sort();
        pids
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
        let services = "/System/Library/CoreServices";
        let rows: &[Row] = &[
            // A child of something a run left is not launchd's, wherever its program lies.
            (2000, 1442, 501, DURING, "x", "/usr/libexec/x"),
            (
                2001,
                1,
                501,
                DURING,
                "ruby",
                "/System/Library/Frameworks/Ruby.framework/Versions/2.6/usr/bin/ruby",
            ),
            (
                2002,
                1,
                501,
                DURING,
                "tclsh8.5",
                "/System/Library/Frameworks/Tcl.framework/Versions/8.5/tclsh8.5",
            ),
            (
                2003,
                1,
                501,
                DURING,
                "Feedback",
                "/System/Library/CoreServices/Applications/Feedback Assistant.app/Contents/MacOS/Feedback",
            ),
            (2004, 1, 501, DURING, "screencapture", "/usr/sbin/screencapture"),
            // No path: gone already, or lsof could not say. Not known to be a service.
            (2005, 1, 501, DURING, "unknown", ""),
            (2006, 1, 501, DURING, "cfprefsd", "/usr/sbin/cfprefsd"),
            (
                2007,
                1,
                501,
                DURING,
                "Dock",
                "/System/Library/CoreServices/Dock.app/Contents/MacOS/Dock",
            ),
        ];
        assert!(rows[7].5.starts_with(services));
        assert_eq!(ends(&[rows]), [2000, 2001, 2002, 2003, 2004, 2005]);
    }

    #[test]
    fn only_the_real_agents_and_the_runner_s_own_family_are_kept() {
        let rows: &[Row] = &[
            // A child of the runner (`ps`), and an SSH session with its shell.
            (2000, RUNNER, 501, DURING, "ps", "/bin/ps"),
            (2001, 1, 0, DURING, "sshd", ""),
            (2002, 2001, 501, DURING, "sshd-session", "/usr/libexec/sshd-session"),
            (2003, 2002, 501, DURING, "zsh", "/bin/zsh"),
            // Not root's sshd, and a guest agent that came during the run: both are fakes.
            (2010, 1, 501, DURING, "sshd", "/Users/admin/hyperhq/tasks/t1/sshd"),
            (2011, 2010, 501, DURING, "zsh", "/bin/zsh"),
            (
                2012,
                1,
                501,
                DURING,
                "tart-guest-agent",
                "/opt/homebrew/Cellar/tart-guest-agent/0.15.0/bin/tart-guest-agent",
            ),
            (2013, 2012, 501, DURING, "zsh", "/bin/zsh"),
        ];
        assert_eq!(ends(&[rows]), [2010, 2011, 2012, 2013]);
    }

    #[test]
    fn an_old_guest_agent_at_another_path_protects_nothing() {
        let mut old = OLD.to_vec();
        old[2].5 = "/Users/admin/tart-guest-agent";
        let child: &[Row] = &[(2000, 752, 501, DURING, "zsh", "/bin/zsh")];
        let (now, paths) = scene(&[&old, child]);
        let ended = leftovers(&before(), &now, &paths, RUNNER, 501);
        assert_eq!(ended.iter().map(|p| p.pid).collect::<Vec<_>>(), [2000]);
    }

    #[test]
    fn a_restarted_launcher_and_runner_never_end_themselves() {
        // A run killed both; the new runner cleans up with the old baseline.
        let rows: &[Row] = &[
            (
                3000,
                1,
                501,
                DURING,
                "launcher",
                "/Library/HyperHQ/HyperHQ Runner.app/Contents/MacOS/launcher",
            ),
            (3001, 3000, 501, DURING, "hyperhq", "/usr/local/hyperhq/bin/hyperhq"),
            (3002, 3001, 501, DURING, "ps", "/bin/ps"),
            (3003, 1, 501, DURING, "sleep", "/bin/sleep"),
        ];
        let (now, paths) = scene(&[&OLD[..3], rows]);
        let ended = leftovers(&before(), &now, &paths, 3001, 501);
        assert_eq!(ended.iter().map(|p| p.pid).collect::<Vec<_>>(), [3003]);
    }

    #[test]
    fn a_reused_pid_is_new_and_after_a_reboot_nothing_ends() {
        let reused: &[Row] = &[(869, 1, 501, DURING, "sleep", "/bin/sleep")];
        let (now, paths) = scene(&[&OLD[..3], &[(RUNNER, 1, 501, BEFORE, "child", "/x")], reused]);
        let ended = leftovers(&before(), &now, &paths, RUNNER, 501);
        assert_eq!(ended.iter().map(|p| p.pid).collect::<Vec<_>>(), [869]);

        let (mut now, paths) = scene(&[OLD, LEFT]);
        now[0].start = DURING.into();
        assert!(
            leftovers(&before(), &now, &paths, RUNNER, 501).is_empty(),
            "launchd is new: the machine started again, and everything would look new"
        );
    }

    #[test]
    fn without_real_paths_nothing_ends() {
        let (now, _) = scene(&[OLD, LEFT, KEPT]);
        assert!(
            leftovers(&before(), &now, &HashMap::new(), RUNNER, 501).is_empty(),
            "lsof failed: every service would look like a leftover"
        );
    }

    #[test]
    fn the_output_of_the_tools_is_read() {
        let ps = "    1     0     0 Sun Nov 29 14:20:20 2026     launchd         \n 1442     1   501 Sun Nov  1 14:27:50 2026     My App          \ngarbage\n";
        let procs = parse_ps(ps);
        assert_eq!(procs.len(), 2, "{procs:?}");
        assert_eq!((procs[0].pid, procs[0].ppid, procs[0].uid), (1, 0, 0));
        assert_eq!((procs[0].start.as_str(), procs[0].name.as_str()), (BOOT, "launchd"));
        assert_eq!(
            (procs[1].start.as_str(), procs[1].name.as_str()),
            ("Sun Nov 1 14:27:50 2026", "My App")
        );

        let lsof = "p1442\nftxt\nn/bin/sleep\nftxt\nn/usr/lib/dyld\np1443\nftxt\nn/usr/bin/ruby\n";
        let paths = parse_lsof(lsof);
        assert_eq!(paths.len(), 2);
        assert_eq!(paths[&1442], Path::new("/bin/sleep"), "the program, not a library");
        assert_eq!(paths[&1443], Path::new("/usr/bin/ruby"));

        let udid = "D6C006DF-1CEF-4EB4-823D-EE547D0E18E4";
        let json = format!(
            r#"{{"devices":{{"tvOS-27-2":[],"iOS-27-2":[{{"udid":"{udid}","state":"Booted"}},{{"udid":"--all","state":"Booted"}},{{"udid":"E6C006DF-1CEF-4EB4-823D-EE547D0E18E4","state":"Shutdown"}}]}}}}"#
        );
        assert_eq!(
            parse_booted(&json).unwrap(),
            HashSet::from([udid.to_owned()]),
            "only booted ones, and nothing that could be an option"
        );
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

    #[tokio::test]
    async fn only_the_same_process_ends() {
        use std::os::unix::process::ExitStatusExt;
        let spawn = |script: &str| {
            std::process::Command::new("/bin/sh")
                .args(["-c", script])
                .spawn()
                .unwrap()
        };
        let (mut gentle, mut stubborn, mut other) = (
            spawn("exec sleep 30"),
            spawn("trap '' TERM; exec sleep 30"),
            spawn("exec sleep 30"),
        );
        // The trap has to be set before the signal.
        tokio::time::sleep(Duration::from_millis(500)).await;
        let now = processes().await;
        let of = |c: &std::process::Child| now.iter().find(|p| p.pid == c.id() as i32).unwrap().clone();
        let (a, b, mut c) = (of(&gentle), of(&stubborn), of(&other));
        assert_eq!(a.uid, nix::unistd::getuid().as_raw());
        c.start = "Mon Jan 1 00:00:00 2001".into();
        end(&[&a, &b, &c]).await;
        assert_eq!(gentle.wait().unwrap().signal(), Some(15));
        assert_eq!(stubborn.wait().unwrap().signal(), Some(9));
        let goes_on = other.try_wait().unwrap().is_none();
        other.kill().unwrap();
        other.wait().unwrap();
        assert!(goes_on, "its pid went to another process since");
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
        let hosts = Marker::read(Path::new("/usr/bin/env")).unwrap();
        assert!(hosts.roots_file && hosts.roots_folder, "{hosts:?}");
    }
}
