//! Static musl builds of `olo-diskbackup-host` (`x86_64` and `aarch64`)
//! carried in Olo Rex Client and deployed directly to Rex hosts so each host
//! backs up straight to cloud storage without routing through the desktop.

use std::path::{Path, PathBuf};
use std::process::Command;

#[path = "../../tools/carried.rs"]
mod carried;

const HOSTS: [(&str, &str, &str); 2] = [("x86_64-unknown-linux-musl", "x86_64-linux-musl", "x86_64"), ("aarch64-unknown-linux-musl", "aarch64-linux-musl", "aarch64")];

fn main() {
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(2).unwrap().to_owned();
    for changed in [
        "crates/diskbackup/src",
        "crates/diskbackup/Cargo.toml",
        "crates/files/src",
        "crates/files/Cargo.toml",
        "crates/google/src",
        "crates/google/Cargo.toml",
        "crates/pqc/src",
        "crates/pqc/Cargo.toml",
        "crates/net/src",
        "crates/sync/src",
        "crates/protocol/src",
        "crates/xdg/src",
        "Cargo.lock",
        "rust-toolchain.toml",
    ] {
        println!("cargo:rerun-if-changed={}", root.join(changed).display());
    }
    println!("cargo:rerun-if-env-changed=OLO_DISKBACKUP_HOST_SKIP");
    let profile = out.ancestors().find(|dir| dir.file_name().is_some_and(|name| name == "build")).and_then(Path::parent).unwrap_or(&out);
    let target = profile.parent().unwrap_or(profile).join("diskbackup-host");
    let skip = std::env::var_os("OLO_DISKBACKUP_HOST_SKIP").is_some();
    let zig = !skip && Command::new("zig").arg("version").output().is_ok_and(|o| o.status.success());
    if !zig && !skip {
        println!("cargo:warning=zig isn't installed (`dnf install zig`): Olo Rex Client is built without DiskBackup's program for Rex hosts");
    }
    let mut id = 0xcbf29ce484222325u64;
    for (triple, zig_target, name) in HOSTS {
        let carried = out.join(format!("olo-diskbackup-host-{name}"));
        let bytes = if zig { build(&root, &target, &out, triple, zig_target) } else { Vec::new() };
        for byte in &bytes {
            id = (id ^ u64::from(*byte)).wrapping_mul(0x100000001b3);
        }
        carried::publish(&carried, "OLO_DISKBACKUP_HOST", name, &bytes);
    }
    println!("cargo:rustc-env=OLO_DISKBACKUP_HOST_ID={id:016x}");
}

fn wrappers(out: &Path, zig_target: &str) -> std::io::Result<(PathBuf, PathBuf)> {
    use std::os::unix::fs::PermissionsExt;
    let (cc, ar) = (out.join(format!("zcc-{zig_target}")), out.join(format!("zar-{zig_target}")));
    let script = format!("#!/bin/sh\nfor a in \"$@\"; do shift; case \"$a\" in --target=*) ;; *) set -- \"$@\" \"$a\";; esac; done\nexec zig cc -target {zig_target} -fno-sanitize=undefined \"$@\"\n");
    std::fs::write(&cc, script)?;
    std::fs::write(&ar, "#!/bin/sh\nexec zig ar \"$@\"\n")?;
    for file in [&cc, &ar] {
        std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o755))?;
    }
    Ok((cc, ar))
}

fn build(root: &Path, target: &Path, out: &Path, triple: &str, zig_target: &str) -> Vec<u8> {
    let (cc, ar) = wrappers(out, zig_target).unwrap_or_else(|e| panic!("couldn't prepare Zig for olo-diskbackup on {triple}: {e}"));
    let mut cargo = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()));
    cargo
        .current_dir(root)
        .args(["build", "--release", "--locked", "-p", "olo-diskbackup", "--no-default-features", "--features", "host-bin", "--bin", "olo-diskbackup-host", "--target", triple, "--target-dir"])
        .arg(target);
    for (name, _) in std::env::vars() {
        if name == "RUSTFLAGS"
            || name == "CARGO_TARGET_DIR"
            || name == "CARGO_BUILD_TARGET"
            || name == "CC"
            || name == "CFLAGS"
            || name == "AR"
            || name.starts_with("CARGO_PROFILE_")
            || name.starts_with("CARGO_CFG_")
            || name.starts_with("CARGO_FEATURE_")
        {
            cargo.env_remove(name);
        }
    }
    let mut flags = vec!["-Clinker=rust-lld".to_owned(), format!("--remap-path-prefix={}=/olo", root.display())];
    for (var, named) in [("HOME", "/home"), ("CARGO_HOME", "/cargo"), ("RUSTUP_HOME", "/rustup")] {
        if let Some(dir) = std::env::var_os(var).filter(|dir| !dir.is_empty()) {
            flags.push(format!("--remap-path-prefix={}={named}", Path::new(&dir).display()));
        }
    }
    let under = triple.replace('-', "_");
    cargo
        .env("CARGO_ENCODED_RUSTFLAGS", flags.join("\x1f"))
        .env("CARGO_RESOLVER_FEATURE_UNIFICATION", "selected")
        .env(format!("CC_{under}"), &cc)
        .env(format!("AR_{under}"), &ar)
        .env(format!("CFLAGS_{under}"), format!("-ffile-prefix-map={}=/olo", root.display()))
        .env("CARGO_PROFILE_RELEASE_DEBUG", "0")
        .env("CARGO_PROFILE_RELEASE_STRIP", "symbols");
    carried::build(&mut cargo, "olo-diskbackup", triple, &target.join(triple).join("release/olo-diskbackup-host"))
}
