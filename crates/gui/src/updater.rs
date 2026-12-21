//! Standalone auto-updater: check, download, verify (SHA256 + minisign),
//! replace binary, and restart. Skipped entirely in debug builds.

use std::io::Write;
use std::path::PathBuf;

use anyhow::{bail, Context, Result};
use futures::StreamExt;
use semver::Version;
use sha2::{Digest, Sha256};
use tokio::sync::mpsc;

// ─── Constants ───────────────────────────────────────────────────────────────

// A distribution must supply its own release channel and verification key at build time.
const RELEASES_OWNER: Option<&str> = option_env!("HARMNY_UPDATE_OWNER");
const RELEASES_REPO: Option<&str> = option_env!("HARMNY_UPDATE_REPO");
const MINISIGN_PUBLIC_KEY: Option<&str> = option_env!("HARMNY_UPDATE_PUBLIC_KEY");

pub fn configured() -> bool {
    [RELEASES_OWNER, RELEASES_REPO, MINISIGN_PUBLIC_KEY]
        .iter()
        .all(|v| v.is_some_and(|s| !s.trim().is_empty()))
}

const GITHUB_API: &str = "https://api.github.com";
const USER_AGENT: &str = "harmny-updater/1";

/// Throttle: don't auto-check more than once per 24 h.
pub const CHECK_INTERVAL_SECS: u64 = 86_400;

// ─── Types ───────────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct UpdateInfo {
    pub version: Version,
    pub asset_url: String,
    pub minisig_url: String,
    pub checksums_url: String,
}

#[derive(Debug, Clone)]
pub enum UpdateState {
    Idle,
    Checking,
    UpToDate,
    Available(UpdateInfo),
    Downloading(f32),
    Verifying,
    ReadyToRestart,
    Failed(String),
}

impl Default for UpdateState {
    fn default() -> Self {
        Self::Idle
    }
}

// ─── Helpers ─────────────────────────────────────────────────────────────────

pub fn current_version() -> Version {
    Version::parse(env!("CARGO_PKG_VERSION")).expect("CARGO_PKG_VERSION must be valid semver")
}

pub fn platform_asset_name() -> &'static str {
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        "harmny-windows-x64.exe"
    }
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        "harmny-macos-x64"
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        "harmny-macos-arm64"
    }
    #[cfg(not(any(
        all(target_os = "windows", target_arch = "x86_64"),
        all(target_os = "macos", target_arch = "x86_64"),
        all(target_os = "macos", target_arch = "aarch64"),
    )))]
    {
        "unsupported-platform"
    }
}

fn build_client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .build()
        .context("failed to build HTTP client")
}

// ─── Check ───────────────────────────────────────────────────────────────────

/// Query the GitHub releases API for the latest release.
/// Returns `None` if we are already at (or ahead of) the latest.
pub async fn check_for_update() -> Result<Option<UpdateInfo>> {
    if !configured() || cfg!(debug_assertions) {
        return Ok(None);
    }

    let client = build_client()?;
    let url = format!(
        "{GITHUB_API}/repos/{}/{}/releases/latest",
        RELEASES_OWNER.context("missing update owner")?,
        RELEASES_REPO.context("missing update repo")?
    );
    let resp: serde_json::Value = client
        .get(&url)
        .send()
        .await
        .context("release check request failed")?
        .error_for_status()
        .context("release API returned error")?
        .json()
        .await
        .context("failed to parse release JSON")?;

    let tag = resp["tag_name"]
        .as_str()
        .context("missing tag_name in release")?;
    let remote = Version::parse(tag.trim_start_matches('v')).context("invalid semver in tag")?;

    if remote <= current_version() {
        return Ok(None);
    }

    let assets = resp["assets"].as_array().context("missing assets array")?;

    let asset_name = platform_asset_name();
    let find_asset = |name: &str| -> Option<String> {
        assets.iter().find_map(|a| {
            if a["name"].as_str() == Some(name) {
                a["browser_download_url"].as_str().map(String::from)
            } else {
                None
            }
        })
    };

    let asset_url =
        find_asset(asset_name).with_context(|| format!("release has no asset: {asset_name}"))?;
    let minisig_url = find_asset(&format!("{asset_name}.minisig"))
        .with_context(|| format!("release has no minisig for: {asset_name}"))?;
    let checksums_url = find_asset("checksums.txt").context("release has no checksums.txt")?;

    Ok(Some(UpdateInfo {
        version: remote,
        asset_url,
        minisig_url,
        checksums_url,
    }))
}

// ─── Download ────────────────────────────────────────────────────────────────

/// Download the binary to a temp file, reporting fractional progress (0.0..=1.0).
/// Returns the path to the downloaded temp file.
pub async fn download_update(
    info: &UpdateInfo,
    progress_tx: mpsc::UnboundedSender<f32>,
) -> Result<PathBuf> {
    let client = build_client()?;
    let resp = client
        .get(&info.asset_url)
        .send()
        .await
        .context("download request failed")?
        .error_for_status()
        .context("download returned error status")?;

    let total = resp.content_length().unwrap_or(0);
    let mut stream = resp.bytes_stream();

    let mut tmp = tempfile::NamedTempFile::new().context("failed to create temp file")?;
    let mut downloaded: u64 = 0;

    while let Some(chunk) = stream.next().await {
        let chunk = chunk.context("download stream error")?;
        tmp.write_all(&chunk).context("failed to write temp file")?;
        downloaded += chunk.len() as u64;
        if total > 0 {
            let _ = progress_tx.send((downloaded as f32 / total as f32).min(1.0));
        }
    }
    tmp.flush().context("failed to flush temp file")?;

    let path = tmp
        .into_temp_path()
        .keep()
        .context("failed to persist temp file")?;
    Ok(path)
}

// ─── Verify ──────────────────────────────────────────────────────────────────

/// Verify SHA256 checksum AND minisign signature. Both must pass.
pub async fn verify_update(path: &std::path::Path, info: &UpdateInfo) -> Result<()> {
    verify_sha256(path, info).await?;
    verify_minisign(path, info).await?;
    Ok(())
}

async fn verify_sha256(path: &std::path::Path, info: &UpdateInfo) -> Result<()> {
    let client = build_client()?;
    let checksums_text = client
        .get(&info.checksums_url)
        .send()
        .await?
        .error_for_status()?
        .text()
        .await
        .context("failed to fetch checksums.txt")?;

    let asset_name = platform_asset_name();
    let expected_hex = parse_checksum(&checksums_text, asset_name)?;

    let bytes = tokio::fs::read(path)
        .await
        .context("failed to read downloaded file")?;
    let actual_hex = hex_sha256(&bytes);

    if actual_hex != expected_hex {
        bail!("SHA256 mismatch: expected {expected_hex}, got {actual_hex}");
    }
    Ok(())
}

fn parse_checksum(checksums: &str, asset_name: &str) -> Result<String> {
    for line in checksums.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() >= 2 && parts[1] == asset_name {
            return Ok(parts[0].to_lowercase());
        }
    }
    bail!("no checksum found for {asset_name} in checksums.txt")
}

fn hex_sha256(data: &[u8]) -> String {
    let hash = Sha256::digest(data);
    hash.iter().map(|b| format!("{b:02x}")).collect()
}

async fn verify_minisign(path: &std::path::Path, info: &UpdateInfo) -> Result<()> {
    let client = build_client()?;
    let sig_text = client
        .get(&info.minisig_url)
        .send()
        .await?
        .error_for_status()?
        .text()
        .await
        .context("failed to fetch .minisig")?;

    let pk = minisign_verify::PublicKey::from_base64(
        MINISIGN_PUBLIC_KEY
            .context("missing update public key")?
            .trim(),
    )
    .context("invalid embedded minisign public key")?;

    let sig =
        minisign_verify::Signature::decode(&sig_text).context("invalid minisign signature")?;

    let data = tokio::fs::read(path)
        .await
        .context("failed to read downloaded file")?;
    pk.verify(&data, &sig, false)
        .context("minisign verification failed")?;

    Ok(())
}

// ─── Apply ───────────────────────────────────────────────────────────────────

/// Replace the running binary and relaunch. Does NOT return on success.
pub fn apply_and_restart(temp_path: &std::path::Path) -> Result<()> {
    strip_quarantine(temp_path);
    set_executable(temp_path);

    self_replace::self_replace(temp_path).context("failed to replace binary")?;

    let _ = std::fs::remove_file(temp_path);

    let exe = std::env::current_exe().context("failed to resolve current exe")?;
    std::process::Command::new(exe)
        .spawn()
        .context("failed to relaunch")?;

    std::process::exit(0);
}

#[cfg(target_os = "macos")]
fn strip_quarantine(path: &std::path::Path) {
    let _ = std::process::Command::new("xattr")
        .args(["-d", "com.apple.quarantine"])
        .arg(path)
        .output();
}

#[cfg(not(target_os = "macos"))]
fn strip_quarantine(_path: &std::path::Path) {}

#[cfg(unix)]
fn set_executable(path: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755));
}

#[cfg(not(unix))]
fn set_executable(_path: &std::path::Path) {}

// ─── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_version_is_valid() {
        let v = current_version();
        assert!(v.major < 1000);
    }

    #[test]
    fn platform_asset_name_not_empty() {
        let name = platform_asset_name();
        assert!(!name.is_empty());
        assert!(name.starts_with("harmny-") || name == "unsupported-platform");
    }

    #[test]
    fn parse_checksum_finds_asset() {
        let checksums = "abc123  harmny-windows-x64.exe\ndef456  harmny-macos-arm64\n";
        assert_eq!(
            parse_checksum(checksums, "harmny-windows-x64.exe").unwrap(),
            "abc123"
        );
        assert_eq!(
            parse_checksum(checksums, "harmny-macos-arm64").unwrap(),
            "def456"
        );
    }

    #[test]
    fn parse_checksum_missing_asset_errors() {
        let checksums = "abc123  harmny-windows-x64.exe\n";
        assert!(parse_checksum(checksums, "harmny-linux-x64").is_err());
    }

    #[test]
    fn hex_sha256_known_value() {
        let hash = hex_sha256(b"hello world");
        assert_eq!(
            hash,
            "b94d27b9934d3e08a52e52d7da7dabfac484efe37a5380ee9088f7ace2efcde9"
        );
    }

    #[test]
    fn debug_build_returns_none() {
        // In test (debug) mode, check_for_update always returns None.
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let result = rt.block_on(check_for_update()).unwrap();
        assert!(result.is_none());
    }
}
