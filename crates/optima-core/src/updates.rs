//! Optima.Core.Updates, the parts without a network: the signed payload and its check, versions,
//! and GitHub's latest-release answer. Asset names, payload bytes and the key are the 0.8.8 contract.

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use p256::ecdsa::signature::Verifier;
use p256::ecdsa::{Signature, VerifyingKey};
use p256::pkcs8::DecodePublicKey;

use crate::text;

/// The release key every 0.8.x verified with (SubjectPublicKeyInfo, base64).
pub const PUBLIC_KEY: &str = "MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEOv8ug2dGAaOzAnv/rTe561J2n4sYcobtoKA+e0QWLg6STl/qdtKWCRjvEJtjMJ3jN1sMzztXGDkAB71DDuavbw==";

pub const RELEASES_PAGE: &str = "https://github.com/inspectsoftware/Optima/releases";
pub const LATEST_RELEASE_URL: &str = "https://api.github.com/repos/inspectsoftware/Optima/releases/latest";
pub const DOWNLOAD_ROOT: &str = "https://github.com/inspectsoftware/Optima/releases/download/";
/// Nothing this large is an Optima setup.
pub const MAX_SETUP_BYTES: i64 = 400 * 1024 * 1024;

/// System.Version: two to four parts; a part that was not given is -1.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Version {
    pub major: i32,
    pub minor: i32,
    pub build: i32,
    pub revision: i32,
}

impl Version {
    pub const fn new(major: i32, minor: i32, build: i32) -> Self {
        Self { major, minor, build, revision: -1 }
    }

    /// `Version.TryParse`: "1.2", "1.2.3" or "1.2.3.4", non-negative whole numbers.
    pub fn parse(text: &str) -> Option<Self> {
        let parts: Vec<i32> = text.trim().split('.').map(|p| p.parse::<u32>().ok().and_then(|n| i32::try_from(n).ok())).collect::<Option<_>>()?;
        match parts[..] {
            [major, minor] => Some(Self { major, minor, build: -1, revision: -1 }),
            [major, minor, build] => Some(Self { major, minor, build, revision: -1 }),
            [major, minor, build, revision] => Some(Self { major, minor, build, revision }),
            _ => None,
        }
    }

    /// "major.minor.build", a missing build as 0: how versions are named in assets and the payload.
    pub fn three(&self) -> String {
        format!("{}.{}.{}", self.major, self.minor, self.build.max(0))
    }

    fn key(&self) -> (i32, i32, i32) {
        (self.major, self.minor, self.build.max(0))
    }
}

/// This build's version, as the setup and the User-Agent name it.
pub fn current_version() -> Version {
    Version::parse(env!("CARGO_PKG_VERSION")).expect("the crate version is a version")
}

/// Newer by major, minor and build; the revision does not count.
pub fn is_newer(release: Version, current: Version) -> bool {
    release.key() > current.key()
}

/// The bytes a release signature covers: "optima-update\n" + version + "\n" + UPPERCASE hex(SHA-256 of the setup).
pub fn payload(setup_sha256: &[u8], version: Version) -> Vec<u8> {
    let hex: String = setup_sha256.iter().map(|b| format!("{b:02X}")).collect();
    format!("optima-update\n{}\n{hex}", version.three()).into_bytes()
}

/// ECDSA P-256 / SHA-256 over the payload, the signature base64 r‖s. Anything malformed is false.
pub fn verify(setup_sha256: &[u8], version: Version, signature: &str, public_key: &str) -> bool {
    let Ok(key_der) = BASE64.decode(public_key) else { return false };
    let Ok(key) = VerifyingKey::from_public_key_der(&key_der) else { return false };
    let Ok(sig_bytes) = BASE64.decode(signature.trim()) else { return false };
    let Ok(sig) = Signature::from_slice(&sig_bytes) else { return false };
    key.verify(&payload(setup_sha256, version), &sig).is_ok()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateRelease {
    pub version: Version,
    pub setup_name: String,
    pub setup_url: String,
    pub signature_url: String,
    pub setup_size: i64,
}

/// GitHub's latest-release JSON: a release only when it has `Optima-Setup-x.y.z.exe` and its `.sig`
/// on GitHub's own download host, and the setup is not absurdly large.
pub fn parse_latest_release(json: &str) -> Option<UpdateRelease> {
    let root: serde_json::Value = serde_json::from_str(json).ok()?;
    let tag = root.get("tag_name")?.as_str().filter(|t| !t.is_empty())?;
    let version = Version::parse(tag.trim_start_matches(['v', 'V']))?;
    let assets = root.get("assets")?.as_array()?;
    let setup_name = format!("Optima-Setup-{}.exe", version.three());
    let sig_name = format!("{setup_name}.sig");
    let (mut setup_url, mut signature_url, mut size) = (None, None, 0);
    for asset in assets {
        let (Some(name), Some(url)) = (asset.get("name").and_then(|v| v.as_str()), asset.get("browser_download_url").and_then(|v| v.as_str())) else {
            continue;
        };
        if !url.starts_with(DOWNLOAD_ROOT) {
            continue;
        }
        if text::eq_ignore_case(name, &setup_name) {
            setup_url = Some(url.to_string());
            size = asset.get("size").and_then(|s| s.as_i64()).unwrap_or(0);
        } else if text::eq_ignore_case(name, &sig_name) {
            signature_url = Some(url.to_string());
        }
    }
    if size > MAX_SETUP_BYTES {
        return None;
    }
    Some(UpdateRelease { version, setup_name, setup_url: setup_url?, signature_url: signature_url?, setup_size: size })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_parse_and_compare_like_system_version() {
        assert_eq!(Version::parse("0.8.8"), Some(Version::new(0, 8, 8)));
        assert_eq!(Version::parse("1.2").map(|v| v.three()), Some("1.2.0".into()));
        assert_eq!(Version::parse("1"), None);
        assert_eq!(Version::parse("1.x.3"), None);
        assert!(is_newer(Version::parse("0.9").unwrap(), Version::new(0, 8, 8)));
        assert!(!is_newer(Version::parse("0.9.0.5").unwrap(), Version::new(0, 9, 0)));
        assert_eq!(current_version().three(), env!("CARGO_PKG_VERSION"));
    }

    fn release(tag: &str, assets: &str) -> Option<UpdateRelease> {
        parse_latest_release(&format!(r#"{{"tag_name":"{tag}","assets":[{assets}]}}"#))
    }

    fn asset(name: &str, size: i64) -> String {
        format!(r#"{{"name":"{name}","browser_download_url":"{DOWNLOAD_ROOT}v0.9.0/{name}","size":{size}}}"#)
    }

    #[test]
    fn a_release_needs_its_setup_and_signature_on_githubs_host() {
        let both = format!("{},{}", asset("Optima-Setup-0.9.0.exe", 5_000_000), asset("Optima-Setup-0.9.0.exe.sig", 96));
        let r = release("v0.9.0", &both).unwrap();
        assert_eq!((r.setup_name.as_str(), r.setup_size), ("Optima-Setup-0.9.0.exe", 5_000_000));
        assert!(r.signature_url.ends_with(".sig"));

        assert_eq!(release("v0.9.0", &asset("Optima-Setup-0.9.0.exe", 1)), None);
        let elsewhere = both.replace(DOWNLOAD_ROOT, "https://example.com/");
        assert_eq!(release("v0.9.0", &elsewhere), None);
        let huge = format!("{},{}", asset("Optima-Setup-0.9.0.exe", MAX_SETUP_BYTES + 1), asset("Optima-Setup-0.9.0.exe.sig", 96));
        assert_eq!(release("v0.9.0", &huge), None);
        assert_eq!(release("nightly", &both), None);
        assert_eq!(parse_latest_release("not json"), None);
    }
}
