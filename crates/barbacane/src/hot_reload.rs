//! Hot-reload functionality for zero-downtime artifact updates.
//!
//! This module handles downloading, verifying, and applying new artifacts
//! while the gateway continues serving requests.

use aws_lc_rs::digest::{digest, Context, SHA256};
use futures_util::StreamExt;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::sync::watch;
use uuid::Uuid;

/// Result of a hot-reload attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HotReloadResult {
    /// Hot-reload completed successfully.
    Success { artifact_id: Uuid },
    /// Hot-reload failed with an error.
    Failed { artifact_id: Uuid, error: String },
}

/// The last artifact deployed, in the artifact directory. A data plane in
/// connected mode loads it in place of `--artifact` when it exists.
pub const CURRENT_ARTIFACT: &str = "current.bca";

/// The control plane's id of [`CURRENT_ARTIFACT`], which a restarted data
/// plane reports when it registers.
pub const CURRENT_ARTIFACT_ID: &str = "current.id";

/// The number of the deployment [`CURRENT_ARTIFACT`] came from. A data plane
/// that pins a key loads no deployment numbered at or below it.
pub const CURRENT_DEPLOYMENT: &str = "current.deployment";

/// A downloaded artifact, verified but not yet loaded. Promoted to
/// [`CURRENT_ARTIFACT`] once the gateway runs it.
pub const NEXT_ARTIFACT: &str = "current.bca.next";

/// The path of [`CURRENT_ARTIFACT`] in `artifact_dir`, when the file exists.
pub fn current_artifact(artifact_dir: &Path) -> Option<PathBuf> {
    let path = artifact_dir.join(CURRENT_ARTIFACT);
    path.is_file().then_some(path)
}

/// The id [`CURRENT_ARTIFACT_ID`] records, when the file holds one.
pub fn current_artifact_id(artifact_dir: &Path) -> Option<Uuid> {
    std::fs::read_to_string(artifact_dir.join(CURRENT_ARTIFACT_ID))
        .ok()
        .and_then(|id| id.trim().parse().ok())
}

/// Write `contents` to `path` and to disk.
async fn write_synced(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    use tokio::io::AsyncWriteExt;
    let mut file = tokio::fs::File::create(path).await?;
    file.write_all(contents).await?;
    file.sync_all().await
}

/// Write the directory's entries to disk, so the renames into it survive a
/// crash. A failure is logged: the files are in place either way.
async fn sync_dir(dir: &Path) {
    let synced = match tokio::fs::File::open(dir).await {
        Ok(handle) => handle.sync_all().await,
        Err(e) => Err(e),
    };
    if let Err(e) = synced {
        tracing::warn!(dir = %dir.display(), error = %e, "cannot sync the artifact directory");
    }
}

/// The number [`CURRENT_DEPLOYMENT`] records; 0 without one.
pub fn current_deployment(artifact_dir: &Path) -> u64 {
    std::fs::read_to_string(artifact_dir.join(CURRENT_DEPLOYMENT))
        .ok()
        .and_then(|n| n.trim().parse().ok())
        .unwrap_or(0)
}

/// Make the downloaded artifact the current one, record `artifact_id` as its
/// id and `sequence` as its deployment's number, and remove what earlier
/// downloads left (`artifact-<uuid>.bca`, stale `.next` files).
pub async fn promote(
    artifact_dir: &Path,
    artifact_id: Uuid,
    sequence: u64,
) -> Result<PathBuf, String> {
    let next = artifact_dir.join(NEXT_ARTIFACT);
    let current = artifact_dir.join(CURRENT_ARTIFACT);
    tokio::fs::rename(&next, &current)
        .await
        .map_err(|e| format!("cannot replace {}: {e}", current.display()))?;
    let id_next = artifact_dir.join(format!("{CURRENT_ARTIFACT_ID}.next"));
    let id_path = artifact_dir.join(CURRENT_ARTIFACT_ID);
    write_synced(&id_next, artifact_id.to_string().as_bytes())
        .await
        .map_err(|e| format!("cannot write {}: {e}", id_next.display()))?;
    tokio::fs::rename(&id_next, &id_path)
        .await
        .map_err(|e| format!("cannot replace {}: {e}", id_path.display()))?;
    let sequence_next = artifact_dir.join(format!("{CURRENT_DEPLOYMENT}.next"));
    let sequence_path = artifact_dir.join(CURRENT_DEPLOYMENT);
    write_synced(&sequence_next, sequence.to_string().as_bytes())
        .await
        .map_err(|e| format!("cannot write {}: {e}", sequence_next.display()))?;
    tokio::fs::rename(&sequence_next, &sequence_path)
        .await
        .map_err(|e| format!("cannot replace {}: {e}", sequence_path.display()))?;
    sync_dir(artifact_dir).await;
    if let Ok(mut entries) = tokio::fs::read_dir(artifact_dir).await {
        while let Ok(Some(entry)) = entries.next_entry().await {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with("artifact-") && name.ends_with(".bca") {
                let _ = tokio::fs::remove_file(entry.path()).await;
            }
        }
    }
    Ok(current)
}

/// How long a download may take to connect to the control plane.
const DOWNLOAD_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// How long a download may wait for the next bytes before it is abandoned.
const DOWNLOAD_READ_TIMEOUT: Duration = Duration::from_secs(30);

/// The client artifacts are downloaded with, trusting `trust`'s CAs. It does
/// not decompress, so the bytes written are the bytes the checksum covers. A
/// download that stalls is abandoned.
pub fn download_client(
    trust: &crate::control_plane::ControlPlaneTrust,
) -> Result<reqwest::Client, String> {
    client_with_read_timeout(trust, DOWNLOAD_READ_TIMEOUT)
}

fn client_with_read_timeout(
    trust: &crate::control_plane::ControlPlaneTrust,
    read_timeout: Duration,
) -> Result<reqwest::Client, String> {
    trust
        .apply(
            reqwest::Client::builder()
                .no_gzip()
                .connect_timeout(DOWNLOAD_CONNECT_TIMEOUT)
                .read_timeout(read_timeout),
        )?
        .build()
        .map_err(|e| format!("failed to build the download client: {e}"))
}

/// Apply the latest deployment `deployments` holds, one at a time: `fetch` it,
/// then `apply` what it fetched. A newer deployment that arrives while `fetch`
/// runs cancels it and is fetched instead; one that arrives while `apply` runs
/// is fetched next. Returns once the sender is dropped.
pub async fn apply_latest<N, P, F, FF, A, AF>(
    mut deployments: watch::Receiver<Option<N>>,
    fetch: F,
    mut apply: A,
) where
    N: Clone,
    F: Fn(&N) -> FF,
    FF: Future<Output = P>,
    A: FnMut(N, P) -> AF,
    AF: Future<Output = ()>,
{
    loop {
        let next = deployments.borrow_and_update().clone();
        if let Some(deployment) = next {
            let fetched = tokio::select! {
                changed = deployments.changed() => {
                    if changed.is_err() {
                        return;
                    }
                    tracing::info!("a newer deployment replaces the one being downloaded");
                    continue;
                }
                fetched = fetch(&deployment) => fetched,
            };
            apply(deployment, fetched).await;
        }
        if deployments.changed().await.is_err() {
            return;
        }
    }
}

/// `key` when `download_url` has the origin (scheme, host and port) of the
/// control plane's API at `control_plane_base`: the data plane's key is that
/// control plane's credential and is sent to no other host. A download from
/// another origin, such as storage the control plane points to, goes without it.
pub fn credential_for<'a>(
    download_url: &str,
    control_plane_base: &str,
    key: &'a str,
) -> Option<&'a str> {
    let origin = |url: &str| reqwest::Url::parse(url).ok().map(|url| url.origin());
    match (origin(download_url), origin(control_plane_base)) {
        (Some(download), Some(control_plane)) if download == control_plane => Some(key),
        _ => None,
    }
}

/// Download an artifact from the control plane and verify its checksum.
///
/// # Arguments
/// * `http_client` - The HTTP client to use for downloading
/// * `download_url` - URL to download the artifact from
/// * `bearer` - Credential sent as a bearer token, the data plane's API key
/// * `expected_sha256` - Expected SHA256 hash of the artifact (hex-encoded)
/// * `artifact_dir` - Directory to store the downloaded artifact
/// * `max_bytes` - Size past which the download is abandoned
///
/// # Returns
/// The path to the downloaded and verified artifact, or an error message. On
/// failure, or if the download is cancelled, nothing is left in `artifact_dir`.
pub async fn download_artifact(
    http_client: &reqwest::Client,
    download_url: &str,
    bearer: Option<&str>,
    expected_sha256: &str,
    artifact_dir: &Path,
    max_bytes: u64,
) -> Result<PathBuf, String> {
    // Create temp file path
    let temp_filename = format!("artifact-{}.bca.tmp", Uuid::new_v4());
    let temp_path = artifact_dir.join(&temp_filename);
    let temp_guard = RemoveOnDrop(Some(temp_path.clone()));

    tracing::info!(
        download_url = %download_url,
        temp_path = %temp_path.display(),
        "Downloading artifact"
    );

    // Start download
    let mut request = http_client.get(download_url);
    if let Some(token) = bearer {
        request = request.bearer_auth(token);
    }
    let response = request
        .send()
        .await
        .map_err(|e| format!("download request failed: {}", e))?;

    if !response.status().is_success() {
        return Err(format!(
            "download failed with status: {}",
            response.status()
        ));
    }

    // Create temp file
    let mut file = tokio::fs::File::create(&temp_path)
        .await
        .map_err(|e| format!("failed to create temp file: {}", e))?;

    // Stream to file while computing SHA256
    let mut hasher = Context::new(&SHA256);
    let mut stream = response.bytes_stream();
    let mut total_bytes = 0u64;

    while let Some(chunk_result) = stream.next().await {
        let chunk = chunk_result.map_err(|e| format!("download stream error: {}", e))?;
        total_bytes += chunk.len() as u64;
        if total_bytes > max_bytes {
            return Err(format!("the artifact is larger than {max_bytes} bytes"));
        }
        hasher.update(&chunk);
        file.write_all(&chunk)
            .await
            .map_err(|e| format!("write error: {}", e))?;
    }

    file.flush()
        .await
        .map_err(|e| format!("flush error: {}", e))?;
    // On disk before it is renamed: a rename can reach the disk before the
    // data does, leaving an empty file under the new name after a crash.
    file.sync_all()
        .await
        .map_err(|e| format!("sync error: {}", e))?;
    drop(file);

    // Verify checksum
    let computed_sha256 = hex::encode(hasher.finish());
    if computed_sha256 != expected_sha256 {
        return Err(format!(
            "checksum mismatch: expected {}, got {}",
            expected_sha256, computed_sha256
        ));
    }

    // Atomic rename to the next-artifact path; `promote` makes it current
    // once the gateway runs it.
    let final_path = artifact_dir.join(NEXT_ARTIFACT);
    tokio::fs::rename(&temp_path, &final_path)
        .await
        .map_err(|e| format!("rename failed: {}", e))?;
    temp_guard.disarm();

    tracing::info!(
        final_path = %final_path.display(),
        size_bytes = total_bytes,
        sha256 = %computed_sha256,
        "Artifact downloaded and verified"
    );

    Ok(final_path)
}

#[cfg(test)]
mod file_tests {
    use super::*;

    #[tokio::test]
    async fn promotion_replaces_the_current_artifact_and_removes_leftovers() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(CURRENT_ARTIFACT), b"old").unwrap();
        std::fs::write(dir.path().join("artifact-1234.bca"), b"legacy").unwrap();
        std::fs::write(dir.path().join(NEXT_ARTIFACT), b"new").unwrap();

        let id = Uuid::new_v4();
        let current = promote(dir.path(), id, 3).await.unwrap();
        assert_eq!(current, dir.path().join(CURRENT_ARTIFACT));
        assert_eq!(std::fs::read(&current).unwrap(), b"new");
        let mut names: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        names.sort();
        assert_eq!(
            names,
            vec![
                CURRENT_ARTIFACT.to_string(),
                CURRENT_DEPLOYMENT.to_string(),
                CURRENT_ARTIFACT_ID.to_string()
            ],
            "{names:?}"
        );
        assert_eq!(current_deployment(dir.path()), 3);
        assert_eq!(current_artifact(dir.path()), Some(current));
        assert_eq!(current_artifact_id(dir.path()), Some(id));
    }

    #[test]
    fn no_current_artifact_without_the_file() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(current_artifact(dir.path()), None);
    }
}

/// Removes the file at its path when dropped, unless disarmed.
struct RemoveOnDrop(Option<PathBuf>);

impl RemoveOnDrop {
    fn disarm(mut self) {
        self.0 = None;
    }
}

impl Drop for RemoveOnDrop {
    fn drop(&mut self) {
        if let Some(path) = &self.0 {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Compute SHA256 hash of data (hex-encoded).
pub fn compute_sha256(data: &[u8]) -> String {
    hex::encode(digest(&SHA256, data))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::SocketAddr;
    use tokio::io::AsyncReadExt;
    use tokio::net::TcpListener;

    const MAX: u64 = barbacane_compiler::MAX_ARTIFACT_BYTES;

    /// Simple HTTP server for testing downloads.
    async fn start_test_server(
        content: Vec<u8>,
        status: u16,
    ) -> (SocketAddr, tokio::task::JoinHandle<()>) {
        let mut response = format!(
            "HTTP/1.1 {} OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            status,
            content.len()
        )
        .into_bytes();
        response.extend_from_slice(&content);
        start_raw_server(response).await
    }

    /// A server that answers one request with `response`, written as is.
    async fn start_raw_server(response: Vec<u8>) -> (SocketAddr, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let handle = tokio::spawn(async move {
            if let Ok((mut socket, _)) = listener.accept().await {
                // Read the request (we don't care about the content)
                let mut buf = [0u8; 1024];
                let _ = socket.read(&mut buf).await;
                let _ = socket.write_all(&response).await;
            }
        });

        (addr, handle)
    }

    fn is_empty(dir: &Path) -> bool {
        std::fs::read_dir(dir).unwrap().next().is_none()
    }

    #[tokio::test]
    async fn a_stalled_download_is_abandoned_and_removed() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            if let Ok((mut socket, _)) = listener.accept().await {
                let mut buf = [0u8; 1024];
                let _ = socket.read(&mut buf).await;
                let _ = socket
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1000\r\n\r\npartial")
                    .await;
                // The rest never comes, and the connection stays open.
                tokio::time::sleep(Duration::from_secs(60)).await;
            }
        });
        let temp_dir = tempfile::tempdir().unwrap();
        let client =
            client_with_read_timeout(&Default::default(), Duration::from_millis(200)).unwrap();
        let url = format!("http://{addr}/artifact.bca");

        let download = download_artifact(&client, &url, None, "0", temp_dir.path(), MAX);
        let outcome = tokio::time::timeout(Duration::from_secs(5), download).await;
        let error = outcome.expect("the download gives up").unwrap_err();
        assert!(error.contains("download stream error"), "{error}");
        assert!(is_empty(temp_dir.path()), "the partial file is removed");
        server.abort();
    }

    /// Run [`apply_latest`] over string deployments: `fetch` returns at once
    /// except for one named `stall`, which never returns, and `apply` records
    /// each deployment once `gate` lets it finish. The deployments sender, the
    /// gate, and what was applied.
    #[allow(clippy::type_complexity)]
    fn driver() -> (
        watch::Sender<Option<&'static str>>,
        std::sync::Arc<tokio::sync::Semaphore>,
        std::sync::Arc<std::sync::Mutex<Vec<&'static str>>>,
        tokio::task::JoinHandle<()>,
    ) {
        let (tx, rx) = watch::channel(None);
        let gate = std::sync::Arc::new(tokio::sync::Semaphore::new(0));
        let applied = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let (task_gate, task_applied) = (gate.clone(), applied.clone());
        let task = tokio::spawn(apply_latest(
            rx,
            |deployment: &&'static str| {
                let stall = *deployment == "stall";
                async move {
                    if stall {
                        std::future::pending::<()>().await;
                    }
                }
            },
            move |deployment, ()| {
                let (gate, applied) = (task_gate.clone(), task_applied.clone());
                async move {
                    gate.acquire().await.expect("gate").forget();
                    applied.lock().expect("lock").push(deployment);
                }
            },
        ));
        (tx, gate, applied, task)
    }

    /// Wait until `applied` holds `count` deployments.
    async fn applied_count(applied: &std::sync::Mutex<Vec<&'static str>>, count: usize) {
        tokio::time::timeout(Duration::from_secs(5), async {
            while applied.lock().expect("lock").len() < count {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("applied in time");
    }

    #[tokio::test]
    async fn a_newer_deployment_replaces_a_download_that_stalls() {
        let (tx, gate, applied, task) = driver();
        gate.add_permits(10);
        tx.send_replace(Some("stall"));
        tokio::time::sleep(Duration::from_millis(50)).await;
        tx.send_replace(Some("v2"));
        applied_count(&applied, 1).await;
        assert_eq!(*applied.lock().expect("lock"), vec!["v2"]);

        drop(tx);
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("the driver returns once the sender is gone")
            .expect("no panic");
    }

    #[tokio::test]
    async fn the_latest_deployment_sent_during_a_load_comes_next() {
        let (tx, gate, applied, _task) = driver();
        tx.send_replace(Some("v1"));
        tokio::time::sleep(Duration::from_millis(50)).await;
        // v1 is being applied; v2 and v3 arrive meanwhile.
        tx.send_replace(Some("v2"));
        tx.send_replace(Some("v3"));
        gate.add_permits(10);
        applied_count(&applied, 2).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(*applied.lock().expect("lock"), vec!["v1", "v3"]);
    }

    #[tokio::test]
    async fn a_download_past_the_limit_is_abandoned_and_removed() {
        let content = vec![7u8; 4096];
        let (addr, server_handle) = start_test_server(content.clone(), 200).await;
        let url = format!("http://{}/artifact.bca", addr);
        let temp_dir = tempfile::tempdir().unwrap();

        let client = download_client(&Default::default()).unwrap();
        let sha = compute_sha256(&content);
        let error = download_artifact(&client, &url, None, &sha, temp_dir.path(), 1024)
            .await
            .unwrap_err();
        assert!(error.contains("larger than 1024"), "{error}");
        assert!(is_empty(temp_dir.path()), "the partial file is removed");
        server_handle.abort();
    }

    #[tokio::test]
    async fn a_download_cut_short_leaves_nothing_behind() {
        let mut response =
            b"HTTP/1.1 200 OK\r\nContent-Length: 1000\r\nConnection: close\r\n\r\n".to_vec();
        response.extend_from_slice(&[1u8; 100]);
        let (addr, server_handle) = start_raw_server(response).await;
        let url = format!("http://{}/artifact.bca", addr);
        let temp_dir = tempfile::tempdir().unwrap();

        let client = download_client(&Default::default()).unwrap();
        let result = download_artifact(&client, &url, None, "dummy", temp_dir.path(), MAX).await;
        assert!(result.is_err());
        assert!(is_empty(temp_dir.path()), "the partial file is removed");
        server_handle.abort();
    }

    #[tokio::test]
    async fn a_compressed_response_is_written_as_sent() {
        use std::io::Write as _;
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        encoder.write_all(&vec![0u8; 64 << 10]).unwrap();
        let sent = encoder.finish().unwrap();
        let mut response = format!(
            "HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            sent.len()
        )
        .into_bytes();
        response.extend_from_slice(&sent);
        let (addr, server_handle) = start_raw_server(response).await;
        let url = format!("http://{}/artifact.bca", addr);
        let temp_dir = tempfile::tempdir().unwrap();

        let client = download_client(&Default::default()).unwrap();
        let path = download_artifact(
            &client,
            &url,
            None,
            &compute_sha256(&sent),
            temp_dir.path(),
            MAX,
        )
        .await
        .expect("the bytes sent match their checksum");
        assert_eq!(std::fs::read(path).unwrap(), sent);
        server_handle.abort();
    }

    /// A server that answers 200 with `content` when the request carries
    /// `Authorization: Bearer <token>`, and 401 otherwise.
    async fn start_bearer_server(
        content: Vec<u8>,
        token: &str,
    ) -> (SocketAddr, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let expected = format!("authorization: Bearer {token}\r\n");
        let handle = tokio::spawn(async move {
            if let Ok((mut socket, _)) = listener.accept().await {
                let mut buf = [0u8; 4096];
                let n = socket.read(&mut buf).await.unwrap_or(0);
                let head = String::from_utf8_lossy(&buf[..n]).to_ascii_lowercase();
                let response = if head.contains(&expected.to_ascii_lowercase()) {
                    let mut r = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        content.len()
                    )
                    .into_bytes();
                    r.extend_from_slice(&content);
                    r
                } else {
                    b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        .to_vec()
                };
                let _ = socket.write_all(&response).await;
            }
        });
        (addr, handle)
    }

    /// The data plane's key is the control plane's credential: it goes with a
    /// download from the control plane's origin, and nowhere else.
    #[test]
    fn the_key_goes_only_to_the_control_planes_origin() {
        let base = "https://control.example:9443/cp";
        let key = "dp-key";
        for url in [
            "https://control.example:9443/cp/artifacts/1/download",
            "https://CONTROL.example:9443/other/path",
        ] {
            assert_eq!(credential_for(url, base, key), Some(key), "{url}");
        }
        for url in [
            "https://artifacts-cdn.example/cp/artifacts/1/download",
            "http://control.example:9443/cp/artifacts/1/download",
            "https://control.example/cp/artifacts/1/download",
            "https://control.example:9443@evil.example/x",
            "not a url",
        ] {
            assert_eq!(credential_for(url, base, key), None, "{url}");
        }
    }

    #[tokio::test]
    async fn the_bearer_token_is_sent_with_the_download() {
        let content = b"artifact".to_vec();
        let sha = compute_sha256(&content);
        let client = download_client(&Default::default()).unwrap();
        let temp_dir = tempfile::tempdir().unwrap();

        let (addr, server) = start_bearer_server(content.clone(), "bbk_secret").await;
        let url = format!("http://{}/artifacts/1/download", addr);
        let path = download_artifact(
            &client,
            &url,
            Some("bbk_secret"),
            &sha,
            temp_dir.path(),
            MAX,
        )
        .await
        .unwrap();
        assert_eq!(std::fs::read(path).unwrap(), content);
        server.abort();

        let (addr, server) = start_bearer_server(content, "bbk_secret").await;
        let url = format!("http://{}/artifacts/1/download", addr);
        let error = download_artifact(&client, &url, None, &sha, temp_dir.path(), MAX)
            .await
            .unwrap_err();
        assert!(error.contains("401"), "{error}");
        server.abort();
    }

    #[tokio::test]
    async fn test_download_artifact_success() {
        // Create test content
        let content = b"test artifact content for download verification";
        let expected_sha256 = compute_sha256(content);

        // Start test server
        let (addr, server_handle) = start_test_server(content.to_vec(), 200).await;
        let url = format!("http://{}/artifact.bca", addr);

        // Create temp directory
        let temp_dir = tempfile::tempdir().unwrap();

        // Download artifact
        let client = reqwest::Client::new();
        let result =
            download_artifact(&client, &url, None, &expected_sha256, temp_dir.path(), MAX).await;

        // Verify success
        assert!(result.is_ok(), "download should succeed: {:?}", result);
        let artifact_path = result.unwrap();
        assert!(artifact_path.exists(), "artifact file should exist");

        // Verify content
        let downloaded_content = tokio::fs::read(&artifact_path).await.unwrap();
        assert_eq!(downloaded_content, content);

        // Cleanup
        server_handle.abort();
    }

    #[tokio::test]
    async fn test_download_artifact_checksum_mismatch() {
        // Create test content
        let content = b"test artifact content";
        let wrong_sha256 = "0000000000000000000000000000000000000000000000000000000000000000";

        // Start test server
        let (addr, server_handle) = start_test_server(content.to_vec(), 200).await;
        let url = format!("http://{}/artifact.bca", addr);

        // Create temp directory
        let temp_dir = tempfile::tempdir().unwrap();

        // Download artifact
        let client = reqwest::Client::new();
        let result =
            download_artifact(&client, &url, None, wrong_sha256, temp_dir.path(), MAX).await;

        // Verify failure
        assert!(
            result.is_err(),
            "download should fail with checksum mismatch"
        );
        let error = result.unwrap_err();
        assert!(
            error.contains("checksum mismatch"),
            "error should mention checksum: {}",
            error
        );

        // Verify temp file was cleaned up
        let files: Vec<_> = std::fs::read_dir(temp_dir.path()).unwrap().collect();
        assert!(files.is_empty(), "temp file should be cleaned up");

        // Cleanup
        server_handle.abort();
    }

    #[tokio::test]
    async fn test_download_artifact_http_error() {
        // Start test server that returns 404
        let (addr, server_handle) = start_test_server(vec![], 404).await;
        let url = format!("http://{}/artifact.bca", addr);

        // Create temp directory
        let temp_dir = tempfile::tempdir().unwrap();

        // Download artifact
        let client = reqwest::Client::new();
        let result = download_artifact(&client, &url, None, "dummy", temp_dir.path(), MAX).await;

        // Verify failure
        assert!(result.is_err(), "download should fail with HTTP error");
        let error = result.unwrap_err();
        assert!(
            error.contains("404") || error.contains("status"),
            "error should mention status: {}",
            error
        );

        // Cleanup
        server_handle.abort();
    }

    #[tokio::test]
    async fn test_download_artifact_connection_refused() {
        // Use a URL that will fail to connect
        let url = "http://127.0.0.1:1/artifact.bca";

        // Create temp directory
        let temp_dir = tempfile::tempdir().unwrap();

        // Download artifact
        let client = reqwest::Client::new();
        let result = download_artifact(&client, url, None, "dummy", temp_dir.path(), MAX).await;

        // Verify failure
        assert!(
            result.is_err(),
            "download should fail with connection error"
        );
        let error = result.unwrap_err();
        assert!(
            error.contains("download request failed"),
            "error should mention request failed: {}",
            error
        );
    }

    #[test]
    fn test_compute_sha256() {
        let data = b"hello world";
        let hash = compute_sha256(data);
        // Known SHA256 of "hello world"
        assert_eq!(
            hash,
            "b94d27b9934d3e08a52e52d7da7dabfac484efe37a5380ee9088f7ace2efcde9"
        );
    }

    #[test]
    fn test_compute_sha256_empty() {
        let data = b"";
        let hash = compute_sha256(data);
        // Known SHA256 of empty string
        assert_eq!(
            hash,
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }
}
