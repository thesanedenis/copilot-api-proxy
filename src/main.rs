//! copilot-api-proxy — Multi-protocol reverse proxy for GitHub Copilot API.

use anyhow::Result;
use clap::{Parser, Subcommand};
use copilot_api_proxy::{
    auth, config,
    security::{SecurityCliOptions, SecurityPolicyConfig},
    server,
};
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt};

#[derive(Parser)]
#[command(name = "copilot-api-proxy")]
#[command(about = "Multi-protocol reverse proxy for GitHub Copilot API (OpenAI, Anthropic, Gemini v1beta)")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Run GitHub OAuth device-flow authentication and save token locally
    Auth,
    /// Start the HTTP reverse proxy server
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
        /// Maximum request body size in MiB (default: 32).
        #[arg(long)]
        max_body_mb: Option<usize>,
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
    },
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
            allow_unauthenticated_network,
            disable_litellm_probe_intercept,
            metrics_port,
            metrics_require_auth,
        } => {
            let sec_opts = SecurityCliOptions {
                host: host.clone(),
                api_key,
                max_body_mb,
                allow_unauthenticated_network,
                disable_litellm_probe_intercept,
                metrics_require_auth,
                metrics_port,
            };
            run_server(&host, port, &log_level, sec_opts).await
        }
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

async fn run_server(
    host: &str,
    port: u16,
    log_level: &str,
    sec_opts: SecurityCliOptions,
) -> Result<()> {
    let filter = format!("copilot_api_proxy={},tower_http={}", log_level, log_level);
    init_tracing(&filter);

    let security = SecurityPolicyConfig::from_cli_and_env(&sec_opts)?;
    let metrics_port = security.metrics_port;
    let state = server::AppState::new(security).await?;
    let app = server::create_router(state.clone());

    if let Some(mport) = metrics_port
        && mport != port
    {
        let metrics_listener = tokio::net::TcpListener::bind(format!("{}:{}", host, mport)).await?;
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

    let listener = tokio::net::TcpListener::bind(format!("{}:{}", host, port)).await?;
    tracing::info!(
        "Server listening on http://{}:{} (Prometheus metrics at /metrics)",
        host,
        port
    );

    axum::serve(listener, app).await?;
    Ok(())
}

fn init_tracing(default_filter: &str) {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(default_filter));

    tracing_subscriber::registry()
        .with(filter)
        .with(tracing_subscriber::fmt::layer())
        .init();
}
