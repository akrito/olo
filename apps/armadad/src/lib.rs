pub mod cli;
pub mod cli_wait;
mod harness_cmd;
pub mod file_cmd;
pub mod handoff;
pub mod job_cmd;
pub mod pin_cmd;
pub mod pin_file_cmd;
pub mod prune_cmd;
pub mod provision;
pub mod quic_server;
pub mod server;
mod status;
pub mod stdio_bridge;
mod vault_service;
#[cfg(test)]
mod test_dir;

#[cfg(test)]
#[path = "../../../crates/armada-proto/tests/starts/read.rs"]
mod starts_read;

#[cfg(test)]
mod tests {
    /// Every program the daemon starts is made by `fds::command`, which closes in the child
    /// what the daemon has open (its doc says why), read in this crate's own sources: a
    /// program started otherwise fails here, not as a terminal held open or the people's
    /// socket kept by a job after an update.
    /// (Those here: the daemon's own exec of its next build, which keeps open what it hands
    /// that build (`handoff`); and the `oa` command's, run in its own process, never the
    /// daemon's (`job_cmd`: a command run holding a slot, which takes what its shell gave it;
    /// `provision`: setting a host up).)
    #[test]
    fn every_program_the_daemon_starts_is_made_by_fds_command() {
        let found = crate::starts_read::starts_otherwise(std::path::Path::new(env!("CARGO_MANIFEST_DIR")));
        assert_eq!(found, [
            "src/handoff.rs: libc::execve(argv_ptrs[0], argv_ptrs.as_ptr(), envp_ptrs.as_ptr());",
            "src/handoff.rs: libc::fexecve(file.as_raw_fd(), argv_ptrs.as_ptr(), envp_ptrs.as_ptr());",
            "src/job_cmd.rs: let mut command = std::process::Command::new(&cmd[0]);",
            "src/job_cmd.rs: let status = std::process::Command::new(&cmd[0]).args(&cmd[1..]).status();",
            "src/provision.rs: let exists = Command::new(\"id\").arg(user).status().is_ok_and(|s| s.success());",
            "src/provision.rs: let mut child = Command::new(\"sudo\").args(args).stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() }).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| format!(\"sudo: {e}\"))?;",
        ], "a program started other than by `olo_armada_proto::fds::command`");
    }

    /// No other crate of the workspace's that the daemon links (each a path dependency of
    /// its own or of one it links, read from their Cargo.toml) starts a program: the four
    /// that may read their own sources (`every_program_the_daemon_starts_is_made_by_fds_command`
    /// in each); any other that comes to start one is read there too, or named with why.
    #[test]
    fn no_other_crate_the_daemon_links_starts_a_program() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap();
        let read = |dir: &std::path::Path| -> toml::Table { toml::from_str(&std::fs::read_to_string(dir.join("Cargo.toml")).unwrap()).unwrap() };
        let workspace = read(&root);
        let shared = workspace.get("workspace").and_then(|w| w.get("dependencies")).and_then(|d| d.as_table()).cloned().unwrap_or_default();
        // (What a crate links: its dependencies, its machines' own too, never those of its
        // tests or its build script.)
        let linked = |dir: &std::path::Path| -> Vec<std::path::PathBuf> {
            let manifest = read(dir);
            let machines = manifest.get("target").and_then(|t| t.as_table()).into_iter().flat_map(|t| t.values()).filter_map(|m| m.get("dependencies"));
            manifest
                .get("dependencies")
                .into_iter()
                .chain(machines)
                .filter_map(|d| d.as_table())
                .flat_map(|d| d.iter())
                .filter_map(|(name, how)| {
                    let path = |t: &toml::Value| t.get("path").and_then(|p| p.as_str()).map(str::to_owned);
                    match how.get("workspace").and_then(|w| w.as_bool()) {
                        Some(true) => shared.get(name).and_then(path).map(|p| root.join(p)),
                        _ => path(how).map(|p| dir.join(p)),
                    }
                })
                .filter_map(|p| p.canonicalize().ok())
                .collect()
        };
        let reads_its_own = ["crates/armada-proto", "crates/armada-core", "crates/armada-pty", "apps/armadad"].map(|d| root.join(d));
        let (mut seen, mut next) = (std::collections::BTreeSet::new(), vec![root.join("apps/armadad")]);
        while let Some(dir) = next.pop() {
            for found in linked(&dir) {
                if seen.insert(found.clone()) {
                    next.push(found);
                }
            }
        }
        let others: Vec<_> = seen.iter().filter(|d| !reads_its_own.contains(d)).collect();
        assert!(others.len() >= 5, "the crates the daemon links weren't found: {others:?}");
        for dir in others {
            let found = crate::starts_read::starts_otherwise(dir);
            assert!(found.is_empty(), "{} (linked into the daemon) starts a program other than by `olo_armada_proto::fds::command`: {found:?}", dir.display());
        }
    }
}
