//! Barbacane control plane CLI.
//!
//! Provides `serve`, `seed-plugins` and `health` subcommands for running the control
//! plane server, seeding the plugin registry and checking a running server.

// Handlers return `Result<_, ProblemDetails>`, and `ProblemDetails` is exactly
// 128 bytes: the six fields RFC 9457 defines, five of them String, Option<String>
// or Vec. There is nothing to trim, and it sits exactly on this lint's default
// threshold.
//
// Boxing it would trade a 128-byte move on the success path for a heap
// allocation on every error path, in an administrative API whose handlers run
// at human frequency. That is a worse trade, not a better one, so the lint is
// allowed here rather than satisfied. The data plane, where per-request cost
// does matter, keeps it enabled.
#![allow(clippy::result_large_err)]

use std::net::SocketAddr;
use std::path::Path;
use std::process::ExitCode;
use std::time::Duration;

use anyhow::Context;
use clap::{Parser, Subcommand};

mod api;
mod compiler;
mod db;
mod error;
mod listener;
mod metrics;
mod server;

#[derive(Parser, Debug)]
#[command(
    name = "barbacane-control",
    about = "Barbacane control plane CLI",
    version
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Start the control plane HTTP server.
    Serve {
        /// Listen address.
        #[arg(long, default_value = "127.0.0.1:9090")]
        listen: SocketAddr,

        /// PostgreSQL database URL.
        #[arg(long, env = "DATABASE_URL", hide_env_values = true)]
        database_url: String,

        /// Run database migrations on startup; `--migrate=false` skips them.
        #[arg(
            long,
            default_value_t = true,
            action = clap::ArgAction::Set,
            num_args = 0..=1,
            require_equals = true,
            default_missing_value = "true"
        )]
        migrate: bool,

        /// Most data-plane sessions served at once, registered or still
        /// registering.
        #[arg(
            long,
            env = "BARBACANE_CONTROL_MAX_SESSIONS",
            default_value_t = api::DEFAULT_MAX_SESSIONS,
            value_parser = clap::value_parser!(u32).range(1..),
        )]
        max_sessions: u32,

        /// Most of those sessions one project's data planes hold at once.
        #[arg(
            long,
            env = "BARBACANE_CONTROL_MAX_SESSIONS_PER_PROJECT",
            default_value_t = api::DEFAULT_MAX_SESSIONS_PER_PROJECT,
            value_parser = clap::value_parser!(u32).range(1..),
        )]
        max_sessions_per_project: u32,
    },

    /// Seed the plugin registry with built-in plugins.
    SeedPlugins {
        /// Path to the plugins directory.
        #[arg(long, default_value = "plugins")]
        plugins_dir: String,

        /// PostgreSQL database URL.
        #[arg(long, env = "DATABASE_URL", hide_env_values = true)]
        database_url: String,

        /// Force re-seed plugins that already exist (update metadata and binary).
        #[arg(long)]
        force: bool,

        /// Show detailed output.
        #[arg(long)]
        verbose: bool,
    },

    /// Check that a control plane answers on `/health`: exits 0 when it answers
    /// 200 within 5 seconds, 1 otherwise. The container image's health check.
    Health {
        /// Base URL of the control plane.
        #[arg(long, default_value = "http://127.0.0.1:9090")]
        url: String,
    },
}

/// The log filter `RUST_LOG` gives, global level included; `info` when it is
/// unset, empty or does not parse.
fn log_filter(rust_log: Option<&str>) -> tracing_subscriber::EnvFilter {
    rust_log
        .filter(|directives| !directives.trim().is_empty())
        .and_then(|directives| tracing_subscriber::EnvFilter::try_new(directives).ok())
        .unwrap_or_else(|| tracing_subscriber::EnvFilter::new("info"))
}

fn main() -> ExitCode {
    let cli = Cli::parse();

    match cli.command {
        Command::Serve {
            listen,
            database_url,
            migrate,
            max_sessions,
            max_sessions_per_project,
        } => {
            let session_limits =
                match api::SessionLimits::new(max_sessions, max_sessions_per_project) {
                    Ok(limits) => limits,
                    Err(e) => {
                        eprintln!("error: {e}");
                        return ExitCode::from(2);
                    }
                };
            tracing_subscriber::fmt()
                .with_env_filter(log_filter(std::env::var("RUST_LOG").ok().as_deref()))
                .init();

            // Run async server
            let rt = tokio::runtime::Runtime::new().expect("Failed to create runtime");
            rt.block_on(async {
                match run_server(listen, &database_url, migrate, session_limits).await {
                    Ok(()) => ExitCode::SUCCESS,
                    Err(e) => {
                        eprintln!("error: {}", e);
                        ExitCode::from(1)
                    }
                }
            })
        }

        Command::SeedPlugins {
            plugins_dir,
            database_url,
            force,
            verbose,
        } => {
            let rt = tokio::runtime::Runtime::new().expect("Failed to create runtime");
            rt.block_on(async {
                match seed_plugins(&plugins_dir, &database_url, force, verbose).await {
                    Ok(count) => {
                        println!("Seeded {} plugin(s) into the registry.", count);
                        ExitCode::SUCCESS
                    }
                    Err(e) => {
                        eprintln!("error: {}", e);
                        ExitCode::from(1)
                    }
                }
            })
        }

        Command::Health { url } => match check_health(&url) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("error: {e:#}");
                ExitCode::from(1)
            }
        },
    }
}

/// `GET <url>/health`, which needs no token and no database: Ok when it
/// answers 200 within 5 seconds.
fn check_health(url: &str) -> anyhow::Result<()> {
    let endpoint = format!("{}/health", url.trim_end_matches('/'));
    let response = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(5))
        .redirect(reqwest::redirect::Policy::none())
        .build()?
        .get(&endpoint)
        .send()
        .with_context(|| format!("{endpoint} did not answer"))?;
    if response.status() != reqwest::StatusCode::OK {
        anyhow::bail!("{endpoint} answered {}", response.status());
    }
    Ok(())
}

/// Read and parse the key `BARBACANE_SIGNING_KEY` names, when it names one.
fn check_signing_key() -> anyhow::Result<()> {
    match std::env::var_os("BARBACANE_SIGNING_KEY").filter(|p| !p.is_empty()) {
        Some(path) => check_signing_key_file(std::path::Path::new(&path)),
        None => Ok(()),
    }
}

/// Read and parse the signing key at `path`.
fn check_signing_key_file(path: &std::path::Path) -> anyhow::Result<()> {
    let key = std::fs::read(path).with_context(|| {
        format!(
            "cannot read the signing key {} (BARBACANE_SIGNING_KEY); the control plane's image \
             runs as uid 65532, so the file must be readable by it",
            path.display()
        )
    })?;
    barbacane_compiler::signing::load_signing_key(&key)
        .map_err(|e| anyhow::anyhow!("the signing key {} is not usable: {e}", path.display()))?;
    Ok(())
}

async fn run_server(
    listen: SocketAddr,
    database_url: &str,
    migrate: bool,
    session_limits: api::SessionLimits,
) -> anyhow::Result<()> {
    // Admin authentication is mandatory: the control plane can mint API keys,
    // upload plugin WASM, and deploy artifacts, so it must never run without a
    // credential. Fail closed if the token is not configured.
    let admin_auth = api::AdminAuth::from_env_values(
        std::env::var("BARBACANE_CONTROL_ADMIN_TOKEN")
            .ok()
            .as_deref(),
        std::env::var("BARBACANE_CONTROL_ADMIN_TOKEN_PREVIOUS")
            .ok()
            .as_deref(),
    )
    .and_then(|auth| {
        auth.with_metrics_token(
            std::env::var("BARBACANE_CONTROL_METRICS_TOKEN")
                .ok()
                .as_deref(),
        )
    })
    .map_err(|e| anyhow::anyhow!(e))?;

    // The signing key is read at every compilation; read it now, so a key the
    // process cannot open stops the start instead of the first compilation.
    check_signing_key()?;

    // Create database pool
    let pool = db::create_pool(database_url).await?;

    // Run migrations if requested
    if migrate {
        db::run_migrations(&pool).await?;
    }

    // Start server
    server::run(server::ServerConfig {
        listen_addr: listen,
        pool,
        admin_auth,
        session_limits,
    })
    .await
}

/// Plugin manifest from plugin.toml
#[derive(Debug, serde::Deserialize)]
struct PluginManifest {
    plugin: PluginInfo,
    #[serde(default)]
    capabilities: ManifestCapabilities,
}

/// The `[capabilities]` section; the registry keeps its `host_functions`.
#[derive(Debug, Default, serde::Deserialize)]
struct ManifestCapabilities {
    #[serde(default)]
    host_functions: Vec<String>,
}

#[derive(Debug, serde::Deserialize)]
struct PluginInfo {
    name: String,
    version: String,
    #[serde(rename = "type")]
    plugin_type: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    wasm: Option<String>,
}

async fn seed_plugins(
    plugins_dir: &str,
    database_url: &str,
    force: bool,
    verbose: bool,
) -> anyhow::Result<usize> {
    use sha2::{Digest, Sha256};

    let plugins_path = Path::new(plugins_dir);
    if !plugins_path.exists() {
        anyhow::bail!("Plugins directory not found: {}", plugins_dir);
    }

    // Create database pool and run migrations
    let pool = db::create_pool(database_url).await?;
    db::run_migrations(&pool).await?;

    let repo = db::PluginsRepository::new(pool);
    let mut seeded_count = 0;

    // Iterate over plugin directories
    for entry in std::fs::read_dir(plugins_path)? {
        let entry = entry?;
        let plugin_path = entry.path();

        if !plugin_path.is_dir() {
            continue;
        }

        let plugin_name = plugin_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("unknown");

        // Check for plugin.toml
        let manifest_path = plugin_path.join("plugin.toml");
        if !manifest_path.exists() {
            if verbose {
                eprintln!("  Skipping {} - no plugin.toml", plugin_name);
            }
            continue;
        }

        // Parse plugin.toml
        let manifest_content = std::fs::read_to_string(&manifest_path)?;
        let manifest: PluginManifest = toml::from_str(&manifest_content)
            .map_err(|e| anyhow::anyhow!("Failed to parse {}/plugin.toml: {}", plugin_name, e))?;

        // Determine WASM filename
        let wasm_filename = manifest
            .plugin
            .wasm
            .clone()
            .unwrap_or_else(|| format!("{}.wasm", plugin_name));
        let wasm_path = plugin_path.join(&wasm_filename);

        if !wasm_path.exists() {
            if verbose {
                eprintln!(
                    "  Skipping {} - WASM file not found: {}",
                    plugin_name, wasm_filename
                );
            }
            continue;
        }

        // Check if plugin already exists
        let already_exists = repo
            .exists(&manifest.plugin.name, &manifest.plugin.version)
            .await?;
        if already_exists && !force {
            if verbose {
                eprintln!(
                    "  Skipping {} v{} - already exists (use --force to update)",
                    manifest.plugin.name, manifest.plugin.version
                );
            }
            continue;
        }

        // Read WASM binary
        let wasm_binary = std::fs::read(&wasm_path)?;

        // Compute SHA256
        let mut hasher = Sha256::new();
        hasher.update(&wasm_binary);
        let sha256 = hex::encode(hasher.finalize());

        // Read config-schema.json if exists
        let schema_path = plugin_path.join("config-schema.json");
        let config_schema: serde_json::Value = if schema_path.exists() {
            let schema_content = std::fs::read_to_string(&schema_path)?;
            serde_json::from_str(&schema_content)?
        } else {
            serde_json::json!({})
        };

        let capabilities = serde_json::json!(manifest.capabilities.host_functions);

        // Get description from manifest or Cargo.toml
        let description = manifest.plugin.description.or_else(|| {
            let cargo_toml_path = plugin_path.join("Cargo.toml");
            if cargo_toml_path.exists() {
                if let Ok(content) = std::fs::read_to_string(&cargo_toml_path) {
                    if let Ok(cargo) = toml::from_str::<toml::Value>(&content) {
                        return cargo
                            .get("package")
                            .and_then(|p| p.get("description"))
                            .and_then(|d| d.as_str())
                            .map(String::from);
                    }
                }
            }
            None
        });

        // Create plugin record
        let new_plugin = db::NewPlugin {
            name: manifest.plugin.name.clone(),
            version: manifest.plugin.version.clone(),
            plugin_type: manifest.plugin.plugin_type.clone(),
            description,
            capabilities,
            config_schema,
            wasm_binary,
            sha256,
        };

        if already_exists {
            repo.upsert(new_plugin).await?;
            if verbose {
                eprintln!(
                    "  Updated {} v{} ({})",
                    manifest.plugin.name, manifest.plugin.version, manifest.plugin.plugin_type
                );
            }
        } else {
            repo.create(new_plugin).await?;
            if verbose {
                eprintln!(
                    "  Registered {} v{} ({})",
                    manifest.plugin.name, manifest.plugin.version, manifest.plugin.plugin_type
                );
            }
        }
        seeded_count += 1;
    }

    Ok(seeded_count)
}

#[cfg(test)]
mod help_tests {
    use super::*;
    use clap::CommandFactory;

    /// Arguments read from these variables carry credentials.
    fn is_credential(variable: &str) -> bool {
        ["API_KEY", "TOKEN", "PASSWORD", "SECRET", "DATABASE_URL"]
            .iter()
            .any(|word| variable.contains(word))
    }

    /// The arguments of `command` and its subcommands whose help would print
    /// a credential from the environment.
    fn credentials_shown(command: &clap::Command, path: &str, shown: &mut Vec<String>) {
        for arg in command.get_arguments() {
            let variable = arg.get_env().and_then(|v| v.to_str()).unwrap_or_default();
            if is_credential(variable) && !arg.is_hide_env_values_set() {
                shown.push(format!("{path} --{} ({variable})", arg.get_id()));
            }
        }
        for sub in command.get_subcommands() {
            credentials_shown(sub, &format!("{path} {}", sub.get_name()), shown);
        }
    }

    #[test]
    fn help_prints_no_credential_from_the_environment() {
        let mut shown = Vec::new();
        credentials_shown(&Cli::command(), "barbacane-control", &mut shown);
        assert!(shown.is_empty(), "{shown:?}");
    }
}

#[cfg(test)]
mod tests {
    /// `RUST_LOG` sets the global level; unset, empty or unparsable, it is
    /// `info`.
    #[test]
    fn rust_log_sets_the_global_level() {
        use tracing_subscriber::filter::LevelFilter;
        let level = |rust_log| super::log_filter(rust_log).max_level_hint();
        assert_eq!(level(Some("warn")), Some(LevelFilter::WARN));
        assert_eq!(level(Some("error,sqlx=error")), Some(LevelFilter::ERROR));
        assert_eq!(level(Some("debug")), Some(LevelFilter::DEBUG));
        for unset in [None, Some(""), Some("info,=[")] {
            assert_eq!(level(unset), Some(LevelFilter::INFO), "{unset:?}");
        }
    }

    /// A key the control plane cannot read, or cannot use, is refused before
    /// the start goes on; an Ed25519 or ML-DSA-87 key is accepted.
    #[test]
    fn a_signing_key_the_control_plane_cannot_use_is_refused() {
        use barbacane_compiler::signing::{generate_signing_key, SigningAlgorithm};
        let dir = std::env::temp_dir().join(format!("bcp-signing-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();

        let err = check_signing_key_file(&dir.join("absent.pem"))
            .expect_err("a missing file")
            .to_string();
        assert!(err.contains("cannot read the signing key"), "{err}");

        let garbage = dir.join("garbage.pem");
        std::fs::write(&garbage, "not a key").unwrap();
        let err = check_signing_key_file(&garbage)
            .expect_err("a file that is not a key")
            .to_string();
        assert!(err.contains("is not usable"), "{err}");

        for algorithm in [SigningAlgorithm::Ed25519, SigningAlgorithm::MlDsa87] {
            let path = dir.join(format!("{}.pem", algorithm.name()));
            std::fs::write(&path, generate_signing_key(algorithm).unwrap()).unwrap();
            check_signing_key_file(&path).unwrap_or_else(|e| panic!("{}: {e}", algorithm.name()));
        }
    }

    use super::*;

    /// The `migrate` value `serve` parses from these arguments.
    fn migrate(args: &[&str]) -> Result<bool, clap::Error> {
        let argv = [
            "barbacane-control",
            "serve",
            "--database-url",
            "postgres://x",
        ];
        let cli = Cli::try_parse_from(argv.iter().chain(args))?;
        match cli.command {
            Command::Serve { migrate, .. } => Ok(migrate),
            other => panic!("parsed {other:?}"),
        }
    }

    #[test]
    fn migrate_defaults_to_true_and_takes_a_value() {
        assert!(migrate(&[]).unwrap());
        assert!(migrate(&["--migrate"]).unwrap());
        assert!(migrate(&["--migrate=true"]).unwrap());
        assert!(!migrate(&["--migrate=false"]).unwrap());
        assert!(migrate(&["--migrate=maybe"]).is_err());
    }

    #[test]
    fn test_parse_plugin_manifest_full() {
        let toml_content = r#"
[plugin]
name = "http-upstream"
version = "0.1.0"
type = "dispatcher"
description = "HTTP upstream reverse proxy dispatcher"
wasm = "http-upstream.wasm"

[capabilities]
host_functions = ["host_http_call", "host_log"]
"#;

        let manifest: PluginManifest = toml::from_str(toml_content).unwrap();

        assert_eq!(manifest.plugin.name, "http-upstream");
        assert_eq!(manifest.plugin.version, "0.1.0");
        assert_eq!(manifest.plugin.plugin_type, "dispatcher");
        assert_eq!(
            manifest.plugin.description,
            Some("HTTP upstream reverse proxy dispatcher".to_string())
        );
        assert_eq!(manifest.plugin.wasm, Some("http-upstream.wasm".to_string()));
        assert_eq!(
            manifest.capabilities.host_functions,
            vec!["host_http_call", "host_log"]
        );
    }

    #[test]
    fn test_parse_plugin_manifest_minimal() {
        let toml_content = r#"
[plugin]
name = "mock"
version = "0.1.0"
type = "dispatcher"
"#;

        let manifest: PluginManifest = toml::from_str(toml_content).unwrap();

        assert_eq!(manifest.plugin.name, "mock");
        assert_eq!(manifest.plugin.version, "0.1.0");
        assert_eq!(manifest.plugin.plugin_type, "dispatcher");
        assert!(manifest.plugin.description.is_none());
        assert!(manifest.plugin.wasm.is_none());
        assert!(manifest.capabilities.host_functions.is_empty());
    }

    #[test]
    fn test_parse_plugin_manifest_middleware() {
        let toml_content = r#"
[plugin]
name = "rate-limit"
version = "0.1.0"
type = "middleware"
description = "Rate limiting middleware"
wasm = "rate-limit.wasm"

[capabilities]
host_functions = ["rate_limit", "log"]
body_access = true
"#;

        let manifest: PluginManifest = toml::from_str(toml_content).unwrap();

        assert_eq!(manifest.plugin.name, "rate-limit");
        assert_eq!(manifest.plugin.plugin_type, "middleware");
        assert_eq!(
            manifest.capabilities.host_functions,
            vec!["rate_limit", "log"]
        );
    }

    #[test]
    fn test_parse_plugin_manifest_with_host_functions() {
        let toml_content = r#"
[plugin]
name = "jwt-auth"
version = "0.1.0"
type = "middleware"

[capabilities]
host_functions = ["host_verify_signature"]
"#;

        let manifest: PluginManifest = toml::from_str(toml_content).unwrap();

        assert_eq!(
            manifest.capabilities.host_functions,
            vec!["host_verify_signature"]
        );
    }

    #[test]
    fn test_wasm_filename_default() {
        let toml_content = r#"
[plugin]
name = "my-plugin"
version = "1.0.0"
type = "middleware"
"#;

        let manifest: PluginManifest = toml::from_str(toml_content).unwrap();

        // When wasm is not specified, it should default to {plugin_name}.wasm
        let wasm_filename = manifest
            .plugin
            .wasm
            .clone()
            .unwrap_or_else(|| format!("{}.wasm", "my-plugin"));

        assert_eq!(wasm_filename, "my-plugin.wasm");
    }

    #[test]
    fn test_wasm_filename_explicit() {
        let toml_content = r#"
[plugin]
name = "my-plugin"
version = "1.0.0"
type = "middleware"
wasm = "custom-name.wasm"
"#;

        let manifest: PluginManifest = toml::from_str(toml_content).unwrap();

        let wasm_filename = manifest
            .plugin
            .wasm
            .clone()
            .unwrap_or_else(|| format!("{}.wasm", "my-plugin"));

        assert_eq!(wasm_filename, "custom-name.wasm");
    }
}
