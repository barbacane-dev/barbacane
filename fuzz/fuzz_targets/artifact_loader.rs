//! Fuzz the `.bca` artifact load path (gzip + tar decompression).
//!
//! Targets the loaders in `crates/barbacane-compiler/src/artifact.rs`:
//!   * `ArtifactArchive::read(&Path)` and `ArtifactArchive::verify`, the path
//!     the data plane loads artifacts through
//!   * `load_manifest(&Path)`
//!   * `load_routes(&Path)`
//!
//! Each opens the file, wraps it in `flate2::read::GzDecoder` + `tar::Archive`,
//! and walks entries. Hostile input we care about: decompression bombs
//! (tiny gzip → huge expansion), malformed/oversized tar headers, path-traversal
//! entry names, truncated streams. The invariant is: no panic, no unbounded
//! memory blowup that OOM-kills the process for a small input.
//!
//! The first byte picks what the rest is. Odd: the `.bca` file as it is, so
//! the gzip framing is fuzzed. Even: the tar stream inside it, which the target
//! compresses, so mutations reach the tar entries and their JSON instead of
//! breaking the compressed stream. The nightly run seeds both forms from the
//! released artifacts in `tests/fixtures/artifacts`.
//!
//! The loaders take a `&Path`, so the target writes the file to a temp file.
//!
//! Run: `cargo +nightly fuzz run artifact_loader`

#![no_main]

use std::io::Write;

use flate2::{write::GzEncoder, Compression};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Some((&form, rest)) = data.split_first() else {
        return;
    };
    let file = if form % 2 == 1 {
        rest.to_vec()
    } else {
        let mut gz = GzEncoder::new(Vec::new(), Compression::fast());
        if gz.write_all(rest).is_err() {
            return;
        }
        let Ok(compressed) = gz.finish() else {
            return;
        };
        compressed
    };
    let Ok(mut tmp) = tempfile::NamedTempFile::new() else {
        return;
    };
    if tmp.write_all(&file).is_err() {
        return;
    }
    if tmp.flush().is_err() {
        return;
    }
    let path = tmp.path();

    // The loaders share the gzip+tar walk; fuzz each so the manifest and
    // routes JSON handling and the member verification are all exercised.
    let _ = barbacane_compiler::ArtifactArchive::read(path).and_then(|a| a.verify());
    let _ = barbacane_compiler::load_manifest(path);
    let _ = barbacane_compiler::load_routes(path);
});
