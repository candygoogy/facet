//! GitHub is a discovery service. Only the exact bytes signed by the
//! maintainer can bind a version to an installer.

use minisign_verify::PublicKey;
use serde::{Deserialize, Serialize};
use windows::Win32::Security::Cryptography::{BCRYPT_SHA256_ALG_HANDLE, BCryptHash};

use crate::{Failure::*, Result};

pub const SUMS: &str = "SHA256SUMS.txt";
pub const SIGNATURE: &str = "SHA256SUMS.txt.minisig";
pub const MAX_SETUP: u64 = 128 * 1024 * 1024;
pub const KEYS: [&str; 2] = [
    include_str!("../../../packaging/keys/release.pub"),
    include_str!("../../../packaging/keys/release-backup.pub"),
];

pub type Version = [u32; 3];

/// Only canonical decimal x.y.z can enter a URL, comparison or UI state.
pub fn version(text: &str) -> Result<Version> {
    let mut parts = text.split('.');
    let mut result = [0; 3];
    for component in &mut result {
        let field = parts.next().ok_or(InvalidRelease)?;
        *component = field.parse().map_err(|_| InvalidRelease)?;
        if component.to_string() != field {
            return Err(InvalidRelease);
        }
    }
    if parts.next().is_some() {
        return Err(InvalidRelease);
    }
    Ok(result)
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    size: u64,
}

pub fn setup(version: &str) -> String {
    format!("facet-setup-{version}.exe")
}

/// Never follow an API-supplied download URL. Construct every request locally.
pub fn discover(bytes: &[u8]) -> Result<(String, u64)> {
    let release: Release = serde_json::from_slice(bytes).map_err(|_| InvalidRelease)?;
    if release.draft || release.prerelease || release.tag_name.contains('-') {
        return Err(Prerelease);
    }
    let tag = release.tag_name.strip_prefix('v').ok_or(InvalidRelease)?;
    version(tag)?;
    let installer = setup(tag);
    let mut names = [SUMS, SIGNATURE, &installer];
    let mut size = None;
    for asset in &release.assets {
        let slot = names
            .iter_mut()
            .find(|name| **name == asset.name && !name.is_empty())
            .ok_or(InvalidRelease)?;
        *slot = "";
        if asset.name == installer {
            size = Some(asset.size);
        }
    }
    if names != ["", "", ""] {
        return Err(InvalidRelease);
    }
    Ok((tag.to_owned(), size.ok_or(InvalidRelease)?))
}

/// Re-verify this untrusted cache before every download and install.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Offer {
    pub version: String,
    pub size: u64,
    pub sums: String,
    pub signature: String,
}

impl Offer {
    pub fn verify(&self, keys: &[&str], current: Version) -> Result<[u8; 32]> {
        if self.signature.lines().count() != 4 {
            return Err(Signature);
        }
        let sig = minisign_verify::Signature::decode(&self.signature).map_err(|_| Signature)?;
        if !keys.iter().any(|key| {
            PublicKey::decode(key)
                .is_ok_and(|k| k.verify(self.sums.as_bytes(), &sig, false).is_ok())
        }) {
            return Err(Signature);
        }
        let v = version(&self.version)?;
        if sig.trusted_comment() != format!("facet v{}", self.version) {
            return Err(Signature);
        }
        // Exactly one LF-terminated sha256sum line. Git for Windows emits
        // the binary marker '*' (including v0.6.1), Unix uses a space.
        let digest = self
            .sums
            .strip_suffix(&format!("{}\n", setup(&self.version)))
            .and_then(|line| line.strip_suffix(" *").or_else(|| line.strip_suffix("  ")))
            .ok_or(InvalidRelease)?;
        if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(InvalidRelease);
        }
        let mut hash = [0; 32];
        for (i, byte) in hash.iter_mut().enumerate() {
            *byte =
                u8::from_str_radix(&digest[i * 2..i * 2 + 2], 16).map_err(|_| InvalidRelease)?;
        }
        if v <= current {
            return Err(NotNewer);
        }
        if self.size == 0 || self.size > MAX_SETUP {
            return Err(TooLarge);
        }
        Ok(hash)
    }
}

pub fn hash(bytes: &[u8]) -> Result<[u8; 32]> {
    let mut digest = [0; 32];
    // SAFETY: CNG's predefined SHA-256 handle, unkeyed, at most MAX_SETUP
    // input bytes and a full digest buffer, both live for this call.
    unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, None, bytes, &mut digest) }
        .ok()
        .map_err(|_| Hash)?;
    Ok(digest)
}
