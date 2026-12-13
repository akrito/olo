//! `olo-armadad` multicall host binary:
//! - When invoked as `oa` (via symlink), executes the `oa` CLI directly.
//! - When invoked as `olo-armadad daemon` (or with no args), starts the host daemon.
//! - Otherwise dispatches any `oa` / `quic-bridge` / `setup-host` subcommand.

use std::path::Path;

fn main() -> std::process::ExitCode {
    // (The first program of each run the daemon starts: nothing else is set up first, and it
    // forks before any thread is started. `sandbox-init`: its name to a daemon from before
    // ARMADA-HOST-15 (2026-12-08), while the host is updated in place.)
    let mut first = std::env::args().skip(1);
    if matches!(first.next().as_deref(), Some("agent-init" | "sandbox-init")) {
        let rest: Vec<String> = first.collect();
        std::process::exit(olo_armada_pty::init::main(&rest));
    }
    olo_crash::install();
    tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::from_default_env().add_directive("olo_armada=info".parse().unwrap())).with_writer(std::io::stderr).init();

    let mut raw_args = std::env::args();
    let argv0 = raw_args.next().unwrap_or_default();
    let args: Vec<String> = raw_args.collect();

    if args == ["--account-pool-revision"] {
        use olo_armada_proto::handover;
        return handover::report_accounts(handover::ACCOUNT_DAEMON);
    }
    let invoked_as_oa = Path::new(&argv0).file_name().and_then(|n| n.to_str()).is_some_and(|n| n == "oa");

    let code = if invoked_as_oa {
        olo_armadad::cli::run_from_args(args)
    } else if args.is_empty() {
        olo_armadad::cli::run_from_args(vec!["daemon".into()])
    } else {
        olo_armadad::cli::run_from_args(args)
    };
    std::process::exit(code);
}
