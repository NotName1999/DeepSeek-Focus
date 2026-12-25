#![cfg(windows)]

use anyhow::{Context as _, Result, ensure};
use ring::{digest, signature};
use semver::Version;
use std::{fs::File, io::Read, path::Path};

pub const MAX_SETUP_BYTES: u64 = 1024 * 1024 * 1024;
pub const RELEASES: &str = "https://github.com/NotName1999/DeepSeek-Focus/releases";
const PUBLIC_KEY: &str = "048C94F05FB3CB7366092C2D742C21FEA136E4A4CC8F7455579A0A50280D119A8D1AE8E34E0CEE00E7A22FE93347705D3D47E75DCB78E38CE15D8F1679165B9D24";

pub fn available_release(body: &[u8], installed: &Version) -> Result<Option<(Version, String)>> {
    let response: serde_json::Value = serde_json::from_slice(body)?;
    ensure!(response["ok"] == true, "Version service returned an error");
    let policy = &response["client_version"];
    let latest = policy["latest_version"]
        .as_str()
        .context("Missing or invalid latest IDE version")?;
    let allowed = policy["is_allowed"]
        .as_bool()
        .context("Missing or invalid IDE version policy")?;
    if latest.is_empty() {
        ensure!(allowed, "A required release is missing its version");
        return Ok(None);
    }
    let version = Version::parse(latest)?;
    ensure!(
        version.pre.is_empty() && version.build.is_empty(),
        "Expected a stable release"
    );
    if !version.cmp_precedence(installed).is_gt() {
        ensure!(
            allowed,
            "This version is blocked and no newer release is available"
        );
        return Ok(None);
    }
    let expected = format!("{RELEASES}/download/v{version}/Setup.exe");
    ensure!(
        policy["download_url"].as_str() == Some(expected.as_str()),
        "DeepSeek Focus {version} needs a matching GitHub Setup.exe link"
    );
    Ok(Some((version, expected)))
}

pub fn verify_setup(path: &Path, version: &Version, signature_bytes: &[u8]) -> Result<()> {
    ensure!(
        signature_bytes.len() == 64,
        "Invalid update signature length"
    );
    let mut file = File::open(path)?;
    let size = file.metadata()?.len();
    ensure!(
        (1..=MAX_SETUP_BYTES).contains(&size),
        "Invalid installer size"
    );
    let mut hash = digest::Context::new(&digest::SHA256);
    let mut buffer = [0u8; 65536];
    let mut total = 0_u64;
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        total += count as u64;
        ensure!(total <= size, "The installer changed during verification");
        hash.update(&buffer[..count]);
    }
    ensure!(total == size, "Truncated installer");
    let checksum = hex::encode(hash.finish());
    let message = format!("DeepSeek Focus Windows x64\n{version}\n{checksum}\n");
    let public_key = hex::decode(PUBLIC_KEY).context("Invalid update public key")?;
    signature::UnparsedPublicKey::new(&signature::ECDSA_P256_SHA256_FIXED, public_key)
        .verify(message.as_bytes(), signature_bytes)
        .map_err(|_| anyhow::anyhow!("DeepSeek Focus installer signature verification failed"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_newer_matching_releases_can_be_installed() -> Result<()> {
        let current = Version::parse("1.0.0+stable.1234")?;
        let url = format!("{RELEASES}/download/v1.0.1/Setup.exe");
        let check = |version: &str, link: &str, allowed: bool| {
            let data = serde_json::json!({"ok": true, "client_version":{
                "latest_version": version, "is_allowed": allowed, "download_url": link
            }});
            available_release(data.to_string().as_bytes(), &current)
        };
        assert!(check("1.0.0", "", true)?.is_none());
        assert!(check("0.9.0", &url, true)?.is_none());
        assert!(check("1.0.1", &url, true)?.is_some());
        assert!(check("1.0.1", &url, false)?.is_some());
        assert!(check("1.0.1", "", false).is_err());
        assert!(check("1.0.1-beta", &url, true).is_err());
        assert!(check("1.0.2", &url, false).is_err());
        assert!(check("1.0.1", &url.replace("NotName1999", "other"), false).is_err());
        assert!(check("1.0.1", &url.replace("https:", "http:"), false).is_err());
        assert!(check("1.0.1", &format!("{url}?redirect=1"), false).is_err());
        Ok(())
    }
}
