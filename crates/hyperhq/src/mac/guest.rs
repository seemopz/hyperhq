//! What setup does inside the VM: steps that first look (`check`, as `admin`) and then change
//! (`apply`, as root) only what is not done. Each script starts with `# hq:check <step>` or
//! `# hq:apply <step>`, which the tests' fake `ssh` answers to.

use anyhow::Context;
use sha2::{Digest, Sha256};

use super::host::Vm;
use super::render::quote;

const HQ: &str = "/usr/local/hyperhq";
pub const LAUNCHER: &str = "/Library/HyperHQ/HyperHQ Runner.app";
/// What goes into the VM, from the folder of the running program (the macOS release).
pub const PAYLOAD: [&str; 6] = [
    "hyperhq",
    "hyperhq-procs",
    "hyperhq-ui",
    "HyperHQ Runner.app",
    "dev.hyperhq.runner.plist",
    "dev.hyperhq.root-helper.plist",
];

pub struct Step {
    what: &'static str,
    check: String,
    apply: String,
    stdin: Vec<u8>,
}

impl Step {
    fn new(name: &'static str, what: &'static str, check: impl AsRef<str>, apply: impl AsRef<str>) -> Step {
        Step {
            what,
            check: format!("# hq:check {name}\n{}", check.as_ref()),
            apply: format!("# hq:apply {name}\nset -e\n{}", apply.as_ref()),
            stdin: Vec::new(),
        }
    }

    fn with_stdin(mut self, stdin: Vec<u8>) -> Step {
        self.stdin = stdin;
        self
    }

    pub fn done(&self, vm: &Vm) -> bool {
        vm.test(&self.check)
    }

    /// Applies the step unless it is done, and checks that it is then.
    pub fn run(&self, vm: &Vm) -> anyhow::Result<()> {
        if self.done(vm) {
            println!("✓ {} (done before)", self.what);
            return Ok(());
        }
        println!("→ {}", self.what);
        self.apply_to(vm)?;
        anyhow::ensure!(self.done(vm), "{}: it did not take effect", self.what);
        Ok(())
    }

    pub fn apply_to(&self, vm: &Vm) -> anyhow::Result<()> {
        vm.root(&self.apply, &self.stdin).context(self.what)?;
        Ok(())
    }
}

/// Needs the image's passwordless sudo, which it removes: the new password is stored on the Mac
/// before this runs, so an interrupted setup never loses it.
pub fn password(password: &str) -> Step {
    Step::new(
        "password",
        "give admin a random password and end passwordless sudo",
        "test ! -e /etc/sudoers.d/admin-nopasswd",
        r#"IFS= read -r p
/usr/bin/dscl . -passwd /Users/admin "$p"
/usr/sbin/sysadminctl -autologin set -userName admin -password "$p"
k=/Users/admin/Library/Keychains/login.keychain-db
/usr/bin/sudo -H -u admin /usr/bin/security set-keychain-password -o admin -p "$p" "$k" ||
    /usr/bin/sudo -H -u admin /usr/bin/security unlock-keychain -p "$p" "$k"
/bin/rm /etc/sudoers.d/admin-nopasswd"#,
    )
    .with_stdin(format!("{password}\n").into_bytes())
}

/// Key logins only, with a key file only root writes. The client sends `admin`'s password through
/// SSH, so what runs before its command must not be `admin`'s to change either: no `~/.ssh/rc`,
/// and zsh (which reads startup files for every command) is pointed away from the home folder.
pub fn sshd(public_key: &str) -> Step {
    let key = quote(public_key);
    let config = "/etc/ssh/sshd_config.d/000-hyperhq.conf";
    Step::new(
        "sshd",
        "allow SSH with the client's key only",
        format!(
            r#"/usr/bin/grep -qxF {key} /etc/ssh/hyperhq_authorized_keys &&
/usr/bin/grep -qxF 'SetEnv ZDOTDIR=/var/empty' {config}"#
        ),
        format!(
            r#"umask 022
printf '%s\n' {key} > /etc/ssh/hyperhq_authorized_keys
printf '%s\n' 'PasswordAuthentication no' 'KbdInteractiveAuthentication no' 'PermitUserRC no' \
    'AuthorizedKeysFile /etc/ssh/hyperhq_authorized_keys' 'SetEnv ZDOTDIR=/var/empty' > {config}"#
        ),
    )
}

/// The new password must hold over a reboot (auto-login). The check is true only after one.
pub fn reboot() -> Step {
    let marker = format!("{HQ}/booted");
    Step::new(
        "reboot",
        "restart the VM and see that admin is logged in again",
        format!(
            r#"before=$(/bin/cat {marker} 2>/dev/null) && [ -n "$before" ] &&
[ "$before" != "$(/usr/sbin/sysctl -n kern.boottime)" ] &&
[ "$(/usr/bin/stat -f %Su /dev/console)" = admin ]"#
        ),
        format!(
            r#"/bin/mkdir -p {HQ}
/usr/sbin/chown root:wheel {HQ}
/bin/chmod 755 {HQ}
/usr/sbin/sysctl -n kern.boottime > {marker}
/sbin/shutdown -r now"#
        ),
    )
}

/// The image's guest daemon runs as root from Homebrew, whose files `admin` owns.
pub fn guest_agent() -> Step {
    let plist = "/Library/LaunchDaemons/org.cirruslabs.tart-guest-daemon.plist";
    let copy = format!("{HQ}/guest/tart-guest-agent");
    Step::new(
        "guest-agent",
        "run the guest daemon from a copy only root can change",
        format!(r#"[ ! -e {plist} ] || [ "$(/usr/bin/plutil -extract ProgramArguments.0 raw {plist})" = {copy} ]"#),
        format!(
            r#"exe=$(/usr/bin/plutil -extract ProgramArguments.0 raw {plist})
/bin/mkdir -p {HQ}/guest
/usr/sbin/chown root:wheel {HQ} {HQ}/guest
/bin/chmod 755 {HQ} {HQ}/guest
/usr/bin/install -S -o root -g wheel -m 755 "$exe" {copy}
/usr/bin/plutil -replace ProgramArguments.0 -string {copy} {plist}
/bin/launchctl bootout system {plist} 2>/dev/null || true
/bin/launchctl bootstrap system {plist}"#
        ),
    )
}

/// Prints each LaunchDaemon whose program, or a folder above it, someone else than root can change.
pub const ROOT_RUNS_CHANGEABLE: &str = r#"# hq:exposed
for p in /Library/LaunchDaemons/*.plist; do
    exe=$(/usr/bin/plutil -extract ProgramArguments.0 raw "$p" 2>/dev/null) ||
        exe=$(/usr/bin/plutil -extract Program raw "$p" 2>/dev/null) || continue
    f=$(/bin/realpath "$exe" 2>/dev/null) || continue
    while [ "$f" != / ]; do
        if [ -n "$(/usr/bin/find "$f" -maxdepth 0 \( ! -user root -o -perm -002 -o \( -perm -020 \( -group admin -o -group staff \) \) \) 2>/dev/null)" ]; then
            echo "$p runs $exe as root, and someone else can change $f"
            break
        fi
        f=$(/usr/bin/dirname "$f")
    done
done"#;

/// Apart from [`xcode_sandboxes`]: whatever `admin` changes must not make root run Xcode again.
pub fn xcode() -> Step {
    Step::new(
        "xcode",
        "finish Xcode's first launch",
        "/usr/bin/xcodebuild -checkFirstLaunchStatus",
        "/usr/bin/xcodebuild -license accept\n/usr/bin/xcodebuild -runFirstLaunch",
    )
}

/// Any outer Seatbelt makes Xcode's own `sandbox-exec` calls fail.
pub fn xcode_sandboxes() -> Step {
    let keys = "IDEPackageSupportDisableManifestSandbox IDEPackageSupportDisablePluginExecutionSandbox";
    Step::new(
        "xcode-sandboxes",
        "turn Xcode's own sandboxes off for admin",
        format!(
            r#"for k in {keys}; do [ "$(/usr/bin/defaults read com.apple.dt.Xcode $k 2>/dev/null)" = 1 ] || exit 1; done"#
        ),
        format!(
            r#"for k in {keys}; do /usr/bin/sudo -H -u admin /usr/bin/defaults write com.apple.dt.Xcode $k -bool YES; done"#
        ),
    )
}

/// The Mac's time zone and keyboard layouts (`input` is `defaults export com.apple.HIToolbox`).
/// The marker holds what was applied: the layouts cannot be compared with the export.
pub fn locale(zone: &str, input: Vec<u8>) -> anyhow::Result<Step> {
    anyhow::ensure!(
        !zone.is_empty() && zone.chars().all(|c| c.is_ascii_alphanumeric() || "/_+-".contains(c)),
        "not a time zone: {zone:?}"
    );
    let applied: String = Sha256::digest([zone.as_bytes(), b"\n", &input].concat())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let marker = format!("{HQ}/locale");
    Ok(Step::new(
        "locale",
        "take the Mac's time zone and keyboard layouts",
        format!(r#"[ "$(/bin/cat {marker} 2>/dev/null)" = {applied} ]"#),
        format!(
            r#"/usr/sbin/systemsetup -settimezone {zone} </dev/null >/dev/null
/usr/bin/sudo -H -u admin /usr/bin/defaults import com.apple.HIToolbox -
/bin/mkdir -p {HQ}
printf %s {applied} > {marker}"#
        ),
    )
    .with_stdin(input))
}

/// macOS prepares updates on its own, which grows the VM's disk and may restart it during a run
/// (owner, 2026-12-02). A newer macOS comes with a newer image.
pub fn updates() -> Step {
    let file = "/Library/Preferences/com.apple.SoftwareUpdate";
    let keys = "AutomaticCheckEnabled AutomaticDownload AutomaticallyInstallMacOSUpdates";
    Step::new(
        "updates",
        "turn macOS' automatic updates off",
        format!(r#"for k in {keys}; do [ "$(/usr/bin/defaults read {file} $k 2>/dev/null)" = 0 ] || exit 1; done"#),
        format!(
            r#"/usr/sbin/softwareupdate --schedule off
for k in {keys}; do /usr/bin/defaults write {file} $k -bool false; done"#
        ),
    )
}

/// The runner, its helpers, the launcher and the two launchd files. `hashes` are those of the
/// single files, by their path in the VM, `launcher` the app's own version, `payload` a tar of
/// [`PAYLOAD`]. The launcher is replaced only when its version differs: a changed one loses the
/// privacy grants. Unpacked into a folder only root can write.
pub fn files(hashes: &[(&str, String)], launcher: &str, payload: Vec<u8>) -> anyhow::Result<Step> {
    anyhow::ensure!(
        !launcher.is_empty() && launcher.chars().all(|c| c.is_ascii_alphanumeric() || c == '.'),
        "not a launcher version: {launcher:?}"
    );
    let installed = format!(
        "/usr/bin/plutil -extract CFBundleVersion raw {}",
        quote(&format!("{LAUNCHER}/Contents/Info.plist"))
    );
    let mut check = String::new();
    for (path, hash) in hashes {
        check.push_str(&format!(
            "[ \"$(/usr/bin/shasum -a 256 {path} 2>/dev/null | /usr/bin/cut -d' ' -f1)\" = {hash} ] &&\n"
        ));
    }
    check.push_str(&format!("[ \"$({installed} 2>/dev/null)\" = {launcher} ]"));
    let app = quote(LAUNCHER);
    let apply = format!(
        r#"d={HQ}
/bin/mkdir -p $d/bin $d/cli /Library/HyperHQ
/usr/sbin/chown root:wheel $d $d/bin $d/cli /Library/HyperHQ
/bin/chmod 755 $d $d/bin $d/cli /Library/HyperHQ
/bin/rm -rf $d/incoming
/bin/mkdir -m 700 $d/incoming
/usr/bin/tar -xf - -C $d/incoming
for f in hyperhq hyperhq-procs hyperhq-ui; do /usr/bin/install -S -o root -g wheel -m 755 $d/incoming/$f $d/bin/$f; done
if [ "$({installed} 2>/dev/null)" != {launcher} ]; then
    /bin/rm -rf {app}
    /bin/cp -R "$d/incoming/HyperHQ Runner.app" {app}
    /usr/sbin/chown -R root:wheel {app}
fi
/usr/bin/install -o root -g wheel -m 644 $d/incoming/dev.hyperhq.runner.plist /Library/LaunchAgents/
/usr/bin/install -o root -g wheel -m 644 $d/incoming/dev.hyperhq.root-helper.plist /Library/LaunchDaemons/
/bin/rm -rf $d/incoming"#
    );
    Ok(Step::new(
        "files",
        "install the runner, the launcher and the root helper",
        check,
        apply,
    )
    .with_stdin(payload))
}

const AGENT: &str = "dev.hyperhq.runner";
const HELPER: &str = "dev.hyperhq.root-helper";

pub fn services() -> Step {
    Step::new(
        "services",
        "start the runner and its root helper",
        format!(
            r#"/bin/launchctl print gui/$(/usr/bin/id -u)/{AGENT} >/dev/null 2>&1 &&
/bin/launchctl print system/{HELPER} >/dev/null 2>&1"#
        ),
        format!(
            r#"u=$(/usr/bin/id -u admin)
/bin/launchctl enable gui/$u/{AGENT}
/bin/launchctl print gui/$u/{AGENT} >/dev/null 2>&1 || /bin/launchctl bootstrap gui/$u /Library/LaunchAgents/{AGENT}.plist
/bin/launchctl enable system/{HELPER}
/bin/launchctl print system/{HELPER} >/dev/null 2>&1 || /bin/launchctl bootstrap system /Library/LaunchDaemons/{HELPER}.plist"#
        ),
    )
}

/// `bootout` returns before the job is gone: wait, or the next `services` step sees the old one.
fn stop_lines() -> String {
    format!(
        r#"u=$(/usr/bin/id -u admin)
for s in gui/$u/{AGENT} system/{HELPER}; do
    /bin/launchctl bootout $s 2>/dev/null || true
    n=0
    while /bin/launchctl print $s >/dev/null 2>&1; do
        n=$((n + 1))
        [ $n -lt 60 ] || {{ echo "$s does not stop" >&2; exit 1; }}
        /bin/sleep 1
    done
done"#
    )
}

/// Before the runner's files change: both read the program they run only when they start.
pub fn stop_services() -> String {
    format!("# hq:apply stop-services\n{}", stop_lines())
}

/// The pinned CLI as `<version>/bin/claude`, from the npm package's tarball. No `npm` runs as root.
pub fn cli(version: &str, tarball: Vec<u8>) -> Step {
    let d = format!("{HQ}/cli/{version}");
    Step::new(
        "cli",
        "install the claude CLI the server pins",
        format!("test -x {d}/bin/claude"),
        format!(
            r#"/bin/rm -rf {d} {d}.new
/bin/mkdir -p {d}.new/bin
/usr/bin/tar -xzf - -C {d}.new/bin --strip-components 1 package/claude
/usr/sbin/chown -R root:wheel {d}.new
/bin/chmod 755 {d}.new {d}.new/bin {d}.new/bin/claude
/bin/mv {d}.new {d}"#
        ),
    )
    .with_stdin(tarball)
}

/// The runner's and the root helper's files. Paired means: there is a token and `runner.toml`
/// names this server (a VM paired with another one pairs again). `stdin`: the root token, then the
/// runner token, one per line. Running services are stopped: they read these when they start.
pub fn pairing(runner_toml: &str, root_toml: &str, tokens: Vec<u8>) -> Step {
    let server_line = quote(runner_toml.lines().next().unwrap_or_default());
    let (runner_toml, root_toml) = (quote(runner_toml), quote(root_toml));
    let stop = stop_lines();
    Step::new(
        "pairing",
        "hand the VM its tokens",
        format!(
            "test -s /Users/admin/hyperhq/token && /usr/bin/grep -qxF {server_line} /Users/admin/hyperhq/runner.toml"
        ),
        format!(
            r#"IFS= read -r root
IFS= read -r runner
as_admin() {{ /usr/bin/sudo -u admin /bin/sh -c "umask 077; /bin/mkdir -p /Users/admin/hyperhq && /bin/cat > /Users/admin/hyperhq/$1"; }}
umask 077
/bin/mkdir -p {HQ}/root
/usr/sbin/chown root:wheel {HQ} {HQ}/root
/bin/chmod 755 {HQ}
/bin/chmod 700 {HQ}/root
printf %s {root_toml} > {HQ}/root/root.toml
printf %s "$root" > {HQ}/root/token
printf %s "$runner" | as_admin token
printf %s {runner_toml} | as_admin runner.toml
{stop}"#
        ),
    )
    .with_stdin(tokens)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every script must at least parse: a quoting mistake would only show in the VM.
    #[test]
    fn every_script_parses() {
        let steps = [
            password("pw"),
            sshd("ssh-ed25519 AAAA it's me"),
            reboot(),
            guest_agent(),
            xcode(),
            xcode_sandboxes(),
            locale("Europe/Vienna", Vec::new()).unwrap(),
            updates(),
            files(&[("/usr/local/hyperhq/bin/hyperhq", "ab".into())], "1", Vec::new()).unwrap(),
            services(),
            cli("2.1.0", Vec::new()),
            pairing(
                "server = \"https://a\"\ncleanup = true\n",
                "server = \"https://a\"\n",
                Vec::new(),
            ),
        ];
        let mut scripts: Vec<String> = steps.iter().flat_map(|s| [s.check.clone(), s.apply.clone()]).collect();
        scripts.push(stop_services());
        scripts.push(ROOT_RUNS_CHANGEABLE.to_owned());
        for script in scripts {
            let out = std::process::Command::new("sh")
                .args(["-n", "-c", &script])
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{script}\n{}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }

    #[test]
    fn a_zone_or_version_that_could_be_a_command_is_refused() {
        assert!(locale("Europe/Vienna;reboot", Vec::new()).is_err());
        assert!(files(&[], "1; reboot", Vec::new()).is_err());
    }
}
