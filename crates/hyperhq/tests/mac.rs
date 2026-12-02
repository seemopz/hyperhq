//! `hyperhq mac` against fake tools: the built program runs with `PATH` set to a folder of fake
//! scripts and `HOME` to a temporary folder, so it cannot reach the real `tart`, `ssh`, `security`,
//! `sudo` or `launchctl`. Each fake logs its arguments; the fake `ssh` answers the `# hq:` marker
//! at the start of each script.
#![cfg(target_os = "macos")]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};

const TART: &str = r#"
case "$1" in
--version) echo 2.42.0 ;;
list)
    printf '['
    [ -e "$s/vm" ] && printf '{"Source":"local","Name":"hyperhq","State":"%s"}' "$(cat "$s/vm")"
    printf ']\n' ;;
clone) echo stopped > "$s/vm" ;;
pull) [ ! -e "$s/no-pull" ] || exit 1 ;;
ip) echo 192.168.64.9 ;;
exec) touch "$s/key" ;;
stop) echo stopped > "$s/vm" ;;
suspend) echo suspended > "$s/vm" ;;
delete) [ "$2" != hyperhq ] || rm -f "$s/vm" "$s/key" "$s"/step-* ;;
esac
"#;

const SSH: &str = r##"
for a; do remote=$a; done
step() { printf '%s' "$remote" | sed -n "s/.*# hq:$1 \([a-z-]*\).*/\1/p" | head -1; }
case "$remote" in
*"# hq:check "*) [ -e "$s/step-$(step check)" ] ;;
*"# hq:apply stop-services"*) rm -f "$s/step-services" ;;
*"# hq:apply "*) name=$(step apply); cat > "$s/stdin-$name"; touch "$s/step-$name" ;;
*"# hq:marker"*) [ ! -e "$s/no-marker" ] ;;
*"# hq:shutdown"*) echo stopped > "$s/vm" ;;
*"# hq:unsaved"*) [ ! -e "$s/unreachable" ] || exit 255; cat "$s/unsaved" 2>/dev/null; echo hq:listed ;;
*"# hq:status"*) echo "runner: running"; echo "root helper: not loaded" ;;
*"# hq:privacy"*)
    g=true; [ ! -e "$s/no-grants" ] || g=false
    echo "{\"version\":\"1\",\"screen\":$g,\"accessibility\":$g}" ;;
*"# hq:sip"*) echo "System Integrity Protection status: disabled." ;;
*"# hq:token"*) sed -n 2p "$s/stdin-pairing" ;;
*"# hq:runs"*) cat "$s/runs" 2>/dev/null || true ;;
*"# hq:tasks"* | *"# hq:exposed"* | *"# hq:pane"*) true ;;
*"/usr/bin/sudo -n /usr/bin/true"*) [ ! -e "$s/step-password" ] ;;
*"/usr/bin/true"*) [ -e "$s/key" ] ;;
*) echo "fake ssh: unknown command: $remote" >&2; exit 99 ;;
esac
"##;

const OTHERS: [(&str, &str); 11] = [
    ("stat", r#"[ -e "$s/softnet-files" ]"#),
    (
        "security",
        r#"case "$1" in
-i) read -r line; printf '%s\n' "${line##* -w }" > "$s/keychain" ;;
find-generic-password) cat "$s/keychain" 2>/dev/null || exit 44 ;;
delete-generic-password) rm -f "$s/keychain" ;;
esac"#,
    ),
    (
        "launchctl",
        r#"[ "$1" != bootstrap ] || [ ! -e "$s/vm" ] || echo running > "$s/vm""#,
    ),
    ("sudo", ""),
    ("open", ""),
    (
        "ssh-keygen",
        r#"for a; do f=$a; done; : > "$f"; echo "ssh-ed25519 AAAAfake hyperhq-mac" > "$f.pub""#,
    ),
    ("sw_vers", "echo 27.0.1"),
    (
        "sysctl",
        r#"case "$2" in hw.ncpu) echo 10 ;; *) echo 25769803776 ;; esac"#,
    ),
    (
        "df",
        r#"printf 'Filesystem 1024-blocks Used Available\n/dev/x 1 1 %s\n' "$(cat "$s/free_kb" 2>/dev/null || echo 500000000)""#,
    ),
    (
        "defaults",
        r#"case "$1" in read) exit 1 ;; export) echo '<plist/>' ;; esac"#,
    ),
    ("curl", r#"cat "$s/curl" 2>/dev/null || exit 22"#),
];

const TAR: &str = r#"case " $* " in *" -cf "*) echo TAR ;; *) cat > /dev/null ;; esac"#;

fn script(path: &Path, name: &str, body: &str) {
    let text = format!(
        "#!/bin/sh\nPATH=/usr/bin:/bin\ns=\"$HQ_STATE\"\n{{ printf '%s ' {name} \"$@\" | tr '\\n' ' '; echo; }} >> \"$s/log\"\n{body}\n"
    );
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// What HyperHQ was asked, as `request line` + body.
type Requests = Arc<Mutex<Vec<String>>>;

fn front() -> (String, Requests) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let asked: Requests = Arc::default();
    let seen = asked.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let (mut head, mut length) = (String::new(), 0);
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                    break;
                }
                if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = v.trim().parse().unwrap();
                }
                head.push_str(&line);
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let answer = if head.starts_with("POST /api/company/runner/pair ") {
                r#"{"name":"mac","token":"ghq_rk_x_runnertoken","root_token":"ghq_rr_x_roottoken"}"#
            } else {
                r#"{"version":null}"#
            };
            seen.lock()
                .unwrap()
                .push(format!("{head}{}", String::from_utf8_lossy(&body)));
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{answer}",
                answer.len()
            );
        }
    });
    (url, asked)
}

struct Mac {
    dir: tempfile::TempDir,
    server: String,
    asked: Requests,
}

impl Mac {
    fn new() -> Mac {
        let dir = tempfile::tempdir().unwrap();
        let (server, asked) = front();
        let mac = Mac { dir, server, asked };
        for d in ["bin", "state", "files/HyperHQ Runner.app/Contents", "home/.local/bin"] {
            std::fs::create_dir_all(mac.path(d)).unwrap();
        }
        let tart = mac.path("home/Applications/tart.app/Contents/MacOS");
        std::fs::create_dir_all(&tart).unwrap();
        script(&tart.join("tart"), "tart", TART);
        symlink(tart.join("tart"), mac.path("home/.local/bin/tart")).unwrap();
        script(&mac.path("bin/ssh"), "ssh", SSH);
        script(&mac.path("bin/tar"), "tar", TAR);
        for (name, body) in OTHERS {
            script(&mac.path("bin").join(name), name, body);
        }
        for f in [
            "hyperhq",
            "hyperhq-procs",
            "hyperhq-ui",
            "dev.hyperhq.runner.plist",
            "dev.hyperhq.root-helper.plist",
        ] {
            std::fs::write(mac.path("files").join(f), f).unwrap();
        }
        std::fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../mac/launcher/Info.plist"),
            mac.path("files/HyperHQ Runner.app/Contents/Info.plist"),
        )
        .unwrap();
        mac
    }

    fn path(&self, p: &str) -> PathBuf {
        self.dir.path().join(p)
    }

    fn state(&self, name: &str) -> String {
        std::fs::read_to_string(self.path("state").join(name)).unwrap_or_default()
    }

    fn set(&self, name: &str, value: &str) {
        std::fs::write(self.path("state").join(name), value).unwrap();
    }

    fn log(&self) -> Vec<String> {
        self.state("log").lines().map(str::to_owned).collect()
    }

    fn calls(&self, containing: &str) -> usize {
        self.log().iter().filter(|l| l.contains(containing)).count()
    }

    /// The names after `# hq:apply ` in the order they ran.
    fn applied(&self) -> Vec<String> {
        self.log()
            .iter()
            .filter_map(|l| l.split("# hq:apply ").nth(1))
            .map(|rest| rest.split_whitespace().next().unwrap().to_owned())
            .collect()
    }

    fn run(&self, args: &[&str], input: &str) -> (Output, String) {
        std::fs::write(self.path("state/log"), "").unwrap();
        let mut child = Command::new(env!("CARGO_BIN_EXE_hyperhq"))
            .env_clear()
            .env("PATH", self.path("bin"))
            .env("HOME", self.path("home"))
            .env("HQ_STATE", self.path("state"))
            .arg("mac")
            .args(args)
            .arg("--files")
            .arg(self.path("files"))
            .args(["--grant-timeout", "0"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
        let out = child.wait_with_output().unwrap();
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        (out, text)
    }

    fn ok(&self, args: &[&str], input: &str) -> String {
        let (out, text) = self.run(args, input);
        assert!(out.status.success(), "{args:?}: {text}\n{}", self.state("log"));
        text
    }

    fn fails(&self, args: &[&str], input: &str) -> String {
        let (out, text) = self.run(args, input);
        assert!(!out.status.success(), "{args:?} succeeded: {text}");
        text
    }

    fn setup_args(&self) -> [&str; 6] {
        ["setup", "--server", &self.server, "--allow-http", "--image", "xcode"]
    }

    /// A VM that is set up: Softnet declined, then the pairing code.
    fn set_up(&self) -> String {
        self.ok(&self.setup_args(), "n\nPAIRINGCODE\n")
    }
}

const STEPS: [&str; 12] = [
    "password",
    "sshd",
    "reboot",
    "guest-agent",
    "xcode",
    "xcode-sandboxes",
    "locale",
    "updates",
    "stop-services",
    "files",
    "pairing",
    "services",
];

#[test]
fn setup_on_a_fresh_state_runs_the_steps_in_order() {
    let mac = Mac::new();
    let said = mac.set_up();
    assert_eq!(mac.applied(), STEPS, "{said}");
    let log = mac.log();
    let at = |what: &str| {
        log.iter()
            .position(|l| l.contains(what))
            .unwrap_or_else(|| panic!("no {what}: {log:#?}"))
    };
    assert!(at("tart pull") < at("tart clone"));
    assert!(at("tart clone") < at("tart set"));
    assert!(at("tart set") < at("launchctl bootstrap"));
    assert!(at("tart exec") < at("# hq:apply password"));
    assert!(
        at("security -i") < at("# hq:apply password"),
        "the keychain comes first"
    );
    assert!(
        log[at("tart set")].contains("--cpu 5 --memory 12288 --disk-size 140"),
        "{log:#?}"
    );
    assert_eq!(mac.calls("sudo defaults write"), 1);
    assert!(
        said.contains("Without Softnet") && said.contains("System Integrity Protection is off"),
        "{said}"
    );

    let asked = mac.asked.lock().unwrap().clone();
    assert!(asked[0].contains("authorization: Bearer PAIRINGCODE"), "{asked:#?}");
    assert!(asked[0].contains(r#""fresh_vm":true"#), "{asked:#?}");
    let password = mac.state("keychain").trim().to_owned();
    assert_eq!(password.len(), 32);
    assert!(asked[0].contains(&password), "the vault gets the password");
    assert_eq!(mac.state("stdin-password").trim(), password);
    assert_eq!(
        mac.state("stdin-pairing"),
        format!("{password}\nghq_rr_x_roottoken\nghq_rk_x_runnertoken\n")
    );

    let plist = std::fs::read_to_string(mac.path("home/Library/LaunchAgents/dev.hyperhq.vm.hyperhq.plist")).unwrap();
    assert!(plist.contains("--no-graphics") && !plist.contains("softnet"), "{plist}");
}

#[test]
fn no_password_or_token_is_ever_an_argument() {
    let mac = Mac::new();
    mac.set_up();
    let log = mac.state("log");
    let password = mac.state("keychain").trim().to_owned();
    for secret in [&password, "PAIRINGCODE", "runnertoken", "roottoken"] {
        assert!(!log.contains(secret), "{secret} is in {log}");
    }
}

#[test]
fn a_second_setup_skips_what_is_done() {
    let mac = Mac::new();
    mac.set_up();
    let said = mac.ok(&["setup"], "");
    assert_eq!(mac.applied(), Vec::<String>::new(), "{said}");
    for done in [
        "tart pull",
        "tart clone",
        "tart set ",
        "tart exec",
        "security -i",
        "ssh-keygen",
    ] {
        assert_eq!(mac.calls(done), 0, "{done}: {}", mac.state("log"));
    }
    assert_eq!(
        mac.asked
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.starts_with("POST /api/company/runner/pair "))
            .count(),
        1
    );
}

#[test]
fn a_vm_of_someone_else_is_changed_only_after_a_yes() {
    let mac = Mac::new();
    mac.set("vm", "stopped");
    let said = mac.fails(&mac.setup_args(), "no\n");
    assert!(
        said.contains("did not create it") && said.contains("nothing was changed"),
        "{said}"
    );
    assert_eq!(mac.calls("ssh "), 0);
    assert_eq!(mac.calls("sudo "), 0);
}

#[test]
fn too_little_disk_stops_before_the_pull() {
    let mac = Mac::new();
    mac.set("free_kb", "50000000");
    let said = mac.fails(&mac.setup_args(), "n\n");
    assert!(said.contains("not enough disk space"), "{said}");
    assert_eq!(mac.calls("tart pull"), 0);
    assert_eq!(mac.calls("tart clone"), 0);
}

#[test]
fn a_download_that_is_not_the_pinned_one_is_refused() {
    let mac = Mac::new();
    std::fs::remove_file(mac.path("home/.local/bin/tart")).unwrap();
    std::fs::remove_dir_all(mac.path("home/Applications")).unwrap();
    mac.set("curl", "something else");
    let said = mac.fails(&mac.setup_args(), "");
    assert!(said.contains("not the pinned file"), "{said}");
    assert_eq!(mac.calls("tar "), 0);
    assert!(!mac.path("home/.local/bin/tart").exists());
}

#[test]
fn a_missing_grant_is_reported() {
    let mac = Mac::new();
    mac.set("no-grants", "");
    let said = mac.set_up();
    assert!(said.contains("A privacy grant is missing"), "{said}");
    assert_eq!(mac.calls("Privacy_ScreenCapture"), 1);
    assert_eq!(mac.calls("Privacy_Accessibility"), 1);
    assert_eq!(mac.calls("open vnc://admin@192.168.64.9"), 1);
}

#[test]
fn open_marks_the_vm_before_the_screen_opens() {
    let mac = Mac::new();
    mac.set_up();
    mac.ok(&["open"], "");
    let log = mac.log();
    let at = |what: &str| log.iter().position(|l| l.contains(what)).unwrap();
    assert!(at("# hq:marker") < at("open vnc://admin@192.168.64.9"), "{log:#?}");
    assert!(log[at("# hq:marker")].contains("sudo -k -S"), "{log:#?}");

    mac.set("no-marker", "");
    let said = mac.fails(&["open"], "");
    assert!(said.contains("screen stays closed"), "{said}");
    assert_eq!(mac.calls("open vnc:"), 0);
}

#[test]
fn stop_shuts_down_from_inside_and_pause_suspends() {
    let mac = Mac::new();
    mac.set_up();
    mac.ok(&["stop"], "");
    assert_eq!(mac.calls("# hq:shutdown"), 1);
    assert_eq!(mac.calls("tart stop"), 0);
    assert_eq!(mac.calls("launchctl disable"), 1);
    assert_eq!(mac.state("vm").trim(), "stopped");

    mac.ok(&["start"], "");
    assert_eq!(mac.state("vm").trim(), "running");
    mac.ok(&["pause"], "");
    assert_eq!(mac.state("vm").trim(), "suspended");
    assert_eq!(mac.calls("tart suspend hyperhq"), 1);
}

#[test]
fn status_and_password() {
    let mac = Mac::new();
    mac.set_up();
    let said = mac.ok(&["status"], "");
    assert!(
        said.contains("VM hyperhq: running") && said.contains("no Softnet"),
        "{said}"
    );
    assert!(said.contains("root helper: not loaded"), "{said}");
    assert_eq!(mac.ok(&["password"], "").trim(), mac.state("keychain").trim());
}

#[test]
fn reset_asks_before_deleting_unpushed_work() {
    let mac = Mac::new();
    mac.set_up();
    mac.set("unsaved", "t7: commits that are not pushed\n");
    for no in ["", "y\n", "no\n"] {
        let said = mac.fails(&["reset"], no);
        assert!(
            said.contains("t7: commits that are not pushed") && said.contains("nothing was deleted"),
            "{said}"
        );
        assert_eq!(mac.calls("tart delete"), 0);
    }
    let old = mac.state("keychain");
    // The Softnet answer is remembered; the new VM needs a pairing code.
    let said = mac.ok(&["reset"], "yes\nNEWCODE\n");
    assert_eq!(mac.calls("tart delete hyperhq"), 1, "{said}");
    assert_eq!(mac.applied(), STEPS, "{said}");
    assert_ne!(mac.state("keychain"), old, "a new VM gets a new password");
}

#[test]
fn reset_asks_when_the_vm_cannot_be_reached() {
    let mac = Mac::new();
    mac.set_up();
    mac.set("unreachable", "");
    let said = mac.fails(&["reset"], "");
    assert!(said.contains("cannot be asked"), "{said}");
    assert_eq!(mac.calls("tart delete"), 0);
}

#[test]
fn a_new_image_that_cannot_be_pulled_costs_no_vm() {
    let mac = Mac::new();
    mac.set_up();
    mac.set("no-pull", "");
    mac.fails(&["upgrade", "--image", "ghcr.io/cirruslabs/no-such-image:1"], "yes\n");
    assert_eq!(mac.calls("tart pull ghcr.io/cirruslabs/no-such-image:1"), 1);
    assert_eq!(mac.calls("# hq:unsaved"), 0);
    assert_eq!(mac.calls("tart delete"), 0);
}

/// A pull takes hours and the old runner keeps working: what it did meanwhile must be listed.
#[test]
fn unpushed_work_is_listed_only_once_the_image_is_there() {
    let mac = Mac::new();
    mac.set_up();
    mac.fails(&["reset"], "no\n");
    let log = mac.log();
    let at = |what: &str| log.iter().position(|l| l.contains(what)).unwrap();
    assert!(at("tart pull") < at("# hq:unsaved"), "{log:#?}");
}

#[test]
fn a_vm_of_someone_else_is_deleted_only_by_its_name() {
    let mac = Mac::new();
    mac.set("vm", "stopped");
    let said = mac.fails(&["remove"], "yes\n");
    assert!(
        said.contains("did not create") && said.contains("nothing was deleted"),
        "{said}"
    );
    assert_eq!(mac.calls("tart delete"), 0);
    mac.ok(&["remove"], "hyperhq\n");
    assert_eq!(mac.calls("tart delete hyperhq"), 1);
}

#[test]
fn upgrade_waits_for_runs_to_end() {
    let mac = Mac::new();
    mac.set_up();
    mac.set("runs", "r1\n");
    std::fs::remove_file(mac.path("state/step-files")).unwrap();
    let said = mac.fails(&["upgrade"], "");
    assert!(said.contains("a run is active"), "{said}");
    assert_eq!(mac.applied(), Vec::<String>::new());

    mac.set("runs", "");
    mac.ok(&["upgrade"], "");
    assert_eq!(mac.applied(), ["stop-services", "files", "services"]);
}

#[test]
fn remove_all_removes_everything_it_installed() {
    let mac = Mac::new();
    mac.set_up();
    let config = mac.path("home/.config/hyperhq/mac/hyperhq/mac.toml");
    let text = std::fs::read_to_string(&config).unwrap();
    std::fs::write(&config, text.replace("softnet = false", "softnet = true")).unwrap();
    mac.fails(&["remove", "--all"], "");
    assert_eq!(mac.calls("tart delete"), 0);

    mac.ok(&["remove", "--all"], "yes\n");
    assert_eq!(mac.calls("tart delete hyperhq"), 1);
    assert_eq!(
        mac.calls("tart delete ghcr.io/cirruslabs/macos-golden-gate-xcode:27.2"),
        1
    );
    assert_eq!(mac.calls("security delete-generic-password"), 1);
    assert_eq!(
        mac.calls("sudo /bin/rm -f /etc/sudoers.d/hyperhq-softnet /usr/local/libexec/hyperhq/softnet"),
        1
    );
    for gone in [
        "home/.config/hyperhq/mac/hyperhq",
        "home/Library/LaunchAgents/dev.hyperhq.vm.hyperhq.plist",
        "home/.local/bin/tart",
        "home/Applications/tart.app",
    ] {
        assert!(!mac.path(gone).exists(), "{gone} is still there");
    }
}

#[test]
fn remove_all_finds_softnet_without_the_config() {
    let mac = Mac::new();
    mac.set_up();
    let said = mac.ok(&["remove"], "yes\n");
    assert!(said.contains("stays"), "{said}");
    assert_eq!(mac.calls("sudo /bin/rm"), 0);
    mac.set("softnet-files", "");
    mac.ok(&["remove", "--all"], "");
    assert_eq!(
        mac.calls("sudo /bin/rm -f /etc/sudoers.d/hyperhq-softnet /usr/local/libexec/hyperhq/softnet"),
        1
    );
}

#[test]
fn a_tart_app_of_someone_else_is_left_alone() {
    let mac = Mac::new();
    std::fs::remove_file(mac.path("home/.local/bin/tart")).unwrap();
    let said = mac.fails(&mac.setup_args(), "n\n");
    assert!(said.contains("not this client's"), "{said}");
    assert_eq!(mac.calls("curl "), 0);
    assert_eq!(mac.calls("tar "), 0);
    assert!(mac.path("home/Applications/tart.app/Contents/MacOS/tart").exists());
}

#[test]
fn only_a_clear_answer_about_softnet_is_recorded() {
    let mac = Mac::new();
    let config = mac.path("home/.config/hyperhq/mac/hyperhq/mac.toml");
    for unclear in ["", "\n", "maybe\n"] {
        let said = mac.fails(&mac.setup_args(), unclear);
        assert!(said.contains("nothing is recorded"), "{unclear:?}: {said}");
        let text = std::fs::read_to_string(&config).unwrap();
        assert!(!text.contains("softnet"), "{text}");
    }
    mac.ok(&mac.setup_args(), "maybe\nn\nPAIRINGCODE\n");
    assert!(std::fs::read_to_string(&config).unwrap().contains("softnet = false"));
}
