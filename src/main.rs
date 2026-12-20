use std::io::Write;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use clap::Parser;
use nixpkgs_notifier::api;
use nixpkgs_notifier::cli::{self, Cli, Commands, ServeArgs};
use nixpkgs_notifier::db::Database;
use nixpkgs_notifier::github::{self, GitHubClient};
use nixpkgs_notifier::notifier::DiscordWebhookNotifier;
use nixpkgs_notifier::poller::Poller;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tracing_subscriber::EnvFilter;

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
    match cli.command {
        Commands::Serve(args) => run_serve(args).await,
        Commands::Add { .. }
        | Commands::List { .. }
        | Commands::Remove { .. }
        | Commands::Events { .. }
        | Commands::Poll => {
            let mut stdout = std::io::stdout();
            cli::run_client_command(&cli.api_url, &cli.command, &mut stdout).await?;
            stdout.flush().context("failed to flush stdout")?;
            Ok(())
        }
    }
}

fn init_tracing() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt().with_env_filter(filter).try_init();
}

fn resolve_github_api_base_from(raw: Option<&str>) -> String {
    raw.map(str::trim)
        .filter(|val| !val.is_empty())
        .unwrap_or(github::DEFAULT_GITHUB_REPO_API_BASE)
        .to_string()
}

fn resolve_github_api_base() -> anyhow::Result<String> {
    match std::env::var(GITHUB_API_BASE_ENV) {
        Ok(val) => Ok(resolve_github_api_base_from(Some(&val))),
        Err(std::env::VarError::NotPresent) => Ok(resolve_github_api_base_from(None)),
        Err(std::env::VarError::NotUnicode(_)) => {
            anyhow::bail!("{GITHUB_API_BASE_ENV} contains invalid UTF-8")
        }
    }
}

async fn run_serve(args: ServeArgs) -> anyhow::Result<()> {
    init_tracing();
    let signals = ShutdownSignals::install()?;
    let (poller, listener) = prepare_daemon(&args).await?;
    serve_daemon(poller, listener, &args, signals.wait()).await
}

async fn prepare_daemon(args: &ServeArgs) -> anyhow::Result<(Arc<Poller>, TcpListener)> {
    let db = Database::open(&args.db_path).with_context(|| {
        format!(
            "failed to open SQLite database at '{}'",
            args.db_path.display()
        )
    })?;

    let github_base_url = resolve_github_api_base()?;
    let github_client =
        GitHubClient::from_token_file(github_base_url, args.github_token_file.as_deref())
            .context("failed to initialize GitHub client")?;

    let discord_notifier =
        DiscordWebhookNotifier::from_webhook_file(&args.discord_webhook_url_file)?;

    let poller = Arc::new(Poller::new(
        db,
        Arc::new(github_client),
        Arc::new(discord_notifier),
    ));

    let listener = TcpListener::bind(&args.listen)
        .await
        .with_context(|| format!("failed to bind HTTP listener on '{}'", args.listen))?;

    Ok((poller, listener))
}

async fn serve_daemon<F>(
    poller: Arc<Poller>,
    listener: TcpListener,
    args: &ServeArgs,
    shutdown_signal: F,
) -> anyhow::Result<()>
where
    F: Future<Output = ()> + Send + 'static,
{
    let local_addr = listener
        .local_addr()
        .context("failed to read local address from bound HTTP listener")?;
    let poll_interval = Duration::from_secs(args.poll_interval_secs.max(1));

    tracing::info!(
        listen = %local_addr,
        db_path = %args.db_path.display(),
        poll_interval_secs = poll_interval.as_secs(),
        "starting nixpkgs-notifier daemon"
    );

    let mut shutdown_signal = Box::pin(shutdown_signal);

    if !args.watch.is_empty() {
        tokio::select! {
            _ = api::seed_configured_items(poller.as_ref(), &args.watch) => {}
            () = &mut shutdown_signal => {
                tracing::info!("shutdown signal received during startup seeding; stopping");
                return Ok(());
            }
        }
    }

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let poller_handle =
        tokio::spawn(Arc::clone(&poller).run_until_shutdown(poll_interval, shutdown_rx));

    let router = api::build_router(poller);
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
    use nixpkgs_notifier::domain::ItemStatusFilter;
    use tempfile::tempdir;
    use tokio::sync::oneshot;

    #[test]
    fn resolves_github_api_base_default_and_override() {
        assert_eq!(
            resolve_github_api_base_from(None),
            github::DEFAULT_GITHUB_REPO_API_BASE
        );
        assert_eq!(
            resolve_github_api_base_from(Some("")),
            github::DEFAULT_GITHUB_REPO_API_BASE
        );
        assert_eq!(
            resolve_github_api_base_from(Some("   ")),
            github::DEFAULT_GITHUB_REPO_API_BASE
        );
        assert_eq!(
            resolve_github_api_base_from(Some(" http://127.0.0.1:18080/repos/NixOS/nixpkgs ")),
            "http://127.0.0.1:18080/repos/NixOS/nixpkgs"
        );
    }

    #[tokio::test]
    async fn prepare_daemon_fails_fast_when_listen_port_is_in_use() {
        let occupied = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let occupied_addr = occupied.local_addr().unwrap();

        let dir = tempdir().unwrap();
        let webhook_file = dir.path().join("discord-webhook");
        std::fs::write(&webhook_file, "http://127.0.0.1:9/api/webhooks/1/test\n").unwrap();

        let args = ServeArgs {
            listen: occupied_addr.to_string(),
            db_path: dir.path().join("state.db"),
            poll_interval_secs: 60,
            discord_webhook_url_file: webhook_file,
            github_token_file: None,
            watch: vec!["351234".to_string()],
        };

        let Err(err) = prepare_daemon(&args).await else {
            panic!("expected prepare_daemon to fail when listen port is already bound");
        };
        let msg = format!("{err:#}");
        assert!(
            msg.contains("failed to bind HTTP listener"),
            "unexpected error: {msg}"
        );
    }

    #[tokio::test]
    async fn serve_daemon_serves_http_and_shuts_down_gracefully() {
        let dir = tempdir().unwrap();
        let webhook_file = dir.path().join("discord-webhook");
        std::fs::write(&webhook_file, "http://127.0.0.1:9/api/webhooks/1/test\n").unwrap();

        let args = ServeArgs {
            listen: "127.0.0.1:0".to_string(),
            db_path: dir.path().join("state.db"),
            poll_interval_secs: 0, // verifies .max(1) clamping does not panic
            discord_webhook_url_file: webhook_file,
            github_token_file: None,
            watch: Vec::new(),
        };

        let (poller, listener) = prepare_daemon(&args).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let api_url = format!("http://{addr}");

        let (stop_tx, stop_rx) = oneshot::channel::<()>();
        let args_for_task = args.clone();
        let server_task = tokio::spawn(async move {
            serve_daemon(poller, listener, &args_for_task, async move {
                let _ = stop_rx.await;
            })
            .await
        });

        let health_resp = reqwest::get(format!("{api_url}/api/v1/health"))
            .await
            .unwrap();
        assert!(health_resp.status().is_success());

        run(Cli {
            api_url: api_url.clone(),
            command: Commands::List {
                status: ItemStatusFilter::Active,
            },
        })
        .await
        .unwrap();

        run(Cli {
            api_url: api_url.clone(),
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
