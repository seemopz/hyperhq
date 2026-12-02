//! `hyperhq mac setup` (spec "Mac client", steps 1–9). Every step is named before it runs and
//! skipped when it is done, so an interrupted setup is run again.

use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, bail};
use sha2::{Digest, Sha256};

use super::guest::{self, PAYLOAD};
use super::host::{self, Host, Vm};
use super::render::{self, quote};
use super::{SetupArgs, pair};

const LEASES: &str = "/Library/Preferences/SystemConfiguration/com.apple.InternetSharing.default.plist";
const BOOT_WAIT: Duration = Duration::from_secs(300);

/// A download that must be exactly the pinned bytes.
fn download(url: &str, sha256: &str) -> anyhow::Result<Vec<u8>> {
    println!("  downloading {url}");
    let bytes = host::output("curl", &["-fsSL", "--proto", "=https", url], b"")?;
    let got: String = Sha256::digest(&bytes).iter().map(|b| format!("{b:02x}")).collect();
    anyhow::ensure!(
        got == sha256,
        "{url} is not the pinned file (sha256 {got}): nothing installed"
    );
    Ok(bytes)
}

fn install_tart(host: &Host) -> anyhow::Result<()> {
    let tart = host.tart();
    if host::run(&tart, &["--version"]).is_ok_and(|v| v.trim() == render::TART_VERSION) {
        println!("✓ Tart {} (done before)", render::TART_VERSION);
        return Ok(());
    }
    println!(
        "→ install Tart {} into ~/Applications and ~/.local/bin",
        render::TART_VERSION
    );
    let apps = host.home.join("Applications");
    let app = apps.join("tart.app");
    let link = Path::new(&tart);
    if let Ok(meta) = link.symlink_metadata() {
        anyhow::ensure!(
            meta.is_symlink() && std::fs::read_link(link)?.starts_with(&apps),
            "{tart} is not this client's: move it away first"
        );
    } else {
        // `remove --all` deletes what is installed here, so it must not be somebody's already.
        anyhow::ensure!(
            app.symlink_metadata().is_err(),
            "{} exists and {tart} does not point to it, so it is not this client's: move it away first",
            app.display()
        );
    }
    let bytes = download(render::TART_URL, render::TART_SHA256)?;
    std::fs::create_dir_all(&apps)?;
    std::fs::create_dir_all(link.parent().context("no folder for tart")?)?;
    // The link first: an install that breaks off is then still recognised as this client's.
    let _ = std::fs::remove_file(link);
    std::os::unix::fs::symlink(app.join("Contents/MacOS/tart"), link)?;
    let apps_s = apps.display().to_string();
    host::output("tar", &["-xzf", "-", "-C", &apps_s, "tart.app"], &bytes)?;
    Ok(())
}

/// A sudo rule without a password is only as safe as every folder above its file: whoever can
/// rename one of them chooses what runs as root.
fn only_root_writes(dir: &Path) -> anyhow::Result<()> {
    for d in dir.ancestors() {
        let meta = d
            .symlink_metadata()
            .with_context(|| format!("looking at {}", d.display()))?;
        anyhow::ensure!(
            meta.is_dir() && meta.uid() == 0 && meta.mode() & 0o022 == 0,
            "{} is not a folder that only root can change, so Softnet is not installed: make it root's \
             (and not writable by others), or run setup again and answer n",
            d.display()
        );
    }
    Ok(())
}

/// Softnet needs root, so it gets a root-owned copy and one sudo rule for exactly that file.
fn install_softnet(host: &mut Host) -> anyhow::Result<()> {
    let softnet = format!("{}/softnet", render::SOFTNET_DIR);
    match host.config.softnet {
        Some(false) => {
            println!("✓ Softnet declined before: the VM reaches your tailnet and LAN");
            return Ok(());
        }
        Some(true) if Path::new(&softnet).exists() => {
            println!("✓ Softnet (done before)");
            return Ok(());
        }
        _ => {}
    }
    println!(
        "Softnet keeps the VM away from your tailnet and home network; only HyperHQ, Tailscale's DNS and the\n\
         internet stay open. It needs root on this Mac: a copy at {softnet} (owned by root) and the sudo\n\
         rule {}, which lets you start exactly that file without a password.\n\
         Without it, the VM reaches everything this Mac reaches.",
        render::SUDOERS
    );
    // Only a clear answer is recorded: a no stays for every later setup.
    let yes = loop {
        let answer = host::ask("Install Softnet? [y/n]")?
            .context("no answer, so nothing is recorded: run setup again and answer y or n")?;
        match answer.to_ascii_lowercase().as_str() {
            "y" | "yes" => break true,
            "n" | "no" => break false,
            _ => println!("Answer y or n."),
        }
    };
    if yes {
        let user = nix::unistd::User::from_uid(nix::unistd::getuid())?
            .context("who am I?")?
            .name;
        let rule = render::sudoers(&user)?;
        let bytes = download(render::SOFTNET_URL, render::SOFTNET_SHA256)?;
        println!("→ install Softnet (sudo asks for your password)");
        host::show(
            "sudo",
            &[
                "/usr/bin/install",
                "-d",
                "-o",
                "root",
                "-g",
                "wheel",
                "-m",
                "755",
                render::SOFTNET_DIR,
            ],
        )?;
        only_root_writes(Path::new(render::SOFTNET_DIR))?;
        // The checked bytes go straight into root's tar: no file of yours in between.
        host::output(
            "sudo",
            &["/usr/bin/tar", "-xzf", "-", "-C", render::SOFTNET_DIR, "softnet"],
            &bytes,
        )?;
        host::show("sudo", &["/usr/sbin/chown", "root:wheel", &softnet])?;
        host::show("sudo", &["/bin/chmod", "755", &softnet])?;
        let new = quote(&format!("{}.new", render::SUDOERS));
        let write = format!(
            "umask 227; /bin/cat > {new} && /usr/sbin/visudo -cf {new} && /bin/mv {new} {}",
            quote(render::SUDOERS)
        );
        host::output("sudo", &["/bin/sh", "-c", &write], rule.as_bytes())?;
    }
    host.config.softnet = Some(yes);
    host.save()
}

/// Short DHCP leases, as Tart advises when VMs come and go.
fn dhcp_leases() -> anyhow::Result<()> {
    if host::run("defaults", &["read", LEASES, "bootpd"]).is_ok_and(|v| v.contains("DHCPLeaseTimeSecs = 600")) {
        println!("✓ short DHCP leases for VMs (done before)");
        return Ok(());
    }
    println!("→ short DHCP leases for VMs (sudo asks for your password)");
    host::show(
        "sudo",
        &[
            "defaults",
            "write",
            LEASES,
            "bootpd",
            "-dict",
            "DHCPLeaseTimeSecs",
            "-int",
            "600",
        ],
    )
}

fn free_gb(home: &Path) -> anyhow::Result<u64> {
    let out = host::run("df", &["-k", &home.display().to_string()])?;
    let kb: u64 = out
        .lines()
        .nth(1)
        .and_then(|l| l.split_whitespace().nth(3))
        .and_then(|v| v.parse().ok())
        .with_context(|| format!("df printed {out:?}"))?;
    Ok(kb / (1024 * 1024))
}

fn sysctl(name: &str) -> anyhow::Result<u64> {
    host::run("sysctl", &["-n", name])?
        .trim()
        .parse()
        .with_context(|| format!("sysctl {name}"))
}

fn enough_disk(host: &Host, need: u64) -> anyhow::Result<()> {
    let free = free_gb(&host.home)?;
    anyhow::ensure!(free >= need, "not enough disk space: {free} GB free, {need} GB needed");
    Ok(())
}

fn cached(host: &Host, image: &str) -> anyhow::Result<bool> {
    let list = host.tart_list()?;
    Ok(list.iter().any(|v| v["Source"] == "OCI" && v["Name"] == image))
}

/// Downloads the image unless it is there, after checking that it fits.
pub fn pull_image(host: &Host, image: &str) -> anyhow::Result<()> {
    if cached(host, image)? {
        return Ok(());
    }
    enough_disk(host, render::SPARE_GB + render::image_gb(image))?;
    println!(
        "→ download {image} (about {} GB; run setup again if it breaks off)",
        render::image_gb(image)
    );
    host::show(&host.tart(), &["pull", image, "--concurrency", "4"])
}

/// Installs the runner files. The services are stopped for it, and only without an active run.
pub fn install_files(host: &Host, vm: &Vm) -> anyhow::Result<()> {
    let files = files_step(host)?;
    if !files.done(vm) {
        let runs = vm.sh("# hq:runs\n/bin/ls -A /Users/admin/hyperhq/runs 2>/dev/null || true")?;
        anyhow::ensure!(
            runs.trim().is_empty(),
            "a run is active: pause the runner and try again"
        );
        vm.root(&guest::stop_services(), b"")
            .context("stopping the runner and its root helper")?;
    }
    files.run(vm)
}

/// Image, pull, clone and size. A VM that exists is kept as it is.
fn create_vm(host: &mut Host, args: &SetupArgs) -> anyhow::Result<()> {
    let tart = host.tart();
    let image = host.config.image.clone();
    if host.state()?.is_none() {
        if cached(host, &image)? {
            enough_disk(host, render::SPARE_GB)?;
        } else {
            pull_image(host, &image)?;
        }
        println!("→ create the VM {}", host.vm);
        host.config.unsized_vm = true;
        host.config.ours = true;
        host.save()?;
        host::show(&tart, &["clone", &image, &host.vm])?;
    }
    if host.config.unsized_vm {
        let (cpu, memory) = render::size(sysctl("hw.ncpu")? as u32, sysctl("hw.memsize")?);
        let cpu = args.cpu.unwrap_or(cpu).to_string();
        let memory = (u64::from(args.memory.unwrap_or(memory)) * 1024).to_string();
        println!("→ {cpu} CPUs, {memory} MB memory, 140 GB disk");
        host::run(
            &tart,
            &[
                "set",
                &host.vm,
                "--cpu",
                &cpu,
                "--memory",
                &memory,
                "--disk-size",
                "140",
                "--display",
                "1280x800",
                "--display-refit",
            ],
        )?;
        host.config.unsized_vm = false;
        host.save()?;
    } else {
        println!("✓ the VM {} exists", host.vm);
    }
    Ok(())
}

/// The client's key for `admin`. The first time it goes in through the guest agent, so the image's
/// default password is never used.
fn install_key(host: &Host, vm: &Vm) -> anyhow::Result<String> {
    let key = host.ssh_key();
    let key_s = key.display().to_string();
    if !key.exists() {
        std::fs::create_dir_all(&host.dir)?;
        host::run(
            "ssh-keygen",
            &["-q", "-t", "ed25519", "-N", "", "-C", "hyperhq-mac", "-f", &key_s],
        )?;
    }
    let public = std::fs::read_to_string(key.with_extension("pub")).context("reading the SSH key")?;
    let public = public.trim().to_owned();
    if vm.test("/usr/bin/true") {
        println!("✓ SSH with the client's key (done before)");
        return Ok(public);
    }
    println!("→ install the client's SSH key");
    let tart = host.tart();
    host::wait("the VM's guest agent", BOOT_WAIT, || {
        host::succeeds(&tart, &["exec", &host.vm, "/usr/bin/true"])
    })?;
    let script = format!(
        "d=/Users/admin/.ssh; /bin/mkdir -p $d && printf '%s\\n' {} >> $d/authorized_keys && \
         /usr/sbin/chown -R admin $d && /bin/chmod 700 $d && /bin/chmod 600 $d/authorized_keys",
        quote(&public)
    );
    host::run(&tart, &["exec", &host.vm, "/bin/sh", "-c", &script])?;
    host::wait("SSH", BOOT_WAIT, || vm.test("/usr/bin/true"))
        .context("SSH with the client's key does not work (a VM set up by another client needs `hyperhq mac reset`)")?;
    Ok(public)
}

/// Random, kept in the login keychain, and stored there before the VM learns it.
fn set_password(host: &Host, vm: &Vm) -> anyhow::Result<()> {
    vm.look_at_sudo();
    // The password goes into the step only when it still has to run.
    if guest::password("").done(vm) {
        println!("✓ admin has a random password (done before)");
    } else {
        let password = match host.stored_password() {
            Some(p) => p,
            None => {
                let p = crate::auth::new_token().0[..32].to_owned();
                host.store_password(&p)?;
                p
            }
        };
        guest::password(&password).run(vm)?;
    }
    vm.look_at_sudo();
    anyhow::ensure!(
        host.stored_password().is_some(),
        "the VM's password is not in the keychain: hyperhq mac reset"
    );
    Ok(())
}

/// The runner files of this program's folder, as the step that installs them.
fn files_step(host: &Host) -> anyhow::Result<guest::Step> {
    let mut hashes = Vec::new();
    for (name, to) in [
        ("hyperhq", "/usr/local/hyperhq/bin"),
        ("hyperhq-procs", "/usr/local/hyperhq/bin"),
        ("hyperhq-ui", "/usr/local/hyperhq/bin"),
        ("dev.hyperhq.runner.plist", "/Library/LaunchAgents"),
        ("dev.hyperhq.root-helper.plist", "/Library/LaunchDaemons"),
    ] {
        let bytes = std::fs::read(host.files.join(name)).with_context(|| format!("reading {name}"))?;
        let hash: String = Sha256::digest(&bytes).iter().map(|b| format!("{b:02x}")).collect();
        hashes.push((format!("{to}/{name}"), hash));
    }
    let info = std::fs::read_to_string(host.files.join("HyperHQ Runner.app/Contents/Info.plist"))
        .context("reading the launcher's Info.plist")?;
    let launcher = info
        .split_once("<key>CFBundleVersion</key>")
        .and_then(|(_, rest)| rest.split_once("<string>"))
        .and_then(|(_, rest)| rest.split_once("</string>"))
        .context("the launcher's Info.plist has no CFBundleVersion")?
        .0;
    let folder = host.files.display().to_string();
    let mut args = vec!["--no-mac-metadata", "-cf", "-", "-C", folder.as_str()];
    args.extend(PAYLOAD);
    let payload = host::output("tar", &args, b"")?;
    let hashes: Vec<(&str, String)> = hashes.iter().map(|(p, h)| (p.as_str(), h.clone())).collect();
    guest::files(&hashes, launcher, payload)
}

/// The Mac's time zone and keyboard layouts.
fn locale_step() -> anyhow::Result<guest::Step> {
    let link = std::fs::read_link("/etc/localtime").context("reading the time zone")?;
    let zone = link
        .to_str()
        .and_then(|l| l.split_once("/zoneinfo/"))
        .context("no time zone in /etc/localtime")?
        .1;
    let input = host::output("defaults", &["export", "com.apple.HIToolbox", "-"], b"")?;
    guest::locale(zone, input)
}

pub async fn setup(host: &mut Host, args: &SetupArgs) -> anyhow::Result<()> {
    if let Some(server) = &args.server {
        host.config.server = render::server_url(server, args.allow_http)?;
    }
    anyhow::ensure!(
        !host.config.server.is_empty(),
        "give HyperHQ's address: --server https://…"
    );
    host::require_files(&host.files, &PAYLOAD)?;
    anyhow::ensure!(
        std::env::consts::ARCH == "aarch64",
        "this needs a Mac with Apple silicon"
    );
    let version = host::run("sw_vers", &["-productVersion"])?;
    let major: u32 = version
        .trim()
        .split('.')
        .next()
        .unwrap_or("")
        .parse()
        .context("sw_vers")?;
    if host.config.image.is_empty() {
        let choice = match &args.image {
            Some(c) => c.clone(),
            None => host::ask(
                "Image: xcode (Xcode and simulators, 77 GB download, 94 GB on disk) or base (no Xcode, about 32 GB)? [xcode]",
            )?
            .filter(|a| !a.is_empty())
            .unwrap_or_else(|| "xcode".to_owned()),
        };
        host.config.image = render::image(&choice, major)?;
    } else if args
        .image
        .as_deref()
        .is_some_and(|c| render::image(c, major).ok().as_ref() != Some(&host.config.image))
    {
        bail!(
            "the VM uses {}: `hyperhq mac upgrade --image` changes it",
            host.config.image
        );
    }
    install_tart(host)?;
    // A VM this client did not create is somebody's: setup changes its password and sudo.
    if !host.config.ours && host.state()?.is_some() {
        println!(
            "The VM {} exists and this client did not create it. Setup changes admin's password, turns off\n\
             password logins and passwordless sudo, and replaces the runner.",
            host.vm
        );
        anyhow::ensure!(host::confirm("Set up this VM anyway?")?, "nothing was changed");
        host.config.ours = true;
    }
    host.save()?;
    install_softnet(host)?;
    dhcp_leases()?;
    create_vm(host, args)?;
    if host.state()?.as_deref() == Some("running") {
        println!("✓ the VM runs");
        if host.config.softnet == Some(true) && !host.filtered() {
            println!("! It runs without Softnet until you run `hyperhq mac stop` and `hyperhq mac start`.");
        }
    } else {
        println!("→ start the VM without a window (it starts again after you log in)");
        host.launch(false)?;
    }

    let vm = Vm::new(host, host.ip(180)?);
    let public = install_key(host, &vm)?;
    set_password(host, &vm)?;
    guest::sshd(&public).run(&vm)?;

    let reboot = guest::reboot();
    if reboot.done(&vm) {
        println!("✓ restarted after the password change (done before)");
    } else {
        println!("→ restart the VM and see that admin is logged in again");
        // The connection may drop before the answer.
        let _ = reboot.apply_to(&vm);
        host::wait("the VM after its restart", BOOT_WAIT, || reboot.done(&vm))?;
    }

    guest::guest_agent().run(&vm)?;
    for line in vm.sh(guest::ROOT_RUNS_CHANGEABLE)?.lines() {
        println!("! warning: {}", host::printable(line));
    }
    if render::is_xcode(&host.config.image) {
        guest::xcode().run(&vm)?;
        guest::xcode_sandboxes().run(&vm)?;
    }
    locale_step()?.run(&vm)?;
    guest::updates().run(&vm)?;
    let sip = vm.sh("# hq:sip\n/usr/bin/csrutil status")?;
    install_files(host, &vm)?;
    pair::pair(host, &vm).await?;
    pair::install_cli(host, &vm).await?;
    guest::services().run(&vm)?;
    let granted = pair::privacy(host, &vm)?;

    println!("\nDone: the VM {} is set up.", host.vm);
    if !granted {
        println!("! A privacy grant is missing: run setup again, or screenshots and clicks do not work.");
    }
    if sip.contains("disabled") {
        println!("! System Integrity Protection is off in this VM (as the image comes).");
    }
    if host.config.softnet != Some(true) {
        println!("! Without Softnet the VM reaches your tailnet and home network.");
    }
    println!("`hyperhq mac status` shows it, `hyperhq mac open` opens its screen.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::only_root_writes;
    use std::path::Path;

    #[test]
    fn softnet_goes_only_below_folders_of_root() {
        let mine = tempfile::tempdir().unwrap();
        let said = only_root_writes(mine.path()).unwrap_err().to_string();
        assert!(said.contains("only root can change"), "{said}");
        only_root_writes(Path::new("/usr/bin")).unwrap();
    }
}
