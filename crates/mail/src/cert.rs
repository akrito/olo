//! Which servers' certificates are trusted. The system's certificates
//! decide, as for every other connection Olo makes. A server they don't
//! vouch for (a home Dovecot with a certificate of its own) is refused,
//! and the refusal carries the certificate it showed ([`Untrusted`]), so
//! Preferences can show its fingerprint and ask. Once the person trusts
//! it, the account keeps its SHA-256 ([`crate::servers::Endpoint::pinned`])
//! and that server is taken with exactly that certificate, or with one
//! the system vouches for. Any other is refused, with both fingerprints
//! named.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use rustls::{
    DigitallySignedStruct, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    pki_types::{CertificateDer, ServerName, UnixTime},
};
use sha2::Digest as _;

/// A certificate the system's certificates didn't vouch for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Untrusted {
    /// The server it was shown by.
    pub host: String,
    /// Its SHA-256, lower-case hex.
    pub sha256: String,
    /// Whom it was made for, and by whom (as the certificate writes them).
    pub subject: String,
    pub issuer: String,
    /// When it stops being good (Unix seconds; 0: not read).
    pub not_after: i64,
    /// Why the system refused it.
    pub why: String,
    /// The fingerprint the account had trusted, if it had one: the
    /// server's certificate changed since.
    pub was: Option<String>,
}

impl Untrusted {
    /// The fingerprint as people compare it: pairs of capitals, colons
    /// between.
    pub fn shown(sha256: &str) -> String {
        sha256.as_bytes().chunks(2).map(|p| String::from_utf8_lossy(p).to_ascii_uppercase()).collect::<Vec<_>>().join(":")
    }
}

/// What an Err of a connection begins with where the certificate wasn't
/// trusted: the rest names it ([`untrusted`] reads it back).
const MARK: &str = "untrusted certificate ";

/// The certificates refused lately, by their fingerprint: what an Err's
/// words name.
static REFUSED: Mutex<Option<HashMap<String, Untrusted>>> = Mutex::new(None);

/// The certificate an Err of a connection names, if it was refused for
/// one the system doesn't vouch for.
pub fn untrusted(error: &str) -> Option<Untrusted> {
    let at = error.find(MARK)? + MARK.len();
    let sha: String = error[at..].chars().take_while(char::is_ascii_hexdigit).collect();
    REFUSED.lock().unwrap_or_else(|e| e.into_inner()).as_ref()?.get(&sha).cloned()
}

/// The words of an Err for `u`, which [`untrusted`] reads back.
fn said(u: &Untrusted) -> String {
    match &u.was {
        Some(was) => format!("{MARK}{} from {}: it changed since you trusted it ({}): {}", u.sha256, u.host, Untrusted::shown(was), u.why),
        None => format!("{MARK}{} from {}: {}", u.sha256, u.host, u.why),
    }
}

/// The SHA-256 of a certificate, lower-case hex.
pub fn fingerprint(der: &[u8]) -> String {
    sha2::Sha256::digest(der).iter().map(|b| format!("{b:02x}")).collect()
}

/// The system's verifier, and what it does with one it refuses.
#[derive(Debug)]
struct Verifier {
    system: rustls_platform_verifier::Verifier,
    host: String,
    pinned: Option<String>,
    /// The certificate refused, kept for the Err.
    refused: Arc<Mutex<Option<Untrusted>>>,
}

impl ServerCertVerifier for Verifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let sha = fingerprint(end_entity.as_ref());
        if self.pinned.as_deref().is_some_and(|p| p.eq_ignore_ascii_case(&sha)) {
            return Ok(ServerCertVerified::assertion());
        }
        match self.system.verify_server_cert(end_entity, intermediates, server_name, ocsp, now) {
            Ok(v) => Ok(v),
            Err(e) => {
                let (subject, issuer, not_after) = match x509_parser::parse_x509_certificate(end_entity.as_ref()) {
                    Ok((_, c)) => (c.subject().to_string(), c.issuer().to_string(), c.validity().not_after.timestamp()),
                    Err(_) => (String::new(), String::new(), 0),
                };
                *self.refused.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some(Untrusted { host: self.host.clone(), sha256: sha, subject, issuer, not_after, why: e.to_string(), was: self.pinned.clone() });
                Err(e)
            }
        }
    }

    fn verify_tls12_signature(&self, message: &[u8], cert: &CertificateDer<'_>, dss: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.system.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(&self, message: &[u8], cert: &CertificateDer<'_>, dss: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.system.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.system.supported_verify_schemes()
    }
}

/// Where a connection's verifier puts the certificate it refused.
pub(crate) type Refusal = Arc<Mutex<Option<Untrusted>>>;

/// TLS to `host`: the system's certificates, or `pinned`'s.
pub(crate) fn config(host: &str, pinned: Option<&str>) -> Result<(Arc<rustls::ClientConfig>, Refusal), String> {
    let provider = Arc::new(olo_pqc::tls::provider());
    let system = rustls_platform_verifier::Verifier::new(provider.clone()).map_err(|e| e.to_string())?;
    let refused = Arc::new(Mutex::new(None));
    let verifier = Verifier { system, host: host.to_owned(), pinned: pinned.map(str::to_ascii_lowercase), refused: refused.clone() };
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_no_client_auth();
    Ok((Arc::new(config), refused))
}

/// The handshake's Err: one that refused the certificate names it (and
/// keeps it for [`untrusted`]); any other is TLS not agreed.
pub(crate) fn failed(host: &str, e: impl std::fmt::Display, refused: &Mutex<Option<Untrusted>>) -> crate::Failed {
    match refused.lock().unwrap_or_else(|e| e.into_inner()).take() {
        Some(u) => {
            let words = said(&u);
            REFUSED.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).insert(u.sha256.clone(), u);
            crate::Failed::new(crate::Trouble::Certificate, host, words)
        }
        None => crate::Failed::new(crate::Trouble::Tls, host, format!("{host}: {e}")),
    }
}
