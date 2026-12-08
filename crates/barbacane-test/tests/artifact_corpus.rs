//! Every artifact a released 1.x compiler produced loads in this gateway.
//!
//! The artifacts live under `tests/fixtures/artifacts/v<format>/` and are never
//! rebuilt; each is loaded with `barbacane check`, the load path `serve` uses.
//! An artifact with a `.pubkey` file beside it is signed, and loads only with
//! its signature verified against that key.

use std::path::{Path, PathBuf};
use std::process::Command;

fn corpus() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/artifacts")
        .canonicalize()
        .expect("the artifact corpus exists")
}

/// The `.bca` files of each format directory, by format.
fn artifacts() -> Vec<(u32, PathBuf)> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(corpus()).expect("read the corpus") {
        let dir = entry.expect("entry").path();
        let Some(format) = dir
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|n| n.strip_prefix('v'))
            .and_then(|n| n.parse::<u32>().ok())
        else {
            continue;
        };
        for file in std::fs::read_dir(&dir).expect("read a format directory") {
            let path = file.expect("entry").path();
            if path.extension().is_some_and(|e| e == "bca") {
                found.push((format, path));
            }
        }
    }
    found.sort();
    found
}

#[test]
fn every_released_artifact_loads() {
    let binary = barbacane_test::gateway::find_barbacane_binary()
        .expect("barbacane binary not found; run `cargo build -p barbacane` first");
    let artifacts = artifacts();
    assert!(!artifacts.is_empty(), "the corpus holds no artifact");
    for (format, artifact) in artifacts {
        assert!(
            (barbacane_compiler::OLDEST_ARTIFACT_VERSION..=barbacane_compiler::ARTIFACT_VERSION)
                .contains(&format),
            "{}: format {format} is outside what this major reads",
            artifact.display()
        );
        let mut check = Command::new(&binary);
        check.arg("check").env_remove("BARBACANE_TRUSTED_PUBKEY");
        let pubkey = trusted_pubkey(&artifact);
        match &pubkey {
            Some(key) => check.env("BARBACANE_TRUSTED_PUBKEY", key),
            None => check.arg("--allow-unsigned"),
        };
        let output = check
            .arg("--artifact")
            .arg(&artifact)
            .output()
            .expect("run barbacane check");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success(),
            "{} does not load:\n{stdout}{stderr}",
            artifact.display()
        );
        assert!(
            stdout.contains(&format!("artifact format {format},")),
            "{}: {stdout}",
            artifact.display()
        );
        let signature = if pubkey.is_some() {
            "signature verified ("
        } else {
            "signature not checked"
        };
        assert!(
            stdout.contains(signature),
            "{}: {stdout}",
            artifact.display()
        );
    }
}

/// The key a signed artifact verifies against: the `.pubkey` file beside it.
fn trusted_pubkey(artifact: &Path) -> Option<String> {
    std::fs::read_to_string(artifact.with_extension("pubkey"))
        .ok()
        .map(|key| key.trim().to_string())
}

/// The current format has an artifact signed with each signature algorithm.
#[test]
fn the_current_format_has_an_artifact_signed_with_each_algorithm() {
    let binary = barbacane_test::gateway::find_barbacane_binary()
        .expect("barbacane binary not found; run `cargo build -p barbacane` first");
    for algorithm in ["Ed25519", "ML-DSA-87"] {
        let signed = artifacts().into_iter().any(|(format, artifact)| {
            format == barbacane_compiler::ARTIFACT_VERSION
                && trusted_pubkey(&artifact).is_some_and(|key| {
                    let output = Command::new(&binary)
                        .args(["check", "--artifact"])
                        .arg(&artifact)
                        .env("BARBACANE_TRUSTED_PUBKEY", key)
                        .output()
                        .expect("run barbacane check");
                    String::from_utf8_lossy(&output.stdout)
                        .contains(&format!("signature verified ({algorithm})"))
                })
        });
        assert!(
            signed,
            "no artifact of format {} signed with {algorithm} under {}",
            barbacane_compiler::ARTIFACT_VERSION,
            corpus().display()
        );
    }
}

/// A release that changes the format adds an artifact of it.
#[test]
fn the_current_format_has_an_artifact() {
    assert!(
        artifacts()
            .iter()
            .any(|(format, _)| *format == barbacane_compiler::ARTIFACT_VERSION),
        "no artifact of format {} under {}",
        barbacane_compiler::ARTIFACT_VERSION,
        corpus().display()
    );
}
