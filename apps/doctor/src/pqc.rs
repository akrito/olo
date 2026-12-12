//! OS-level post-quantum cryptography (CNSA 2.0) audit, automated reversible
//! system upgrades, and guided key/tunnel migration helpers for Olo Doctor.
//!
//! Olo's own transports, vaults, backups, Secret Service, and keyring prompts
//! automatically migrate to post-quantum cryptography on upgrade (see
//! [`olo_pqc`]). This module inspects the surrounding Linux / Fedora OS layer
//! (system crypto policies, OpenSSH client & server, `systemd-resolved`
//! DNS-over-TLS, Chrome/Chromium managed PQ policy, local SSH keys,
//! WireGuard pre-shared keys, and LUKS encryption cipher strength) and reports
//! findings in Olo Doctor's standard [`Report`] as well as structured data for
//! the interactive Post-Quantum Transition Wizard ([`crate::pqc_wizard`]) and
//! `olo-doctor --pqc-audit`.

use std::{
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
};

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::{
    checks::{Finding, Fine, Fix, Report, Roots, Severity},
    fix::{Step, UnitAction},
};

/// Drop-in configs installed by Olo Doctor's OS-level PQC upgrades.
pub const SSH_CLIENT_PQC_PATH: &str = "/etc/ssh/ssh_config.d/05-olo-pqc.conf";
pub const SSH_SERVER_PQC_PATH: &str = "/etc/ssh/sshd_config.d/05-olo-pqc.conf";
pub const RESOLVED_DNS_TLS_PATH: &str = "/etc/systemd/resolved.conf.d/60-olo-pqc-dns.conf";
pub const CHROME_PQC_POLICY_PATH: &str = "/etc/opt/chrome/policies/managed/50-olo-pqc.json";
pub const CHROMIUM_PQC_POLICY_PATH: &str = "/etc/chromium/policies/managed/50-olo-pqc.json";

/// OpenSSH client drop-in (used only when the OS's own crypto policy does not
/// already put ML-KEM first): prefers FIPS 203 ML-KEM hybrid key exchange and
/// 256-bit AEAD ciphers first, while preserving classical KEX, 128-bit cipher,
/// and 2048-bit RSA compatibility so older servers and keys are never blocked.
pub const SSH_CLIENT_PQC_CONF: &str = "\
# Managed by Olo Doctor: Post-Quantum OpenSSH client preferences (non-blocking).
# Prefers FIPS 203 ML-KEM hybrid key exchange and 256-bit AEAD ciphers first,
# while keeping classical KEX, 128-bit cipher, and 2048-bit RSA compatibility.
KexAlgorithms mlkem768x25519-sha256,mlkem1024nistp384-sha384,mlkem768nistp256-sha256,sntrup761x25519-sha512,sntrup761x25519-sha512@openssh.com,curve25519-sha256,curve25519-sha256@libssh.org,ecdh-sha2-nistp256,ecdh-sha2-nistp384,ecdh-sha2-nistp521,diffie-hellman-group-exchange-sha256,diffie-hellman-group16-sha512,diffie-hellman-group14-sha256
Ciphers chacha20-poly1305@openssh.com,aes256-gcm@openssh.com,aes256-ctr,aes128-gcm@openssh.com,aes128-ctr
MACs hmac-sha2-512-etm@openssh.com,hmac-sha2-256-etm@openssh.com,hmac-sha2-512,hmac-sha2-256
";

/// OpenSSH server drop-in (validated with `sshd -t` before restarting `sshd`;
/// non-blocking so older clients and 2048-bit RSA keys continue to work).
pub const SSH_SERVER_PQC_CONF: &str = "\
# Managed by Olo Doctor: Post-Quantum OpenSSH server preferences (non-blocking).
KexAlgorithms mlkem768x25519-sha256,mlkem1024nistp384-sha384,mlkem768nistp256-sha256,sntrup761x25519-sha512,sntrup761x25519-sha512@openssh.com,curve25519-sha256,curve25519-sha256@libssh.org,ecdh-sha2-nistp256,ecdh-sha2-nistp384,ecdh-sha2-nistp521,diffie-hellman-group-exchange-sha256,diffie-hellman-group16-sha512,diffie-hellman-group14-sha256
Ciphers chacha20-poly1305@openssh.com,aes256-gcm@openssh.com,aes256-ctr,aes128-gcm@openssh.com,aes128-ctr
MACs hmac-sha2-512-etm@openssh.com,hmac-sha2-256-etm@openssh.com,hmac-sha2-512,hmac-sha2-256
";

/// Opportunistic DNS-over-TLS for `systemd-resolved`: encrypts DNS queries
/// whenever the upstream resolver supports TLS, without breaking local LAN
/// resolvers or captive portals.
pub const RESOLVED_DNS_TLS_CONF: &str = "\
# Managed by Olo Doctor: encrypt DNS queries over TLS whenever supported.
[Resolve]
DNSOverTLS=opportunistic
";

/// Managed Chrome/Chromium policy enforcing Post-Quantum ML-KEM TLS key agreement.
pub const CHROME_PQC_POLICY_JSON: &str = "{\n  \"PostQuantumKeyAgreementEnabled\": true\n}\n";

/// A weak or legacy SSH key discovered in `~/.ssh`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WeakSshKey {
    pub path: String,
    pub algorithm: String,
    pub reason: String,
}

/// A WireGuard configuration lacking a 256-bit `PresharedKey` (standard
/// Curve25519 WireGuard without a PSK is vulnerable to Shor's algorithm).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WeakWireGuard {
    pub name: String,
    pub path: String,
    pub peers_missing_psk: usize,
}

/// A LUKS / dm-crypt volume using a 128-bit cipher or legacy LUKS1 header.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WeakLuks {
    pub name: String,
    pub detail: String,
}

/// One OS-level automated upgrade offered by Olo Doctor and the Transition Wizard.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OsUpgrade {
    pub id: String,
    pub severity: Severity,
    pub title: String,
    pub summary: String,
    pub detail: String,
    pub fix: Fix,
}

/// One already-protected layer shown in the verification summary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProtectedLayer {
    pub name: String,
    pub detail: String,
}

/// Complete structured PQC audit of Olo + the host OS (used by Doctor checks,
/// the interactive Transition Wizard, and `olo-doctor --pqc-audit`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PqcAudit {
    /// Olo's own built-in layers (automatically active on upgrade).
    pub olo_protected: Vec<ProtectedLayer>,
    /// OS-level layers that are already hardened.
    pub os_protected: Vec<ProtectedLayer>,
    /// OS-level automated upgrades Doctor can apply with one click (and Undo).
    pub os_upgrades: Vec<OsUpgrade>,
    /// Local SSH keys needing user-guided rotation (DSA or RSA < 3072 bits).
    pub weak_ssh_keys: Vec<WeakSshKey>,
    /// User `~/.ssh/config` classical-only `KexAlgorithms` override, if any.
    pub user_ssh_kex_override: Option<String>,
    /// WireGuard tunnels missing a 256-bit `PresharedKey`.
    pub weak_wireguard: Vec<WeakWireGuard>,
    /// LUKS / dm-crypt volumes using < 256-bit effective cipher strength.
    pub weak_luks: Vec<WeakLuks>,
    /// External hardware/protocol standards that cannot be changed unilaterally.
    pub external_standards: Vec<ProtectedLayer>,
}

impl PqcAudit {
    pub fn has_manual_items(&self) -> bool {
        !self.weak_ssh_keys.is_empty() || self.user_ssh_kex_override.is_some() || !self.weak_wireguard.is_empty() || !self.weak_luks.is_empty()
    }
}

/// Built-in Olo post-quantum layers (always active automatically after upgrade).
pub fn olo_builtin_layers() -> Vec<ProtectedLayer> {
    vec![
        ProtectedLayer {
            name: "HTTPS, Mail, Calendar & Updates (TLS 1.3)".into(),
            detail: "Hybrid X25519MLKEM768 key exchange preferred first with 256-bit AES-256-GCM / ChaCha20-Poly1305 (aws-lc-rs; ring removed).".into(),
        },
        ProtectedLayer {
            name: "Olo Rex QUIC Host Link".into(),
            detail: "Strict CNSA 2.0: ML-KEM-1024 key exchange, NIST FIPS 204 ML-DSA-87 certificates, AES-256-GCM-SHA384, and SHA-384 pinning.".into(),
        },
        ProtectedLayer {
            name: "Olo Rex SSH Transport".into(),
            detail: "Hybrid mlkem768x25519-sha256 and 256-bit AEAD ciphers preferred first, with non-blocking fallback and warning notifications for older hosts or keys.".into(),
        },
        ProtectedLayer {
            name: "Secret Service & Keyring Prompts".into(),
            detail: "Pure-Rust FIPS 203 ML-KEM-1024 + HKDF-SHA-384 + 256-bit XChaCha20-Poly1305 on D-Bus (seamless fallback for external apps).".into(),
        },
        ProtectedLayer {
            name: "Vaults, Backups & Releases".into(),
            detail: "256-bit XChaCha20-Poly1305 + Argon2id across Passwords, Secrets, Token Pool, Preferences, and DiskBackup; SHA-512 release checksums.".into(),
        },
    ]
}

/// Third-party / hardware-fixed standards documented transparently in the audit.
pub fn external_standard_notes() -> Vec<ProtectedLayer> {
    vec![
        ProtectedLayer { name: "Apple AirPlay & AirPods BLE".into(), detail: "Fixed by Apple hardware protocols (HomeKit HAP X25519/Ed25519 and AES-128 RPA).".into() },
        ProtectedLayer {
            name: "FIDO2 / WebAuthn Passkeys".into(),
            detail: "Fixed by CTAP2 hardware keys and WebAuthn ES256 relying parties (local Olo FIDO seal uses 256-bit XChaCha20-Poly1305).".into(),
        },
        ProtectedLayer { name: "Chrome Extensions (CRX3) & Telegram".into(), detail: "Fixed by Chromium's CRX3 P-256 manifest format and Telegram's MTProto 2.0 servers.".into() },
        ProtectedLayer { name: "External libsecret Apps (Chrome, Slack)".into(), detail: "Olo Secrets accepts legacy DH sessions only when third-party clients cannot negotiate ML-KEM-1024.".into() },
    ]
}

/// Full PQC audit of Olo and the system under `roots`.
pub fn audit(roots: &Roots) -> PqcAudit {
    let mut a = PqcAudit { olo_protected: olo_builtin_layers(), external_standards: external_standard_notes(), ..PqcAudit::default() };
    let home = home_dir(roots);
    check_crypto_policy(roots, &mut a);
    check_openssh_client(roots, &home, &mut a);
    check_openssh_server(roots, &mut a);
    check_dns_tls(roots, &mut a);
    check_browser_policy(roots, &mut a);
    check_ssh_keys(&home, &mut a);
    check_wireguard(roots, &mut a);
    check_luks(roots, &mut a);
    a
}

/// Demo audit used when `OLO_DOCTOR_DEMO=pqc` so the Transition Wizard and
/// Doctor cards can be visually verified headlessly without modifying the host.
pub fn demo_audit() -> PqcAudit {
    PqcAudit {
        olo_protected: olo_builtin_layers(),
        os_protected: vec![
            ProtectedLayer {
                name: "System crypto policy is DEFAULT (post-quantum preferred)".into(),
                detail: "Prefers ML-KEM, ML-DSA, and 256-bit AEAD suites first with SHA-1 signatures disabled while staying compatible with 2048-bit public web certificates.".into(),
            },
            ProtectedLayer {
                name: "System OpenSSH client prefers post-quantum key exchange".into(),
                detail: "Fedora DEFAULT prioritizes mlkem768x25519-sha256 and 256-bit AEAD ciphers without blocking older servers or 2048-bit keys.".into(),
            },
        ],
        os_upgrades: vec![
            OsUpgrade {
                id: "pqc:openssh-client-strict".into(),
                severity: Severity::Problem,
                title: "OpenSSH client config blocks 2048-bit RSA keys and older servers".into(),
                summary: "Remove restrictive /etc/ssh/ssh_config.d/05-olo-pqc.conf so Fedora DEFAULT handles ML-KEM without blocking legacy keys or hosts.".into(),
                detail: "An earlier Olo Doctor SSH drop-in set RequiredRSASize 3072 and dropped 128-bit cipher fallbacks, which can lock you out of servers using 2048-bit RSA keys or older SSH daemons. Fedora's DEFAULT policy already puts mlkem768x25519-sha256 and 256-bit AEAD ciphers first without blocking weaker keys — Olo will warn via a notification when a weaker key or server is used instead.".into(),
                fix: Fix { label: "Unblock OpenSSH Client".into(), root: true, steps: vec![Step::RemoveFile { path: PathBuf::from(SSH_CLIENT_PQC_PATH) }] },
            },
            OsUpgrade {
                id: "pqc:dns-tls".into(),
                severity: Severity::Suggestion,
                title: "System DNS queries are sent unencrypted".into(),
                summary: "Enable opportunistic DNS-over-TLS in systemd-resolved (optional).".into(),
                detail: "systemd-resolved is running without DNS-over-TLS, leaving DNS lookups visible in plaintext on the network. Opportunistic DNS-over-TLS encrypts lookups whenever your DNS resolver supports TLS and falls back on local networks or captive portals.".into(),
                fix: Fix {
                    label: "Enable DNS-over-TLS".into(),
                    root: true,
                    steps: vec![
                        Step::WriteFile { path: PathBuf::from(RESOLVED_DNS_TLS_PATH), content: RESOLVED_DNS_TLS_CONF.into(), mode: 0o644 },
                        Step::Unit { name: "systemd-resolved.service".into(), action: UnitAction::Restart },
                    ],
                },
            },
        ],
        weak_ssh_keys: vec![WeakSshKey {
            path: "~/.ssh/id_rsa.pub".into(),
            algorithm: "RSA 2048-bit".into(),
            reason: "RSA-2048 still works (Olo warns rather than blocking), but falls below post-quantum transition guidance. Generate an Ed25519 replacement when ready.".into(),
        }],
        user_ssh_kex_override: None,
        weak_wireguard: vec![WeakWireGuard {
            name: "wg0".into(),
            path: "/etc/wireguard/wg0.conf".into(),
            peers_missing_psk: 1,
        }],
        weak_luks: Vec::new(),
        external_standards: external_standard_notes(),
    }
}

/// Run all OS-level PQC checks and populate Doctor's [`Report`].
pub fn check(roots: &Roots, report: &mut Report) {
    let a = audit(roots);
    let has_os_surface = !a.os_protected.is_empty() || !a.os_upgrades.is_empty() || a.has_manual_items() || roots.fs.join("etc/crypto-policies/config").exists() || roots.fs.join("etc/ssh").is_dir();
    if has_os_surface {
        report.fine.push(Fine {
            title: "Olo uses post-quantum encryption".into(),
            detail: "TLS 1.3 X25519MLKEM768 + 256-bit AEAD, Rex QUIC ML-KEM-1024 + ML-DSA-87, SSH mlkem768x25519-sha256, Secret Service & prompts ML-KEM-1024 + XChaCha20-Poly1305, and 256-bit vaults and backups.".into(),
        });
    }
    for layer in &a.os_protected {
        report.fine.push(Fine { title: layer.name.clone(), detail: layer.detail.clone() });
    }
    for u in a.os_upgrades {
        report.findings.push(Finding { id: u.id, severity: u.severity, title: u.title, detail: u.detail, fix: Some(u.fix) });
    }
    if !a.weak_ssh_keys.is_empty() {
        let names: Vec<String> = a.weak_ssh_keys.iter().map(|k| format!("{} ({})", k.path, k.algorithm)).collect();
        report.findings.push(Finding {
            id: "pqc:ssh-keys".into(),
            severity: Severity::Problem,
            title: if a.weak_ssh_keys.len() == 1 {
                "An SSH key uses a weak legacy algorithm".into()
            } else {
                format!("{} SSH keys use weak legacy algorithms", a.weak_ssh_keys.len())
            },
            detail: format!(
                "Found {}. Rotating an SSH key requires adding the new public key to GitHub and your servers before retiring the old one. Open the Post-Quantum Transition Wizard to generate a replacement Ed25519 key.",
                names.join(", ")
            ),
            fix: Some(Fix { label: "Open Transition Wizard…".into(), root: false, steps: vec![Step::OpenPqcWizard] }),
        });
    }
    if let Some(line) = &a.user_ssh_kex_override {
        report.findings.push(Finding {
            id: "pqc:ssh-user-kex".into(),
            severity: Severity::Problem,
            title: "Your ~/.ssh/config overrides SSH key exchange without post-quantum algorithms".into(),
            detail: format!("~/.ssh/config sets `{line}`, which blocks OpenSSH from negotiating mlkem768x25519-sha256. Remove that line or place mlkem768x25519-sha256 first."),
            fix: Some(Fix { label: "Open Transition Wizard…".into(), root: false, steps: vec![Step::OpenPqcWizard] }),
        });
    }
    if !a.weak_wireguard.is_empty() {
        let names: Vec<String> = a.weak_wireguard.iter().map(|w| w.name.clone()).collect();
        report.findings.push(Finding {
            id: "pqc:wireguard-psk".into(),
            severity: Severity::Problem,
            title: "WireGuard tunnel has no quantum-resistant pre-shared key".into(),
            detail: format!(
                "WireGuard ({}) relies on Curve25519 alone without a 256-bit PresharedKey, leaving recorded traffic vulnerable to quantum decryption. Adding a matching PresharedKey on both ends makes the tunnel post-quantum safe.",
                names.join(", ")
            ),
            fix: Some(Fix { label: "Open Transition Wizard…".into(), root: false, steps: vec![Step::OpenPqcWizard] }),
        });
    }
    if !a.weak_luks.is_empty() {
        let names: Vec<String> = a.weak_luks.iter().map(|l| format!("{} ({})", l.name, l.detail)).collect();
        report.findings.push(Finding {
            id: "pqc:luks".into(),
            severity: Severity::Problem,
            title: "Disk encryption uses a 128-bit cipher".into(),
            detail: format!(
                "Encrypted volume {} uses 128-bit effective symmetric strength (64-bit post-quantum Grover security). Back up with Olo DiskBackup first, then follow the Transition Wizard's offline AES-256-XTS re-encryption guide.",
                names.join(", ")
            ),
            fix: Some(Fix { label: "Open Transition Wizard…".into(), root: false, steps: vec![Step::OpenPqcWizard] }),
        });
    }
}

fn home_dir(roots: &Roots) -> PathBuf {
    // `roots.bin` is `<home>/.local/bin` (both in real scans and in `Roots` tests).
    roots.bin.parent().and_then(Path::parent).map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()))
}

fn check_crypto_policy(roots: &Roots, out: &mut PqcAudit) {
    let config_path = roots.fs.join("etc/crypto-policies/config");
    let Ok(raw) = std::fs::read_to_string(&config_path) else { return };
    let policy = raw.lines().map(str::trim).find(|l| !l.is_empty() && !l.starts_with('#')).unwrap_or("");
    if policy.is_empty() {
        return;
    }
    let upper = policy.to_ascii_uppercase();
    let has_no_pq = upper.split(':').any(|part| part == "NO-PQ");
    let base = upper.split(':').next().unwrap_or("");
    if has_no_pq || base == "LEGACY" {
        out.os_upgrades.push(OsUpgrade {
            id: "pqc:crypto-policy".into(),
            severity: Severity::Critical,
            title: format!("System crypto policy ({policy}) disables post-quantum or strong encryption"),
            summary: format!("Switch system crypto policy from {policy} to DEFAULT."),
            detail: format!(
                "The system crypto policy in /etc/crypto-policies/config is set to {policy}. This weakens or disables ML-KEM post-quantum key exchange and modern cipher preferences across OpenSSL, GnuTLS, NSS, and OpenSSH. Switching to DEFAULT restores post-quantum ML-KEM / ML-DSA and 256-bit AEAD priority system-wide without breaking 2048-bit web certificates, and can be undone from Olo Doctor."
            ),
            fix: Fix { label: "Set Policy to DEFAULT".into(), root: true, steps: vec![Step::SetCryptoPolicy { policy: "DEFAULT".into() }] },
        });
    } else if base == "FUTURE" {
        // Fix forward: earlier builds recommended FUTURE, which enforces
        // OpenSSL @SECLEVEL=3 (3072-bit RSA minimum) and breaks crates.io,
        // PyPI, 1Password, Slack, AWS, curl, cargo, pip, and git.
        out.os_upgrades.push(OsUpgrade {
            id: "pqc:crypto-policy-future".into(),
            severity: Severity::Problem,
            title: "System crypto policy (FUTURE) blocks 2048-bit web certificates".into(),
            summary: "Switch Fedora crypto policy from FUTURE back to DEFAULT (keeps ML-KEM & ML-DSA first without breaking developer tools).".into(),
            detail: "This computer uses Fedora's FUTURE crypto policy, which enforces OpenSSL @SECLEVEL=3 (3072-bit RSA minimum) and breaks everyday sites and tools that still serve 2048-bit TLS certificates (crates.io, PyPI, 1Password, Slack, AWS, cargo, pip, curl, git).\n\nFedora's DEFAULT policy already puts X25519MLKEM768, mlkem768x25519-sha256, ML-DSA, and 256-bit AEAD suites first with SHA-1 signatures disabled, without breaking web compatibility. Click Ignore if you intentionally want FUTURE.".into(),
            fix: Fix { label: "Switch to DEFAULT".into(), root: true, steps: vec![Step::SetCryptoPolicy { policy: "DEFAULT".into() }] },
        });
    } else if base == "DEFAULT" {
        out.os_protected.push(ProtectedLayer {
            name: format!("System crypto policy is {policy} (post-quantum preferred)"),
            detail: "Prefers ML-KEM, ML-DSA, and 256-bit AEAD suites first with SHA-1 signatures disabled while staying compatible with 2048-bit public web certificates.".into(),
        });
    } else if matches!(base, "FIPS" | "BSI") {
        out.os_protected.push(ProtectedLayer {
            name: format!("System crypto policy is {policy}"),
            detail: "Enforces strong ciphers and post-quantum ML-KEM / ML-DSA across OpenSSL, GnuTLS, NSS, and OpenSSH.".into(),
        });
    }
}

/// The key exchanges, ciphers and MACs the installed OpenSSH has
/// (`ssh -Q kex`, `cipher` and `mac`), or `None` where it can't be asked.
/// The drop-ins are written with only these: OpenSSH takes a name it
/// doesn't have in `KexAlgorithms` for a fatal mistake, not a preference to
/// pass over, and with one in `ssh_config.d` no `ssh`, `scp` or `git` over
/// SSH starts at all ("Bad SSH2 KexAlgorithms"; in `sshd_config.d`, no
/// connection is taken). Ubuntu 26.04's OpenSSH 10.2 has
/// `mlkem768x25519-sha256` and neither `mlkem1024nistp384-sha384` nor
/// `mlkem768nistp256-sha256` (Inferno, 2026-12-11: the nightly pull from
/// GitHub failed, and sshd refused its configuration at the next boot).
/// A `Roots` test gives the names in `etc/olo-doctor-ssh-q`.
fn openssh_names(roots: &Roots) -> Option<std::collections::HashSet<String>> {
    if let Ok(text) = std::fs::read_to_string(roots.fs.join("etc/olo-doctor-ssh-q")) {
        return Some(text.split_whitespace().map(str::to_owned).collect());
    }
    if roots.fs != Path::new("/") {
        return None;
    }
    let mut names = std::collections::HashSet::new();
    for what in ["kex", "cipher", "mac"] {
        let output = std::process::Command::new("ssh").args(["-Q", what]).output().ok().filter(|o| o.status.success())?;
        names.extend(String::from_utf8_lossy(&output.stdout).split_whitespace().map(str::to_owned));
    }
    (!names.is_empty()).then_some(names)
}

/// The names a line of an SSH configuration lists, if it is one of the
/// three lists the drop-ins set.
fn ssh_list(line: &str) -> Option<(&str, &str)> {
    let t = line.trim();
    ["KexAlgorithms", "Ciphers", "MACs"].into_iter().find_map(|key| {
        let rest = t.get(..key.len()).filter(|k| k.eq_ignore_ascii_case(key)).and(t.get(key.len()..))?;
        rest.starts_with(|c: char| c.is_whitespace() || c == '=').then(|| (key, rest.trim_start_matches(|c: char| c.is_whitespace() || c == '=')))
    })
}

/// `conf` with each of its lists keeping only what this OpenSSH has
/// (`openssh_names`), in the order given; as it is where that isn't known.
fn ssh_conf_for(conf: &str, has: Option<&std::collections::HashSet<String>>) -> String {
    let Some(has) = has else { return conf.to_owned() };
    let mut out = String::new();
    for line in conf.lines() {
        match ssh_list(line) {
            Some((key, names)) => {
                let kept: Vec<&str> = names.split(',').map(str::trim).filter(|n| has.contains(*n)).collect();
                // (A list with nothing left is left to OpenSSH's own.)
                if !kept.is_empty() {
                    out.push_str(&format!("{key} {}\n", kept.join(",")));
                }
            }
            None => {
                out.push_str(line);
                out.push('\n');
            }
        }
    }
    out
}

/// What an Olo-managed drop-in lists that this OpenSSH doesn't have: with
/// any, OpenSSH refuses the whole configuration.
fn unsupported_in_olo_ssh_dropin(content: &str, has: Option<&std::collections::HashSet<String>>) -> Vec<String> {
    let Some(has) = has else { return Vec::new() };
    if !content.contains("# Managed by Olo Doctor") {
        return Vec::new();
    }
    content
        .lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .filter_map(ssh_list)
        .flat_map(|(_, names)| names.split(','))
        .map(str::trim)
        .filter(|n| !n.is_empty() && !has.contains(*n))
        .map(str::to_owned)
        .collect()
}

/// Whether an existing Olo-managed SSH drop-in contains overly strict settings
/// from an earlier release (`RequiredRSASize 3072`, or missing 128-bit cipher /
/// classical KEX fallbacks) that can lock users out of servers or 2048-bit keys.
fn is_blocking_olo_ssh_dropin(content: &str) -> bool {
    if !content.contains("# Managed by Olo Doctor") {
        return false;
    }
    let blocks_rsa_2048 = content.lines().any(|line| {
        let t = line.trim();
        if t.starts_with('#') {
            return false;
        }
        t.to_ascii_lowercase().strip_prefix("requiredrsasize").and_then(|rest| rest.trim_start_matches(|c: char| c.is_whitespace() || c == '=').parse::<usize>().ok()).is_some_and(|bits| bits > 2048)
    });
    let lacks_fallbacks = !content.contains("aes128-") || !content.contains("ecdh-sha2-nistp256");
    blocks_rsa_2048 || lacks_fallbacks
}

/// Whether the OS's own OpenSSH crypto-policy backend (either currently active
/// or in Fedora's `DEFAULT` policy that fix-forward restores) already puts
/// post-quantum `mlkem` key exchange first without blocking 2048-bit RSA keys.
fn system_openssh_prefers_pq(roots: &Roots, server: bool) -> bool {
    let candidates = if server {
        ["etc/crypto-policies/back-ends/opensshserver.config", "usr/share/crypto-policies/DEFAULT/opensshserver.config", "usr/share/crypto-policies/DEFAULT/openssh.txt"]
    } else {
        ["etc/crypto-policies/back-ends/openssh.config", "usr/share/crypto-policies/DEFAULT/openssh.txt", "usr/share/crypto-policies/DEFAULT/openssh.config"]
    };
    let config_policy = std::fs::read_to_string(roots.fs.join("etc/crypto-policies/config"))
        .ok()
        .and_then(|raw| raw.lines().map(str::trim).find(|l| !l.is_empty() && !l.starts_with('#')).map(|s| s.to_ascii_uppercase()))
        .unwrap_or_default();
    // Only trust DEFAULT's packaged template when active policy is DEFAULT or
    // FUTURE (about to switch back to DEFAULT); otherwise check only the active backend.
    let active_only = !(config_policy == "DEFAULT" || config_policy == "FUTURE");
    let slice = if active_only { &candidates[..1] } else { &candidates[..] };
    for rel in slice {
        let Ok(text) = std::fs::read_to_string(roots.fs.join(rel)) else { continue };
        let has_mlkem_first = text.lines().any(|line| {
            let t = line.trim();
            !t.starts_with('#') && t.to_ascii_lowercase().strip_prefix("kexalgorithms").map(|r| r.trim_start_matches(|c: char| c.is_whitespace() || c == '=').starts_with("mlkem")).unwrap_or(false)
        });
        if has_mlkem_first {
            return true;
        }
    }
    false
}

fn check_openssh_client(roots: &Roots, home: &Path, out: &mut PqcAudit) {
    let ssh_dir = roots.fs.join("etc/ssh/ssh_config.d");
    if ssh_dir.is_dir() {
        let dropin = roots.fs.join(SSH_CLIENT_PQC_PATH.trim_start_matches('/'));
        let current = std::fs::read_to_string(&dropin).ok();
        let os_has_pq = system_openssh_prefers_pq(roots, false);
        let has = openssh_names(roots);
        let conf = ssh_conf_for(SSH_CLIENT_PQC_CONF, has.as_ref());
        let unsupported = current.as_deref().map(|t| unsupported_in_olo_ssh_dropin(t, has.as_ref())).unwrap_or_default();
        if !unsupported.is_empty() {
            // Written by an Olo Doctor whose list was not fitted to this
            // OpenSSH: nothing that uses `ssh` starts until it is.
            let steps = if os_has_pq {
                vec![Step::RemoveFile { path: PathBuf::from(SSH_CLIENT_PQC_PATH) }]
            } else {
                vec![Step::WriteFile { path: PathBuf::from(SSH_CLIENT_PQC_PATH), content: conf, mode: 0o644 }]
            };
            out.os_upgrades.push(OsUpgrade {
                id: "pqc:openssh-client-unsupported".into(),
                severity: Severity::Problem,
                title: "OpenSSH client config stops ssh from starting".into(),
                summary: format!("Rewrite {SSH_CLIENT_PQC_PATH} with only what this computer's OpenSSH has."),
                detail: format!(
                    "{SSH_CLIENT_PQC_PATH} lists {} that this computer's OpenSSH does not have ({}). OpenSSH refuses a configuration that names one, so `ssh`, `scp` and `git` over SSH stop with \"Bad SSH2 KexAlgorithms\" before connecting anywhere.\n\nRewriting it keeps post-quantum key exchange first, from the ones this OpenSSH does have.",
                    if unsupported.len() == 1 { "an algorithm" } else { "algorithms" },
                    unsupported.join(", ")
                ),
                fix: Fix { label: "Repair OpenSSH Client Config".into(), root: true, steps },
            });
        } else if let Some(text) = current.as_deref()
            && is_blocking_olo_ssh_dropin(text)
        {
            // Fix forward: earlier Olo Doctor drop-in enforced RequiredRSASize 3072
            // and removed 128-bit/classical fallbacks, locking out 2048-bit keys and older servers.
            let (label, summary, steps) = if os_has_pq {
                (
                    "Unblock OpenSSH Client".into(),
                    format!("Remove restrictive {SSH_CLIENT_PQC_PATH} so Fedora DEFAULT handles ML-KEM without blocking 2048-bit RSA keys or legacy servers."),
                    vec![Step::RemoveFile { path: PathBuf::from(SSH_CLIENT_PQC_PATH) }],
                )
            } else {
                (
                    "Relax OpenSSH Client Config".into(),
                    format!("Replace {SSH_CLIENT_PQC_PATH} with non-blocking ML-KEM-first preferences (keeps 2048-bit RSA and legacy server fallbacks)."),
                    vec![Step::WriteFile { path: PathBuf::from(SSH_CLIENT_PQC_PATH), content: conf, mode: 0o644 }],
                )
            };
            out.os_upgrades.push(OsUpgrade {
                id: "pqc:openssh-client-strict".into(),
                severity: Severity::Problem,
                title: "OpenSSH client config blocks 2048-bit RSA keys and older servers".into(),
                summary,
                detail: "An earlier Olo Doctor SSH drop-in (/etc/ssh/ssh_config.d/05-olo-pqc.conf) set RequiredRSASize 3072 and dropped 128-bit cipher and classical key-exchange fallbacks, which can lock you out of servers using 2048-bit RSA keys or older SSH daemons.\n\nOlo now keeps post-quantum ML-KEM and 256-bit ciphers preferred first without blocking weaker keys or servers — warning via a notification instead when a legacy key or server is used.".into(),
                fix: Fix { label, root: true, steps },
            });
        } else if os_has_pq || current.as_deref() == Some(conf.as_str()) {
            out.os_protected.push(ProtectedLayer {
                name: "System OpenSSH client prefers post-quantum key exchange".into(),
                detail: "Prioritizes mlkem768x25519-sha256 and 256-bit AEAD ciphers first while keeping compatibility with 2048-bit RSA keys and older servers.".into(),
            });
        } else {
            out.os_upgrades.push(OsUpgrade {
                id: "pqc:openssh-client".into(),
                severity: Severity::Advice,
                title: "System OpenSSH client does not prefer post-quantum key exchange".into(),
                summary: "Install non-blocking /etc/ssh/ssh_config.d/05-olo-pqc.conf (ML-KEM & 256-bit first, full legacy fallback).".into(),
                detail: "Writing /etc/ssh/ssh_config.d/05-olo-pqc.conf ensures `ssh`, `scp`, and `git` try mlkem768x25519-sha256 and 256-bit AEAD ciphers first while keeping full fallback compatibility for older servers and 2048-bit RSA keys.".into(),
                fix: Fix {
                    label: "Prefer Post-Quantum SSH".into(),
                    root: true,
                    steps: vec![Step::WriteFile { path: PathBuf::from(SSH_CLIENT_PQC_PATH), content: conf, mode: 0o644 }],
                },
            });
        }
    }

    // Check user ~/.ssh/config for a classical-only KexAlgorithms override.
    if let Ok(cfg) = std::fs::read_to_string(home.join(".ssh/config")) {
        for line in cfg.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with('#') || trimmed.is_empty() {
                continue;
            }
            let lower = trimmed.to_ascii_lowercase();
            if let Some(rest) = lower.strip_prefix("kexalgorithms").filter(|r| r.starts_with(char::is_whitespace) || r.starts_with('=')) {
                let val = rest.trim_start_matches(|c: char| c.is_whitespace() || c == '=');
                // `+...` appends without removing defaults; `-...` removes.
                if !val.starts_with('+') && !val.starts_with('^') && !val.contains("mlkem") && !val.contains("sntrup") {
                    out.user_ssh_kex_override = Some(trimmed.to_owned());
                    break;
                }
            }
        }
    }
}

fn check_openssh_server(roots: &Roots, out: &mut PqcAudit) {
    let dropin = roots.fs.join(SSH_SERVER_PQC_PATH.trim_start_matches('/'));
    let current = std::fs::read_to_string(&dropin).ok();
    let sshd_unit = (roots.units)("sshd.service").ok();
    let sshd_running = sshd_unit.as_ref().is_some_and(|u| u.active || u.enabled);
    let os_has_pq = system_openssh_prefers_pq(roots, true);
    let has = openssh_names(roots);
    let conf = ssh_conf_for(SSH_SERVER_PQC_CONF, has.as_ref());

    // One that names what this OpenSSH doesn't have: sshd refuses its whole
    // configuration, at its next start if not sooner (found even with sshd
    // stopped, as below).
    let unsupported = current.as_deref().map(|t| unsupported_in_olo_ssh_dropin(t, has.as_ref())).unwrap_or_default();
    if !unsupported.is_empty() {
        let mut steps = if os_has_pq {
            vec![Step::RemoveFile { path: PathBuf::from(SSH_SERVER_PQC_PATH) }]
        } else {
            vec![Step::WriteFile { path: PathBuf::from(SSH_SERVER_PQC_PATH), content: conf, mode: 0o644 }]
        };
        if sshd_running {
            steps.push(Step::ValidateSshdConfig);
            steps.push(Step::Unit { name: "sshd.service".into(), action: UnitAction::Restart });
        }
        out.os_upgrades.push(OsUpgrade {
            id: "pqc:openssh-server-unsupported".into(),
            severity: Severity::Problem,
            title: "OpenSSH server config stops sshd from starting".into(),
            summary: format!("Rewrite {SSH_SERVER_PQC_PATH} with only what this computer's OpenSSH has, and validate with sshd -t."),
            detail: format!(
                "{SSH_SERVER_PQC_PATH} lists {} that this computer's OpenSSH does not have ({}). sshd refuses a configuration that names one: it takes no connection from its next start on, which can lock you out of this computer over SSH.\n\nRewriting it keeps post-quantum key exchange first, from the ones this OpenSSH does have.",
                if unsupported.len() == 1 { "an algorithm" } else { "algorithms" },
                unsupported.join(", ")
            ),
            fix: Fix { label: "Repair OpenSSH Server Config".into(), root: true, steps },
        });
        return;
    }

    // Fix forward even if sshd is currently stopped, so enabling sshd later
    // doesn't inherit a strict drop-in that rejects 2048-bit keys.
    if let Some(text) = current.as_deref()
        && is_blocking_olo_ssh_dropin(text)
    {
        let mut steps = if os_has_pq {
            vec![Step::RemoveFile { path: PathBuf::from(SSH_SERVER_PQC_PATH) }]
        } else {
            vec![Step::WriteFile { path: PathBuf::from(SSH_SERVER_PQC_PATH), content: conf, mode: 0o644 }]
        };
        if sshd_running {
            steps.push(Step::ValidateSshdConfig);
            steps.push(Step::Unit { name: "sshd.service".into(), action: UnitAction::Restart });
        }
        out.os_upgrades.push(OsUpgrade {
            id: "pqc:openssh-server-strict".into(),
            severity: Severity::Problem,
            title: "OpenSSH server config blocks 2048-bit RSA keys and older clients".into(),
            summary: if os_has_pq {
                format!("Remove restrictive {SSH_SERVER_PQC_PATH} so Fedora DEFAULT handles ML-KEM without locking out older clients or keys.")
            } else {
                format!("Replace {SSH_SERVER_PQC_PATH} with non-blocking ML-KEM-first preferences and validate with sshd -t.")
            },
            detail: "An earlier Olo Doctor sshd drop-in (/etc/ssh/sshd_config.d/05-olo-pqc.conf) set RequiredRSASize 3072 and dropped 128-bit cipher fallbacks, which can lock out clients authenticating with 2048-bit RSA keys or older SSH builds. Relaxing it keeps ML-KEM and 256-bit AEAD ciphers preferred first without blocking legacy clients.".into(),
            fix: Fix { label: if os_has_pq { "Unblock OpenSSH Server".into() } else { "Relax OpenSSH Server Config".into() }, root: true, steps },
        });
        return;
    }

    if !sshd_running {
        return;
    }
    if os_has_pq || current.as_deref() == Some(conf.as_str()) {
        out.os_protected.push(ProtectedLayer {
            name: "OpenSSH server prefers post-quantum key exchange".into(),
            detail: "Prioritizes ML-KEM hybrid KEX and 256-bit ciphers on sshd without blocking older clients.".into(),
        });
    } else {
        out.os_upgrades.push(OsUpgrade {
            id: "pqc:openssh-server".into(),
            severity: Severity::Advice,
            title: "OpenSSH server does not prefer post-quantum key exchange".into(),
            summary: "Install non-blocking /etc/ssh/sshd_config.d/05-olo-pqc.conf, validate with sshd -t, and reload sshd.".into(),
            detail: "sshd is enabled on this computer without ML-KEM key exchange prioritized first. Installing a non-blocking 05-olo-pqc.conf prefers ML-KEM and 256-bit ciphers first while keeping legacy fallbacks and 2048-bit RSA compatibility. Olo Doctor validates with `sshd -t` before restarting sshd.".into(),
            fix: Fix {
                label: "Prefer Post-Quantum sshd".into(),
                root: true,
                steps: vec![
                    Step::WriteFile { path: PathBuf::from(SSH_SERVER_PQC_PATH), content: conf, mode: 0o644 },
                    Step::ValidateSshdConfig,
                    Step::Unit { name: "sshd.service".into(), action: UnitAction::Restart },
                ],
            },
        });
    }
}

fn check_dns_tls(roots: &Roots, out: &mut PqcAudit) {
    let active = (roots.units)("systemd-resolved.service").ok().is_some_and(|u| u.active);
    if !active {
        return;
    }
    let mut enabled = false;
    let check_file = |p: &Path| -> Option<bool> {
        let text = std::fs::read_to_string(p).ok()?;
        let mut last = None;
        for line in text.lines().map(str::trim) {
            if line.starts_with('#') || line.starts_with(';') {
                continue;
            }
            if let Some((k, v)) = line.split_once('=')
                && k.trim().eq_ignore_ascii_case("DNSOverTLS")
            {
                let v = v.trim();
                last = Some(v.eq_ignore_ascii_case("yes") || v.eq_ignore_ascii_case("opportunistic"));
            }
        }
        last
    };
    if let Some(v) = check_file(&roots.fs.join("etc/systemd/resolved.conf")) {
        enabled = v;
    }
    let dir = roots.fs.join("etc/systemd/resolved.conf.d");
    let mut confs: Vec<PathBuf> = std::fs::read_dir(&dir).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "conf")).collect();
    confs.sort();
    for c in confs {
        if let Some(v) = check_file(&c) {
            enabled = v;
        }
    }
    if enabled {
        out.os_protected.push(ProtectedLayer { name: "System DNS-over-TLS is enabled".into(), detail: "systemd-resolved encrypts DNS queries over TLS when supported by your resolver.".into() });
    } else {
        out.os_upgrades.push(OsUpgrade {
            id: "pqc:dns-tls".into(),
            severity: Severity::Suggestion,
            title: "System DNS queries are sent unencrypted".into(),
            summary: "Enable opportunistic DNS-over-TLS in systemd-resolved (optional).".into(),
            detail: "systemd-resolved currently sends DNS lookups in plaintext UDP/53. Opportunistic DNS-over-TLS upgrades queries to TLS whenever your resolver supports it and falls back on captive portals and LAN DNS (note: a few routers that silently drop port 853 can add a brief initial delay before fallback).".into(),
            fix: Fix {
                label: "Enable DNS-over-TLS".into(),
                root: true,
                steps: vec![
                    Step::WriteFile { path: PathBuf::from(RESOLVED_DNS_TLS_PATH), content: RESOLVED_DNS_TLS_CONF.into(), mode: 0o644 },
                    Step::Unit { name: "systemd-resolved.service".into(), action: UnitAction::Restart },
                ],
            },
        });
    }
}

fn check_browser_policy(roots: &Roots, out: &mut PqcAudit) {
    let chrome = roots.fs.join("opt/google/chrome/chrome").exists() || roots.fs.join("usr/bin/google-chrome-stable").exists();
    let chromium = roots.fs.join("usr/bin/chromium-browser").exists() || roots.fs.join("usr/bin/chromium").exists();
    if !chrome && !chromium {
        return;
    }
    let policy_dirs: Vec<(&str, PathBuf)> =
        [chrome.then(|| (CHROME_PQC_POLICY_PATH, roots.fs.join("etc/opt/chrome/policies/managed"))), chromium.then(|| (CHROMIUM_PQC_POLICY_PATH, roots.fs.join("etc/chromium/policies/managed")))]
            .into_iter()
            .flatten()
            .collect();

    let mut explicitly_disabled = false;
    let mut enforced = true;
    for (target_path, dir) in &policy_dirs {
        let mut dir_enforced = false;
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            if entry.path().extension().is_none_or(|e| e != "json") {
                continue;
            }
            if let Ok(text) = std::fs::read_to_string(entry.path())
                && let Ok(val) = serde_json::from_str::<serde_json::Value>(&text)
                && let Some(b) = val.get("PostQuantumKeyAgreementEnabled").and_then(|v| v.as_bool())
            {
                if !b {
                    explicitly_disabled = true;
                } else {
                    dir_enforced = true;
                }
            }
        }
        let target_exists = roots.fs.join(target_path.trim_start_matches('/')).exists();
        if !dir_enforced && !target_exists {
            enforced = false;
        }
    }

    if explicitly_disabled {
        let steps: Vec<Step> = policy_dirs.iter().map(|(p, _)| Step::WriteFile { path: PathBuf::from(p), content: CHROME_PQC_POLICY_JSON.into(), mode: 0o644 }).collect();
        out.os_upgrades.push(OsUpgrade {
            id: "pqc:browser".into(),
            severity: Severity::Critical,
            title: "Browser policy disables post-quantum TLS key exchange".into(),
            summary: "Re-enable PostQuantumKeyAgreementEnabled in Chrome/Chromium managed policies.".into(),
            detail: "A browser policy explicitly sets PostQuantumKeyAgreementEnabled to false, downgrading HTTPS connections in Chrome/Chromium to classical X25519. Writing Olo's managed policy restores ML-KEM hybrid TLS key exchange.".into(),
            fix: Fix { label: "Enable Browser PQC".into(), root: true, steps },
        });
    } else if enforced {
        out.os_protected
            .push(ProtectedLayer { name: "Browser enforces post-quantum TLS key exchange".into(), detail: "Managed policy keeps PostQuantumKeyAgreementEnabled on for Chrome/Chromium.".into() });
    } else {
        let steps: Vec<Step> = policy_dirs.iter().map(|(p, _)| Step::WriteFile { path: PathBuf::from(p), content: CHROME_PQC_POLICY_JSON.into(), mode: 0o644 }).collect();
        out.os_upgrades.push(OsUpgrade {
            id: "pqc:browser".into(),
            severity: Severity::Suggestion,
            title: "Chrome/Chromium post-quantum TLS policy isn't locked on".into(),
            summary: "Lock PostQuantumKeyAgreementEnabled on via managed browser policy (optional).".into(),
            detail: "Chrome/Chromium already negotiates ML-KEM hybrid TLS by default; installing Olo's managed policy locks PostQuantumKeyAgreementEnabled on so it cannot silently turn off if an experiment flag resets."
                .into(),
            fix: Fix { label: "Lock On Browser PQC".into(), root: true, steps },
        });
    }
}

fn check_ssh_keys(home: &Path, out: &mut PqcAudit) {
    let dir = home.join(".ssh");
    let Ok(entries) = std::fs::read_dir(&dir) else { return };
    let mut keys: Vec<PathBuf> = entries.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "pub")).collect();
    keys.sort();
    for path in keys {
        let Ok(text) = std::fs::read_to_string(&path) else { continue };
        let Ok(pub_key) = ssh_key::PublicKey::from_openssh(text.trim()) else { continue };
        let display = format!("~/.ssh/{}", path.file_name().unwrap_or_default().to_string_lossy());
        match pub_key.key_data() {
            ssh_key::public::KeyData::Dsa(_) => {
                out.weak_ssh_keys.push(WeakSshKey {
                    path: display,
                    algorithm: "DSA (1024-bit)".into(),
                    reason: "DSA is cryptographically broken and disabled in modern OpenSSH. Generate a replacement Ed25519 key.".into(),
                });
            }
            ssh_key::public::KeyData::Rsa(rsa) => {
                let bits = olo_pqc::rsa_modulus_bits(rsa.n().as_bytes());
                if let Some(alg) = olo_pqc::weak_rsa_label(bits) {
                    out.weak_ssh_keys.push(WeakSshKey {
                        path: display,
                        algorithm: alg,
                        reason: "RSA keys smaller than 3072 bits still work (Olo warns rather than blocking), but fall short of transition guidance. Replace with Ed25519 when ready.".into(),
                    });
                }
            }
            _ => {}
        }
    }
}

fn check_wireguard(roots: &Roots, out: &mut PqcAudit) {
    // 1. /etc/wireguard/*.conf (readable when run as root or user-readable)
    let wg_dir = roots.fs.join("etc/wireguard");
    if let Ok(entries) = std::fs::read_dir(&wg_dir) {
        let mut files: Vec<PathBuf> = entries.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "conf")).collect();
        files.sort();
        for f in files {
            if let Ok(text) = std::fs::read_to_string(&f) {
                let missing = count_wg_peers_missing_psk(&text, false);
                if missing > 0 {
                    let name = f.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "wireguard".into());
                    out.weak_wireguard.push(WeakWireGuard { name, path: f.display().to_string(), peers_missing_psk: missing });
                }
            }
        }
    }
    // 2. NetworkManager WireGuard profiles
    let nm_dir = roots.fs.join("etc/NetworkManager/system-connections");
    if let Ok(entries) = std::fs::read_dir(&nm_dir) {
        let mut files: Vec<PathBuf> = entries.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "nmconnection")).collect();
        files.sort();
        for f in files {
            if let Ok(text) = std::fs::read_to_string(&f)
                && text.contains("type=wireguard")
            {
                let missing = count_wg_peers_missing_psk(&text, true);
                if missing > 0 {
                    let name = f.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "wireguard".into());
                    out.weak_wireguard.push(WeakWireGuard { name, path: f.display().to_string(), peers_missing_psk: missing });
                }
            }
        }
    }
}

/// Count `[Peer]` (wg-quick) or `[wireguard-peer.*]` (NetworkManager) sections
/// that do not define a non-empty `PresharedKey` / `preshared-key`.
pub fn count_wg_peers_missing_psk(text: &str, nm_format: bool) -> usize {
    let mut in_peer = false;
    let mut has_psk = false;
    let mut missing = 0usize;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some(section) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            if in_peer && !has_psk {
                missing += 1;
            }
            let s = section.trim();
            in_peer = if nm_format { s.starts_with("wireguard-peer.") } else { s.eq_ignore_ascii_case("Peer") };
            has_psk = false;
        } else if in_peer && let Some((k, v)) = line.split_once('=') {
            let key = k.trim();
            let val = v.trim();
            if !val.is_empty() && (key.eq_ignore_ascii_case("PresharedKey") || key.eq_ignore_ascii_case("preshared-key")) {
                has_psk = true;
            }
        }
    }
    if in_peer && !has_psk {
        missing += 1;
    }
    missing
}

fn check_luks(roots: &Roots, out: &mut PqcAudit) {
    // Check /etc/crypttab entries against live cryptsetup metadata when present,
    // or a test-injected snapshot under `etc/olo-doctor-luks-status` in `Roots` tests.
    let status_snap = roots.fs.join("etc/olo-doctor-luks-status");
    if let Ok(text) = std::fs::read_to_string(&status_snap) {
        parse_luks_status_block(&text, out);
        return;
    }
    let crypttab = roots.fs.join("etc/crypttab");
    let Ok(tab) = std::fs::read_to_string(&crypttab) else { return };
    let names: Vec<String> = tab.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).filter_map(|l| l.split_whitespace().next().map(str::to_owned)).collect();
    if names.is_empty() || roots.fs != Path::new("/") {
        return;
    }
    for name in names {
        let Ok(output) = std::process::Command::new("cryptsetup").args(["status", &name]).output() else { continue };
        if !output.status.success() {
            continue;
        }
        let text = String::from_utf8_lossy(&output.stdout);
        parse_single_luks_status(&name, &text, out);
    }
}

fn parse_luks_status_block(text: &str, out: &mut PqcAudit) {
    let mut current: Option<(String, String)> = None;
    for line in text.lines() {
        if let Some(name) = line.strip_prefix("VOLUME ") {
            if let Some((n, body)) = current.take() {
                parse_single_luks_status(&n, &body, out);
            }
            current = Some((name.trim().to_owned(), String::new()));
        } else if let Some((_, body)) = current.as_mut() {
            body.push_str(line);
            body.push('\n');
        }
    }
    if let Some((n, body)) = current {
        parse_single_luks_status(&n, &body, out);
    }
}

fn parse_single_luks_status(name: &str, text: &str, out: &mut PqcAudit) {
    let mut luks_type = "";
    let mut cipher = "";
    let mut keysize: Option<usize> = None;
    for line in text.lines().map(str::trim) {
        if let Some(v) = line.strip_prefix("type:") {
            luks_type = v.trim();
        } else if let Some(v) = line.strip_prefix("cipher:") {
            cipher = v.trim();
        } else if let Some(v) = line.strip_prefix("keysize:") {
            keysize = v.split_whitespace().next().and_then(|n| n.parse().ok());
        }
    }
    let effective_bits = match keysize {
        // XTS splits the key in half between the two AES keys: 256-bit XTS = AES-128!
        Some(bits) if cipher.to_ascii_lowercase().contains("xts") => bits / 2,
        Some(bits) => bits,
        None => return,
    };
    if effective_bits < 256 || luks_type.eq_ignore_ascii_case("LUKS1") {
        out.weak_luks.push(WeakLuks { name: name.to_owned(), detail: format!("{luks_type}, {cipher}, {effective_bits}-bit effective cipher") });
    } else {
        out.os_protected
            .push(ProtectedLayer { name: format!("Disk volume {name} uses {effective_bits}-bit encryption"), detail: format!("{luks_type} with {cipher} ({}-bit key).", keysize.unwrap_or(0)) });
    }
}

/// Output of [`generate_ed25519_ssh_key`].
#[derive(Debug, Clone)]
pub struct GeneratedSshKey {
    pub private_path: PathBuf,
    pub public_path: PathBuf,
    pub public_openssh: String,
    pub fingerprint: String,
}

/// Generate a fresh Ed25519 SSH key pair inside `ssh_dir` without overwriting
/// any existing key file, written with `0600` private / `0644` public perms.
pub fn generate_ed25519_ssh_key(ssh_dir: &Path, filename: &str, comment: &str, passphrase: &str) -> Result<GeneratedSshKey, String> {
    let filename = filename.trim();
    if filename.is_empty()
        || filename.contains('/')
        || filename.contains('\\')
        || filename == "."
        || filename == ".."
        || filename.starts_with('.')
        || !filename.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
    {
        return Err("Key filename must use letters, digits, '-', '_' or '.' with no path separators.".into());
    }
    std::fs::create_dir_all(ssh_dir).map_err(|e| format!("{}: {e}", ssh_dir.display()))?;
    let _ = std::fs::set_permissions(ssh_dir, std::fs::Permissions::from_mode(0o700));
    let private_path = ssh_dir.join(filename);
    let public_path = ssh_dir.join(format!("{filename}.pub"));
    if private_path.exists() || public_path.exists() {
        return Err(format!("{} already exists; choose a new filename so existing keys are untouched.", private_path.display()));
    }

    let mut seed = Zeroizing::new([0u8; 32]);
    getrandom::fill(seed.as_mut()).map_err(|e| format!("system randomness failed: {e}"))?;
    let kp = ssh_key::private::Ed25519Keypair::from_seed(&seed);
    let mut priv_key = ssh_key::PrivateKey::new(ssh_key::private::KeypairData::Ed25519(kp), comment.trim()).map_err(|e| format!("creating SSH key: {e}"))?;
    if !passphrase.is_empty() {
        priv_key = priv_key.encrypt_with_cipher(&mut SystemRandom, ssh_key::Cipher::Aes256Ctr, passphrase).map_err(|e| format!("encrypting SSH key with passphrase: {e}"))?;
    }
    let priv_pem = priv_key.to_openssh(ssh_key::LineEnding::LF).map_err(|e| format!("encoding private key: {e}"))?;
    let pub_openssh = priv_key.public_key().to_openssh().map_err(|e| format!("encoding public key: {e}"))?;
    let fingerprint = priv_key.fingerprint(ssh_key::HashAlg::Sha256).to_string();

    {
        use std::io::Write as _;
        use std::os::unix::fs::OpenOptionsExt as _;
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&private_path).map_err(|e| format!("{}: {e}", private_path.display()))?;
        f.write_all(priv_pem.as_bytes()).map_err(|e| format!("{}: {e}", private_path.display()))?;
    }
    std::fs::write(&public_path, format!("{pub_openssh}\n")).map_err(|e| format!("{}: {e}", public_path.display()))?;
    let _ = std::fs::set_permissions(&public_path, std::fs::Permissions::from_mode(0o644));

    Ok(GeneratedSshKey { private_path, public_path, public_openssh: pub_openssh, fingerprint })
}

struct SystemRandom;

impl ssh_key::rand_core::TryRng for SystemRandom {
    type Error = core::convert::Infallible;

    fn try_next_u32(&mut self) -> Result<u32, Self::Error> {
        let mut b = [0u8; 4];
        self.try_fill_bytes(&mut b)?;
        Ok(u32::from_le_bytes(b))
    }

    fn try_next_u64(&mut self) -> Result<u64, Self::Error> {
        let mut b = [0u8; 8];
        self.try_fill_bytes(&mut b)?;
        Ok(u64::from_le_bytes(b))
    }

    fn try_fill_bytes(&mut self, dst: &mut [u8]) -> Result<(), Self::Error> {
        getrandom::fill(dst).expect("system randomness unavailable");
        Ok(())
    }
}

impl ssh_key::rand_core::TryCryptoRng for SystemRandom {}

/// Generate a cryptographically random 256-bit WireGuard `PresharedKey` (44-char base64).
pub fn generate_wireguard_psk() -> Result<Zeroizing<String>, String> {
    let mut raw = Zeroizing::new([0u8; 32]);
    getrandom::fill(raw.as_mut()).map_err(|e| format!("system randomness failed: {e}"))?;
    Ok(Zeroizing::new(base64::engine::general_purpose::STANDARD.encode(raw.as_ref())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fix::UnitState;

    fn test_roots(dir: &Path, sshd: bool, resolved: bool) -> Roots {
        Roots {
            fs: dir.to_path_buf(),
            bin: dir.join("home/u/.local/bin"),
            uid: 1000,
            scope: None,
            session_pid: None,
            gpu_first: None,
            units: Box::new(move |name| {
                Ok(UnitState { active: (name == "sshd.service" && sshd) || (name == "systemd-resolved.service" && resolved), enabled: name == "sshd.service" && sshd, loaded: true, path: None })
            }),
            airpods: false,
            phone: false,
            iphone: false,
            phone_connected: false,
            bluetooth_class: None,
            bluetooth_stuck: Vec::new(),
            packages: Box::new(|_| None),
            updates: Box::new(|| None),
            package_services: Box::new(Vec::new),
            temp: Default::default(),
            pool_port: 17891,
            kernels_bbr: None,
        }
    }

    /// Ubuntu 26.04's OpenSSH 10.2 has one of the three ML-KEM key
    /// exchanges the drop-ins name. Written whole, the client's stopped
    /// every `ssh` on Inferno and the server's was refused by sshd at the
    /// next boot (2026-12-11): what is written names only what OpenSSH
    /// has, and one already there that names more is a problem to repair.
    #[test]
    fn ssh_dropins_name_only_what_this_openssh_has() {
        let dir = PathBuf::from(format!("/var/tmp/olo-doctor-pqc-ssh-q-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("etc/ssh/ssh_config.d")).unwrap();
        std::fs::create_dir_all(dir.join("etc/ssh/sshd_config.d")).unwrap();
        // (`ssh -Q kex`, `cipher` and `mac` there, of what the drop-ins name.)
        let has = "mlkem768x25519-sha256 sntrup761x25519-sha512 sntrup761x25519-sha512@openssh.com curve25519-sha256 curve25519-sha256@libssh.org ecdh-sha2-nistp256 ecdh-sha2-nistp384 ecdh-sha2-nistp521 \
                   diffie-hellman-group-exchange-sha256 diffie-hellman-group16-sha512 diffie-hellman-group14-sha256 chacha20-poly1305@openssh.com aes256-gcm@openssh.com aes256-ctr aes128-gcm@openssh.com aes128-ctr \
                   hmac-sha2-512-etm@openssh.com hmac-sha2-256-etm@openssh.com hmac-sha2-512 hmac-sha2-256";
        std::fs::write(dir.join("etc/olo-doctor-ssh-q"), has).unwrap();
        let roots = test_roots(&dir, true, false);
        let missing = ["mlkem1024nistp384-sha384", "mlkem768nistp256-sha256"];
        let written = |a: &PqcAudit, id: &str| -> String {
            let fix = &a.os_upgrades.iter().find(|u| u.id == id).unwrap_or_else(|| panic!("{id} in {:?}", a.os_upgrades.iter().map(|u| &u.id).collect::<Vec<_>>())).fix;
            match &fix.steps[0] {
                Step::WriteFile { content, .. } => content.clone(),
                other => panic!("{id} writes no file: {other:?}"),
            }
        };

        // Nothing there yet: what is offered leaves the two out, and keeps
        // the rest as it was, ML-KEM first.
        let a = audit(&roots);
        for (id, whole) in [("pqc:openssh-client", SSH_CLIENT_PQC_CONF), ("pqc:openssh-server", SSH_SERVER_PQC_CONF)] {
            let conf = written(&a, id);
            assert!(missing.iter().all(|m| !conf.contains(m)), "{id}: {conf}");
            assert_eq!(conf, whole.replace("mlkem1024nistp384-sha384,mlkem768nistp256-sha256,", ""), "{id}: only the two are left out");
            assert!(conf.contains("\nKexAlgorithms mlkem768x25519-sha256,sntrup761x25519-sha512,"), "{id}: {conf}");
        }

        // The whole lists there, as an Olo Doctor before wrote them: a
        // problem each, repaired by the fitted ones, sshd's checked.
        std::fs::write(dir.join("etc/ssh/ssh_config.d/05-olo-pqc.conf"), SSH_CLIENT_PQC_CONF).unwrap();
        std::fs::write(dir.join("etc/ssh/sshd_config.d/05-olo-pqc.conf"), SSH_SERVER_PQC_CONF).unwrap();
        let broken = audit(&roots);
        for id in ["pqc:openssh-client-unsupported", "pqc:openssh-server-unsupported"] {
            let u = broken.os_upgrades.iter().find(|u| u.id == id).unwrap_or_else(|| panic!("{id} flagged"));
            assert_eq!(u.severity, Severity::Problem);
            assert!(missing.iter().all(|m| u.detail.contains(m)), "names what is wrong: {}", u.detail);
            assert!(missing.iter().all(|m| !written(&broken, id).contains(m)));
        }
        let server = &broken.os_upgrades.iter().find(|u| u.id == "pqc:openssh-server-unsupported").unwrap().fix.steps;
        assert!(server.contains(&Step::ValidateSshdConfig), "{server:?}");

        // Repaired: nothing more to do for either.
        std::fs::write(dir.join("etc/ssh/ssh_config.d/05-olo-pqc.conf"), written(&broken, "pqc:openssh-client-unsupported")).unwrap();
        std::fs::write(dir.join("etc/ssh/sshd_config.d/05-olo-pqc.conf"), written(&broken, "pqc:openssh-server-unsupported")).unwrap();
        let mended = audit(&roots);
        assert!(!mended.os_upgrades.iter().any(|u| u.id.starts_with("pqc:openssh")), "{:?}", mended.os_upgrades.iter().map(|u| &u.id).collect::<Vec<_>>());

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// This computer's OpenSSH against the drop-ins
    /// (`cargo test -p olo-doctor openssh_here -- --ignored --nocapture`).
    #[test]
    #[ignore = "asks this computer's ssh"]
    fn openssh_here() {
        let mut roots = test_roots(Path::new("/"), false, false);
        roots.fs = PathBuf::from("/");
        let has = openssh_names(&roots).expect("ssh -Q");
        for (name, conf) in [("client", SSH_CLIENT_PQC_CONF), ("server", SSH_SERVER_PQC_CONF)] {
            let left_out = unsupported_in_olo_ssh_dropin(conf, Some(&has));
            eprintln!("{name}: left out {left_out:?}\n{}", ssh_conf_for(conf, Some(&has)));
        }
    }

    #[test]
    fn audit_detects_os_pqc_gaps_and_clears_when_hardened() {
        let dir = PathBuf::from(format!("/var/tmp/olo-doctor-pqc-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("etc/crypto-policies/back-ends")).unwrap();
        std::fs::create_dir_all(dir.join("usr/share/crypto-policies/DEFAULT")).unwrap();
        std::fs::create_dir_all(dir.join("etc/ssh/ssh_config.d")).unwrap();
        std::fs::create_dir_all(dir.join("etc/ssh/sshd_config.d")).unwrap();
        std::fs::create_dir_all(dir.join("etc/systemd/resolved.conf.d")).unwrap();
        std::fs::create_dir_all(dir.join("etc/wireguard")).unwrap();
        std::fs::create_dir_all(dir.join("home/u/.ssh")).unwrap();

        std::fs::write(dir.join("etc/crypto-policies/config"), "DEFAULT:NO-PQ\n").unwrap();
        std::fs::write(dir.join("home/u/.ssh/config"), "Host *\n  KexAlgorithms curve25519-sha256\n").unwrap();
        std::fs::write(dir.join("etc/wireguard/wg0.conf"), "[Interface]\nPrivateKey = x\n[Peer]\nPublicKey = y\n").unwrap();
        std::fs::write(dir.join("etc/olo-doctor-luks-status"), "VOLUME luks-root\n  type: LUKS2\n  cipher: aes-xts-plain64\n  keysize: 256 bits\n").unwrap();

        let roots = test_roots(&dir, true, true);
        let a = audit(&roots);
        let policy_fix = a.os_upgrades.iter().find(|u| u.id == "pqc:crypto-policy").expect("NO-PQ flagged");
        assert_eq!(policy_fix.severity, Severity::Critical);
        assert_eq!(policy_fix.fix.steps, vec![Step::SetCryptoPolicy { policy: "DEFAULT".into() }]);
        assert!(a.os_upgrades.iter().any(|u| u.id == "pqc:openssh-client"));
        assert!(a.os_upgrades.iter().any(|u| u.id == "pqc:openssh-server"));
        assert!(a.os_upgrades.iter().any(|u| u.id == "pqc:dns-tls" && u.severity == Severity::Suggestion));
        assert!(a.user_ssh_kex_override.is_some());
        assert_eq!(a.weak_wireguard.len(), 1);
        assert_eq!(a.weak_luks.len(), 1);

        // Fedora DEFAULT with ML-KEM in its crypto-policy backend is already clean
        // — never recommends FUTURE or a restrictive SSH drop-in.
        std::fs::write(dir.join("etc/crypto-policies/config"), "DEFAULT\n").unwrap();
        std::fs::write(dir.join("etc/crypto-policies/back-ends/openssh.config"), "KexAlgorithms mlkem768x25519-sha256,curve25519-sha256\nRequiredRSASize 2048\n").unwrap();
        std::fs::write(dir.join("etc/crypto-policies/back-ends/opensshserver.config"), "KexAlgorithms mlkem768x25519-sha256,curve25519-sha256\nRequiredRSASize 2048\n").unwrap();
        std::fs::write(dir.join("etc/systemd/resolved.conf.d/60-olo-pqc-dns.conf"), RESOLVED_DNS_TLS_CONF).unwrap();
        std::fs::write(dir.join("home/u/.ssh/config"), "Host *\n  KexAlgorithms +mlkem768x25519-sha256\n").unwrap();
        std::fs::write(dir.join("etc/wireguard/wg0.conf"), "[Interface]\nPrivateKey = x\n[Peer]\nPublicKey = y\nPresharedKey = abc=\n").unwrap();
        std::fs::write(dir.join("etc/olo-doctor-luks-status"), "VOLUME luks-root\n  type: LUKS2\n  cipher: aes-xts-plain64\n  keysize: 512 bits\n").unwrap();

        let clean = audit(&roots);
        assert!(clean.os_upgrades.is_empty(), "DEFAULT with ML-KEM should have zero upgrades: {:?}", clean.os_upgrades);
        assert!(!clean.has_manual_items());
        assert!(clean.os_protected.len() >= 4);

        // Fix-forward: if a user previously applied FUTURE and the old strict
        // 05-olo-pqc.conf (RequiredRSASize 3072), Doctor detects both Problems
        // and offers to switch back to DEFAULT + remove the blocking drop-ins.
        std::fs::write(dir.join("etc/crypto-policies/config"), "FUTURE\n").unwrap();
        std::fs::write(dir.join("etc/ssh/ssh_config.d/05-olo-pqc.conf"), "# Managed by Olo Doctor: CNSA 2.0\nCiphers aes256-gcm@openssh.com\nRequiredRSASize 3072\n").unwrap();
        std::fs::write(dir.join("etc/ssh/sshd_config.d/05-olo-pqc.conf"), "# Managed by Olo Doctor: CNSA 2.0\nCiphers aes256-gcm@openssh.com\nRequiredRSASize 3072\n").unwrap();
        let strict = audit(&roots);
        let fut = strict.os_upgrades.iter().find(|u| u.id == "pqc:crypto-policy-future").expect("FUTURE flagged for fix-forward");
        assert_eq!(fut.severity, Severity::Problem);
        assert_eq!(fut.fix.steps, vec![Step::SetCryptoPolicy { policy: "DEFAULT".into() }]);
        let ssh_c = strict.os_upgrades.iter().find(|u| u.id == "pqc:openssh-client-strict").expect("strict SSH client flagged");
        assert_eq!(ssh_c.severity, Severity::Problem);
        assert_eq!(ssh_c.fix.steps, vec![Step::RemoveFile { path: PathBuf::from(SSH_CLIENT_PQC_PATH) }]);
        let ssh_s = strict.os_upgrades.iter().find(|u| u.id == "pqc:openssh-server-strict").expect("strict SSH server flagged");
        assert_eq!(ssh_s.severity, Severity::Problem);
        assert_eq!(ssh_s.fix.steps[0], Step::RemoveFile { path: PathBuf::from(SSH_SERVER_PQC_PATH) });

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ssh_key_and_wireguard_psk_generators_produce_valid_outputs() {
        let dir = PathBuf::from(format!("/var/tmp/olo-doctor-pqc-gen-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let key = generate_ed25519_ssh_key(&dir, "id_ed25519_pqc", "ben@olo", "").unwrap();
        assert!(key.public_openssh.starts_with("ssh-ed25519 "));
        assert!(key.fingerprint.starts_with("SHA256:"));
        // Refuses to overwrite an existing key file or accept traversal names.
        assert!(generate_ed25519_ssh_key(&dir, "id_ed25519_pqc", "ben@olo", "").is_err());
        assert!(generate_ed25519_ssh_key(&dir, "../evil", "ben@olo", "").is_err());

        let psk = generate_wireguard_psk().unwrap();
        assert_eq!(base64::engine::general_purpose::STANDARD.decode(psk.as_bytes()).unwrap().len(), 32);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
