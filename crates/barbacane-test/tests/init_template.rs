//! The project `barbacane init` creates serves what its example spec says.

use std::process::Command;

use barbacane_test::TestGateway;
use tempfile::TempDir;

fn barbacane_binary() -> std::path::PathBuf {
    barbacane_test::gateway::find_barbacane_binary()
        .map(std::path::PathBuf::from)
        .expect("the barbacane binary is built (cargo build -p barbacane)")
}

#[tokio::test]
async fn the_basic_template_answers_with_the_requested_user_id() {
    let tmp = TempDir::new().expect("temp dir");
    let project = tmp.path().join("my-api");
    let status = Command::new(barbacane_binary())
        .args(["init"])
        .arg(&project)
        .status()
        .expect("run init");
    assert!(status.success());

    // The template dispatches to `mock`; declare the repository's build of it.
    let mock =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins/mock/mock.wasm");
    std::fs::write(
        project.join("specs/barbacane.yaml"),
        format!("plugins:\n  mock:\n    path: {}\n", mock.display()),
    )
    .expect("manifest");

    let spec = project.join("specs/api.yaml");
    let gateway = TestGateway::from_spec(spec.to_str().expect("utf-8"))
        .await
        .expect("the template compiles and serves");
    let id = "0b7c6f2e-8d5a-4c1e-9f3b-2a6d8e4c1b9f";
    let response = gateway.get(&format!("/users/{id}")).await.expect("request");
    assert_eq!(response.status(), 200);
    let body: serde_json::Value = response.json().await.expect("JSON body");
    assert_eq!(body["id"], id);
}

/// Run `barbacane init` in `dir`, the current directory.
fn init_here(dir: &std::path::Path) -> std::process::Output {
    Command::new(barbacane_binary())
        .arg("init")
        .current_dir(dir)
        .output()
        .expect("run init")
}

#[test]
fn init_keeps_the_files_of_an_existing_project() {
    let tmp = TempDir::new().expect("temp dir");
    std::fs::write(tmp.path().join("barbacane.yaml"), "mine\n").expect("manifest");
    std::fs::create_dir(tmp.path().join("specs")).expect("specs");
    std::fs::write(tmp.path().join("specs/api.yaml"), "my spec\n").expect("spec");

    let output = init_here(tmp.path());

    assert!(output.status.success(), "{output:?}");
    let read = |p: &str| std::fs::read_to_string(tmp.path().join(p)).expect(p);
    assert_eq!(read("barbacane.yaml"), "mine\n");
    assert_eq!(read("specs/api.yaml"), "my spec\n");
    assert!(
        read(".gitignore").contains("*.bca"),
        "the missing file is created"
    );
}

#[cfg(unix)]
#[test]
fn init_does_not_write_through_a_symlink() {
    let tmp = TempDir::new().expect("temp dir");
    let outside = tmp.path().join("outside.txt");
    std::fs::write(&outside, "untouched\n").expect("outside file");
    let project = tmp.path().join("project");
    std::fs::create_dir(&project).expect("project");
    std::os::unix::fs::symlink(&outside, project.join(".gitignore")).expect("symlink");

    let output = init_here(&project);

    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        std::fs::read_to_string(&outside).expect("outside"),
        "untouched\n"
    );
}

#[cfg(unix)]
#[test]
fn init_refuses_a_symlinked_project_folder() {
    let tmp = TempDir::new().expect("temp dir");
    let outside = tmp.path().join("outside");
    std::fs::create_dir(&outside).expect("outside folder");
    let project = tmp.path().join("project");
    std::fs::create_dir(&project).expect("project");
    std::os::unix::fs::symlink(&outside, project.join("specs")).expect("symlink");

    let output = init_here(&project);

    assert!(!output.status.success(), "{output:?}");
    assert!(
        std::fs::read_dir(&outside)
            .expect("outside")
            .next()
            .is_none(),
        "nothing is written outside the project"
    );
}
