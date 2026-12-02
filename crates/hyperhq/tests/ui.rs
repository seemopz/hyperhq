//! `hyperhq ui` and its Swift helper `hyperhq-ui` (`mac/ui`).
//! No test here may read or drive an app: a developer's terminal may hold the Accessibility grant.

use std::process::Command;

#[test]
fn ui_runs_the_helper_next_to_the_binary_and_passes_everything_on() {
    use std::os::unix::fs::PermissionsExt;
    // Under the target folder: a hard link, so that no test thread holds a binary open for writing.
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let exe = dir.path().join("hyperhq");
    std::fs::hard_link(env!("CARGO_BIN_EXE_hyperhq"), &exe).unwrap();

    let out = Command::new(&exe).args(["ui", "apps"]).output().unwrap();
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("hyperhq-ui"), "{err}");

    let helper = dir.path().join("hyperhq-ui");
    std::fs::write(&helper, "#!/bin/sh\nfor a in \"$@\"; do echo \"[$a]\"; done\nexit 7\n").unwrap();
    std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755)).unwrap();
    // Flags of hyperhq itself, after `ui`, belong to the helper: they may be text to type.
    let args = ["type", "App", "--config", "--help", "-V", "--", "a b"];
    let out = Command::new(&exe).arg("ui").args(args).output().unwrap();
    assert_eq!(out.status.code(), Some(7), "{out:?}");
    let want: String = args.iter().map(|a| format!("[{a}]\n")).collect();
    assert_eq!(String::from_utf8_lossy(&out.stdout), want);
    let out = Command::new(&exe).args(["ui", "--help"]).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout), "[--help]\n");
}

#[cfg(target_os = "macos")]
mod helper {
    use std::path::{Path, PathBuf};
    use std::process::{Command, Output};

    fn source(file: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../mac/ui").join(file)
    }

    fn text(out: &Output) -> String {
        format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    }

    #[test]
    fn refs_tree_and_keys() {
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("tests");
        let out = Command::new("/usr/bin/swiftc")
            .args(["-target", "arm64-apple-macos15.0", "-o"])
            .arg(&program)
            .args([source("core.swift"), source("tests/main.swift")])
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", text(&out));
        let out = Command::new(program).output().unwrap();
        assert!(out.status.success(), "{}", text(&out));
    }

    #[test]
    fn wrong_usage_and_unknown_apps_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let out = Command::new("/bin/sh")
            .arg(source("build.sh"))
            .arg(dir.path())
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", text(&out));
        let run = |args: &[&str]| Command::new(dir.path().join("hyperhq-ui")).args(args).output().unwrap();
        let no_app = "hyperhq-test-no-such-app";
        for args in [
            &[][..],
            &["frobnicate"],
            &["apps", "x"],
            &["tree"],
            &["tree", no_app, "--depth", "x"],
            &["tree", no_app, "--depth", "0"],
            &["tree", no_app, "--find"],
            &["tree", no_app, "--nope"],
            &["click", no_app],
            &["click", no_app, "not-a-ref"],
            &["set", no_app, "0#0000"],
            &["type", no_app],
            &["type", no_app, "a", "b"],
            &["key", no_app, "hyper+s"],
        ] {
            let out = run(args);
            assert_eq!(out.status.code(), Some(2), "{args:?}: {}", text(&out));
            assert!(text(&out).contains("usage:"), "{args:?}: {}", text(&out));
        }
        for args in [
            &["tree", no_app][..],
            &["click", no_app, "0#0000"],
            &["set", no_app, "0#0000", "x"],
            &["type", no_app, "x"],
            &["key", no_app, "return"],
        ] {
            let out = run(args);
            assert_eq!(out.status.code(), Some(1), "{args:?}: {}", text(&out));
            assert!(text(&out).contains("no running app"), "{args:?}: {}", text(&out));
        }
    }
}
