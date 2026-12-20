use std::future::Future;
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use clap::Parser;
use nixpkgs_notifier::api;
use nixpkgs_notifier::cli::{self, Cli, Commands, ServeArgs};
use nixpkgs_notifier::config::{self, AppConfig};
use nixpkgs_notifier::db::Database;
use nixpkgs_notifier::domain::ItemService;
use nixpkgs_notifier::github::{self, GitHubClient};
use nixpkgs_notifier::notifier::DiscordWebhookNotifier;
use nixpkgs_notifier::poller::Poller;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tracing_subscriber::EnvFilter;

const GITHUB_API_URL_ENV: &str = "NIXPKGS_NOTIFIER_GITHUB_API_URL";
const GITHUB_API_BASE_ENV: &str = "NIXPKGS_NOTIFIER_GITHUB_API_BASE";

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    if let Err(err) = run(cli).await {
        eprintln!("Error: {err:#}");
        return ExitCode::from(1);
    }
    ExitCode::SUCCESS
}

async fn run(cli: Cli) -> anyhow::Result<()> {
    let Cli {
        api_url,
        config,
        api_key,
        api_key_file,
        command,
    } = cli;

    match command {
        Commands::Serve(serve_args) => run_serve(serve_args, config, api_key, api_key_file).await,
        client_cmd @ (Commands::Add { .. }
        | Commands::List { .. }
        | Commands::Remove { .. }
        | Commands::Events { .. }
        | Commands::Poll) => {
            let connection = config::resolve_client_connection(
                api_url,
                api_key,
                api_key_file,
                config.as_deref(),
            )?;
            let mut stdout = std::io::stdout();
            cli::run_client_command_with_auth(
                &connection.api_url,
                connection.api_key.as_deref(),
                &client_cmd,
                &mut stdout,
            )
            .await?;
            stdout.flush().context("failed to flush stdout")?;
            Ok(())
        }
    }
}

fn init_tracing() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt().with_env_filter(filter).try_init();
}

fn read_optional_env(name: &str) -> anyhow::Result<Option<String>> {
    match std::env::var(name) {
        Ok(val) => Ok(Some(val)),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(std::env::VarError::NotUnicode(_)) => {
            anyhow::bail!("{name} contains invalid UTF-8")
        }
    }
}

fn resolve_github_api_root_from(api_url: Option<&str>, api_base: Option<&str>) -> String {
    api_url
        .map(str::trim)
        .filter(|val| !val.is_empty())
        .or_else(|| api_base.map(str::trim).filter(|val| !val.is_empty()))
        .unwrap_or(github::DEFAULT_GITHUB_API_ROOT)
        .to_string()
}

fn resolve_github_api_root() -> anyhow::Result<String> {
    let api_url = read_optional_env(GITHUB_API_URL_ENV)?;
    let api_base = read_optional_env(GITHUB_API_BASE_ENV)?;
    Ok(resolve_github_api_root_from(
        api_url.as_deref(),
        api_base.as_deref(),
    ))
}

async fn run_serve(
    serve_args: ServeArgs,
    global_config: Option<PathBuf>,
    api_key: Option<String>,
    api_key_file: Option<PathBuf>,
) -> anyhow::Result<()> {
    init_tracing();
    let app_config = Arc::new(AppConfig::resolve(serve_args.to_overrides_with_auth(
        global_config,
        api_key,
        api_key_file,
    ))?);
    let signals = ShutdownSignals::install()?;
    let (poller, listener, loaded_api_key) = prepare_daemon(Arc::clone(&app_config)).await?;
    serve_daemon(
        poller,
        listener,
        loaded_api_key,
        &app_config,
        signals.wait(),
    )
    .await
}

async fn prepare_daemon(
    app_config: Arc<AppConfig>,
) -> anyhow::Result<(Arc<Poller>, TcpListener, Option<String>)> {
    let api_key = app_config
        .load_api_key()
        .context("failed to load API key")?;

    let db = Database::open(&app_config.db_path).with_context(|| {
        format!(
            "failed to open SQLite database at '{}'",
            app_config.db_path.display()
        )
    })?;

    let github_api_root = resolve_github_api_root()?;
    let github_token = app_config
        .load_github_token()
        .context("failed to load GitHub token")?;
    let github_client = GitHubClient::new(github_api_root, github_token)
        .context("failed to initialize GitHub client")?;

    let webhook_url = app_config.load_discord_webhook_url()?;
    let discord_notifier = DiscordWebhookNotifier::new(webhook_url)?;

    let poller = Arc::new(Poller::new(
        db,
        Arc::new(github_client),
        Arc::new(discord_notifier),
        Arc::clone(&app_config),
    ));

    let listener = TcpListener::bind(&app_config.listen)
        .await
        .with_context(|| format!("failed to bind HTTP listener on '{}'", app_config.listen))?;

    Ok((poller, listener, api_key))
}

async fn serve_daemon<F>(
    poller: Arc<Poller>,
    listener: TcpListener,
    api_key: Option<String>,
    app_config: &AppConfig,
    shutdown_signal: F,
) -> anyhow::Result<()>
where
    F: Future<Output = ()> + Send + 'static,
{
    let local_addr = listener
        .local_addr()
        .context("failed to read local address from bound HTTP listener")?;
    let poll_interval = Duration::from_secs(app_config.poll_interval_secs.max(1));

    tracing::info!(
        listen = %local_addr,
        db_path = %app_config.db_path.display(),
        default_repo = %app_config.default_repo,
        configured_repos = app_config.repos.len(),
        poll_interval_secs = poll_interval.as_secs(),
        notify_on_add = app_config.notify_on_add,
        auth_required = api_key.is_some(),
        "starting nixpkgs-notifier daemon"
    );

    let mut shutdown_signal = Box::pin(shutdown_signal);

    if !app_config.watch.is_empty() {
        tokio::select! {
            _ = api::seed_configured_items(poller.as_ref(), &app_config.watch) => {}
            () = &mut shutdown_signal => {
                tracing::info!("shutdown signal received during startup seeding; stopping");
                return Ok(());
            }
        }
    }

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let poller_handle =
        tokio::spawn(Arc::clone(&poller).run_until_shutdown(poll_interval, shutdown_rx));

    let router =
        api::build_router_with_api_key(Arc::clone(&poller) as Arc<dyn ItemService>, api_key);
    let signal_shutdown_tx = shutdown_tx.clone();
    let serve_result = axum::serve(listener, router)
        .with_graceful_shutdown(async move {
            shutdown_signal.await;
            let _ = signal_shutdown_tx.send(true);
        })
        .await;

    let _ = shutdown_tx.send(true);
    poller_handle
        .await
        .context("background poller task terminated unexpectedly")?;
    serve_result.context("HTTP server terminated with error")?;

    tracing::info!("nixpkgs-notifier daemon stopped cleanly");
    Ok(())
}

#[cfg(unix)]
struct ShutdownSignals {
    sigterm: tokio::signal::unix::Signal,
}

#[cfg(not(unix))]
struct ShutdownSignals;

impl ShutdownSignals {
    fn install() -> anyhow::Result<Self> {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{SignalKind, signal};
            let sigterm = signal(SignalKind::terminate())
                .context("failed to install SIGTERM signal handler")?;
            Ok(Self { sigterm })
        }
        #[cfg(not(unix))]
        {
            Ok(Self)
        }
    }

    async fn wait(mut self) {
        #[cfg(unix)]
        {
            tokio::select! {
                res = tokio::signal::ctrl_c() => {
                    match res {
                        Ok(()) => tracing::info!("received SIGINT (Ctrl-C), initiating graceful shutdown"),
                        Err(err) => tracing::warn!(error = %err, "failed listening for Ctrl-C signal; initiating shutdown"),
                    }
                }
                _ = self.sigterm.recv() => {
                    tracing::info!("received SIGTERM, initiating graceful shutdown");
                }
            }
        }
        #[cfg(not(unix))]
        {
            let _ = &mut self;
            match tokio::signal::ctrl_c().await {
                Ok(()) => tracing::info!("received Ctrl-C, initiating graceful shutdown"),
                Err(err) => tracing::warn!(
                    error = %err,
                    "failed listening for Ctrl-C signal; initiating shutdown"
                ),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nixpkgs_notifier::domain::{ItemStatusFilter, PublicConfigResponse};
    use tempfile::tempdir;
    use tokio::sync::oneshot;

    #[test]
    fn resolves_github_api_root_default_and_env_precedence() {
        assert_eq!(
            resolve_github_api_root_from(None, None),
            github::DEFAULT_GITHUB_API_ROOT
        );
        assert_eq!(
            resolve_github_api_root_from(Some(""), Some("   ")),
            github::DEFAULT_GITHUB_API_ROOT
        );
        assert_eq!(
            resolve_github_api_root_from(None, Some(" http://127.0.0.1:18080 ")),
            "http://127.0.0.1:18080"
        );
        assert_eq!(
            resolve_github_api_root_from(
                Some(" http://127.0.0.1:19090 "),
                Some("http://127.0.0.1:18080")
            ),
            "http://127.0.0.1:19090"
        );
    }

    #[tokio::test]
    async fn prepare_daemon_fails_fast_when_listen_port_is_in_use() {
        let occupied = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let occupied_addr = occupied.local_addr().unwrap();

        let dir = tempdir().unwrap();

        let args = ServeArgs {
            listen: Some(occupied_addr.to_string()),
            db_path: Some(dir.path().join("state.db")),
            poll_interval_secs: Some(60),
            discord_webhook_url: Some("http://127.0.0.1:9/api/webhooks/1/test".to_string()),
            watch: vec!["351234".to_string()],
            ..Default::default()
        };
        let app_config =
            Arc::new(AppConfig::resolve_with_env(args.to_overrides(None), |_| None).unwrap());

        let Err(err) = prepare_daemon(app_config).await else {
            panic!("expected prepare_daemon to fail when listen port is already bound");
        };
        let msg = format!("{err:#}");
        assert!(
            msg.contains("failed to bind HTTP listener"),
            "unexpected error: {msg}"
        );
    }

    #[tokio::test]
    async fn prepare_daemon_fails_fast_before_binding_when_api_key_file_is_invalid() {
        let dir = tempdir().unwrap();
        let missing_key = dir.path().join("missing-api-key");

        let args = ServeArgs {
            listen: Some("127.0.0.1:0".to_string()),
            db_path: Some(dir.path().join("state.db")),
            poll_interval_secs: Some(60),
            discord_webhook_url: Some("http://127.0.0.1:9/api/webhooks/1/test".to_string()),
            ..Default::default()
        };
        let app_config = Arc::new(
            AppConfig::resolve_with_env(
                args.to_overrides_with_auth(None, None, Some(missing_key)),
                |_| None,
            )
            .unwrap(),
        );

        let Err(err) = prepare_daemon(app_config).await else {
            panic!("expected prepare_daemon to fail when api_key_file is missing");
        };
        let msg = format!("{err:#}");
        assert!(
            msg.contains("failed to load API key"),
            "unexpected error: {msg}"
        );
    }

    #[tokio::test]
    async fn serve_daemon_exposes_toml_config_and_serves_client_via_config_file() {
        let dir = tempdir().unwrap();

        let daemon_toml = dir.path().join("daemon.toml");
        std::fs::write(
            &daemon_toml,
            format!(
                r#"
listen = "127.0.0.1:0"
db_path = "{}"
poll_interval_secs = 60
discord_webhook_url = "http://127.0.0.1:9/api/webhooks/1/test"
default_repo = "NixOS/nixpkgs"
events = ["pr_merged", "pr_branch"]

[repos."nix-community/home-manager"]
branches = ["release-25.05"]
base_branches = ["master"]
events = ["pr_merged"]
"#,
                dir.path().join("state.db").display(),
            ),
        )
        .unwrap();

        let args = ServeArgs::default();
        let app_config = Arc::new(
            AppConfig::resolve_with_env(args.to_overrides(Some(daemon_toml)), |_| None).unwrap(),
        );

        let (poller, listener, api_key) = prepare_daemon(Arc::clone(&app_config)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let api_url = format!("http://{addr}");

        let (stop_tx, stop_rx) = oneshot::channel::<()>();
        let config_for_task = Arc::clone(&app_config);
        let server_task = tokio::spawn(async move {
            serve_daemon(poller, listener, api_key, &config_for_task, async move {
                let _ = stop_rx.await;
            })
            .await
        });

        let health_resp = reqwest::get(format!("{api_url}/api/v1/health"))
            .await
            .unwrap();
        assert!(health_resp.status().is_success());

        let cfg_resp: PublicConfigResponse = reqwest::get(format!("{api_url}/api/v1/config"))
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(cfg_resp.default_repo, "NixOS/nixpkgs");
        assert_eq!(cfg_resp.default_rule.events, vec!["pr_merged", "pr_branch"]);
        assert_eq!(
            cfg_resp
                .repos
                .get("nix-community/home-manager")
                .unwrap()
                .branches,
            vec!["release-25.05"]
        );

        // Verify `run(Cli { api_url: None, config: Some(...), ... })` resolves the daemon URL from TOML `listen`.
        let client_toml = dir.path().join("client.toml");
        std::fs::write(&client_toml, format!("listen = \"{addr}\"\n")).unwrap();

        run(Cli {
            api_url: None,
            config: Some(client_toml.clone()),
            api_key: None,
            api_key_file: None,
            command: Commands::List {
                status: ItemStatusFilter::Active,
                repo: None,
            },
        })
        .await
        .unwrap();

        run(Cli {
            api_url: Some(api_url.clone()),
            config: Some(client_toml),
            api_key: None,
            api_key_file: None,
            command: Commands::Poll,
        })
        .await
        .unwrap();

        stop_tx.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(5), server_task)
            .await
            .expect("daemon should shut down within timeout")
            .expect("server task should not panic")
            .unwrap();
    }
}
