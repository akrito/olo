//! Token pooling for Claude Code and Codex: several subscriptions' sign-ins
//! kept sealed, and a loopback gateway the clients are pointed at that
//! spends whichever account's quota expires soonest first, refreshing
//! sign-ins and reading quota as it goes. Usage is counted from the
//! providers' reports; what is asked and answered is never kept.

#[cfg(test)]
#[path = "../../../tools/dev/test_dir.rs"]
mod test_dir;

pub mod activity;
pub mod authority;
pub mod capture;
pub mod clients;
pub mod codex_daemon;
pub mod drain;
pub mod gateway;
pub mod hello;
pub mod host;
pub mod import;
pub mod intercept;
pub mod likeness;
pub mod meters;
pub mod model;
pub mod ownership;
pub mod peer;
pub mod replacement;
pub mod relay;
pub mod running;
pub mod schedule;
pub mod signin;
pub mod socket;
pub mod store;
pub mod told;
pub mod upstream;
pub mod websignin;
