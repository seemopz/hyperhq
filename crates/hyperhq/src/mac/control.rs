//! Looking after a VM that is set up: its screen, its power state, reset, upgrade and removal.

use std::time::Duration;

use anyhow::{Context, bail};

use super::host::{self, Host, Vm};
use super::{SetupArgs, guest, pair, render, setup};

const WAIT: Duration = Duration::from_secs(180);

fn state(host: &Host) -> anyhow::Result<String> {
    host.state()?
        .with_context(|| format!("there is no VM {}: hyperhq mac setup", host.vm))
}

fn connect(host: &Host) -> anyhow::Result<Vm<'_>> {
    let state = state(host)?;
    anyhow::ensure!(state == "running", "the VM {} is {state}: hyperhq mac start", host.vm);
    Ok(Vm::new(host, host.ip(30)?))
}

/// The marker keeps the cleanup after a run from closing the owner's windows: without it, the
/// screen stays closed.
pub fn open(host: &Host, window: bool) -> anyhow::Result<()> {
    let vm = connect(host)?;
    vm.root("# hq:marker\n/usr/bin/touch /usr/local/hyperhq/in-use", b"")
        .context("could not mark the VM as in use, so its screen stays closed (the cleanup after a run could close your windows)")?;
    if window {
        println!("→ restart the VM with Tart's window");
        stop(host)?;
        return host.launch(true);
    }
    host::show("open", &[&format!("vnc://admin@{}", vm.ip)])?;
    println!("Log in as admin; `hyperhq mac password` prints the password. The mark counts for 8 hours.");
    Ok(())
}

pub fn start(host: &Host) -> anyhow::Result<()> {
    if state(host)? == "running" {
        println!("the VM {} runs already", host.vm);
        return Ok(());
    }
    host.launch(false)?;
    host::wait("the VM", WAIT, || {
        host.state().is_ok_and(|s| s.as_deref() == Some("running"))
    })?;
    println!("the VM {} runs", host.vm);
    Ok(())
}

/// Shut down from inside: after a `tart stop`, the last writes were missing.
pub fn stop(host: &Host) -> anyhow::Result<()> {
    match state(host)?.as_str() {
        "running" => {
            let vm = connect(host)?;
            // The connection may drop before the answer: what counts is that the VM stops.
            let asked = vm.root("# hq:shutdown\n/sbin/shutdown -h now", b"");
            let stopped = host::wait("the VM to shut down", WAIT, || {
                host.state().is_ok_and(|s| s.as_deref() != Some("running"))
            });
            if let (Err(e), Err(asked)) = (&stopped, asked) {
                bail!("{e}: {asked:#}");
            }
            stopped?;
        }
        "suspended" => bail!("the VM is suspended: start it, then stop it"),
        _ => {}
    }
    host.unlaunch();
    println!("the VM {} is stopped", host.vm);
    Ok(())
}

pub fn pause(host: &Host) -> anyhow::Result<()> {
    let state_now = state(host)?;
    anyhow::ensure!(state_now == "running", "the VM {} is {state_now}", host.vm);
    host::run(&host.tart(), &["suspend", &host.vm])?;
    // Only then: taking the LaunchAgent away ends `tart run`, which writes the VM's memory.
    host::wait("the VM to be suspended", WAIT, || {
        host.state().is_ok_and(|s| s.as_deref() == Some("suspended"))
    })?;
    host.unlaunch();
    println!("the VM {} is suspended: `hyperhq mac start` resumes it", host.vm);
    Ok(())
}

const STATUS: &str = r#"# hq:status
agent() { /bin/launchctl print "$1" 2>/dev/null | /usr/bin/awk -F' = ' '$1 ~ /^\tstate$/ {print $2}'; }
r=$(agent gui/$(/usr/bin/id -u)/dev.hyperhq.runner); echo "runner: ${r:-not loaded}"
h=$(agent system/dev.hyperhq.root-helper); echo "root helper: ${h:-not loaded}"
runs=$(/bin/ls -A /Users/admin/hyperhq/runs 2>/dev/null | /usr/bin/tr '\n' ' '); echo "current runs: ${runs:-none}"
/usr/bin/csrutil status
/bin/df -h /System/Volumes/Data | /usr/bin/awk 'NR==2 {print "disk: " $4 " free of " $2}'
echo "last lines of runner.log:"
/usr/bin/tail -n 5 /Users/admin/hyperhq/runner.log 2>/dev/null"#;

pub fn status(host: &Host) -> anyhow::Result<()> {
    let state = state(host)?;
    println!("VM {}: {state}", host.vm);
    println!("image: {}", host.config.image);
    println!("server: {}", host.config.server);
    if host.filtered() {
        println!("network: Softnet (the server, Tailscale DNS and the internet)");
    } else {
        println!("network: no Softnet, the VM reaches your tailnet and home network");
    }
    if state == "running" {
        let vm = connect(host)?;
        println!("IP: {}", vm.ip);
        print!("{}", vm.sh(STATUS).context("asking the VM")?);
    }
    Ok(())
}

pub fn password(host: &Host) -> anyhow::Result<()> {
    let password = host
        .stored_password()
        .context("no password for this VM in the keychain")?;
    println!("{password}");
    Ok(())
}

/// Task folders with work that is only in the VM. Git runs there without the repository's hooks
/// and file system monitor: a run may have planted them.
const UNSAVED: &str = r#"# hq:unsaved
git=$(/usr/bin/xcode-select -p)/usr/bin/git
[ -x "$git" ] || exit 1
for t in /Users/admin/hyperhq/tasks/*; do
    [ -d "$t/repo/.git" ] && [ ! -L "$t/repo" ] || continue
    g() { "$git" -C "$t/repo" -c core.fsmonitor=false -c core.hooksPath=/dev/null "$@"; }
    changed=$(g status --porcelain --ignore-submodules=all) || { echo "${t##*/}: cannot be read"; continue; }
    [ -z "$changed" ] || echo "${t##*/}: uncommitted changes"
    unpushed=$(g log --branches --not --remotes --oneline -n 1) || { echo "${t##*/}: cannot be read"; continue; }
    [ -z "$unpushed" ] || echo "${t##*/}: commits that are not pushed"
done
runs=$(/bin/ls -A /Users/admin/hyperhq/runs 2>/dev/null)
[ -z "$runs" ] || echo "a run is active"
echo hq:listed"#;

fn unsaved(host: &Host) -> anyhow::Result<Vec<String>> {
    let out = connect(host)?.sh(UNSAVED)?;
    let list: Vec<&str> = out.lines().collect();
    anyhow::ensure!(list.last() == Some(&"hq:listed"), "the list is incomplete");
    Ok(list[..list.len() - 1].iter().map(|l| (*l).to_owned()).collect())
}

/// Asks before the VM is deleted. What cannot be looked at counts as unsaved.
fn confirm_loss(host: &Host) -> anyhow::Result<()> {
    if host.state()?.is_none() {
        return Ok(());
    }
    match unsaved(host) {
        Ok(list) if list.is_empty() => println!("No unpushed work in the VM's task folders."),
        Ok(list) => {
            println!("This is only in the VM and will be lost:");
            for line in list {
                println!("  {line}");
            }
        }
        Err(e) => println!("! The VM cannot be asked what is not pushed ({e:#}). Start it first to see."),
    }
    println!(
        "Deleting the VM {} also loses its caches, and results that did not reach HyperHQ yet.",
        host.vm
    );
    anyhow::ensure!(host::confirm("Delete it?")?, "nothing was deleted");
    Ok(())
}

fn delete_vm(host: &Host) -> anyhow::Result<()> {
    host.unlaunch();
    if let Some(state) = host.state()? {
        println!("→ delete the VM {}", host.vm);
        if state != "stopped" {
            // It is being deleted: no need to shut it down from inside.
            let _ = host::run(&host.tart(), &["stop", &host.vm]);
        }
        host::run(&host.tart(), &["delete", &host.vm])?;
    }
    let _ = std::fs::remove_file(host.dir.join("known_hosts"));
    host.forget_password();
    Ok(())
}

/// Deletes the VM and sets it up again, with a new pairing code. `image` moves to another one.
pub async fn reset(host: &mut Host, image: Option<&str>) -> anyhow::Result<()> {
    anyhow::ensure!(
        !host.config.server.is_empty(),
        "this VM was never set up: hyperhq mac setup"
    );
    host::require_files(&host.files, &guest::PAYLOAD)?;
    let image = match image {
        Some(full) if full.starts_with("ghcr.io/cirruslabs/") => Some(full.to_owned()),
        Some(choice) => {
            let version = host::run("sw_vers", &["-productVersion"])?;
            let major = version
                .trim()
                .split('.')
                .next()
                .unwrap_or("")
                .parse()
                .context("sw_vers")?;
            Some(render::image(choice, major)?)
        }
        None => None,
    };
    confirm_loss(host)?;
    delete_vm(host)?;
    if let Some(image) = image {
        host.config.image = image;
    }
    host.save()?;
    setup::setup(host, &SetupArgs::default()).await
}

/// This release's runner and the pinned CLI into the VM, then the privacy check.
pub async fn upgrade(host: &Host) -> anyhow::Result<()> {
    host::require_files(&host.files, &guest::PAYLOAD)?;
    let vm = connect(host)?;
    let runs = vm.sh("# hq:runs\n/bin/ls -A /Users/admin/hyperhq/runs 2>/dev/null || true")?;
    anyhow::ensure!(
        runs.trim().is_empty(),
        "a run is active: pause the runner and try again"
    );
    let files = setup::files_step(host)?;
    if !files.done(&vm) {
        println!("→ stop the runner and its root helper");
        vm.root(&guest::stop_services(), b"")?;
    }
    files.run(&vm)?;
    pair::install_cli(host, &vm).await?;
    guest::services().run(&vm)?;
    if !pair::privacy(host, &vm)? {
        println!("! A privacy grant is missing: screenshots and clicks do not work.");
    }
    Ok(())
}

pub fn remove(host: &Host, all: bool) -> anyhow::Result<()> {
    confirm_loss(host)?;
    delete_vm(host)?;
    let _ = std::fs::remove_file(host.agent_file());
    let _ = std::fs::remove_dir_all(&host.dir);
    println!("Removed the VM {}. Remove its runner in HyperHQ too.", host.vm);
    if !all {
        return Ok(());
    }
    // The image, Tart and Softnet are shared by every VM of this client.
    let others = host.dir.parent().and_then(|p| std::fs::read_dir(p).ok());
    if others.is_some_and(|mut entries| entries.next().is_some()) {
        println!("Kept the image, Tart and Softnet: other VMs of this client use them.");
        return Ok(());
    }
    let tart = host.tart();
    if !host.config.image.is_empty() {
        println!("→ delete the image {}", host.config.image);
        let _ = host::run(&tart, &["delete", &host.config.image]);
    }
    let apps = host.home.join("Applications");
    if std::fs::read_link(&tart).is_ok_and(|to| to.starts_with(&apps)) {
        println!("→ delete the client's Tart");
        std::fs::remove_file(&tart)?;
        std::fs::remove_dir_all(apps.join("tart.app"))?;
    }
    if host.config.softnet == Some(true) {
        println!("→ remove Softnet and its sudo rule (sudo asks for your password)");
        let softnet = format!("{}/softnet", render::SOFTNET_DIR);
        host::show("sudo", &["/bin/rm", "-f", render::SUDOERS, &softnet])?;
    }
    println!("The short DHCP leases and other VMs in ~/.tart stay.");
    Ok(())
}
