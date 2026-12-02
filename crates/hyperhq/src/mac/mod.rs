//! `hyperhq mac`: the client on the owner's Mac that sets up the macOS VM agents run in, opens its
//! screen and looks after it (mac remote runner design 2026-11-20, slice S6).
//!
//! Host tools are called by bare name (and Tart as `~/.local/bin/tart`), so the tests put fakes in
//! their place. In the VM, only absolute system paths are used.

mod control;
mod guest;
mod host;
mod pair;
pub mod render;
mod setup;

use std::path::PathBuf;

use clap::{Args, Subcommand};

#[derive(Args, Debug, Clone)]
pub struct Opts {
    /// The VM's name.
    #[arg(long, global = true, default_value = "hyperhq")]
    vm: String,
    /// The folder with what goes into the VM (default: the folder of this program).
    #[arg(long, global = true, hide = true)]
    files: Option<PathBuf>,
    /// How long to wait for each privacy grant, in seconds.
    #[arg(long, global = true, hide = true, default_value_t = 600)]
    grant_timeout: u64,
}

#[derive(Args, Debug, Default, Clone)]
pub struct SetupArgs {
    /// HyperHQ's address, e.g. https://hyperhq.example.ts.net (needed the first time).
    #[arg(long)]
    server: Option<String>,
    /// `xcode` (the default) or `base`.
    #[arg(long)]
    image: Option<String>,
    /// CPUs of a new VM (default: half of the Mac's, at least 4).
    #[arg(long)]
    cpu: Option<u32>,
    /// Memory of a new VM in GB (default: half of the Mac's, at least 8).
    #[arg(long)]
    memory: Option<u32>,
    /// Accept an `http://` server (a test server only: tokens go in the clear).
    #[arg(long)]
    allow_http: bool,
}

#[derive(Subcommand, Debug, Clone)]
pub enum Cmd {
    /// Create and configure the VM, install the runner in it and pair it. Run again to continue.
    Setup(SetupArgs),
    /// Mark the VM as in use and open its screen.
    Open {
        /// Restart the VM with Tart's own window instead of Screen Sharing.
        #[arg(long)]
        window: bool,
    },
    /// Start the VM (also resumes a paused one).
    Start,
    /// Shut the VM down from inside.
    Stop,
    /// Suspend the VM.
    Pause,
    /// The VM, the runner, the root helper and the current runs.
    Status,
    /// Print the VM's password (for Screen Sharing).
    Password,
    /// Delete the VM and set it up again from the image.
    Reset,
    /// Install this version's runner and the pinned CLI into the VM.
    Upgrade {
        /// Move to another image (`xcode`, `base` or a full reference). This is a reset.
        #[arg(long)]
        image: Option<String>,
    },
    /// Delete the VM and what belongs to it.
    Remove {
        /// Also the pulled image, the client's Tart and Softnet.
        #[arg(long)]
        all: bool,
    },
}

pub async fn run(cmd: Cmd, opts: Opts) -> anyhow::Result<()> {
    anyhow::ensure!(cfg!(target_os = "macos"), "hyperhq mac runs on a Mac only");
    let mut host = host::Host::open(opts)?;
    match cmd {
        Cmd::Setup(args) => setup::setup(&mut host, &args).await,
        Cmd::Open { window } => control::open(&host, window),
        Cmd::Start => control::start(&host),
        Cmd::Stop => control::stop(&host),
        Cmd::Pause => control::pause(&host),
        Cmd::Status => control::status(&host),
        Cmd::Password => control::password(&host),
        Cmd::Reset => control::reset(&mut host, None).await,
        Cmd::Upgrade { image } => match image {
            Some(image) => control::reset(&mut host, Some(&image)).await,
            None => control::upgrade(&host).await,
        },
        Cmd::Remove { all } => control::remove(&host, all),
    }
}
