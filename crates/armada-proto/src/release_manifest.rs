//! The signatures cover the bytes that passed this check. Parsing and writing
//! the JSON again could change the bytes even when the fields agree.

use serde::{Deserialize, Serialize};

pub const MAX_MANIFEST: usize = 1 << 20;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseManifest {
    pub format: String,
    pub repo: String,
    pub tag: String,
    pub commit: String,
    pub version: String,
    pub architecture: String,
    pub extension_id: String,
    pub extension_version: String,
    pub files: Vec<ReleaseFile>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseFile {
    pub name: String,
    pub size: u64,
    pub sha512: String,
}

fn name(s: &str) -> bool {
    !matches!(s, "" | "." | "..") && s.len() <= 255 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

pub fn release_target(repo: &str, tag: &str) -> bool {
    repo.split_once('/').is_some_and(|(owner, project)| name(owner) && name(project)) && name(tag)
}

impl ReleaseManifest {
    pub fn parse(bytes: &[u8], repo: &str, tag: &str) -> Option<Self> {
        if bytes.len() > MAX_MANIFEST || !release_target(repo, tag) {
            return None;
        }
        let manifest: Self = serde_json::from_slice(bytes).ok()?;
        if manifest.format != "olo-release-v1"
            || manifest.repo != repo
            || manifest.tag != tag
            || manifest.commit.len() != 40
            || !manifest.commit.bytes().all(|b| b.is_ascii_hexdigit())
            || !name(&manifest.version)
            || !name(&manifest.architecture)
            || manifest.extension_id.len() != 32
            || !manifest.extension_id.bytes().all(|b| (b'a'..=b'p').contains(&b))
            || !(1..=4).contains(&manifest.extension_version.split('.').count())
            || !manifest.extension_version.split('.').all(|s| s.bytes().all(|b| b.is_ascii_digit()) && s.parse::<u16>().is_ok())
            || manifest.files.is_empty()
            || !manifest.files.windows(2).all(|pair| pair[0].name < pair[1].name)
        {
            return None;
        }
        for file in &manifest.files {
            if !name(&file.name) || file.sha512.len() != 128 || !file.sha512.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
        }
        Some(manifest)
    }
}
