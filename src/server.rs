//! Axum server: router, handlers, Prometheus metrics wiring, LiteLLM route normalization,
//! and application state.

use crate::amp::AmpManagementProxy;
use crate::amp::local::LocalAmpState;
use crate::auth::TokenManager;
use crate::droid::DroidManagementProxy;
use crate::droid::local::LocalDroidState;
use crate::error::Error;
use crate::health_probe::{healthz_handler, readyz_handler};
use crate::llm;
use crate::metrics::{MetricsRegistry, metrics_handler, track_http_metrics_middleware};
use crate::proxy::ProxyClient;
use crate::security::{SecurityPolicyConfig, enforce_security_middleware};
use crate::web_backend::SearchProvider;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{OriginalUri, Path, State};
use axum::http::{HeaderMap, Method, Request};
use axum::response::Response;
use axum::routing::{any, get};
use std::sync::Arc;
use tower_http::trace::MakeSpan;

#[derive(Clone)]
pub struct AppState {
    pub proxy: Arc<ProxyClient>,
    pub metrics: Arc<MetricsRegistry>,
    pub security: Arc<SecurityPolicyConfig>,
    pub amp_management: Arc<AmpManagementProxy>,
    pub amp_local: Option<Arc<LocalAmpState>>,
    pub droid_management: Arc<DroidManagementProxy>,
    pub droid_local: Option<Arc<LocalDroidState>>,
}

impl AppState {
    pub async fn new(
        amp_local: bool,
        droid_local: bool,
        search_provider: SearchProvider,
        search_model: Option<String>,
        security: SecurityPolicyConfig,
    ) -> Result<Self, Error> {
        let credential = crate::config::load_github_credential()?;
        let manager = Arc::new(TokenManager::from_credential(credential).await?);
        let proxy = Arc::new(ProxyClient::new(manager)?);
        Ok(Self::with_proxy(
            proxy,
            amp_local,
            droid_local,
            search_provider,
            search_model,
            security,
        ))
    }

    /// Build `AppState` from an existing `ProxyClient` (used by `new()` and router integration tests).
    pub fn with_proxy(
        proxy: Arc<ProxyClient>,
        amp_local: bool,
        droid_local: bool,
        search_provider: SearchProvider,
        search_model: Option<String>,
        security: SecurityPolicyConfig,
    ) -> Self {
        let metrics = Arc::clone(proxy.metrics());
        let security = Arc::new(security);
        let amp_management = Arc::new(AmpManagementProxy::new());
        let amp_local_state = if amp_local {
            Some(Arc::new(LocalAmpState::new(
                search_provider.clone(),
                Arc::clone(&proxy),
                search_model.clone(),
                Arc::clone(&security),
            )))
        } else {
            None
        };
        let droid_management = Arc::new(DroidManagementProxy::new());
        let droid_local_state = if droid_local {
            Some(Arc::new(LocalDroidState::new(
                search_provider,
                Arc::clone(&proxy),
                search_model,
            )))
        } else {
            None
        };
        Self {
            proxy,
            metrics,
            security,
            amp_management,
            amp_local: amp_local_state,
            droid_management,
            droid_local: droid_local_state,
        }
    }
}

/// Custom span factory that adds empty `initiator` and `upstream` fields to be
/// filled in later when the values are known.
#[derive(Clone)]
struct CopilotMakeSpan;

impl<B> MakeSpan<B> for CopilotMakeSpan {
    fn make_span(&mut self, request: &Request<B>) -> tracing::Span {
        tracing::info_span!(
            "request",
            method = %request.method(),
            uri = %request.uri(),
            initiator = tracing::field::Empty,
            upstream = tracing::field::Empty,
        )
    }
}

/// Record the resolved initiator and upstream path into the current request
/// span so they appear in the TraceLayer's response log line.
pub fn record_upstream(initiator: &str, path: &str) {
    let span = tracing::Span::current();
    span.record("initiator", initiator);
    span.record("upstream", path);
}

pub fn create_router(state: AppState) -> Router {
    let max_body_bytes = state.security.max_body_bytes;
    let security_state = state.clone();
    let metrics_state = state.clone();

    Router::new()
        // Orchestrator health, readiness, and Prometheus metrics endpoints
        .route("/healthz", get(healthz_handler))
        .route("/readyz", get(readyz_handler))
        .route("/metrics", get(metrics_handler))
        // Sanitized usage endpoint + LiteLLM prefix aliases (`FR-016`, `FR-017`)
        .route("/v1/usage", get(usage_handler))
        .route("/v1/v1/usage", get(usage_handler))
        .route("/usage", get(usage_handler))
        // Root LLM aliases for LiteLLM `api_base` without `/v1` (`FR-017`)
        .route(
            "/chat/completions",
            any(|state, method, uri, headers, body| {
                dispatch_v1_path(state, method, "chat/completions".to_string(), uri, headers, body)
            }),
        )
        .route(
            "/responses",
            any(|state, method, uri, headers, body| {
                dispatch_v1_path(state, method, "responses".to_string(), uri, headers, body)
            }),
        )
        .route(
            "/embeddings",
            any(|state, method, uri, headers, body| {
                dispatch_v1_path(state, method, "embeddings".to_string(), uri, headers, body)
            }),
        )
        .route(
            "/models",
            any(|state, method, uri, headers, body| {
                dispatch_v1_path(state, method, "models".to_string(), uri, headers, body)
            }),
        )
        .route(
            "/messages",
            any(|state, method, uri, headers, body| {
                dispatch_v1_path(state, method, "messages".to_string(), uri, headers, body)
            }),
        )
        .route(
            "/messages/count_tokens",
            any(|state, method, uri, headers, body| {
                dispatch_v1_path(
                    state,
                    method,
                    "messages/count_tokens".to_string(),
                    uri,
                    headers,
                    body,
                )
            }),
        )
        // Canonical `/v1/*` and duplicated `/v1/v1/*` routes (`FR-017`)
        .route("/v1/v1/{*path}", any(proxy_handler))
        .route("/v1/{*path}", any(proxy_handler))
        .merge(crate::api::routes())
        .merge(crate::amp::root_routes())
        .layer(tower_http::limit::RequestBodyLimitLayer::new(max_body_bytes))
        .layer(axum::middleware::from_fn_with_state(
            security_state,
            enforce_security_middleware,
        ))
        .layer(axum::middleware::from_fn_with_state(
            metrics_state,
            track_http_metrics_middleware,
        ))
        .layer(tower_http::trace::TraceLayer::new_for_http().make_span_with(CopilotMakeSpan))
        .with_state(state)
}

/// Dedicated lightweight router for `--metrics-port` / `METRICS_PORT` serving
/// only `/metrics`, `/healthz`, and `/readyz` for isolated Prometheus `ServiceMonitor` scraping,
/// while preserving browser `Origin` and loopback `Host` DNS-rebinding guards.
pub fn create_metrics_router(mut state: AppState) -> Router {
    let mut sec = (*state.security).clone();
    sec.metrics_require_auth = false;
    state.security = Arc::new(sec);
    let security_state = state.clone();

    Router::new()
        .route("/metrics", get(metrics_handler))
        .route("/healthz", get(healthz_handler))
        .route("/readyz", get(readyz_handler))
        .layer(axum::middleware::from_fn_with_state(
            security_state,
            enforce_security_middleware,
        ))
        .with_state(state)
}

async fn usage_handler(State(state): State<AppState>) -> Result<Response, Error> {
    state.proxy.fetch_sanitized_usage().await
}

async fn proxy_handler(
    state: State<AppState>,
    method: Method,
    Path(path): Path<String>,
    uri: OriginalUri,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, Error> {
    let normalized = path.strip_prefix("v1/").unwrap_or(&path).to_string();
    dispatch_v1_path(state, method, normalized, uri, headers, body).await
}

async fn dispatch_v1_path(
    State(state): State<AppState>,
    method: Method,
    path: String,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, Error> {
    if path == "messages" || path == "messages/count_tokens" {
        return llm::handle_anthropic_compat(&state, method, &path, uri.query(), &headers, body)
            .await;
    }

    llm::handle_openai_passthrough(&state, method, &path, uri.query(), &headers, body).await
}
