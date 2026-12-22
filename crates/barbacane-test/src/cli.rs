//! CLI regression tests for the `barbacane` binary.
//!
//! These tests invoke the binary as a subprocess to catch regressions in flag
//! names, exit codes, and output formats — things the Rust API tests can't catch.
//!
//! Run with: `cargo test -p barbacane-test`
//! Requires the `barbacane` binary to be built first (`cargo build -p barbacane`).

use std::path::PathBuf;

use assert_cmd::Command;
use predicates::prelude::PredicateBooleanExt;
use predicates::str::contains;
use tempfile::TempDir;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Returns an assert_cmd Command wrapping the `barbacane` binary, found as the
/// gateway harness finds it. `Command::cargo_bin` derives the path from the
/// test executable's location, which varies between cargo versions.
fn barbacane() -> Command {
    let binary = crate::gateway::find_barbacane_binary()
        .expect("barbacane binary not found; run `cargo build -p barbacane` first");
    Command::new(binary)
}

/// Absolute path to the shared test fixtures directory.
fn fixtures() -> PathBuf {
    // CARGO_MANIFEST_DIR = .../crates/barbacane-test
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates/")
        .parent()
        .expect("workspace root")
        .join("tests/fixtures")
}

// ---------------------------------------------------------------------------
// barbacane validate
// ---------------------------------------------------------------------------

#[test]
fn validate_valid_spec_exits_zero() {
    barbacane()
        .args(["validate", "--spec"])
        .arg(fixtures().join("minimal.yaml"))
        .assert()
        .success();
}

#[test]
fn validate_invalid_spec_exits_one() {
    barbacane()
        .args(["validate", "--spec"])
        .arg(fixtures().join("invalid-parse-error.yaml"))
        .assert()
        .failure()
        .code(1);
}

#[test]
fn validate_missing_file_exits_one() {
    barbacane()
        .args(["validate", "--spec", "this-file-does-not-exist.yaml"])
        .assert()
        .failure()
        .code(1);
}

#[test]
fn validate_routing_conflict_exits_one() {
    barbacane()
        .args(["validate", "--spec"])
        .arg(fixtures().join("invalid-routing-conflict/spec-a.yaml"))
        .arg("--spec")
        .arg(fixtures().join("invalid-routing-conflict/spec-b.yaml"))
        .assert()
        .failure()
        .code(1)
        .stderr(contains("E1010"));
}

/// An operation under `/__barbacane/` fails `validate` with E1010, as it
/// fails `compile`: the gateway's own endpoints answer there.
#[test]
fn validate_refuses_an_operation_under_the_reserved_prefix() {
    let dir = TempDir::new().expect("temp dir");
    let spec = dir.path().join("api.yaml");
    std::fs::write(
        &spec,
        r#"openapi: "3.1.0"
info: { title: Reserved, version: "1.0.0" }
paths:
  /__barbacane/status:
    get:
      x-barbacane-dispatch: { name: mock, config: { status: 200 } }
      responses:
        "200": { description: ok }
"#,
    )
    .expect("spec");
    barbacane()
        .args(["validate", "--spec"])
        .arg(&spec)
        .assert()
        .failure()
        .code(1)
        .stderr(contains("E1010"))
        .stderr(contains("/__barbacane/"));
}

#[test]
fn validate_accepts_an_operation_disabling_a_global_middleware() {
    barbacane()
        .args(["validate", "--spec"])
        .arg(fixtures().join("disabled-global-middleware.yaml"))
        .assert()
        .success();
}

#[test]
fn validate_disabled_middleware_matching_no_global_exits_one() {
    barbacane()
        .args(["validate", "--spec"])
        .arg(fixtures().join("invalid-disabled-middleware.yaml"))
        .assert()
        .failure()
        .code(1)
        .stderr(contains("E1013"));
}

#[test]
fn validate_a_null_middleware_list_exits_one() {
    barbacane()
        .args(["validate", "--spec"])
        .arg(fixtures().join("invalid-middleware-entry.yaml"))
        .assert()
        .failure()
        .code(1)
        .stderr(contains("E1011"))
        .stderr(contains("GET /admin must be a list"));
}

#[test]
fn validate_json_format_outputs_valid_json() {
    let output = barbacane()
        .args(["validate", "--spec"])
        .arg(fixtures().join("minimal.yaml"))
        .args(["--format", "json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let s = String::from_utf8(output).expect("stdout should be valid UTF-8");
    let v: serde_json::Value =
        serde_json::from_str(&s).expect("--format json output should be valid JSON");
    assert!(
        v.get("results").is_some(),
        "JSON output missing 'results' key"
    );
    assert!(
        v.get("summary").is_some(),
        "JSON output missing 'summary' key"
    );
}

#[test]
fn validate_json_format_invalid_spec_exits_one_with_json() {
    let output = barbacane()
        .args(["validate", "--spec"])
        .arg(fixtures().join("invalid-parse-error.yaml"))
        .args(["--format", "json"])
        .assert()
        .failure()
        .code(1)
        .get_output()
        .stdout
        .clone();

    let s = String::from_utf8(output).expect("stdout should be valid UTF-8");
    let v: serde_json::Value =
        serde_json::from_str(&s).expect("--format json output should be valid JSON even on error");
    let results = v["results"].as_array().expect("results should be an array");
    assert!(!results.is_empty());
    assert_eq!(results[0]["valid"], false);
}

// ---------------------------------------------------------------------------
// barbacane compile
// ---------------------------------------------------------------------------

/// `module` without its custom section `name`.
fn without_custom_section(module: &[u8], name: &str) -> Vec<u8> {
    fn uleb(bytes: &[u8]) -> (usize, usize) {
        let (mut value, mut shift, mut read) = (0usize, 0, 0);
        loop {
            let byte = bytes[read];
            value |= usize::from(byte & 0x7f) << shift;
            read += 1;
            if byte & 0x80 == 0 {
                return (value, read);
            }
            shift += 7;
        }
    }
    let mut out = module[..8].to_vec();
    let mut pos = 8;
    while pos < module.len() {
        let (size, read) = uleb(&module[pos + 1..]);
        let end = pos + 1 + read + size;
        let payload = &module[pos + 1 + read..end];
        let skip = module[pos] == 0 && {
            let (len, read) = uleb(payload);
            payload.get(read..read + len) == Some(name.as_bytes())
        };
        if !skip {
            out.extend_from_slice(&module[pos..end]);
        }
        pos = end;
    }
    out
}

/// `compile` prints the warnings the compiler logs, here the one for a
/// plugin with no manifest, not only the coded ones, and says when the
/// artifact is unsigned.
#[test]
fn compile_prints_the_logged_warnings() {
    let tmp = TempDir::new().expect("temp dir");
    let mock = fixtures().join("../../plugins/mock/mock.wasm");
    let wasm = std::fs::read(&mock).expect("mock.wasm; build the plugins first");
    std::fs::write(
        tmp.path().join("mock.wasm"),
        without_custom_section(&wasm, "barbacane_manifest"),
    )
    .expect("plugin");
    let manifest = tmp.path().join("barbacane.yaml");
    std::fs::write(&manifest, "plugins:\n  mock:\n    path: ./mock.wasm\n").expect("manifest");

    let compile = || {
        let mut cmd = barbacane();
        cmd.args(["compile", "--spec"])
            .arg(fixtures().join("minimal.yaml"))
            .arg("--manifest")
            .arg(&manifest)
            .arg("--output")
            .arg(tmp.path().join("out.bca"))
            .env_remove("BARBACANE_SIGNING_KEY");
        cmd
    };
    compile()
        .assert()
        .success()
        .stderr(contains("no embedded manifest or plugin.toml found"))
        .stderr(contains("note: the artifact is unsigned"));

    let key = tmp.path().join("signing.pk8");
    barbacane()
        .args(["key", "generate", "--out"])
        .arg(&key)
        .assert()
        .success();
    compile()
        .env("BARBACANE_SIGNING_KEY", &key)
        .assert()
        .success()
        .stderr(contains("unsigned").not());
}

#[test]
fn compile_missing_manifest_flag_exits_two() {
    // --manifest is required; clap returns exit code 2 for missing required args
    let tmp = TempDir::new().expect("temp dir");
    barbacane()
        .args(["compile", "--spec"])
        .arg(fixtures().join("minimal.yaml"))
        .arg("--output")
        .arg(tmp.path().join("out.bca"))
        .assert()
        .failure()
        .code(2);
}

#[test]
fn compile_missing_output_flag_exits_two() {
    let tmp = TempDir::new().expect("temp dir");
    let manifest = tmp.path().join("barbacane.yaml");
    std::fs::write(&manifest, "plugins: {}\n").expect("write manifest");

    barbacane()
        .args(["compile", "--spec"])
        .arg(fixtures().join("minimal.yaml"))
        .arg("--manifest")
        .arg(&manifest)
        .assert()
        .failure()
        .code(2);
}

#[test]
fn compile_nonexistent_spec_exits_one() {
    let tmp = TempDir::new().expect("temp dir");
    let manifest = tmp.path().join("barbacane.yaml");
    std::fs::write(&manifest, "plugins: {}\n").expect("write manifest");

    barbacane()
        .args(["compile", "--spec", "nonexistent.yaml", "--manifest"])
        .arg(&manifest)
        .arg("--output")
        .arg(tmp.path().join("out.bca"))
        .assert()
        .failure()
        .code(1);
}

#[test]
fn compile_invalid_spec_exits_one() {
    let tmp = TempDir::new().expect("temp dir");
    let manifest = tmp.path().join("barbacane.yaml");
    std::fs::write(&manifest, "plugins: {}\n").expect("write manifest");

    barbacane()
        .args(["compile", "--spec"])
        .arg(fixtures().join("invalid-parse-error.yaml"))
        .arg("--manifest")
        .arg(&manifest)
        .arg("--output")
        .arg(tmp.path().join("out.bca"))
        .assert()
        .failure()
        .code(1);
}

#[test]
fn compile_undeclared_plugin_exits_one() {
    // minimal.yaml uses the `mock` plugin but the manifest declares no plugins,
    // so compilation fails with an undeclared-plugin error (exit 1).
    let tmp = TempDir::new().expect("temp dir");
    let manifest = tmp.path().join("barbacane.yaml");
    std::fs::write(&manifest, "plugins: {}\n").expect("write manifest");

    barbacane()
        .args(["compile", "--spec"])
        .arg(fixtures().join("minimal.yaml"))
        .arg("--manifest")
        .arg(&manifest)
        .arg("--output")
        .arg(tmp.path().join("out.bca"))
        .assert()
        .failure()
        .code(1);
}

// ---------------------------------------------------------------------------
// barbacane init
// ---------------------------------------------------------------------------

#[test]
fn init_creates_project_directory() {
    let tmp = TempDir::new().expect("temp dir");
    let project = tmp.path().join("my-api");

    barbacane().args(["init"]).arg(&project).assert().success();

    assert!(
        project.join("barbacane.yaml").exists(),
        "barbacane.yaml missing"
    );
    assert!(
        project.join("specs/api.yaml").exists(),
        "specs/api.yaml missing"
    );
    assert!(project.join("specs").is_dir(), "specs/ dir missing");
    assert!(project.join("plugins").is_dir(), "plugins/ dir missing");
    let gitignore = std::fs::read_to_string(project.join(".gitignore")).expect(".gitignore");
    assert!(
        gitignore.lines().any(|line| line == "*.pk8"),
        "signing keys are ignored"
    );
}

#[test]
fn init_in_current_directory() {
    let tmp = TempDir::new().expect("temp dir");

    barbacane()
        .current_dir(tmp.path())
        .args(["init", "."])
        .assert()
        .success();

    assert!(tmp.path().join("barbacane.yaml").exists());
    assert!(tmp.path().join("specs/api.yaml").exists());
}

#[test]
fn init_minimal_template() {
    let tmp = TempDir::new().expect("temp dir");
    let project = tmp.path().join("my-api");

    barbacane()
        .args(["init"])
        .arg(&project)
        .args(["--template", "minimal"])
        .assert()
        .success();

    assert!(project.join("barbacane.yaml").exists());
    assert!(project.join("specs/api.yaml").exists());
}

#[test]
fn init_short_template_flag() {
    let tmp = TempDir::new().expect("temp dir");
    let project = tmp.path().join("my-api");

    barbacane()
        .args(["init"])
        .arg(&project)
        .args(["-t", "minimal"])
        .assert()
        .success();

    assert!(project.join("barbacane.yaml").exists());
}

#[test]
fn init_fails_on_existing_nonempty_directory() {
    let tmp = TempDir::new().expect("temp dir");
    let project = tmp.path().join("existing");
    std::fs::create_dir(&project).expect("create dir");
    std::fs::write(project.join("some-file.txt"), "content").expect("write file");

    barbacane()
        .args(["init"])
        .arg(&project)
        .assert()
        .failure()
        .code(1);
}

#[test]
fn init_manifest_contains_specs_folder() {
    let tmp = TempDir::new().expect("temp dir");
    let project = tmp.path().join("my-api");

    barbacane().args(["init"]).arg(&project).assert().success();

    let manifest = std::fs::read_to_string(project.join("barbacane.yaml")).expect("read manifest");
    assert!(
        manifest.contains("specs: ./specs/"),
        "manifest should contain specs folder declaration"
    );
}

// ---------------------------------------------------------------------------
// barbacane dev
// ---------------------------------------------------------------------------

#[test]
fn dev_missing_manifest_exits_one() {
    barbacane()
        .args(["dev", "--manifest", "nonexistent.yaml"])
        .assert()
        .failure()
        .code(1)
        .stderr(contains("manifest not found"));
}

#[test]
fn dev_no_specs_configured_exits_one() {
    let tmp = TempDir::new().expect("temp dir");
    let manifest = tmp.path().join("barbacane.yaml");
    std::fs::write(&manifest, "plugins: {}\n").expect("write manifest");

    barbacane()
        .args(["dev", "--manifest"])
        .arg(&manifest)
        .assert()
        .failure()
        .code(1)
        .stderr(contains("no specs found"));
}

#[test]
fn dev_missing_spec_override_exits_one() {
    let tmp = TempDir::new().expect("temp dir");
    let manifest = tmp.path().join("barbacane.yaml");
    std::fs::write(&manifest, "plugins: {}\n").expect("write manifest");

    barbacane()
        .args(["dev", "--manifest"])
        .arg(&manifest)
        .args(["--spec", "nonexistent.yaml"])
        .assert()
        .failure()
        .code(1)
        .stderr(contains("compile error"));
}

#[test]
fn dev_help_shows_expected_options() {
    barbacane()
        .args(["dev", "--help"])
        .assert()
        .success()
        .stdout(contains("auto-reload"))
        .stdout(contains("--manifest"))
        .stdout(contains("--spec"))
        .stdout(contains("--debounce-ms"));
}

// ---------------------------------------------------------------------------
// barbacane compile (specs from manifest)
// ---------------------------------------------------------------------------

#[test]
fn compile_no_specs_and_no_manifest_specs_exits_one() {
    let tmp = TempDir::new().expect("temp dir");
    let manifest = tmp.path().join("barbacane.yaml");
    std::fs::write(&manifest, "plugins: {}\n").expect("write manifest");

    barbacane()
        .args(["compile", "--manifest"])
        .arg(&manifest)
        .arg("--output")
        .arg(tmp.path().join("out.bca"))
        .assert()
        .failure()
        .code(1)
        .stderr(contains("no spec files provided"));
}

#[test]
fn compile_discovers_specs_from_manifest_folder() {
    let tmp = TempDir::new().expect("temp dir");
    let specs_dir = tmp.path().join("specs");
    std::fs::create_dir_all(&specs_dir).expect("create specs dir");

    // Copy a minimal spec into the specs folder.
    let spec_content = std::fs::read_to_string(fixtures().join("minimal.yaml")).expect("read spec");
    std::fs::write(specs_dir.join("api.yaml"), &spec_content).expect("write spec");

    // Manifest with specs folder and the mock plugin declared.
    let manifest_content = format!(
        "specs: ./specs/\nplugins:\n  mock:\n    path: {}\n",
        fixtures().join("../../plugins/mock/mock.wasm").display()
    );
    let manifest = tmp.path().join("barbacane.yaml");
    std::fs::write(&manifest, &manifest_content).expect("write manifest");

    let output = tmp.path().join("out.bca");
    barbacane()
        .args(["compile", "--manifest"])
        .arg(&manifest)
        .arg("--output")
        .arg(&output)
        .assert()
        .success()
        .stderr(contains("compiled 1 spec(s)"));

    assert!(output.exists(), "artifact should be created");
}
