//! Inbound security policy, Origin/Host DNS-rebinding protection, uniform API-key
//! authentication, and outbound management header sanitization.

use crate::config::read_secret_file;
use crate::error::Error;
use crate::server::AppState;
use axum::Json;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::Path;

/// Default maximum request & decompressed body size (`32 MiB`) supporting 1M-token
/// extended-context and multimodal requests (`FR-013`).
pub const DEFAULT_MAX_BODY_MB: usize = 32;

/// Runtime security policy (`FR-007`–`FR-010`, `FR-013`, `FR-018`).
#[derive(Clone)]
pub struct SecurityPolicyConfig {
    /// Derived from `--host` (`127.0.0.0/8`, `::1`, `localhost`).
    pub is_loopback_bind: bool,
    /// Shared secret resolved from `--api-key` → `PROXY_API_KEY` → `PROXY_API_KEY_FILE` → `ANTHROPIC_API_KEY`.
    pub proxy_api_key: Option<String>,
    /// Explicit override permitting non-loopback bind without an access secret.
    pub allow_unauthenticated_network: bool,
    /// Maximum request body and decompressed gzip payload size in bytes (`default 32 * 1024 * 1024`).
    pub max_body_bytes: usize,
    /// Explicit opt-in to forward unmatched Amp management calls to `ampcode.com`.
    pub enable_amp_cloud: bool,
    /// Explicit opt-in to forward non-LLM Droid control-plane calls to `api.factory.ai`.
    pub enable_droid_cloud: bool,
    /// Dedicated read-only GitHub token for `--amp-local` helper bridge (`AMP_GITHUB_TOKEN` → `AMP_GITHUB_TOKEN_FILE`).
    pub amp_github_token: Option<String>,
    /// Intercept LiteLLM v1.110.4 synthetic model health-check probes locally (`default true`).
    pub intercept_litellm_probes: bool,
    /// Require proxy access-key authentication on `GET /metrics` (`default false` for Prometheus scraping).
    pub metrics_require_auth: bool,
    /// Optional dedicated TCP port for Prometheus `/metrics` + `/healthz` + `/readyz` listener.
    pub metrics_port: Option<u16>,
}

impl fmt::Debug for SecurityPolicyConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SecurityPolicyConfig")
            .field("is_loopback_bind", &self.is_loopback_bind)
            .field(
                "proxy_api_key",
                &self.proxy_api_key.as_ref().map(|_| "[REDACTED]"),
            )
            .field(
                "allow_unauthenticated_network",
                &self.allow_unauthenticated_network,
            )
            .field("max_body_bytes", &self.max_body_bytes)
            .field("enable_amp_cloud", &self.enable_amp_cloud)
            .field("enable_droid_cloud", &self.enable_droid_cloud)
            .field(
                "amp_github_token",
                &self.amp_github_token.as_ref().map(|_| "[REDACTED]"),
            )
            .field("intercept_litellm_probes", &self.intercept_litellm_probes)
            .field("metrics_require_auth", &self.metrics_require_auth)
            .field("metrics_port", &self.metrics_port)
            .finish()
    }
}

impl Default for SecurityPolicyConfig {
    fn default() -> Self {
        Self {
            is_loopback_bind: true,
            proxy_api_key: None,
            allow_unauthenticated_network: false,
            max_body_bytes: DEFAULT_MAX_BODY_MB * 1024 * 1024,
            enable_amp_cloud: false,
            enable_droid_cloud: false,
            amp_github_token: None,
            intercept_litellm_probes: true,
            metrics_require_auth: false,
            metrics_port: None,
        }
    }
}

/// Input options from CLI flags before environment fallback resolution.
#[derive(Debug, Clone, Default)]
pub struct SecurityCliOptions {
    pub host: String,
    pub api_key: Option<String>,
    pub max_body_mb: Option<usize>,
    pub enable_amp_cloud: bool,
    pub enable_droid_cloud: bool,
    pub allow_unauthenticated_network: bool,
    pub disable_litellm_probe_intercept: bool,
    pub metrics_require_auth: bool,
    pub metrics_port: Option<u16>,
}

impl SecurityPolicyConfig {
    /// Build `SecurityPolicyConfig` from CLI options and environment variables (`contracts/cli-and-env.md`).
    pub fn from_cli_and_env(opts: &SecurityCliOptions) -> Result<Self, Error> {
        let host = if opts.host.trim().is_empty() {
            "127.0.0.1"
        } else {
            opts.host.trim()
        };
        let is_loopback_bind = is_loopback_host(host);
        let proxy_api_key = resolve_proxy_api_key(opts.api_key.as_deref())?;
        let allow_unauthenticated_network =
            opts.allow_unauthenticated_network || env_bool("ALLOW_UNAUTHENTICATED_NETWORK");
        let max_body_mb = opts
            .max_body_mb
            .or_else(|| {
                std::env::var("MAX_BODY_SIZE_MB")
                    .ok()
                    .and_then(|v| v.trim().parse::<usize>().ok())
            })
            .unwrap_or(DEFAULT_MAX_BODY_MB)
            .max(1);
        let enable_amp_cloud = opts.enable_amp_cloud || env_bool("ENABLE_AMP_CLOUD");
        let enable_droid_cloud = opts.enable_droid_cloud || env_bool("ENABLE_DROID_CLOUD");
        let amp_github_token = resolve_amp_github_token()?;
        let intercept_litellm_probes =
            !(opts.disable_litellm_probe_intercept || env_bool("DISABLE_LITELLM_PROBE_INTERCEPT"));
        let metrics_require_auth = opts.metrics_require_auth || env_bool("METRICS_REQUIRE_AUTH");
        let metrics_port = opts.metrics_port.or_else(|| {
            std::env::var("METRICS_PORT")
                .ok()
                .and_then(|v| v.trim().parse::<u16>().ok())
                .filter(|&p| p > 0)
        });

        let policy = Self {
            is_loopback_bind,
            proxy_api_key,
            allow_unauthenticated_network,
            max_body_bytes: max_body_mb.saturating_mul(1024 * 1024),
            enable_amp_cloud,
            enable_droid_cloud,
            amp_github_token,
            intercept_litellm_probes,
            metrics_require_auth,
            metrics_port,
        };
        policy.validate_startup(host)?;
        Ok(policy)
    }

    /// Enforce startup non-loopback authentication gate (`FR-009`).
    pub fn validate_startup(&self, host: &str) -> Result<(), Error> {
        if !self.is_loopback_bind && self.proxy_api_key.is_none() {
            if !self.allow_unauthenticated_network {
                return Err(Error::Config(format!(
                    "Refusing to bind to non-loopback address '{host}' without a proxy access secret. \
                     Configure `--api-key` / `PROXY_API_KEY` / `PROXY_API_KEY_FILE` (recommended for Kubernetes/containers) \
                     or pass `--allow-unauthenticated-network` to override explicitly."
                )));
            }
            tracing::warn!(
                host = %host,
                "SECURITY WARNING: Binding to non-loopback interface without proxy authentication (--allow-unauthenticated-network enabled)"
            );
        }
        Ok(())
    }
}

fn env_bool(name: &str) -> bool {
    std::env::var(name)
        .ok()
        .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"))
        .unwrap_or(false)
}

fn trimmed_env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn resolve_proxy_api_key(cli_key: Option<&str>) -> Result<Option<String>, Error> {
    if let Some(key) = cli_key.map(str::trim).filter(|k| !k.is_empty()) {
        return Ok(Some(key.to_string()));
    }
    if let Some(key) = trimmed_env("PROXY_API_KEY") {
        return Ok(Some(key));
    }
    if let Some(path) = trimmed_env("PROXY_API_KEY_FILE") {
        return Ok(Some(read_secret_file(Path::new(&path), "PROXY_API_KEY_FILE")?));
    }
    if let Some(key) = trimmed_env("ANTHROPIC_API_KEY") {
        return Ok(Some(key));
    }
    Ok(None)
}

fn resolve_amp_github_token() -> Result<Option<String>, Error> {
    if let Some(tok) = trimmed_env("AMP_GITHUB_TOKEN") {
        return Ok(Some(tok));
    }
    if let Some(path) = trimmed_env("AMP_GITHUB_TOKEN_FILE") {
        return Ok(Some(read_secret_file(Path::new(&path), "AMP_GITHUB_TOKEN_FILE")?));
    }
    Ok(None)
}

/// Determine whether a configured bind host or `Host` header authority is loopback (`FR-008`, `FR-009`).
pub fn is_loopback_host(host: &str) -> bool {
    let stripped = strip_host_port(host.trim());
    if stripped.eq_ignore_ascii_case("localhost") {
        return true;
    }
    let unbracketed = stripped
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(stripped);
    if let Ok(ip) = unbracketed.parse::<IpAddr>() {
        return match ip {
            IpAddr::V4(v4) => v4.is_loopback(),
            IpAddr::V6(v6) => v6.is_loopback() || v6 == Ipv6Addr::new(0, 0, 0, 0, 0, 0xffff, 0x7f00, 1),
        };
    }
    if let Ok(v4) = unbracketed.parse::<Ipv4Addr>() {
        return v4.is_loopback();
    }
    false
}

fn strip_host_port(authority: &str) -> &str {
    if let Some(rest) = authority.strip_prefix('[') {
        if let Some(end) = rest.find(']') {
            return &authority[..=end + 1];
        }
        return authority;
    }
    // Unbracketed IPv6 literal has multiple colons (e.g. `::1`); host:port has at most one.
    if authority.matches(':').count() == 1
        && let Some((host_part, _port)) = authority.rsplit_once(':')
    {
        return host_part;
    }
    authority
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorSurface {
    Anthropic,
    Gemini,
    OpenAi,
}

pub fn classify_error_surface(path: &str) -> ErrorSurface {
    if path == "/messages"
        || path.starts_with("/messages/")
        || path == "/v1/messages"
        || path.starts_with("/v1/messages/")
        || path == "/v1/v1/messages"
        || path.starts_with("/v1/v1/messages/")
        || path.starts_with("/api/provider/anthropic/")
        || path.starts_with("/api/llm/a/")
    {
        ErrorSurface::Anthropic
    } else if path.starts_with("/api/provider/google/") || path.starts_with("/api/llm/g/") {
        ErrorSurface::Gemini
    } else {
        ErrorSurface::OpenAi
    }
}

pub fn shaped_security_error(status: StatusCode, path: &str, message: &str) -> Response {
    let surface = classify_error_surface(path);
    match surface {
        ErrorSurface::Anthropic => {
            let err_type = if status == StatusCode::UNAUTHORIZED {
                "authentication_error"
            } else {
                "permission_error"
            };
            (
                status,
                Json(serde_json::json!({
                    "type": "error",
                    "error": {
                        "type": err_type,
                        "message": message,
                    }
                })),
            )
                .into_response()
        }
        ErrorSurface::Gemini => {
            let grpc_status = if status == StatusCode::UNAUTHORIZED {
                "UNAUTHENTICATED"
            } else {
                "PERMISSION_DENIED"
            };
            (
                status,
                Json(serde_json::json!({
                    "error": {
                        "code": status.as_u16(),
                        "message": message,
                        "status": grpc_status,
                    }
                })),
            )
                .into_response()
        }
        ErrorSurface::OpenAi => {
            let (err_type, code) = if status == StatusCode::UNAUTHORIZED {
                ("authentication_error", "invalid_api_key")
            } else {
                ("permission_error", "forbidden")
            };
            (
                status,
                Json(serde_json::json!({
                    "error": {
                        "message": message,
                        "type": err_type,
                        "param": null,
                        "code": code,
                    }
                })),
            )
                .into_response()
        }
    }
}

/// Constant-time byte comparison to prevent timing side channels on access keys.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn request_matches_proxy_key(headers: &HeaderMap, path: &str, expected: &str) -> bool {
    let expected_bytes = expected.as_bytes();

    if let Some(auth_val) = headers.get("authorization").and_then(|v| v.to_str().ok()) {
        let trimmed = auth_val.trim();
        if trimmed.len() >= 7
            && trimmed[..7].eq_ignore_ascii_case("bearer ")
            && constant_time_eq(trimmed[7..].trim().as_bytes(), expected_bytes)
        {
            return true;
        }
    }

    if let Some(api_key) = headers.get("x-api-key").and_then(|v| v.to_str().ok())
        && constant_time_eq(api_key.trim().as_bytes(), expected_bytes)
    {
        return true;
    }

    if classify_error_surface(path) == ErrorSurface::Gemini
        && let Some(goog_key) = headers.get("x-goog-api-key").and_then(|v| v.to_str().ok())
        && constant_time_eq(goog_key.trim().as_bytes(), expected_bytes)
    {
        return true;
    }

    false
}

/// Global Axum middleware enforcing Cross-Origin blocking, loopback DNS-rebinding
/// protection, probe exemptions, and uniform proxy API-key auth (`FR-008`, `FR-009`).
pub async fn enforce_security_middleware(
    State(state): State<AppState>,
    req: Request,
    next: Next,
) -> Response {
    let path = req.uri().path();
    let method = req.method();
    let headers = req.headers();

    // 1. Block cross-origin browser requests across all interfaces (`FR-008`).
    let has_origin = headers.contains_key("origin");
    let is_cross_site = headers
        .get("sec-fetch-site")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.eq_ignore_ascii_case("cross-site"));
    if has_origin || is_cross_site {
        state.metrics.record_security_rejection("cross_origin");
        return shaped_security_error(
            StatusCode::FORBIDDEN,
            path,
            "Cross-origin browser requests are not permitted.",
        );
    }

    // 2. Block non-local Host headers when bound to loopback (`FR-008`).
    if state.security.is_loopback_bind {
        if let Some(host_val) = headers.get("host").and_then(|v| v.to_str().ok()) {
            if !is_loopback_host(host_val) {
                state.metrics.record_security_rejection("untrusted_host");
                return shaped_security_error(
                    StatusCode::FORBIDDEN,
                    path,
                    "Untrusted Host header rejected on loopback interface.",
                );
            }
        } else if let Some(uri_host) = req.uri().host()
            && !is_loopback_host(uri_host)
        {
            state.metrics.record_security_rejection("untrusted_host");
            return shaped_security_error(
                StatusCode::FORBIDDEN,
                path,
                "Untrusted target host rejected on loopback interface.",
            );
        }
    }

    // 3. Exempt orchestrator liveness/readiness probes and (unless `--metrics-require-auth`
    //    is set) Prometheus `/metrics` scraping from API-key auth (`FR-009`).
    if *method == Method::GET || *method == Method::HEAD {
        if path == "/healthz" || path == "/readyz" {
            return next.run(req).await;
        }
        if path == "/metrics" && !state.security.metrics_require_auth {
            return next.run(req).await;
        }
    }

    // 4. Enforce uniform proxy access-key auth when configured (`FR-009`).
    if let Some(expected) = state.security.proxy_api_key.as_deref()
        && !request_matches_proxy_key(headers, path, expected)
    {
        state
            .metrics
            .record_security_rejection("unauthorized_api_key");
        return shaped_security_error(
            StatusCode::UNAUTHORIZED,
            path,
            "Invalid or missing API key.",
        );
    }

    next.run(req).await
}

/// Check if an outgoing header value carries the proxy's own access secret so it
/// is never leaked to external third-party cloud upstreams (`FR-010`).
pub fn header_carries_proxy_secret(value: &axum::http::HeaderValue, proxy_key: Option<&str>) -> bool {
    let Some(secret) = proxy_key else {
        return false;
    };
    let Ok(val_str) = value.to_str() else {
        return false;
    };
    let trimmed = val_str.trim();
    if constant_time_eq(trimmed.as_bytes(), secret.as_bytes()) {
        return true;
    }
    if trimmed.len() >= 7
        && trimmed[..7].eq_ignore_ascii_case("bearer ")
        && constant_time_eq(trimmed[7..].trim().as_bytes(), secret.as_bytes())
    {
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_host_detection_handles_ports_and_ipv6() {
        assert!(is_loopback_host("127.0.0.1"));
        assert!(is_loopback_host("127.0.0.1:9876"));
        assert!(is_loopback_host("127.0.1.1:8080"));
        assert!(is_loopback_host("localhost"));
        assert!(is_loopback_host("localhost:9876"));
        assert!(is_loopback_host("[::1]:9876"));
        assert!(is_loopback_host("::1"));
        assert!(!is_loopback_host("0.0.0.0"));
        assert!(!is_loopback_host("evil-rebind.example.com:9876"));
        assert!(!is_loopback_host("copilot-proxy.default.svc.cluster.local:9876"));
    }

    #[test]
    fn non_loopback_without_key_blocks_startup_unless_overridden() {
        let mut policy = SecurityPolicyConfig {
            is_loopback_bind: false,
            proxy_api_key: None,
            allow_unauthenticated_network: false,
            ..Default::default()
        };
        assert!(policy.validate_startup("0.0.0.0").is_err());

        policy.allow_unauthenticated_network = true;
        assert!(policy.validate_startup("0.0.0.0").is_ok());
    }
}
