//! Finds newer OpenSense releases on GitHub and downloads the matching installer or portable zip, verified against the
//! SHA-256 digest GitHub publishes for every release asset.

use std::fmt;
use std::io::Write;
use std::path::Path;

use serde::Deserialize;

/// How this copy of OpenSense was deployed, which decides what an update downloads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstallKind {
    /// Installed by setup: updated by running the next setup.
    Installer,
    /// Extracted from the portable zip: updated by replacing its files.
    Portable,
}

/// A three-part version (major.minor.patch).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Version(pub u32, pub u32, pub u32);

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.0, self.1, self.2)
    }
}

impl Version {
    pub fn current() -> Self {
        parse_version(env!("CARGO_PKG_VERSION")).unwrap_or_default()
    }
}

/// A plain file name with a single normal path component and no directory or drive separators.
pub fn is_safe_asset_name(name: &str) -> bool {
    if name.is_empty() || name.contains(['/', '\\', ':']) {
        return false;
    }
    let mut components = Path::new(name).components();
    matches!(
        (components.next(), components.next()),
        (Some(std::path::Component::Normal(_)), None)
    )
}

/// Requires an `https://` scheme (case-insensitive) with no control characters.
pub fn is_https_url(url: &str) -> bool {
    url.get(..8).is_some_and(|p| p.eq_ignore_ascii_case("https://"))
        && url.len() > 8
        && !url.chars().any(char::is_control)
}

/// Parses a `sha256:<64 hex chars>` digest without panicking on non-ASCII UTF-8 boundaries.
fn parse_sha256_digest(digest: &str) -> Option<String> {
    let prefix = digest.get(..7)?;
    if !prefix.eq_ignore_ascii_case("sha256:") {
        return None;
    }
    let hex = digest.get(7..)?;
    if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(hex.to_ascii_lowercase())
}

/// "v1.2.3" or "1.2.3" (no pre-release suffix) as a three-part version; a fourth part may only be 0.
pub fn parse_version(tag: &str) -> Option<Version> {
    let parts: Vec<&str> = tag.trim_start_matches(['v', 'V']).split('.').collect();
    if !(3..=4).contains(&parts.len()) {
        return None;
    }
    let mut numbers = [0u32; 4];
    for (slot, part) in numbers.iter_mut().zip(&parts) {
        if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        *slot = part.parse().ok()?;
    }
    (numbers[3] == 0).then_some(Version(numbers[0], numbers[1], numbers[2]))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseAsset {
    pub name: String,
    pub download_url: String,
    pub api_url: String,
    pub size: u64,
    pub digest: Option<String>,
}

/// A release newer than the running version, and the file this copy updates from (`None` if it has none).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AvailableUpdate {
    pub version: Version,
    pub tag: String,
    pub name: String,
    pub release_page: String,
    pub asset: Option<ReleaseAsset>,
}

/// Why a download could not be verified.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VerificationFailure {
    /// GitHub published no SHA-256 digest for the asset.
    NoDigest,
    /// The download does not match the published digest.
    DigestMismatch,
}

#[derive(Debug)]
pub enum UpdateError {
    /// The request failed or GitHub answered with an error.
    Http(String),
    /// GitHub's answer was not what the API documents.
    Json(String),
    Io(std::io::Error),
    Verification(VerificationFailure, String),
    /// The update holds no app to run.
    InvalidData(String),
}

impl fmt::Display for UpdateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            UpdateError::Http(message) | UpdateError::Json(message) | UpdateError::InvalidData(message) => {
                f.write_str(message)
            }
            UpdateError::Io(error) => write!(f, "{error}"),
            UpdateError::Verification(_, message) => f.write_str(message),
        }
    }
}

impl From<std::io::Error> for UpdateError {
    fn from(error: std::io::Error) -> Self {
        UpdateError::Io(error)
    }
}

/// What the updater needs from HTTP (Windows' own client in the app, a fake in the tests).
pub trait HttpClient: Send + Sync {
    /// The body of `url`, or `None` for 404 Not Found.
    fn get(&self, url: &str) -> Result<Option<Vec<u8>>, UpdateError>;

    /// Streams the body of `url` to `chunk`, after telling `length` the size the server announces.
    fn stream(
        &self,
        url: &str,
        length: &mut dyn FnMut(Option<u64>),
        chunk: &mut dyn FnMut(&[u8]) -> std::io::Result<()>,
    ) -> Result<(), UpdateError>;
}

#[derive(Deserialize)]
struct GitHubRelease {
    tag_name: String,
    name: Option<String>,
    html_url: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GitHubAsset>,
}

#[derive(Clone, Deserialize)]
pub struct GitHubAsset {
    pub name: String,
    pub url: String,
    pub browser_download_url: String,
    #[serde(default)]
    pub size: u64,
    pub digest: Option<String>,
}

pub struct GitHubUpdater<H: HttpClient> {
    http: H,
    /// GitHub "owner/name".
    repository: String,
    current: Version,
}

impl<H: HttpClient> GitHubUpdater<H> {
    pub fn new(http: H, repository: impl Into<String>, current: Version) -> Self {
        Self {
            http,
            repository: repository.into(),
            current,
        }
    }

    /// The latest stable release if it is newer than this one; drafts and pre-releases are ignored.
    pub fn check(&self, kind: InstallKind) -> Result<Option<AvailableUpdate>, UpdateError> {
        let url = format!("https://api.github.com/repos/{}/releases/latest", self.repository);
        let Some(body) = self.http.get(&url)? else {
            log::info!("No releases published yet for {}", self.repository);
            return Ok(None);
        };
        let release: GitHubRelease = serde_json::from_slice(&body).map_err(|e| UpdateError::Json(e.to_string()))?;
        if release.draft || release.prerelease {
            return Ok(None);
        }
        let Some(version) = parse_version(&release.tag_name) else {
            return Ok(None);
        };
        log::info!("Latest release is {}; running {}", release.tag_name, self.current);
        if version <= self.current {
            return Ok(None);
        }
        let name = release
            .name
            .filter(|n| !n.trim().is_empty())
            .unwrap_or_else(|| release.tag_name.clone());
        Ok(Some(AvailableUpdate {
            version,
            asset: select_asset(&release.assets, kind, cfg!(target_arch = "aarch64")),
            tag: release.tag_name,
            name,
            release_page: release.html_url,
        }))
    }

    /// Downloads `asset` to `path` and checks its SHA-256 digest; `progress` gets the share done (0–1).
    pub fn download(
        &self,
        asset: &ReleaseAsset,
        path: &Path,
        progress: &mut dyn FnMut(f64),
    ) -> Result<(), UpdateError> {
        if !is_safe_asset_name(&asset.name) {
            return Err(UpdateError::InvalidData(format!(
                "Refusing unsafe release asset name: {}",
                asset.name
            )));
        }
        // Older API responses may omit the digest on the release listing; the asset itself always has it.
        let digest = match &asset.digest {
            Some(digest) => Some(digest.clone()),
            None => match self.http.get(&asset.api_url)? {
                Some(body) => {
                    serde_json::from_slice::<GitHubAsset>(&body)
                        .map_err(|e| UpdateError::Json(e.to_string()))?
                        .digest
                }
                None => None,
            },
        };
        let Some(expected) = digest.as_deref().and_then(parse_sha256_digest) else {
            return Err(UpdateError::Verification(
                VerificationFailure::NoDigest,
                format!(
                    "GitHub published no SHA-256 digest for {}, so it cannot be verified.",
                    asset.name
                ),
            ));
        };

        if let Some(directory) = path.parent() {
            std::fs::create_dir_all(directory)?;
        }
        let mut file = std::fs::File::create(path)?;
        let mut hash = crate::platform::Sha256::new();
        let total = std::cell::Cell::new(asset.size);
        let mut received = 0u64;
        let streamed = self.http.stream(
            &asset.download_url,
            &mut |length| {
                if let Some(length) = length.filter(|l| *l > 0) {
                    total.set(length);
                }
            },
            &mut |chunk| {
                file.write_all(chunk)?;
                hash.update(chunk);
                received += chunk.len() as u64;
                if total.get() > 0 {
                    progress((received as f64 / total.get() as f64).min(1.0));
                }
                Ok(())
            },
        );
        drop(file);
        if let Err(error) = streamed {
            _ = std::fs::remove_file(path);
            return Err(error);
        }

        let actual = hash.finish_hex();
        if actual != expected {
            _ = std::fs::remove_file(path);
            return Err(UpdateError::Verification(
                VerificationFailure::DigestMismatch,
                format!(
                    "{} does not match its published SHA-256 digest (expected {expected}, got {actual}).",
                    asset.name
                ),
            ));
        }
        log::info!("Downloaded and verified {} to {}", asset.name, path.display());
        Ok(())
    }
}

/// The installer or portable zip for this architecture, by the names CI gives them.
pub fn select_asset(assets: &[GitHubAsset], kind: InstallKind, arm64: bool) -> Option<ReleaseAsset> {
    let arch = if arm64 { "arm64" } else { "x64" };
    let suffix = match kind {
        InstallKind::Installer => format!("-Setup-{arch}.exe"),
        InstallKind::Portable => format!("-Portable-{arch}.zip"),
    }
    .to_ascii_lowercase();
    assets
        .iter()
        .find(|a| is_safe_asset_name(&a.name) && a.name.to_ascii_lowercase().ends_with(&suffix))
        .map(|a| ReleaseAsset {
            name: a.name.clone(),
            download_url: a.browser_download_url.clone(),
            api_url: a.url.clone(),
            size: a.size,
            digest: a.digest.clone(),
        })
}

/// GitHub's "owner/name" from the repository URL in Cargo.toml.
pub fn repository() -> &'static str {
    env!("CARGO_PKG_REPOSITORY")
        .trim_start_matches("https://github.com/")
        .trim_matches('/')
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::path::PathBuf;

    use super::*;

    const SETUP: &[u8] = b"pretend installer";

    fn setup_digest() -> String {
        let hash: String = crate::platform::sha256(SETUP)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        format!("sha256:{hash}")
    }

    /// Answers the URLs the updater uses (and an asset without a digest); 404 for anything else.
    struct FakeGitHub(HashMap<String, Vec<u8>>);

    impl HttpClient for FakeGitHub {
        fn get(&self, url: &str) -> Result<Option<Vec<u8>>, UpdateError> {
            Ok(self.0.get(url).cloned())
        }

        fn stream(
            &self,
            url: &str,
            length: &mut dyn FnMut(Option<u64>),
            chunk: &mut dyn FnMut(&[u8]) -> std::io::Result<()>,
        ) -> Result<(), UpdateError> {
            let body = self.0.get(url).ok_or_else(|| UpdateError::Http("404".into()))?;
            length(Some(body.len() as u64));
            for part in body.chunks(5) {
                chunk(part)?;
            }
            Ok(())
        }
    }

    fn updater(release: Option<String>) -> GitHubUpdater<FakeGitHub> {
        let mut answers = HashMap::new();
        if let Some(release) = release {
            answers.insert(
                "https://api.github.com/repos/owner/opensense/releases/latest".to_owned(),
                release.into_bytes(),
            );
        }
        answers.insert(
            "https://api.github.com/assets/setup".into(),
            format!(
                r#"{{ "name": "setup", "url": "https://api.github.com/assets/setup", "browser_download_url": "https://github.com/download/setup", "size": 1, "digest": "{}" }}"#,
                setup_digest()
            )
            .into_bytes(),
        );
        answers.insert("https://github.com/download/setup".into(), SETUP.to_vec());
        answers.insert(
            "https://api.github.com/assets/unpublished".into(),
            br#"{ "name": "unpublished", "url": "https://api.github.com/assets/unpublished", "browser_download_url": "https://github.com/download/unpublished", "size": 1 }"#.to_vec(),
        );
        answers.insert("https://github.com/download/unpublished".into(), SETUP.to_vec());
        GitHubUpdater::new(FakeGitHub(answers), "owner/opensense", Version(0, 1, 0))
    }

    fn release(tag: &str, setup_digest_json: &str) -> String {
        let bare = tag.trim_start_matches('v');
        format!(
            r#"{{
  "tag_name": "{tag}", "name": "OpenSense {tag}", "html_url": "https://github.com/owner/opensense/releases/tag/{tag}",
  "draft": false, "prerelease": false, "published_at": "2026-10-01T12:00:00Z",
  "assets": [
    {{ "name": "OpenSense-{bare}-Setup-x64.exe", "url": "https://api.github.com/assets/setup",
      "browser_download_url": "https://github.com/download/setup", "size": {size}, "digest": {setup_digest_json} }},
    {{ "name": "OpenSense-{bare}-Portable-x64.zip", "url": "https://api.github.com/assets/zip",
      "browser_download_url": "https://github.com/download/zip", "size": 1, "digest": "sha256:00" }}
  ]
}}"#,
            size = SETUP.len()
        )
    }

    fn published(tag: &str) -> String {
        release(tag, &format!("\"{}\"", setup_digest()))
    }

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let path = std::env::temp_dir().join("OpenSense.Tests").join(format!(
                "{}-{:?}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn tags_parse_as_three_part_versions() {
        assert_eq!(parse_version("v1.2.3"), Some(Version(1, 2, 3)));
        assert_eq!(parse_version("0.4.0"), Some(Version(0, 4, 0)));
        assert_eq!(parse_version("v1.2"), None);
        assert_eq!(parse_version("v1.2.3-beta"), None);
        assert_eq!(parse_version("nightly"), None);
    }

    #[test]
    fn newer_release_offers_the_installer_or_the_zip() {
        let update = updater(Some(published("v0.2.0")))
            .check(InstallKind::Installer)
            .unwrap()
            .unwrap();
        assert_eq!(update.version, Version(0, 2, 0));
        assert_eq!(update.asset.unwrap().name, "OpenSense-0.2.0-Setup-x64.exe");
        let update = updater(Some(published("v0.2.0")))
            .check(InstallKind::Portable)
            .unwrap()
            .unwrap();
        assert_eq!(update.asset.unwrap().name, "OpenSense-0.2.0-Portable-x64.zip");
    }

    #[test]
    fn same_or_older_release_or_none_is_not_an_update() {
        for tag in ["v0.1.0", "v0.0.9"] {
            assert!(
                updater(Some(published(tag)))
                    .check(InstallKind::Installer)
                    .unwrap()
                    .is_none()
            );
        }
        assert!(updater(None).check(InstallKind::Installer).unwrap().is_none());
    }

    #[test]
    fn download_is_verified_against_the_published_digest() {
        let directory = TempDir::new();
        let path = directory.0.join("setup.exe");
        let updater = updater(Some(published("v0.2.0")));
        let asset = updater.check(InstallKind::Installer).unwrap().unwrap().asset.unwrap();
        let mut progress = Vec::new();
        updater.download(&asset, &path, &mut |p| progress.push(p)).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), SETUP);
        assert_eq!(progress.last(), Some(&1.0));

        // A digest missing from the listing is fetched from the asset.
        let updater2 = self::updater(Some(release("v0.2.0", "null")));
        let asset = updater2.check(InstallKind::Installer).unwrap().unwrap().asset.unwrap();
        updater2.download(&asset, &path, &mut |_| {}).unwrap();
    }

    #[test]
    fn tampered_or_unpublished_downloads_are_refused_and_deleted() {
        let directory = TempDir::new();
        let path = directory.0.join("setup.exe");
        let tampered = updater(Some(release("v0.2.0", &format!("\"sha256:{}\"", "0".repeat(64)))));
        let asset = tampered.check(InstallKind::Installer).unwrap().unwrap().asset.unwrap();
        let refused = tampered.download(&asset, &path, &mut |_| {});
        assert!(matches!(
            refused,
            Err(UpdateError::Verification(VerificationFailure::DigestMismatch, _))
        ));
        assert!(!path.exists());

        let unpublished = ReleaseAsset {
            name: "unpublished".into(),
            download_url: "https://github.com/download/unpublished".into(),
            api_url: "https://api.github.com/assets/unpublished".into(),
            size: SETUP.len() as u64,
            digest: None,
        };
        let refused = updater(None).download(&unpublished, &path, &mut |_| {});
        assert!(matches!(
            refused,
            Err(UpdateError::Verification(VerificationFailure::NoDigest, _))
        ));
        assert!(!path.exists());
    }

    #[test]
    fn arm64_machines_pick_arm64_files() {
        let asset = |name: &str| GitHubAsset {
            name: name.into(),
            url: String::new(),
            browser_download_url: String::new(),
            size: 0,
            digest: None,
        };
        let assets = [
            asset("OpenSense-0.2.0-Setup-x64.exe"),
            asset("OpenSense-0.2.0-Setup-arm64.exe"),
        ];
        assert_eq!(
            select_asset(&assets, InstallKind::Installer, true).unwrap().name,
            "OpenSense-0.2.0-Setup-arm64.exe"
        );
    }

    #[test]
    fn unsafe_asset_names_are_rejected() {
        assert!(is_safe_asset_name("OpenSense-0.2.0-Setup-x64.exe"));
        assert!(is_safe_asset_name("OpenSense-0.2.0-Portable-arm64.zip"));
        for bad in [
            "",
            ".",
            "..",
            "../OpenSense-0.2.0-Setup-x64.exe",
            r"..\OpenSense-0.2.0-Setup-x64.exe",
            "sub/OpenSense-0.2.0-Setup-x64.exe",
            r"sub\OpenSense-0.2.0-Setup-x64.exe",
            "C:OpenSense-0.2.0-Setup-x64.exe",
            "OpenSense:stream-Setup-x64.exe",
        ] {
            assert!(!is_safe_asset_name(bad), "expected {bad:?} to be rejected");
        }
        let traversal = [GitHubAsset {
            name: "../OpenSense-0.2.0-Setup-x64.exe".into(),
            url: String::new(),
            browser_download_url: String::new(),
            size: 0,
            digest: None,
        }];
        assert!(select_asset(&traversal, InstallKind::Installer, false).is_none());
    }

    #[test]
    fn digest_parsing_handles_utf8_and_validates_sha256_hex() {
        let valid_upper = format!("SHA256:{}", "A".repeat(64));
        assert_eq!(parse_sha256_digest(&valid_upper), Some("a".repeat(64)));

        // Non-ASCII strings whose byte index 7 falls inside a multi-byte character must not panic.
        for bad in [
            "",
            "sha256:",
            "sha256:00",
            "éééééééé",
            "🦀🦀🦀🦀",
            &format!("sha256:{}", "g".repeat(64)),
            &format!("sha256:{}", "0".repeat(63)),
            &format!("sha256:{}", "0".repeat(65)),
            &format!("sha512:{}", "0".repeat(64)),
        ] {
            assert_eq!(parse_sha256_digest(bad), None, "expected {bad:?} to be rejected");
        }
    }

    #[test]
    fn https_url_validation_requires_https_scheme() {
        assert!(is_https_url("https://github.com/owner/opensense/releases/tag/v1.0.0"));
        assert!(is_https_url("HTTPS://api.github.com/repos/owner/opensense"));
        for bad in [
            "",
            "https://",
            "http://github.com/owner/opensense",
            "file:///C:/Windows/System32/calc.exe",
            "javascript:alert(1)",
            "https://example.com/\r\nfoo",
        ] {
            assert!(!is_https_url(bad), "expected {bad:?} to be rejected");
        }
    }
}
