/// The version this binary reports (`--version`, the web UI's reload hint). A release build is the
/// crate version; CI builds of a pull request set `HYPERHQ_VERSION` to `<crate version>+pr<n>.<sha>`,
/// so `hyperhq-update --pr` and the way back to a release always swap the binary.
pub const VERSION: &str = match option_env!("HYPERHQ_VERSION") {
    Some(v) => v,
    None => env!("CARGO_PKG_VERSION"),
};

pub mod adapter;
pub mod auth;
pub mod cli;
pub mod config;
pub mod db;
pub mod directory;
pub mod front;
pub mod ldap;
pub mod mac;
pub mod mcp_stdio;
pub mod notify;
pub mod notify_settings;
pub mod ops;
pub mod run;
pub mod runner;
pub mod sdnotify;
pub mod setup;
pub mod stream;
pub mod system;
pub mod telegram;
pub mod uds;
pub mod worker;
