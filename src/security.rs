//! Inbound security policy, Origin/Host DNS-rebinding protection, uniform API-key
//! authentication, and surface-appropriate error shaping.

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

/// Default maximum request body size (`32 MiB`) supporting 1M-token extended-context
/// and multimodal requests.
pub const DEFAULT_MAX_BODY_MB: usize = 32;

/// Runtime security policy.
#[derive(Clone)]
pub struct SecurityPolicyConfig {
    /// Derived from `--host` (`127.0.0.0/8`, `::1`, `localhost`).
    pub is_loopback_bind: bool,
    /// Shared secret resolved from `--api-key` → `PROXY_API_KEY` → `PROXY_API_KEY_FILE` → `ANTHROPIC_API_KEY`.
    pub proxy_api_key: Option<String>,
    /// Explicit override permitting non-loopback bind without an access secret.
    pub allow_unauthenticated_network: bool,
    /// Maximum request body size in bytes (`default 32 * 1024 * 1024`).
    pub max_body_bytes: usize,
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
    pub allow_unauthenticated_network: bool,
    pub disable_litellm_probe_intercept: bool,
    pub metrics_require_auth: bool,
    pub metrics_port: Option<u16>,
}

impl SecurityPolicyConfig {
    /// Resolve CLI flags + environment variables and enforce startup non-loopback key requirements.
    pub fn from_cli_and_env(opts: &SecurityCliOptions) -> Result<Self, Error> {
        let host = opts.host.trim();
        let is_loopback_bind = is_loopback_host(host);
        let proxy_api_key = resolve_proxy_api_key(opts.api_key.as_deref())?;

        let max_body_mb = opts
            .max_body_mb
            .or_else(|| {
                std::env::var("MAX_BODY_SIZE_MB")
                    .ok()
                    .and_then(|v| v.trim().parse::<usize>().ok())
            })
            .unwrap_or(DEFAULT_MAX_BODY_MB)
            .max(1);

        let allow_unauthenticated_network =
            opts.allow_unauthenticated_network || env_bool("ALLOW_UNAUTHENTICATED_NETWORK");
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
            intercept_litellm_probes,
            metrics_require_auth,
            metrics_port,
        };
        policy.validate_startup(host)?;
        Ok(policy)
    }

    /// Enforce startup non-loopback authentication gate.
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

/// Determine whether a configured bind host or `Host` header authority is loopback.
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
            IpAddr::V6(v6) => {
                v6.is_loopback() || v6 == Ipv6Addr::new(0, 0, 0, 0, 0, 0xffff, 0x7f00, 1)
            }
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
    {
        ErrorSurface::Anthropic
    } else if path == "/v1beta"
        || path.starts_with("/v1beta/")
        || path == "/v1/v1beta"
        || path.starts_with("/v1/v1beta/")
    {
        ErrorSurface::Gemini
    } else {
        ErrorSurface::OpenAi
    }
}

pub fn shaped_security_error(status: StatusCode, path: &str, message: &str) -> Response {
    match classify_error_surface(path) {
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

fn request_matches_proxy_key(
    headers: &HeaderMap,
    path: &str,
    query: Option<&str>,
    expected: &str,
) -> bool {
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

    if classify_error_surface(path) == ErrorSurface::Gemini {
        if let Some(goog_key) = headers.get("x-goog-api-key").and_then(|v| v.to_str().ok())
            && constant_time_eq(goog_key.trim().as_bytes(), expected_bytes)
        {
            return true;
        }
        if let Some(q) = query {
            for pair in q.split('&') {
                if let Some((k, v)) = pair.split_once('=')
                    && k == "key"
                    && constant_time_eq(v.as_bytes(), expected_bytes)
                {
                    return true;
                }
            }
        }
    }

    false
}

/// Global Axum middleware enforcing Cross-Origin blocking, loopback DNS-rebinding
/// protection, probe exemptions, and uniform proxy API-key auth.
pub async fn enforce_security_middleware(
    State(state): State<AppState>,
    req: Request,
    next: Next,
) -> Response {
    let path = req.uri().path();
    let query = req.uri().query();
    let method = req.method();
    let headers = req.headers();

    // 1. Block cross-origin browser requests across all interfaces.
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

    // 2. Block non-local Host headers when bound to loopback.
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
    //    is set) Prometheus `/metrics` scraping from API-key auth.
    if *method == Method::GET || *method == Method::HEAD {
        if path == "/healthz" || path == "/readyz" {
            return next.run(req).await;
        }
        if path == "/metrics" && !state.security.metrics_require_auth {
            return next.run(req).await;
        }
    }

    // 4. Enforce uniform proxy access-key auth when configured.
    if let Some(expected) = state.security.proxy_api_key.as_deref()
        && !request_matches_proxy_key(headers, path, query, expected)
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
