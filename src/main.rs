//! copilot-api-proxy — Multi-protocol reverse proxy for GitHub Copilot API.

use anyhow::Result;
use clap::{Args, Parser, Subcommand};
use copilot_api_proxy::{
    auth, config,
    security::{SecurityCliOptions, SecurityPolicyConfig},
    server,
};
use std::path::PathBuf;
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt};

#[derive(Parser)]
#[command(name = "copilot-api-proxy")]
#[command(about = "Multi-protocol reverse proxy for GitHub Copilot API (OpenAI, Anthropic, Gemini v1beta)")]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,

    #[command(flatten)]
    server: ServerArgs,
}

#[derive(Args, Clone)]
struct ServerArgs {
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
}

#[derive(Subcommand)]
enum Commands {
    /// Run GitHub Copilot OAuth device-flow authentication (local file, mounted path, or stdout for K8s/Docker)
    Auth {
        /// Print the obtained GitHub Copilot token (`ghu_...`) to stdout instead of writing a file
        /// (ideal for `docker run --rm -it` and `kubectl run --rm -it` secret bootstrap).
        #[arg(long)]
        print_token: bool,
        /// Write the obtained token (`0600`) to an explicit file path (e.g. a mounted Docker volume).
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Skip immediate verification against GitHub Copilot's `/copilot_internal/v2/token` endpoint.
        #[arg(long)]
        no_verify: bool,
    },
    /// Start the HTTP reverse proxy server (default when no subcommand is given)
    Server(ServerArgs),
}

#[tokio::main]
async fn main() -> Result<()> {
    dotenvy::dotenv().ok();

    let cli = Cli::parse();

    match cli.command {
        Some(Commands::Auth {
            print_token,
            output,
            no_verify,
        }) => run_auth(print_token, output, no_verify).await,
        Some(Commands::Server(args)) => dispatch_server(args).await,
        None => dispatch_server(cli.server).await,
    }
}

async fn dispatch_server(args: ServerArgs) -> Result<()> {
    let sec_opts = SecurityCliOptions {
        host: args.host.clone(),
        api_key: args.api_key,
        max_body_mb: args.max_body_mb,
        allow_unauthenticated_network: args.allow_unauthenticated_network,
        disable_litellm_probe_intercept: args.disable_litellm_probe_intercept,
        metrics_require_auth: args.metrics_require_auth,
        metrics_port: args.metrics_port,
    };
    run_server(&args.host, args.port, &args.log_level, sec_opts).await
}

async fn run_auth(print_token: bool, output: Option<PathBuf>, no_verify: bool) -> Result<()> {
    init_tracing("copilot_api_proxy=warn");

    // Resolve destination before starting interactive flow unless printing to stdout.
    let target_path = if print_token {
        None
    } else if let Some(explicit) = output {
        config::ensure_token_dir_for(&explicit)?;
        Some(explicit)
    } else if let Some(default_path) = config::optional_token_path() {
        match config::ensure_token_dir_for(&default_path) {
            Ok(()) => Some(default_path),
            Err(err) => {
                eprintln!(
                    "Note: default token directory is not writable ({err}); token will be printed to stdout instead."
                );
                None
            }
        }
    } else {
        eprintln!(
            "Note: HOME is not set (container mode); token will be printed to stdout instead."
        );
        None
    };

    let github_token = auth::run_device_flow().await?;

    if !no_verify {
        let api_base = auth::verify_copilot_token(&github_token).await?;
        eprintln!("Verified active GitHub Copilot entitlement (upstream: {api_base}).");
    }

    if let Some(path) = target_path {
        config::write_token(&path, &github_token)?;
        eprintln!("Authentication successful! Token saved to: {}", path.display());
    } else {
        eprintln!("Authentication successful! Copy the COPILOT_GITHUB_TOKEN below:");
        println!("{github_token}");
    }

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
        .with(tracing_subscriber::fmt::layer().with_writer(std::io::stderr))
        .init();
}
