//! The documented surface against the code. The `BARBACANE_*` variables the
//! binaries read are the ones the configuration reference lists, and the
//! error and warning codes the compiler, the CLI and the control plane produce
//! are the ones the CLI reference lists, and the problem types the gateway and
//! the official plugins answer with are the ones the problem types reference
//! lists. Each test fails on a drift in either direction.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// The text of every Rust file under `dir`, each cut where its first inline
/// test module (`#[cfg(test)] mod name {`) starts.
fn sources(dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(&dir).expect("a source directory") {
            let path = entry.expect("an entry").path();
            if path.is_dir() {
                pending.push(path);
            } else if path.extension().is_some_and(|e| e == "rs") {
                let text = std::fs::read_to_string(&path).expect("a source file");
                let end = text
                    .match_indices("#[cfg(test)]\nmod ")
                    .map(|(at, _)| at)
                    .find(|at| {
                        text[*at..]
                            .lines()
                            .nth(1)
                            .is_some_and(|line| line.trim_end().ends_with('{'))
                    })
                    .unwrap_or(text.len());
                out.push(text[..end].to_string());
            }
        }
    }
    out
}

/// The `[A-Z0-9_]` run starting at each `prefix` in `text`, after its
/// opening quote.
fn names_after(text: &str, prefix: &str) -> BTreeSet<String> {
    text.match_indices(prefix)
        .map(|(at, _)| {
            let rest = text[at..].trim_start_matches('"');
            let end = rest
                .find(|c: char| !(c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_'))
                .unwrap_or(rest.len());
            rest[..end].to_string()
        })
        .collect()
}

/// Variables only the test suites read.
const TEST_ONLY: &[&str] = &["BARBACANE_UPDATE_DOCS"];

#[test]
fn the_variables_read_are_the_variables_documented() {
    let crates = [
        "barbacane",
        "barbacane-control",
        "barbacane-compiler",
        "barbacane-wasm",
        "barbacane-telemetry",
    ];
    let mut read = BTreeSet::new();
    for name in crates {
        for text in sources(&workspace().join("crates").join(name).join("src")) {
            read.extend(names_after(&text, "\"BARBACANE_"));
        }
    }
    let read: BTreeSet<String> = read
        .into_iter()
        .map(|n| n.trim_start_matches('"').to_string())
        .filter(|n| !n.starts_with("BARBACANE_TEST_") && !TEST_ONLY.contains(&n.as_str()))
        .collect();
    let reference = std::fs::read_to_string(workspace().join("docs/reference/configuration.md"))
        .expect("the configuration reference");
    let documented: BTreeSet<String> = reference
        .lines()
        .filter_map(|l| l.strip_prefix("| `"))
        .filter(|l| l.starts_with("BARBACANE_"))
        .map(|l| l[..l.find('`').expect("a closing backtick")].to_string())
        .collect();
    assert_eq!(read, documented);
}

/// The codes a source produces: in a `code: "..."` field, and as the first
/// argument of a call or macro (`#[error("E1004: ...")]`,
/// `anyhow!("E1041: ...")`, `("E1001".to_string(), ...)`), on its line or the
/// next.
fn codes_produced(text: &str) -> BTreeSet<String> {
    let mut codes = BTreeSet::new();
    for marker in ["code: ", "("] {
        for (at, _) in text.match_indices(marker) {
            let Some(rest) = text[at + marker.len()..].trim_start().strip_prefix('"') else {
                continue;
            };
            let code: String = rest.chars().take(5).collect();
            let shaped = code.len() == 5
                && (code.starts_with("E1") || code.starts_with("W1"))
                && code[1..].chars().all(|c| c.is_ascii_digit());
            let next = rest.chars().nth(5);
            if shaped && matches!(next, Some('"' | ':')) {
                codes.insert(code);
            }
        }
    }
    codes
}

#[test]
fn the_codes_produced_are_the_codes_documented() {
    let mut produced = BTreeSet::new();
    for name in [
        "barbacane-compiler",
        "barbacane",
        "barbacane-wasm",
        "barbacane-control",
    ] {
        for text in sources(&workspace().join("crates").join(name).join("src")) {
            produced.extend(codes_produced(&text));
        }
    }
    let reference = std::fs::read_to_string(workspace().join("docs/reference/cli.md"))
        .expect("the CLI reference");
    let documented: BTreeSet<String> = reference
        .lines()
        .filter_map(|l| l.strip_prefix("| "))
        .filter_map(|l| l.split_once(' ').map(|(code, _)| code))
        .filter(|code| {
            code.len() == 5
                && (code.starts_with('E') || code.starts_with('W'))
                && code[1..].chars().all(|c| c.is_ascii_digit())
        })
        .map(str::to_string)
        .collect();
    assert_eq!(produced, documented);
}

/// `text` without its comment lines.
fn without_comments(text: &str) -> String {
    text.lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The `urn:barbacane:error:*` types written as string literals in `text`.
fn problem_types_in(text: &str) -> BTreeSet<String> {
    let prefix = "\"urn:barbacane:error:";
    text.match_indices(prefix)
        .filter_map(|(at, _)| {
            let rest = &text[at + prefix.len()..];
            let end = rest.find('"')?;
            let name = &rest[..end];
            (!name.is_empty()
                && name
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'))
            .then(|| format!("urn:barbacane:error:{name}"))
        })
        .collect()
}

#[test]
fn the_problem_types_produced_are_the_problem_types_documented() {
    let mut dirs: Vec<PathBuf> = ["barbacane", "barbacane-wasm", "barbacane-plugin-sdk"]
        .iter()
        .map(|name| workspace().join("crates").join(name).join("src"))
        .collect();
    for entry in std::fs::read_dir(workspace().join("plugins")).expect("the plugins") {
        let src = entry.expect("an entry").path().join("src");
        if src.is_dir() {
            dirs.push(src);
        }
    }
    let mut produced = BTreeSet::new();
    for dir in dirs {
        for text in sources(&dir) {
            let text = without_comments(&text);
            assert!(
                !text.contains("\"urn:barbacane:error:{"),
                "a type in urn:barbacane:error: is built from a value, so the list cannot hold it"
            );
            produced.extend(problem_types_in(&text));
        }
    }
    let reference = std::fs::read_to_string(workspace().join("docs/reference/problem-types.md"))
        .expect("the problem types reference");
    let documented: BTreeSet<String> = reference
        .lines()
        .filter_map(|l| l.strip_prefix("| `urn:barbacane:error:"))
        .map(|l| {
            let name = &l[..l.find('`').expect("a closing backtick")];
            format!("urn:barbacane:error:{name}")
        })
        .collect();
    assert_eq!(produced, documented);
}
