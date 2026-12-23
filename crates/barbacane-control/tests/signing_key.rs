//! `serve` reads the signing key before it connects to anything, so a key it
//! cannot use stops the start with that reason.

use std::process::Command;

#[test]
fn serve_refuses_a_signing_key_it_cannot_use() {
    let dir = std::env::temp_dir().join(format!("bcp-serve-key-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let key = dir.join("garbage.pem");
    std::fs::write(&key, "not a key").unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_barbacane-control"))
        .args(["serve", "--listen", "127.0.0.1:0", "--migrate=false"])
        .env("BARBACANE_CONTROL_ADMIN_TOKEN", "a".repeat(64))
        .env_remove("BARBACANE_CONTROL_ADMIN_TOKEN_PREVIOUS")
        .env("BARBACANE_SIGNING_KEY", &key)
        // Nothing listens there: a start that went on would fail on it instead.
        .env(
            "DATABASE_URL",
            "postgres://barbacane:barbacane@127.0.0.1:1/none",
        )
        .output()
        .expect("run the control plane");

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("is not usable"), "{stderr}");
}
