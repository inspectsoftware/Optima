//! Optima.Core.Updates: the signed payload and its check, versions, GitHub's latest-release answer,
//! and the check and download against the project's releases (UpdateService.cs). Asset names, payload
//! bytes and the key are the 0.8.8 contract. Installing is the app's part: starting the setup and
//! closing.

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use p256::ecdsa::signature::Verifier;
use p256::ecdsa::{Signature, VerifyingKey};
use p256::pkcs8::DecodePublicKey;
use sha2::{Digest, Sha256};
use ureq::http::Request;

use crate::configuration::AppPaths;
use crate::error::{Cancel, Error};
use crate::net::Transport;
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

impl UpdateRelease {
    pub fn version_text(&self) -> String {
        self.version.three()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateCheckStatus {
    /// The latest release is this build, or older.
    UpToDate,
    /// A newer release is there and can be installed.
    Available,
    /// The check could not be completed (offline, GitHub answered with an error).
    Failed,
}

/// What a check found, with a sentence that can be shown as it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateCheckResult {
    pub status: UpdateCheckStatus,
    pub release: Option<UpdateRelease>,
    pub detail: String,
}

/// A downloaded and verified setup, or the reason there is none.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateDownloadResult {
    pub setup_path: Option<PathBuf>,
    pub detail: String,
}

impl UpdateDownloadResult {
    pub fn ok(&self) -> bool {
        self.setup_path.is_some()
    }
}

const CHECK_TIMEOUT: Duration = Duration::from_secs(15);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// Looks for a newer Optima on the project's GitHub releases, and fetches and verifies its setup.
/// Nothing here fails to the caller, and nothing downloaded is handed back unless `verify` says it
/// is Optima's.
pub struct UpdateService<'a> {
    http: &'a dyn Transport,
    folder: PathBuf,
    public_key: &'a str,
}

impl<'a> UpdateService<'a> {
    /// Production passes `net::shared()`; the key is always the one this build was compiled with.
    pub fn new(paths: &AppPaths, http: &'a dyn Transport) -> Self {
        Self { http, folder: paths.root.join("updates"), public_key: PUBLIC_KEY }
    }

    fn get(&self, url: &str, timeout: Duration) -> Result<ureq::http::Response<ureq::Body>, Error> {
        let request = Request::get(url).header("Accept", "application/vnd.github+json").body(Vec::new()).map_err(|e| Error::other(e.to_string()))?;
        self.http.send(request, timeout).map_err(|e| Error::other(e.to_string()))
    }

    /// The cancel is looked at once the call is back: a blocking call cannot be stopped, only bounded.
    pub fn check(&self, cancel: &Cancel) -> UpdateCheckResult {
        let result = |status, release, detail: String| UpdateCheckResult { status, release, detail };
        let answer = self.get(LATEST_RELEASE_URL, CHECK_TIMEOUT).and_then(|mut response| {
            let text = response.body_mut().read_to_string().map_err(|e| Error::other(e.to_string()))?;
            Ok((response.status(), text))
        });
        let (status, json) = match answer {
            Ok(answer) if !cancel.is_cancelled() => answer,
            Ok(_) => return result(UpdateCheckStatus::Failed, None, "The update check was cancelled.".into()),
            Err(_) if cancel.is_cancelled() => return result(UpdateCheckStatus::Failed, None, "The update check was cancelled.".into()),
            Err(e) => {
                tracing::debug!("Update check failed: {e}");
                return result(UpdateCheckStatus::Failed, None, "GitHub could not be reached for the update check.".into());
            }
        };
        if !status.is_success() {
            tracing::debug!("Update check answered {}", status.as_u16());
            return result(UpdateCheckStatus::Failed, None, format!("GitHub answered the update check with {}.", status.as_u16()));
        }
        match parse_latest_release(&json).filter(|r| is_newer(r.version, current_version())) {
            Some(release) => {
                tracing::info!("Optima {} is available", release.version_text());
                let detail = format!("Optima {} is available.", release.version_text());
                result(UpdateCheckStatus::Available, Some(release), detail)
            }
            None => result(UpdateCheckStatus::UpToDate, None, format!("Optima {} is the latest version.", current_version().three())),
        }
    }

    /// Fetches the setup and its signature and checks one against the other. The file only gets its
    /// .exe name once it has passed, so nothing unverified in the folder can be started by mistake,
    /// and a download that fails or does not verify is deleted. `progress` gets 0..1.
    pub fn download(&self, release: &UpdateRelease, progress: Option<&dyn Fn(f64)>, cancel: &Cancel) -> UpdateDownloadResult {
        let target = self.folder.join(&release.setup_name);
        let partial = self.folder.join(format!("{}.part", release.setup_name));
        match self.fetch_verified(release, &target, &partial, progress, cancel) {
            Ok(result) => result,
            Err(e) => {
                let _ = fs::remove_file(&partial);
                tracing::warn!("Downloading the update failed: {e}");
                let detail = if cancel.is_cancelled() { "The download was cancelled.".into() } else { format!("The update could not be downloaded: {e}") };
                UpdateDownloadResult { setup_path: None, detail }
            }
        }
    }

    fn fetch_verified(
        &self,
        release: &UpdateRelease,
        target: &Path,
        partial: &Path,
        progress: Option<&dyn Fn(f64)>,
        cancel: &Cancel,
    ) -> Result<UpdateDownloadResult, Error> {
        fs::create_dir_all(&self.folder)?;
        // Earlier downloads, whatever became of them. One setup at a time is all there ever is.
        for old in fs::read_dir(&self.folder)? {
            let old = old?;
            if old.file_type()?.is_file() {
                fs::remove_file(old.path())?;
            }
        }

        let started = std::time::Instant::now();
        let left = || DOWNLOAD_TIMEOUT.saturating_sub(started.elapsed());
        let signature = self.fetch_text(&release.signature_url, left())?;
        cancel.check()?;

        let response = self.get(&release.setup_url, left())?;
        ensure_success(response.status())?;
        let expected = response.body().content_length().map_or(release.setup_size, |n| n as i64);
        if expected > MAX_SETUP_BYTES {
            return Ok(UpdateDownloadResult {
                setup_path: None,
                detail: "The download is far too large to be an Optima setup, so it was not fetched.".into(),
            });
        }

        let mut source = response.into_body().into_reader();
        let mut sha = Sha256::new();
        {
            let mut file = fs::File::create(partial)?;
            let mut buffer = vec![0u8; 128 * 1024];
            let mut total: i64 = 0;
            loop {
                cancel.check()?;
                let read = source.read(&mut buffer)?;
                if read == 0 {
                    break;
                }
                total += read as i64;
                if total > MAX_SETUP_BYTES {
                    return Err(Error::other("The download kept growing past the size of any Optima setup."));
                }
                sha.update(&buffer[..read]);
                file.write_all(&buffer[..read])?;
                if let Some(report) = progress.filter(|_| expected > 0) {
                    report((total as f64 / expected as f64).min(1.0));
                }
            }
        }

        if !verify(&sha.finalize(), release.version, &signature, self.public_key) {
            fs::remove_file(partial)?;
            tracing::error!("The downloaded setup for {} does not carry Optima's signature", release.version_text());
            return Ok(UpdateDownloadResult {
                setup_path: None,
                detail: "The downloaded setup is not signed by Optima's key, so it was deleted and not run.".into(),
            });
        }
        fs::rename(partial, target)?;
        tracing::info!("Update {} downloaded and verified", release.version_text());
        Ok(UpdateDownloadResult { setup_path: Some(target.to_path_buf()), detail: "Downloaded and verified.".into() })
    }

    fn fetch_text(&self, url: &str, timeout: Duration) -> Result<String, Error> {
        let mut response = self.get(url, timeout)?;
        ensure_success(response.status())?;
        response.body_mut().read_to_string().map_err(|e| Error::other(e.to_string()))
    }
}

fn ensure_success(status: ureq::http::StatusCode) -> Result<(), Error> {
    if status.is_success() { Ok(()) } else { Err(Error::other(format!("Response status code does not indicate success: {}.", status.as_u16()))) }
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

    // UpdateServiceTests: the check decides what is offered, and the signature what is run as
    // administrator. Both without a network; the key is one made for the test.

    use crate::configuration::store::tests::TempDir;
    use crate::net::tests::Fake;
    use p256::ecdsa::SigningKey;
    use p256::ecdsa::signature::Signer;
    use p256::pkcs8::EncodePublicKey;

    fn test_key() -> SigningKey {
        SigningKey::from_slice(&[7u8; 32]).unwrap()
    }

    fn public_key_of(key: &SigningKey) -> String {
        BASE64.encode(p256::PublicKey::from(key.verifying_key()).to_public_key_der().unwrap().as_bytes())
    }

    fn sign(setup_sha256: &[u8], version: Version, key: &SigningKey) -> String {
        let signature: Signature = key.sign(&payload(setup_sha256, version));
        BASE64.encode(signature.to_bytes())
    }

    /// GitHub's answer naming each URL's last segment as the asset.
    fn release_json(tag: &str, urls: &[String]) -> String {
        let assets: Vec<String> = urls
            .iter()
            .map(|url| format!(r#"{{"name":"{}","size":1234,"browser_download_url":"{url}"}}"#, &url[url.rfind('/').unwrap() + 1..]))
            .collect();
        format!(r#"{{"tag_name":"{tag}","prerelease":false,"assets":[{}]}}"#, assets.join(","))
    }

    fn setup_and_signature(version: &str) -> Vec<String> {
        vec![format!("{DOWNLOAD_ROOT}v{version}/Optima-Setup-{version}.exe"), format!("{DOWNLOAD_ROOT}v{version}/Optima-Setup-{version}.exe.sig")]
    }

    #[test]
    fn a_release_with_its_setup_and_signature_is_offered() {
        let r = parse_latest_release(&release_json("v0.9.0", &setup_and_signature("0.9.0"))).unwrap();
        assert_eq!((r.version_text().as_str(), r.setup_name.as_str()), ("0.9.0", "Optima-Setup-0.9.0.exe"));
        assert!(r.signature_url.ends_with(".exe.sig"));
    }

    #[test]
    fn releases_that_cannot_be_installed_safely_are_not_offered() {
        let parse = |tag: &str, urls: &[String]| parse_latest_release(&release_json(tag, urls));
        // No signature: there is nothing to check the setup against.
        assert_eq!(parse("v0.9.0", &setup_and_signature("0.9.0")[..1]), None);
        // A preview tag is not a version this build would move to by itself.
        assert_eq!(parse("v0.9.0-preview.1", &setup_and_signature("0.9.0")), None);
        // The portable zip alone is not a setup.
        assert_eq!(parse("v0.9.0", &[format!("{DOWNLOAD_ROOT}v0.9.0/Optima-v0.9.0-win-x64.zip")]), None);
        // A setup anywhere but this project's own release downloads.
        let elsewhere = ["https://example.com/Optima-Setup-0.9.0.exe".to_string(), "https://example.com/Optima-Setup-0.9.0.exe.sig".to_string()];
        assert_eq!(parse("v0.9.0", &elsewhere), None);
        // A setup for another version under this tag.
        assert_eq!(parse("v0.9.0", &setup_and_signature("0.8.0")), None);
        assert_eq!(parse_latest_release("[]"), None);
    }

    #[test]
    fn newer_means_a_higher_three_part_version() {
        for (release, current, expected) in [("0.8.1", "0.8.0.0", true), ("0.9", "0.8.5.0", true), ("0.8.0", "0.8.0.0", false), ("0.7.9", "0.8.0.0", false)] {
            assert_eq!(is_newer(Version::parse(release).unwrap(), Version::parse(current).unwrap()), expected, "{release} {current}");
        }
    }

    #[test]
    fn a_signature_holds_for_exactly_the_setup_and_version_it_was_made_for() {
        let key = test_key();
        let public = public_key_of(&key);
        let hash = Sha256::digest(b"the setup");
        let version = Version::new(0, 9, 0);
        let signature = sign(&hash, version, &key);

        assert!(verify(&hash, version, &signature, &public));
        // The running build spells its version with four parts; it is the same version.
        assert!(verify(&hash, Version::parse("0.9.0.0").unwrap(), &signature, &public));

        assert!(!verify(&Sha256::digest(b"another file"), version, &signature, &public));
        // An old setup with its real signature, offered again as something newer.
        assert!(!verify(&hash, Version::new(0, 9, 1), &signature, &public));
        let stranger = public_key_of(&SigningKey::from_slice(&[9u8; 32]).unwrap());
        assert!(!verify(&hash, version, &signature, &stranger));
        assert!(!verify(&hash, version, "not a signature", &public));
        assert!(!verify(&hash, version, &signature, "not a key"));
    }

    #[test]
    fn the_key_in_this_build_is_a_usable_public_key() {
        assert!(VerifyingKey::from_public_key_der(&BASE64.decode(PUBLIC_KEY).unwrap()).is_ok());
    }

    struct Site {
        _dir: TempDir,
        paths: AppPaths,
        key: SigningKey,
        public: String,
    }

    impl Site {
        fn new() -> Self {
            let dir = TempDir::new("updates");
            let paths = AppPaths::new(&dir.0);
            let key = test_key();
            let public = public_key_of(&key);
            Self { _dir: dir, paths, key, public }
        }

        fn service<'a>(&'a self, http: &'a Fake) -> UpdateService<'a> {
            UpdateService { public_key: &self.public, ..UpdateService::new(&self.paths, http) }
        }

        /// The setup body for any URL but the signature's.
        fn serving(&self, setup_body: &str, signature: String) -> Fake {
            let body = setup_body.to_string();
            Fake::new(move |r| Ok((200, if r.uri().path().ends_with(".sig") { signature.clone() } else { body.clone() })))
        }

        fn signature_for(&self, setup_body: &str) -> String {
            sign(&Sha256::digest(setup_body.as_bytes()), Version::new(0, 9, 0), &self.key)
        }
    }

    fn the_release() -> UpdateRelease {
        parse_latest_release(&release_json("v0.9.0", &setup_and_signature("0.9.0"))).unwrap()
    }

    #[test]
    fn a_verified_download_is_handed_back_under_its_setup_name() {
        let site = Site::new();
        let fake = site.serving("the setup", site.signature_for("the setup"));
        let seen = std::sync::Mutex::new(Vec::new());
        let report = |p: f64| seen.lock().unwrap().push(p);
        let result = site.service(&fake).download(&the_release(), Some(&report), &Cancel::new());

        assert!(result.ok(), "{}", result.detail);
        let path = result.setup_path.unwrap();
        assert_eq!(path.file_name().unwrap(), "Optima-Setup-0.9.0.exe");
        assert_eq!(fs::read_to_string(&path).unwrap(), "the setup");
        assert_eq!(seen.lock().unwrap().last(), Some(&1.0));
    }

    #[test]
    fn a_download_that_is_not_what_was_signed_is_deleted_and_not_handed_back() {
        let site = Site::new();
        let fake = site.serving("something else entirely", site.signature_for("the setup"));
        let result = site.service(&fake).download(&the_release(), None, &Cancel::new());

        assert!(!result.ok());
        assert!(result.detail.contains("not signed"));
        assert_eq!(fs::read_dir(site.paths.root.join("updates")).unwrap().count(), 0);
    }

    #[test]
    fn a_cancelled_download_says_so_and_leaves_nothing() {
        let site = Site::new();
        let fake = site.serving("the setup", site.signature_for("the setup"));
        let cancel = Cancel::new();
        cancel.cancel();
        let result = site.service(&fake).download(&the_release(), None, &cancel);

        assert_eq!(result.detail, "The download was cancelled.");
        assert_eq!(fs::read_dir(site.paths.root.join("updates")).unwrap().count(), 0);
    }

    #[test]
    fn an_outage_is_an_answer_and_not_a_panic() {
        let site = Site::new();
        let fake = Fake::always_throws();
        let service = site.service(&fake);
        let check = service.check(&Cancel::new());
        assert_eq!(check.status, UpdateCheckStatus::Failed);
        assert_eq!(check.detail, "GitHub could not be reached for the update check.");
        assert!(!service.download(&the_release(), None, &Cancel::new()).ok());
    }

    #[test]
    fn the_check_offers_only_what_is_newer_than_this_build() {
        let site = Site::new();
        let older = Fake::answering(200, &release_json("v0.0.1", &setup_and_signature("0.0.1")));
        let newer = Fake::answering(200, &release_json("v99.0.0", &setup_and_signature("99.0.0")));

        assert_eq!(site.service(&older).check(&Cancel::new()).status, UpdateCheckStatus::UpToDate);
        let found = site.service(&newer).check(&Cancel::new());
        assert_eq!(found.status, UpdateCheckStatus::Available);
        assert_eq!(found.release.unwrap().version_text(), "99.0.0");
        assert_eq!(found.detail, "Optima 99.0.0 is available.");
        assert_eq!(newer.last_url().unwrap(), LATEST_RELEASE_URL);

        let refused = Fake::answering(403, "rate limited");
        assert_eq!(site.service(&refused).check(&Cancel::new()).detail, "GitHub answered the update check with 403.");
    }
}
