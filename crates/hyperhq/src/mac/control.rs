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
/usr/bin/tail -n 5 /Users/admin/hyperhq/runner.log 2>/dev/null || true"#;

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
        print!("{}", host::printable(&vm.sh(STATUS).context("asking the VM")?));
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

/// Task and chat folders with work that is only in the VM: `results` reach HyperHQ, a repository is
/// asked what is not pushed, and anything else is listed as it is. A run may have planted hooks,
/// filters or other commands in a repository's config, so git runs under a Seatbelt profile that
/// lets it start nothing, write nothing and reach no network.
const UNSAVED: &str = r#"# hq:unsaved
git=$(/bin/realpath "$(/usr/bin/xcode-select -p)/usr/bin/git")
[ -x "$git" ] || exit 1
for t in /Users/admin/hyperhq/tasks/* /Users/admin/hyperhq/chats/*; do
    [ -d "$t" ] && [ ! -L "$t" ] || continue
    n=${t#/Users/admin/hyperhq/}
    repo=
    [ ! -d "$t/repo/.git" ] || [ -L "$t/repo" ] || repo=repo
    loose=$(/usr/bin/find "$t" -mindepth 1 -maxdepth 1 ! -name results ! -name "$repo") || { echo "$n: cannot be read"; continue; }
    [ -z "$loose" ] || echo "$n: files outside a repository"
    [ -n "$repo" ] || continue
    [ ! -e "$t/repo/.gitmodules" ] && [ ! -e "$t/repo/.git/modules" ] || echo "$n: has submodules, which are not checked"
    g() {
        /usr/bin/sandbox-exec -p "(version 1)(allow default)(deny network*)(deny file-write*)(allow file-write* (literal \"/dev/null\"))(deny process-exec)(allow process-exec (literal \"$git\"))" \
            "$git" -C "$t/repo" -c core.fsmonitor=false -c core.hooksPath=/dev/null "$@"
    }
    changed=$(g status --porcelain --ignore-submodules=all) || { echo "$n: cannot be read"; continue; }
    [ -z "$changed" ] || echo "$n: uncommitted changes"
    unpushed=$(g log HEAD --branches --not --remotes --oneline -n 1) || { echo "$n: cannot be read"; continue; }
    [ -z "$unpushed" ] || echo "$n: commits that are not pushed"
    ! g rev-parse -q --verify refs/stash >/dev/null || echo "$n: stashed changes"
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
        Ok(list) if list.is_empty() => println!("Found no unpushed work in the VM's task and chat folders."),
        Ok(list) => {
            println!("This is only in the VM and will be lost:");
            for line in list {
                println!("  {}", host::printable(&line));
            }
        }
        Err(e) => println!("! The VM cannot be asked what is not pushed ({e:#}). Start it first to see."),
    }
    println!(
        "Deleting the VM {} also loses its caches, and results that did not reach HyperHQ yet.",
        host.vm
    );
    let yes = if host.config.ours {
        host::confirm("Delete it?")?
    } else {
        println!("! This client did not create the VM {} and has not set it up.", host.vm);
        host::ask("Type the VM's name to delete it:")?.as_deref() == Some(host.vm.as_str())
    };
    anyhow::ensure!(yes, "nothing was deleted");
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
    // The image first. A wrong name, no network or a full disk must not cost the VM, and the pull can
    // take hours with the old runner still at work: what is listed must be what gets deleted.
    let wanted = image.as_deref().unwrap_or(&host.config.image);
    setup::pull_image(host, wanted)?;
    if let Err(e) = confirm_loss(host) {
        if wanted != host.config.image {
            println!(
                "The image {wanted} stays: `{} delete {wanted}` removes it.",
                host.tart()
            );
        }
        return Err(e);
    }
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
    setup::install_files(host, &vm)?;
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
        // The client's state is gone, so a later `remove --all` does not know the image.
        if !host.config.image.is_empty() {
            let image = &host.config.image;
            println!("The image {image} stays: `{} delete {image}` removes it.", host.tart());
        }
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
    let softnet = format!("{}/softnet", render::SOFTNET_DIR);
    // By the files too: an earlier plain `remove` took the config that says it was installed.
    let installed = [render::SUDOERS, &softnet]
        .iter()
        .any(|file| host::succeeds("stat", &[file]));
    if installed || host.config.softnet == Some(true) {
        println!("→ remove Softnet and its sudo rule (sudo asks for your password)");
        host::show("sudo", &["/bin/rm", "-f", render::SUDOERS, &softnet])?;
    }
    println!("The short DHCP leases and other VMs in ~/.tart stay.");
    Ok(())
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use std::process::Command;

    /// The real script against real repositories: it must see detached commits and stashes, and
    /// run nothing a repository's config names.
    #[test]
    fn unsaved_work_is_found_without_running_the_repositorys_commands() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let setup = r#"set -e
git=$(/usr/bin/xcode-select -p)/usr/bin/git
export GIT_AUTHOR_NAME=t GIT_AUTHOR_EMAIL=t@t GIT_COMMITTER_NAME=t GIT_COMMITTER_EMAIL=t@t
for t in detached stash filter modules; do
    r=$R/tasks/$t/repo
    "$git" init -q -b main "$r"
    cd "$r"
    echo a > f
    "$git" add f
    "$git" commit -qm a
    "$git" update-ref refs/remotes/origin/main HEAD
done
cd $R/tasks/detached/repo
"$git" checkout -q --detach
"$git" commit -qm b --allow-empty
cd $R/tasks/stash/repo
echo b > f
"$git" stash -q
cd $R/tasks/filter/repo
echo '* filter=x' > .git/info/attributes
"$git" config filter.x.clean "touch $R/ran; cat"
# Same size: git must run the filter to see whether the file changed.
echo c > f
touch $R/tasks/modules/repo/.gitmodules
mkdir -p $R/tasks/loose $R/tasks/uploaded/results $R/chats/c1
touch $R/tasks/loose/notes.txt $R/tasks/uploaded/results/r.txt $R/chats/c1/draft
"#;
        let sh = |script: &str| {
            Command::new("/bin/sh")
                .args(["-c", script])
                .env_clear()
                .env("HOME", &root)
                .env("R", &root)
                .output()
                .unwrap()
        };
        let made = sh(setup);
        assert!(made.status.success(), "{}", String::from_utf8_lossy(&made.stderr));
        let script = super::UNSAVED.replace("/Users/admin/hyperhq", root.to_str().unwrap());
        let out = sh(&script);
        let said = String::from_utf8_lossy(&out.stdout);
        assert!(said.contains("detached: commits that are not pushed"), "{said}");
        assert!(said.contains("stash: stashed changes"), "{said}");
        assert!(said.contains("filter: "), "{said}");
        for listed in [
            "tasks/modules: has submodules",
            "tasks/loose: files outside a repository",
            "chats/c1: files outside a repository",
        ] {
            assert!(said.contains(listed), "no {listed}: {said}");
        }
        assert!(!said.contains("uploaded"), "{said}");
        assert!(!said.contains("detached: files outside"), "{said}");
        assert!(said.ends_with("hq:listed\n"), "{said}");
        assert!(!root.join("ran").exists(), "the repository's filter ran");

        // A VM that never had a chat has no such folder.
        std::fs::remove_dir_all(root.join("chats")).unwrap();
        let said = String::from_utf8(sh(&script).stdout).unwrap();
        assert!(said.contains("tasks/loose: files outside a repository"), "{said}");
        assert!(said.ends_with("hq:listed\n"), "{said}");
    }
}
