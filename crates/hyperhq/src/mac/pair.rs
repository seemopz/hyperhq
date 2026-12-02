//! Spec steps 8 and 9: pairing with HyperHQ, the pinned claude CLI and the privacy grants.

use std::time::Duration;

use anyhow::{Context, bail};
use base64ct::{Base64, Encoding};
use serde_json::{Value, json};
use sha2::{Digest, Sha512};

use super::guest::{self, LAUNCHER};
use super::host::{self, Host, Vm};
use super::render;

const NPM: &str = "https://registry.npmjs.org/@anthropic-ai/claude-code-darwin-arm64";

fn http() -> anyhow::Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(30))
        .build()?)
}

async fn answer(response: reqwest::Response) -> anyhow::Result<Value> {
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    if !status.is_success() {
        bail!(
            "HyperHQ answered {status}: {}",
            body.chars().take(300).collect::<String>()
        );
    }
    serde_json::from_str(&body).context("HyperHQ's answer")
}

/// Trades a one-time code for the runner's tokens, which go into the VM through stdin only.
pub async fn pair(host: &Host, vm: &Vm<'_>) -> anyhow::Result<()> {
    let server = &host.config.server;
    let (runner_toml, root_toml) = (render::runner_toml(server), render::root_toml(server));
    if guest::pairing(&runner_toml, &root_toml, Vec::new()).done(vm) {
        println!("✓ paired with HyperHQ (done before)");
        return Ok(());
    }
    println!("→ pair with HyperHQ: add a runner there (or a new code for it) and paste the code");
    let code = host::ask("Pairing code:")?
        .filter(|c| !c.is_empty())
        .context("no pairing code: run setup again with one")?;
    let password = host
        .stored_password()
        .context("the VM's password is not in the keychain")?;
    // A VM without task folders has nothing of the tasks bound to this runner: they start anew.
    let tasks = vm.sh("# hq:tasks\n/bin/ls -A /Users/admin/hyperhq/tasks 2>/dev/null || true")?;
    let request = http()?
        .post(format!("{server}/api/company/runner/pair"))
        .bearer_auth(&code)
        .json(&json!({"password": password, "fresh_vm": tasks.trim().is_empty()}));
    let paired = answer(request.send().await.with_context(|| format!("reaching {server}"))?).await?;
    let token = |name: &str| -> anyhow::Result<&str> {
        paired[name]
            .as_str()
            .filter(|t| !t.is_empty() && !t.contains(char::is_whitespace))
            .with_context(|| format!("HyperHQ sent no {name}"))
    };
    let tokens = format!("{}\n{}\n", token("root_token")?, token("token")?);
    let step = guest::pairing(&runner_toml, &root_toml, tokens.into_bytes());
    step.run(vm)
        .context("the pairing code is used up: make a new one and run setup again")
}

/// The CLI version the server pins, as the runner asks for it (with the token from the VM).
async fn pinned_cli(host: &Host, vm: &Vm<'_>) -> anyhow::Result<Option<String>> {
    let token = vm.sh("# hq:token\n/usr/bin/head -c 4096 /Users/admin/hyperhq/token")?;
    let request = http()?
        .post(format!("{}/api/company/runner/cli", host.config.server))
        .bearer_auth(token.trim())
        .json(&json!({}));
    let version = answer(request.send().await?).await?["version"]
        .as_str()
        .map(str::to_owned);
    if let Some(v) = &version {
        anyhow::ensure!(crate::cli::valid_version(v), "not a CLI version: {v:?}");
    }
    Ok(version)
}

/// `dist.integrity` of the npm registry: `sha512-<base64>`.
fn check_integrity(bytes: &[u8], integrity: &str) -> anyhow::Result<()> {
    let got = format!("sha512-{}", Base64::encode_string(&Sha512::digest(bytes)));
    anyhow::ensure!(
        got == integrity,
        "the CLI download does not match the registry's checksum"
    );
    Ok(())
}

pub async fn install_cli(host: &Host, vm: &Vm<'_>) -> anyhow::Result<()> {
    let Some(v) = pinned_cli(host, vm).await? else {
        println!("! HyperHQ pins no claude CLI version yet: run `hyperhq mac upgrade` once it does");
        return Ok(());
    };
    if guest::cli(&v, Vec::new()).done(vm) {
        println!("✓ claude CLI {v} (done before)");
        return Ok(());
    }
    println!("→ download claude CLI {v}");
    let curl = |url: String| host::output("curl", &["-fsSL", "--proto", "=https", &url], b"");
    let meta: Value = serde_json::from_slice(&curl(format!("{NPM}/{v}"))?).context("the npm registry's answer")?;
    let integrity = meta["dist"]["integrity"]
        .as_str()
        .context("no checksum in the npm registry")?;
    // shortcut: held in memory; stream through a file if the CLI outgrows that.
    let tarball = curl(format!("{NPM}/-/claude-code-darwin-arm64-{v}.tgz"))?;
    check_integrity(&tarball, integrity)?;
    guest::cli(&v, tarball).run(vm)
}

/// The launcher's grants. Asked through `open`: started from a shell, the launcher would report
/// the shell's.
fn grants(vm: &Vm) -> anyhow::Result<Value> {
    let out = vm.sh(&format!(
        "# hq:privacy\nt=$(/usr/bin/mktemp) && /usr/bin/open -W -n --stdout \"$t\" {} --args --status && /bin/cat \"$t\"; s=$?; /bin/rm -f \"$t\"; exit $s",
        render::quote(LAUNCHER)
    ))?;
    serde_json::from_str(out.trim()).with_context(|| format!("the launcher's status: {out:?}"))
}

/// One permission at a time: there is one settings window. Returns whether both are granted.
pub fn privacy(host: &Host, vm: &Vm) -> anyhow::Result<bool> {
    let mut shown = false;
    let mut all = true;
    for (key, pane, name) in [
        ("screen", "Privacy_ScreenCapture", "Screen Recording"),
        ("accessibility", "Privacy_Accessibility", "Accessibility"),
    ] {
        if grants(vm)?[key] == true {
            println!("✓ {name} is granted");
            continue;
        }
        vm.sh(&format!(
            "# hq:pane\n/usr/bin/open 'x-apple.systempreferences:com.apple.preference.security?{pane}' && /usr/bin/open -R {}",
            render::quote(LAUNCHER)
        ))?;
        if !shown {
            host::show("open", &[&format!("vnc://admin@{}", vm.ip)])?;
            println!("  Log in as admin; `hyperhq mac password` prints the password.");
            shown = true;
        }
        println!(
            "→ {name}, in the VM: if HyperHQ Runner is in the list already, remove it (−) first (an old entry\n\
             \x20 looks switched on and does not count). Drag it from the Finder window into the list, switch it\n\
             \x20 on, and click Allow if macOS asks."
        );
        let granted = host::wait(name, host.grant_timeout, || grants(vm).is_ok_and(|g| g[key] == true));
        if granted.is_err() {
            println!("! {name} is still missing");
            all = false;
        }
    }
    println!(
        "If Xcode in the VM asks about \"External Agent Access\", choose \"Never\": Xcode runs outside a run's\n\
         sandbox. macOS may also ask once whether HyperHQ Runner may bypass the window picker: Allow."
    );
    Ok(all)
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_download_must_match_the_registrys_checksum() {
        // sha512 of "abc"
        let abc = "sha512-3a81oZNherrMQXNJriBBMRLm+k6JqX6iCp7u5ktV05ohkpkqJ0/BqDa6PCOj/uu9RU1EI2Q86A4qmslPpUyknw==";
        super::check_integrity(b"abc", abc).unwrap();
        assert!(super::check_integrity(b"abd", abc).is_err());
    }
}
