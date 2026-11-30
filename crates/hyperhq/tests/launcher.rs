//! The launcher app of the macOS runner (`mac/launcher`), built with a shell script as its child.
//! Never call `--request` here: it opens a privacy prompt on the machine that runs the tests.
#![cfg(target_os = "macos")]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid;

fn source(file: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../mac/launcher")
        .join(file)
}

/// The app's folder as `build.sh` makes it. `TEST_CHILD` takes the child's path as the first
/// argument and shortens the waits.
static APP: LazyLock<(tempfile::TempDir, PathBuf)> = LazyLock::new(|| {
    let d = tempfile::tempdir().unwrap();
    let out = Command::new("/bin/sh")
        .arg(source("build.sh"))
        .arg(d.path())
        .args(["-D", "TEST_CHILD"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let app = d.path().join("HyperHQ Runner.app");
    (d, app)
});

fn program() -> PathBuf {
    APP.1.join("Contents/MacOS/launcher")
}

/// The launcher with `script` as its child. When the test ends, the launcher and the child whose
/// pid is in `pid` are killed.
struct Launcher {
    process: Child,
    dir: tempfile::TempDir,
}

impl Launcher {
    fn start(script: &str) -> Launcher {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let child = dir.path().join("child.sh");
        let d = dir.path().display();
        std::fs::write(
            &child,
            format!("#!/bin/sh\ncd '{d}'\necho $$ > pid\necho \"start $*\" >> log\n{script}\n"),
        )
        .unwrap();
        std::fs::set_permissions(&child, std::fs::Permissions::from_mode(0o755)).unwrap();
        let process = Command::new(program()).arg(&child).spawn().unwrap();
        Launcher { process, dir }
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("log")).unwrap_or_default()
    }

    fn wait_for_log(&self, what: &str, done: impl Fn(&str) -> bool) -> String {
        let begun = Instant::now();
        loop {
            let log = self.log();
            if done(&log) {
                return log;
            }
            assert!(begun.elapsed() < Duration::from_secs(10), "no {what}: {log}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn child_pid(&self) -> Pid {
        let pid = std::fs::read_to_string(self.dir.path().join("pid")).unwrap();
        Pid::from_raw(pid.trim().parse().unwrap())
    }

    fn terminate(&mut self) -> std::process::ExitStatus {
        kill(Pid::from_raw(self.process.id() as i32), Signal::SIGTERM).unwrap();
        let begun = Instant::now();
        while begun.elapsed() < Duration::from_secs(10) {
            if let Some(status) = self.process.try_wait().unwrap() {
                return status;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("the launcher did not end: {}", self.log());
    }
}

impl Drop for Launcher {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
        // Only if it is still our script: the pid may belong to another process by now.
        let Ok(pid) = std::fs::read_to_string(self.dir.path().join("pid")) else {
            return;
        };
        let ps = Command::new("/bin/ps")
            .args(["-o", "command=", "-p", pid.trim()])
            .output();
        let dir = self.dir.path().display().to_string();
        if ps.is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains(&dir)) {
            let _ = Command::new("/bin/kill").args(["-9", pid.trim()]).status();
        }
    }
}

#[test]
fn the_runner_gets_a_fixed_environment() {
    let dir = tempfile::tempdir().unwrap();
    let child = dir.path().join("child.sh");
    let seen = dir.path().join("seen");
    // Written elsewhere and moved, so that it is never read half written. `exec` keeps the
    // shell's own variables out of the way.
    let script = format!(
        "#!/bin/sh\n/usr/bin/env > '{0}.new' && /bin/mv '{0}.new' '{0}'\nexec /bin/sleep 5\n",
        seen.display()
    );
    std::fs::write(&child, script).unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&child, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let mut launcher = Command::new(program())
        .arg(&child)
        .env("HOME", "/fake/home")
        .env("PATH", "/fake/bin")
        .env("PLANTED", "1")
        .spawn()
        .unwrap();
    let begun = Instant::now();
    while !seen.exists() && begun.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(20));
    }
    kill(Pid::from_raw(launcher.id() as i32), Signal::SIGTERM).unwrap();
    launcher.wait().unwrap();
    let env = std::fs::read_to_string(&seen).unwrap();
    let user = nix::unistd::User::from_uid(nix::unistd::getuid()).unwrap().unwrap();
    for line in [
        format!("HOME={}", user.dir.display()),
        format!("USER={}", user.name),
        "PATH=/usr/bin:/bin:/usr/sbin:/sbin".to_owned(),
    ] {
        assert!(env.lines().any(|l| l == line), "{line} missing in\n{env}");
    }
    assert!(!env.contains("PLANTED") && !env.contains("/fake"), "{env}");
}

#[test]
fn no_foreign_code_gets_into_the_launcher() {
    let dir = tempfile::tempdir().unwrap();
    let (source, library) = (dir.path().join("x.c"), dir.path().join("x.dylib"));
    std::fs::write(
        &source,
        "#include <unistd.h>\n__attribute__((constructor)) static void f(void) { write(2, \"PLANTED\", 7); }\n",
    )
    .unwrap();
    let built = Command::new("/usr/bin/clang")
        .args(["-dynamiclib", "-o"])
        .args([&library, &source])
        .status()
        .unwrap();
    assert!(built.success());
    let with = |program: &Path| {
        let out = Command::new(program)
            .arg("--status")
            .env("DYLD_INSERT_LIBRARIES", &library)
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stderr).contains("PLANTED")
    };
    // The control: a program without any protection takes it.
    let (source, soft) = (dir.path().join("soft.c"), dir.path().join("soft"));
    std::fs::write(&source, "int main(void) { return 0; }\n").unwrap();
    let built = Command::new("/usr/bin/clang")
        .arg("-o")
        .args([&soft, &source])
        .status()
        .unwrap();
    assert!(built.success());
    assert!(with(&soft), "the library itself does not work");
    assert!(!with(&program()));
    // Where SIP is off (the VM), the hardened runtime does not keep it out, but this section does.
    // With SIP on, as on most machines that run this test, both do.
    let sections = Command::new("/usr/bin/otool")
        .arg("-l")
        .arg(program())
        .output()
        .unwrap();
    let sections = String::from_utf8_lossy(&sections.stdout);
    assert!(sections.contains("segname __RESTRICT") && sections.contains("sectname __restrict"));
}

fn run(args: &[&str]) -> Output {
    Command::new(program()).args(args).output().unwrap()
}

#[test]
fn it_starts_the_runner_again_with_its_own_pid() {
    let l = Launcher::start("exit 1");
    let log = l.wait_for_log("second start", |log| log.lines().count() >= 2);
    let expected = format!("start runner --launcher-pid {}", l.process.id());
    assert!(log.lines().all(|line| line == expected), "{log}");
}

#[test]
fn it_passes_sigterm_on_and_waits_for_the_runner() {
    let mut l = Launcher::start(
        "trap 'echo term >> log; sleep 0.3; echo done >> log; exit 0' TERM\necho ready >> log\nwhile :; do sleep 0.05; done",
    );
    l.wait_for_log("ready", |log| log.contains("ready"));
    assert!(l.terminate().success());
    let log = l.log();
    assert!(log.ends_with("ready\nterm\ndone\n"), "{log}");
    assert_eq!(log.matches("start").count(), 1, "not started again: {log}");
}

#[test]
fn it_kills_a_runner_that_does_not_stop() {
    let mut l = Launcher::start("trap '' TERM\necho ready >> log\nwhile :; do sleep 0.05; done");
    l.wait_for_log("ready", |log| log.contains("ready"));
    let child = l.child_pid();
    assert!(l.terminate().success());
    assert!(kill(child, None).is_err(), "the runner is still there");
    assert_eq!(l.log().matches("start").count(), 1, "not started again");
}

#[test]
fn it_reports_its_version_and_both_grants_and_refuses_anything_else() {
    let out = run(&["--status"]);
    assert!(out.status.success());
    let status: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(status["version"], "1", "from Info.plist");
    assert!(
        status["screen"].is_boolean() && status["accessibility"].is_boolean(),
        "{status}"
    );
    for bad in [
        &["--nope"][..],
        &["--request"],
        &["--request", "both"],
        &["--status", "x"],
    ] {
        assert_eq!(run(bad).status.code(), Some(2), "{bad:?}");
    }
}

#[test]
fn the_property_lists_and_the_signature_are_valid() {
    let ok = |program: &str, args: &[&std::ffi::OsStr]| {
        let out = Command::new(program).args(args).output().unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    };
    for plist in [
        "Info.plist",
        "entitlements.plist",
        "dev.hyperhq.runner.plist",
        "../root-helper/dev.hyperhq.root-helper.plist",
    ] {
        ok("/usr/bin/plutil", &["-lint".as_ref(), source(plist).as_os_str()]);
    }
    ok(
        "/usr/bin/codesign",
        &["--verify".as_ref(), "--strict".as_ref(), APP.1.as_os_str()],
    );
}
