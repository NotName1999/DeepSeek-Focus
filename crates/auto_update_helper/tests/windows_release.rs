#![cfg(windows)]

use anyhow::{Context as _, Result};
use auto_update_helper::{available_release, verify_setup};
use semver::Version;
use std::{fs, io::Write, path::PathBuf};

#[test]
fn invalid_policy_cannot_trigger_setup() {
    let installed = Version::new(1, 0, 0);
    for body in [
        "not json",
        r#"{"ok":false}"#,
        r#"{"ok":true,"client_version":{"is_allowed":false}}"#,
        r#"{"ok":true}"#,
        r#"{"ok":true,"client_version":{"latest_version":"1.1.0+metadata","is_allowed":true}}"#,
        r#"{"ok":true,"client_version":{"latest_version":"1.0.1","is_allowed":"false"}}"#,
        r#"{"ok":true,"client_version":{"latest_version":"1.0.0","is_allowed":false}}"#,
        r#"{"ok":true,"client_version":{"latest_version":"invalid","is_allowed":true}}"#,
    ] {
        assert!(
            available_release(body.as_bytes(), &installed).is_err(),
            "{body}"
        );
    }
}

#[test]
#[ignore = "requires signed assets from script/bundle-focus.ps1"]
fn packaged_setup_is_bound_to_its_version_and_contents() -> Result<()> {
    let artifacts = std::env::var_os("FOCUS_TEST_ARTIFACTS")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/deepseek-artifacts")
        });
    let version = Version::parse(
        fs::read_to_string(artifacts.join("release/tools/focus-version.txt"))?.trim(),
    )?;
    let installer = artifacts.join("Setup.exe");
    let mut signature = fs::read(artifacts.join("Setup.exe.sig"))?;
    verify_setup(&installer, &version, &signature)?;

    let mut wrong_version = version.clone();
    wrong_version.patch = wrong_version.patch.wrapping_add(1);
    assert!(verify_setup(&installer, &wrong_version, &signature).is_err());

    let mut truncated = tempfile::NamedTempFile::new()?;
    truncated.write_all(b"MZ")?;
    assert!(verify_setup(truncated.path(), &version, &signature).is_err());
    *signature
        .first_mut()
        .context("Missing installer signature")? ^= 1;
    assert!(verify_setup(&installer, &version, &signature).is_err());
    signature.pop();
    assert!(verify_setup(&installer, &version, &signature).is_err());
    Ok(())
}
