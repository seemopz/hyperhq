//! What the client writes and picks, without touching anything (tested on every platform).

use anyhow::{Context, bail};

pub const TART_VERSION: &str = "2.42.0";
pub const TART_URL: &str = "https://github.com/openai/tart/releases/download/2.42.0/tart.tar.gz";
pub const TART_SHA256: &str = "a95dda214b5f676298430d665a8174992e6b300dd20c653385b60481ae819ddf";
pub const SOFTNET_URL: &str = "https://github.com/openai/softnet/releases/download/0.26.0/softnet.tar.gz";
pub const SOFTNET_SHA256: &str = "8469759f9cdfaaba52a150b629877985129308461702bc074c3ad7727837db82";
/// Softnet runs as root through a sudo rule, so its folder and file belong to root.
pub const SOFTNET_DIR: &str = "/usr/local/libexec/hyperhq";
pub const SUDOERS: &str = "/etc/sudoers.d/hyperhq-softnet";
/// Free space a VM needs on top of its image.
pub const SPARE_GB: u64 = 20;

/// A word for a POSIX shell.
pub fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// The pinned image for this Mac's macOS: a guest newer than the host is not assumed to work.
pub fn image(choice: &str, host_major: u32) -> anyhow::Result<String> {
    let reference = match (choice, host_major) {
        ("xcode", 27..) => "macos-golden-gate-xcode:27.2",
        ("xcode", 26) => "macos-tahoe-xcode:26.5",
        ("base", 27..) => {
            "macos-golden-gate-base@sha256:4859ea9483a1f6e377301f23a5243798044266a373fc36635e9dcd045e09292f"
        }
        ("base", 26) => "macos-tahoe-base@sha256:65c3133a633fda8753cf1f71f2d55727792d534a2125b0032466563dcc8e58fd",
        ("xcode" | "base", _) => bail!("this needs macOS 26 or newer"),
        _ => bail!("the image is `xcode` or `base`, not {choice:?}"),
    };
    Ok(format!("ghcr.io/cirruslabs/{reference}"))
}

pub fn is_xcode(image: &str) -> bool {
    image.contains("-xcode")
}

/// What the image takes on disk, in GB.
pub fn image_gb(image: &str) -> u64 {
    if is_xcode(image) { 94 } else { 50 }
}

/// CPUs and memory (GB) of a new VM: half of the Mac's, at least 4 and 8.
pub fn size(ncpu: u32, mem_bytes: u64) -> (u32, u32) {
    ((ncpu / 2).max(4), ((mem_bytes >> 31) as u32).max(8))
}

/// The server's base URL as the runner and its helper use it.
pub fn server_url(url: &str, allow_http: bool) -> anyhow::Result<String> {
    let parsed = reqwest::Url::parse(url).with_context(|| format!("not an address: {url:?}"))?;
    match parsed.scheme() {
        "https" => {}
        "http" if allow_http => {}
        "http" => bail!("{url}: only https (tokens and the password would go in the clear)"),
        other => bail!("{url}: not {other}"),
    }
    anyhow::ensure!(
        parsed.host_str().is_some()
            && parsed.username().is_empty()
            && parsed.password().is_none()
            && parsed.query().is_none()
            && parsed.fragment().is_none(),
        "{url}: give the server's address only"
    );
    Ok(parsed.as_str().trim_end_matches('/').to_owned())
}

fn xml(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

pub fn agent_label(vm: &str) -> String {
    format!("dev.hyperhq.vm.{vm}")
}

/// The owner's LaunchAgent that runs the VM. `softnet_allow`: with the filter, what the VM may
/// reach besides the internet. No `KeepAlive`: a VM that was shut down or suspended stays so.
pub fn launch_agent(vm: &str, tart: &str, log: &str, softnet_allow: Option<&[String]>, window: bool) -> String {
    // No shared clipboard: a run could read what the owner copies on the Mac.
    let mut args: Vec<String> = [tart, "run", vm, "--suspendable", "--no-clipboard"]
        .map(str::to_owned)
        .into();
    if !window {
        args.push("--no-graphics".to_owned());
    }
    let mut path = "/usr/bin:/bin:/usr/sbin:/sbin".to_owned();
    if let Some(allow) = softnet_allow {
        args.push("--net-softnet-allow".to_owned());
        args.push(allow.join(","));
        path = format!("{SOFTNET_DIR}:{path}");
    }
    let args: String = args
        .iter()
        .map(|a| format!("\t\t<string>{}</string>\n", xml(a)))
        .collect();
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>Label</key>
	<string>{label}</string>
	<key>ProgramArguments</key>
	<array>
{args}	</array>
	<key>EnvironmentVariables</key>
	<dict>
		<key>PATH</key>
		<string>{path}</string>
	</dict>
	<key>RunAtLoad</key>
	<true/>
	<key>StandardOutPath</key>
	<string>{log}</string>
	<key>StandardErrorPath</key>
	<string>{log}</string>
</dict>
</plist>
"#,
        label = agent_label(vm),
        log = xml(log),
    )
}

/// Lets `user` start the root-owned Softnet as root without a password, and nothing else. Softnet
/// runs itself again through `sudo -n --preserve-env=…`, so those two variables are kept.
pub fn sudoers(user: &str) -> anyhow::Result<String> {
    anyhow::ensure!(
        !user.is_empty() && user.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c)),
        "cannot write a sudo rule for the user {user:?}"
    );
    let softnet = format!("{SOFTNET_DIR}/softnet");
    Ok(format!(
        "# HyperHQ: the network filter of the runner VM (`hyperhq mac setup`).\n\
         {user} ALL=(root) NOPASSWD: {softnet}\n\
         Defaults!{softnet} env_keep += \"SENTRY_DSN CIRRUS_SENTRY_TAGS\"\n"
    ))
}

fn toml_string(s: &str) -> String {
    toml::Value::String(s.to_owned()).to_string()
}

pub fn runner_toml(server: &str) -> String {
    format!("server = {}\ncleanup = true\n", toml_string(server))
}

pub fn root_toml(server: &str) -> String {
    let http = if server.starts_with("http://") {
        "allow_http = true\n"
    } else {
        ""
    };
    format!("server = {}\nuser = \"admin\"\n{http}", toml_string(server))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_quoted_word_stays_one_word() {
        let word = "a 'b' $(c) \\d";
        let out = std::process::Command::new("sh")
            .args(["-c", &format!("printf %s {}", quote(word))])
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), word);
    }

    #[test]
    fn the_image_follows_the_macs_macos() {
        assert_eq!(
            image("xcode", 27).unwrap(),
            "ghcr.io/cirruslabs/macos-golden-gate-xcode:27.2"
        );
        assert_eq!(image("xcode", 26).unwrap(), "ghcr.io/cirruslabs/macos-tahoe-xcode:26.5");
        assert!(image("base", 27).unwrap().contains("golden-gate-base@sha256:"));
        assert!(image("xcode", 15).is_err());
        assert!(image("vanilla", 27).is_err());
    }

    #[test]
    fn a_vm_gets_half_the_mac_but_not_too_little() {
        assert_eq!(size(10, 24 << 30), (5, 12));
        assert_eq!(size(4, 8 << 30), (4, 8));
    }

    #[test]
    fn only_https_unless_allowed_and_nothing_else_in_the_address() {
        assert_eq!(server_url("https://hq.example/", false).unwrap(), "https://hq.example");
        assert!(server_url("http://hq.example", false).is_err());
        assert_eq!(
            server_url("http://hq.example:8470", true).unwrap(),
            "http://hq.example:8470"
        );
        for bad in [
            "https://u:p@hq.example",
            "https://hq.example/?a=1",
            "file:///etc",
            "hq.example",
        ] {
            assert!(server_url(bad, true).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_agent_runs_the_vm_headless_with_the_filter_first_in_path() {
        let allow = ["100.1.2.3/32".to_owned(), "100.100.100.100/32".to_owned()];
        let p = launch_agent("hq", "/Users/a/.local/bin/tart", "/tmp/a&b.log", Some(&allow), false);
        assert!(
            p.contains("<string>--no-graphics</string>")
                && p.contains("<string>--suspendable</string>")
                && p.contains("<string>--no-clipboard</string>"),
            "{p}"
        );
        assert!(
            p.contains("<string>--net-softnet-allow</string>\n\t\t<string>100.1.2.3/32,100.100.100.100/32</string>")
        );
        assert!(p.contains("<string>/usr/local/libexec/hyperhq:/usr/bin:"));
        assert!(p.contains("a&amp;b.log") && !p.contains("KeepAlive"));
        let p = launch_agent("hq", "tart", "log", None, true);
        assert!(
            !p.contains("softnet") && !p.contains("libexec") && !p.contains("--no-graphics"),
            "{p}"
        );
    }

    #[test]
    fn the_sudo_rule_names_softnet_and_nothing_else() {
        let r = sudoers("sam.doe").unwrap();
        assert!(
            r.contains("sam.doe ALL=(root) NOPASSWD: /usr/local/libexec/hyperhq/softnet\n"),
            "{r}"
        );
        assert!(!r.contains("SETENV"));
        assert!(sudoers("a ALL=(ALL) ALL").is_err());
        assert!(sudoers("").is_err());
    }

    #[test]
    fn the_runners_files_clean_up_and_allow_http_only_for_an_http_server() {
        assert_eq!(
            runner_toml("https://hq.example"),
            "server = \"https://hq.example\"\ncleanup = true\n"
        );
        assert!(!root_toml("https://hq.example").contains("allow_http"));
        assert!(root_toml("http://10.0.0.1").contains("allow_http = true"));
    }
}
