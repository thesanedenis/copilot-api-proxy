//! copilot-api-proxy - A reverse proxy server for GitHub Copilot API

use anyhow::Result;
use clap::{Parser, Subcommand};
use copilot_api_proxy::{
    auth, config,
    security::{SecurityCliOptions, SecurityPolicyConfig},
    server,
    web_backend::SearchProvider,
};
use service_manager::{
    RestartPolicy, ServiceInstallCtx, ServiceLabel, ServiceLevel, ServiceManager,
    ServiceUninstallCtx,
};
use std::ffi::OsString;
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt};

#[derive(Parser)]
#[command(name = "copilot-api-proxy")]
#[command(about = "A reverse proxy server for GitHub Copilot API")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Run OAuth authentication flow
    Auth,
    /// Start the proxy server
    Server {
        #[arg(long, default_value = "127.0.0.1")]
        host: String,
        #[arg(short, long, default_value = "9876")]
        port: u16,
        #[arg(long, default_value = "info")]
        log_level: String,
        /// Shared access secret enforced uniformly across all functional routes.
        /// Required when binding to non-loopback interfaces unless --allow-unauthenticated-network is passed.
        #[arg(long)]
        api_key: Option<String>,
        /// Maximum request body and decompressed gzip payload size in MiB (default: 32).
        #[arg(long)]
        max_body_mb: Option<usize>,
        /// Handle Amp management APIs locally instead of blocking or proxying to ampcode.com.
        #[arg(long)]
        amp_local: bool,
        /// Handle Droid control-plane APIs locally instead of blocking or proxying to Factory.
        #[arg(long)]
        droid_local: bool,
        /// Explicitly allow forwarding unmatched Amp management routes to ampcode.com.
        #[arg(long)]
        enable_amp_cloud: bool,
        /// Explicitly allow forwarding non-LLM Droid control-plane routes to api.factory.ai.
        #[arg(long)]
        enable_droid_cloud: bool,
        /// Explicitly allow binding to non-loopback interfaces (e.g. 0.0.0.0) without an access secret.
        #[arg(long)]
        allow_unauthenticated_network: bool,
        /// Disable implicit signature-based local interception of LiteLLM v1.110.4 health probes.
        #[arg(long)]
        disable_litellm_probe_intercept: bool,
        /// Optional dedicated TCP port exposing `/metrics`, `/healthz`, and `/readyz` for Prometheus scraping.
        #[arg(long)]
        metrics_port: Option<u16>,
        /// Require proxy access-key authentication on `GET /metrics` on the main server port.
        #[arg(long)]
        metrics_require_auth: bool,
        /// Search backend for web search and page extraction in --amp-local / --droid-local mode.
        #[arg(long, default_value = "jina", value_parser = clap::value_parser!(SearchProvider))]
        search_provider: SearchProvider,
        /// Model to use for --search-provider=model.
        #[arg(long, default_value = "gpt-5-mini")]
        search_model: String,
    },
    /// Manage the system service
    Service {
        #[command(subcommand)]
        action: ServiceAction,
    },
}

#[derive(Subcommand)]
enum ServiceAction {
    /// Install the service daemon
    Install {
        #[arg(short, long, default_value = "9876")]
        port: u16,
    },
    /// Uninstall the service daemon
    Uninstall,
}

#[tokio::main]
async fn main() -> Result<()> {
    dotenvy::dotenv().ok();

    let cli = Cli::parse();

    match cli.command {
        Commands::Auth => run_auth().await,
        Commands::Server {
            host,
            port,
            log_level,
            api_key,
            max_body_mb,
            amp_local,
            droid_local,
            enable_amp_cloud,
            enable_droid_cloud,
            allow_unauthenticated_network,
            disable_litellm_probe_intercept,
            metrics_port,
            metrics_require_auth,
            search_provider,
            search_model,
        } => {
            let sec_opts = SecurityCliOptions {
                host: host.clone(),
                api_key,
                max_body_mb,
                enable_amp_cloud,
                enable_droid_cloud,
                allow_unauthenticated_network,
                disable_litellm_probe_intercept,
                metrics_require_auth,
                metrics_port,
            };
            run_server(
                &host,
                port,
                &log_level,
                amp_local,
                droid_local,
                search_provider,
                search_model,
                sec_opts,
            )
            .await
        }
        Commands::Service { action } => match action {
            ServiceAction::Install { port } => install_service(port),
            ServiceAction::Uninstall => uninstall_service(),
        },
    }
}

async fn run_auth() -> Result<()> {
    init_tracing("copilot_api_proxy=debug");

    let token_path = config::token_path()?;
    config::ensure_token_dir_for(&token_path)?;

    let github_token = auth::run_device_flow().await?;
    config::write_token(&token_path, &github_token)?;

    println!("\nAuthentication successful!");
    println!("Token saved to: {}\n", token_path.display());

    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn run_server(
    host: &str,
    port: u16,
    log_level: &str,
    amp_local: bool,
    droid_local: bool,
    search_provider: SearchProvider,
    search_model: String,
    sec_opts: SecurityCliOptions,
) -> Result<()> {
    let filter = format!("copilot_api_proxy={},tower_http={}", log_level, log_level);
    init_tracing(&filter);

    let security = SecurityPolicyConfig::from_cli_and_env(&sec_opts)?;

    let model_opt = if matches!(search_provider, SearchProvider::Model) {
        Some(search_model)
    } else {
        None
    };
    let metrics_port = security.metrics_port;
    let state =
        server::AppState::new(amp_local, droid_local, search_provider, model_opt, security).await?;
    let app = server::create_router(state.clone());

    if amp_local {
        tracing::info!("Amp local mode enabled — management APIs served from local thread data");
    }
    if droid_local {
        tracing::info!("Droid local mode enabled — Factory control-plane APIs served locally");
    }

    if let Some(mport) = metrics_port {
        if mport != port {
            let metrics_listener =
                tokio::net::TcpListener::bind(format!("{}:{}", host, mport)).await?;
            tracing::info!(
                "Dedicated Prometheus metrics listener on http://{}:{}/metrics",
                host,
                mport
            );
            let metrics_app = server::create_metrics_router(state);
            tokio::spawn(async move {
                if let Err(err) = axum::serve(metrics_listener, metrics_app).await {
                    tracing::error!("Metrics listener stopped with error: {err}");
                }
            });
        }
    }

    let listener = tokio::net::TcpListener::bind(format!("{}:{}", host, port)).await?;
    tracing::info!(
        "Server listening on http://{}:{} (Prometheus metrics at /metrics)",
        host,
        port
    );

    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            tokio::signal::ctrl_c().await.ok();
        })
        .await?;

    Ok(())
}

fn init_tracing(default_filter: &str) {
    tracing_subscriber::registry()
        .with(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| default_filter.into()),
        )
        .with(tracing_subscriber::fmt::layer())
        .init();
}

const SERVICE_LABEL: &str = "me.messense.copilot-api-proxy";

fn install_service(port: u16) -> Result<()> {
    let label: ServiceLabel = SERVICE_LABEL.parse()?;
    let mut manager = <dyn ServiceManager>::native()?;

    let program = std::env::current_exe()?;
    let args = vec![
        OsString::from("server"),
        OsString::from("--port"),
        OsString::from(port.to_string()),
    ];

    manager.set_level(ServiceLevel::User)?;
    manager.install(ServiceInstallCtx {
        label: label.clone(),
        program,
        args,
        contents: None,
        username: None,
        working_directory: None,
        environment: None,
        autostart: true,
        restart_policy: RestartPolicy::OnFailure {
            delay_secs: Some(10),
        },
    })?;

    println!("Service installed successfully as '{}'", SERVICE_LABEL);
    println!("The service will start automatically on system boot.");
    println!("\nTo start the service now, run:");
    #[cfg(target_os = "macos")]
    println!(
        "  launchctl load ~/Library/LaunchAgents/{}.plist",
        SERVICE_LABEL
    );
    #[cfg(target_os = "linux")]
    println!("  systemctl --user start {}", SERVICE_LABEL);

    Ok(())
}

fn uninstall_service() -> Result<()> {
    let label: ServiceLabel = SERVICE_LABEL.parse()?;
    let mut manager = <dyn ServiceManager>::native()?;
    manager.set_level(ServiceLevel::User)?;

    manager.uninstall(ServiceUninstallCtx { label })?;

    println!("Service '{}' uninstalled successfully.", SERVICE_LABEL);

    Ok(())
}
