//! HTTP proxy client for forwarding requests to Copilot API.

use crate::auth::{ClientIdentityProfile, TokenManager};
use crate::error::Error;
use axum::Json;
use axum::body::{Body, Bytes};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use futures::TryStreamExt;
use reqwest::Client;
use reqwest::header::{HeaderMap, HeaderValue};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::RwLock;

const HOP_BY_HOP: &[&str] = &[
    "transfer-encoding",
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailers",
    "upgrade",
];

const MODELS_CACHE_TTL: Duration = Duration::from_secs(24 * 60 * 60);
const MODELS_UNKNOWN_REFRESH_TTL: Duration = Duration::from_secs(5 * 60);

struct ModelsCache {
    fetched_at: Instant,
    reasoning_efforts_by_model: HashMap<String, Vec<String>>,
}

/// Redacted projection of `/copilot_internal/user` (`FR-016`, `data-model.md` §7).
///
/// Personal account identifiers (`login`, `organization_login_list`, `organization_list`,
/// `billable_owner`, `analytics_tracking_id`, `endpoints`, `is_staff`) are never deserialized
/// into the output or serialized to callers.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct SanitizedUsageSnapshot {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub copilot_plan: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub access_type_sku: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chat_enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token_based_billing: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quota_reset_date: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quota_reset_date_utc: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limited_user_reset_date: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quota_snapshots: Option<BTreeMap<String, SanitizedQuotaCategory>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limited_user_quotas: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub monthly_quotas: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct SanitizedQuotaCategory {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quota_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entitlement: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remaining: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quota_remaining: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub percent_remaining: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unlimited: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub overage_permitted: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub overage_count: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token_based_billing: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timestamp_utc: Option<String>,
}

pub struct ProxyClient {
    client: Client,
    token_manager: Arc<TokenManager>,
    device_id: String,
    machine_id: String,
    session_id: String,
    models_cache: RwLock<Option<ModelsCache>>,
}

impl ProxyClient {
    pub fn new(token_manager: Arc<TokenManager>) -> Result<Self, Error> {
        let client = Client::builder()
            .timeout(Duration::from_secs(300))
            .build()?;
        let device_id = crate::config::load_vscode_device_id();
        let machine_id = crate::config::load_vscode_machine_id();
        let session_id = uuid::Uuid::new_v4().to_string();
        Ok(Self {
            client,
            token_manager,
            device_id,
            machine_id,
            session_id,
            models_cache: RwLock::new(None),
        })
    }

    pub fn metrics(&self) -> &Arc<crate::metrics::MetricsRegistry> {
        &self.token_manager.metrics
    }

    pub async fn session_metrics_state(&self) -> (bool, f64) {
        self.token_manager.session_metrics_state().await
    }

    pub async fn is_session_healthy(&self) -> bool {
        self.token_manager.is_healthy().await
    }

    pub async fn ensure_session_healthy(&self) -> bool {
        self.token_manager.ensure_healthy().await
    }

    pub async fn forward(
        &self,
        path: &str,
        method: reqwest::Method,
        body: Bytes,
        content_type: Option<&str>,
        initiator: Option<&str>,
        is_vision: bool,
    ) -> Result<reqwest::Response, Error> {
        self.forward_inner(
            path,
            method,
            body,
            content_type,
            initiator,
            is_vision,
            None,
            true,
        )
        .await
    }

    pub async fn forward_with_headers(
        &self,
        path: &str,
        method: reqwest::Method,
        body: Bytes,
        content_type: Option<&str>,
        initiator: Option<&str>,
        is_vision: bool,
        extra_headers: Option<&HeaderMap>,
    ) -> Result<reqwest::Response, Error> {
        self.forward_inner(
            path,
            method,
            body,
            content_type,
            initiator,
            is_vision,
            extra_headers,
            true,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn forward_inner(
        &self,
        path: &str,
        method: reqwest::Method,
        body: Bytes,
        content_type: Option<&str>,
        initiator: Option<&str>,
        is_vision: bool,
        extra_headers: Option<&HeaderMap>,
        track_upstream: bool,
    ) -> Result<reqwest::Response, Error> {
        let token = self.token_manager.get_token().await?;
        let api_base = self.token_manager.get_api_base().await?;

        let resp = self
            .send_request(
                &api_base,
                path,
                method.clone(),
                &body,
                content_type,
                &token,
                initiator,
                is_vision,
                extra_headers,
                track_upstream,
            )
            .await?;

        // On 401, force-refresh the Copilot session token and retry once (`FR-003`).
        if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
            tracing::warn!("Received 401 from upstream, attempting token refresh and single retry");
            if self
                .token_manager
                .force_refresh_with_trigger(&token, "reactive_401")
                .await
                .is_ok()
            {
                let new_token = self.token_manager.get_token().await?;
                let new_api_base = self.token_manager.get_api_base().await?;
                return self
                    .send_request(
                        &new_api_base,
                        path,
                        method,
                        &body,
                        content_type,
                        &new_token,
                        initiator,
                        is_vision,
                        extra_headers,
                        track_upstream,
                    )
                    .await;
            }
            return Ok(resp);
        }

        // On 403, inspect body to distinguish server-revoked session tokens (empty body or
        // token/auth rejection) from genuine quota/policy/entitlement 403s (`FR-003`).
        if resp.status() == reqwest::StatusCode::FORBIDDEN {
            let status = resp.status();
            let version = resp.version();
            let resp_headers = resp.headers().clone();
            let resp_bytes = resp.bytes().await?;

            if is_session_revoked_403(&resp_bytes) {
                tracing::warn!(
                    "Received session-revoked 403 from upstream, attempting token refresh and single retry"
                );
                if self
                    .token_manager
                    .force_refresh_with_trigger(&token, "reactive_403")
                    .await
                    .is_ok()
                {
                    let new_token = self.token_manager.get_token().await?;
                    let new_api_base = self.token_manager.get_api_base().await?;
                    return self
                        .send_request(
                            &new_api_base,
                            path,
                            method,
                            &body,
                            content_type,
                            &new_token,
                            initiator,
                            is_vision,
                            extra_headers,
                            track_upstream,
                        )
                        .await;
                }
            }

            let mut rebuilt = axum::http::Response::builder()
                .status(status)
                .version(version);
            for (k, v) in resp_headers.iter() {
                rebuilt = rebuilt.header(k, v);
            }
            let http_resp = rebuilt
                .body(resp_bytes.to_vec())
                .map_err(|e| Error::InvalidRequest(e.to_string()))?;
            return Ok(reqwest::Response::from(http_resp));
        }

        Ok(resp)
    }

    pub async fn fetch_usage(&self) -> Result<reqwest::Response, Error> {
        let mut headers = HeaderMap::new();
        self.token_manager
            .identity
            .apply_common_headers(&mut headers);

        let url = format!(
            "{}/copilot_internal/user",
            self.token_manager.github_api_base.trim_end_matches('/')
        );
        let resp = self
            .client
            .get(&url)
            .header(
                "Authorization",
                format!("token {}", self.token_manager.github_token),
            )
            .header("Accept", "application/json")
            .headers(headers)
            .send()
            .await?;
        Ok(resp)
    }

    /// Fetch `/copilot_internal/user` and return a sanitized allowlist JSON response (`FR-016`).
    pub async fn fetch_sanitized_usage(&self) -> Result<Response, Error> {
        let resp = self.fetch_usage().await?;
        let status = resp.status();
        if !status.is_success() {
            return Ok((
                StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::BAD_GATEWAY),
                Json(serde_json::json!({
                    "error": {
                        "message": format!("Upstream Copilot usage lookup returned HTTP {status}"),
                        "type": "upstream_error",
                        "param": null,
                        "code": null
                    }
                })),
            )
                .into_response());
        }

        let bytes = resp.bytes().await?;
        let snapshot: SanitizedUsageSnapshot = serde_json::from_slice(&bytes)
            .map_err(|e| Error::InvalidRequest(format!("Invalid upstream usage payload: {e}")))?;
        self.token_manager.metrics.update_quota_snapshot(&snapshot);
        Ok((StatusCode::OK, Json(snapshot)).into_response())
    }

    pub async fn supported_reasoning_efforts(
        &self,
        model: &str,
    ) -> Result<Option<Vec<String>>, Error> {
        let keys = model_lookup_keys(model);
        if let Some(efforts) = self.cached_reasoning_efforts(&keys).await {
            return Ok(efforts);
        }

        let reasoning_efforts_by_model = self.fetch_model_reasoning_efforts().await?;
        let efforts = keys
            .iter()
            .find_map(|key| reasoning_efforts_by_model.get(key).cloned());
        *self.models_cache.write().await = Some(ModelsCache {
            fetched_at: Instant::now(),
            reasoning_efforts_by_model,
        });
        Ok(efforts)
    }

    async fn cached_reasoning_efforts(&self, keys: &[String]) -> Option<Option<Vec<String>>> {
        let cache = self.models_cache.read().await;
        let cache = cache.as_ref()?;
        cached_reasoning_efforts_from_cache(cache, keys)
    }

    async fn fetch_model_reasoning_efforts(&self) -> Result<HashMap<String, Vec<String>>, Error> {
        let resp = self
            .forward_inner(
                "/models",
                reqwest::Method::GET,
                Bytes::new(),
                None,
                None,
                false,
                None,
                false,
            )
            .await?;
        if !resp.status().is_success() {
            return Err(Error::InvalidRequest(format!(
                "failed to fetch Copilot models: HTTP {}",
                resp.status()
            )));
        }

        let value: serde_json::Value = resp.json().await?;
        let mut map = HashMap::new();
        let Some(models) = value.get("data").and_then(|v| v.as_array()) else {
            return Ok(map);
        };

        for model in models {
            let Some(efforts) = model
                .pointer("/capabilities/supports/reasoning_effort")
                .and_then(|v| v.as_array())
                .map(|values| {
                    values
                        .iter()
                        .filter_map(|v| v.as_str().map(|s| s.to_string()))
                        .collect::<Vec<_>>()
                })
                .filter(|values| !values.is_empty())
            else {
                continue;
            };

            for pointer in ["/id", "/version", "/capabilities/family"] {
                if let Some(key) = model.pointer(pointer).and_then(|v| v.as_str()) {
                    for key in model_lookup_keys(key) {
                        map.insert(key, efforts.clone());
                    }
                }
            }
        }

        Ok(map)
    }

    #[allow(clippy::too_many_arguments)]
    async fn send_request(
        &self,
        api_base: &str,
        path: &str,
        method: reqwest::Method,
        body: &Bytes,
        content_type: Option<&str>,
        token: &str,
        initiator: Option<&str>,
        is_vision: bool,
        extra_headers: Option<&HeaderMap>,
        track_upstream: bool,
    ) -> Result<reqwest::Response, Error> {
        if track_upstream {
            let resolved_initiator = initiator.unwrap_or("none");
            crate::server::record_upstream(resolved_initiator, path);
        }

        let mut headers = copilot_headers(
            &self.token_manager.identity,
            &self.device_id,
            &self.machine_id,
            &self.session_id,
            initiator,
            is_vision,
        );
        if let Some(extra) = extra_headers {
            for (k, v) in extra.iter() {
                headers.insert(k.clone(), v.clone());
            }
        }

        let mut req = self
            .client
            .request(method, format!("{}{}", api_base, path))
            .bearer_auth(token)
            .headers(headers);

        if let Some(ct) = content_type {
            req = req.header("Content-Type", ct);
        }

        let started = Instant::now();
        let result = req.body(body.clone()).send().await;
        if track_upstream {
            let status_code = result.as_ref().ok().map(|r| r.status().as_u16());
            self.token_manager.metrics.record_upstream_request(
                path,
                initiator,
                is_vision,
                status_code,
                started.elapsed().as_secs_f64(),
            );
        }
        Ok(result?)
    }
}

/// Determine whether a `403 Forbidden` response from Copilot indicates a revoked/invalid
/// short-lived session credential (empty body or auth/token failure) rather than a business
/// policy, entitlement, or quota denial (`FR-003`).
pub fn is_session_revoked_403(body: &[u8]) -> bool {
    if body.iter().all(|b| b.is_ascii_whitespace()) {
        return true;
    }
    let lower = String::from_utf8_lossy(body).to_ascii_lowercase();
    let business_denials = [
        "quota",
        "rate limit",
        "rate_limit",
        "overage",
        "not available",
        "not supported",
        "policy",
        "terms of service",
        "suspended",
    ];
    if business_denials.iter().any(|p| lower.contains(p)) {
        return false;
    }

    let token_signals = [
        "token",
        "unauthorized",
        "authentication",
        "bad credentials",
        "expired",
        "revoked",
        "invalid session",
    ];
    token_signals.iter().any(|p| lower.contains(p))
}

fn cached_reasoning_efforts_from_cache(
    cache: &ModelsCache,
    keys: &[String],
) -> Option<Option<Vec<String>>> {
    let elapsed = cache.fetched_at.elapsed();
    if elapsed > MODELS_CACHE_TTL {
        return None;
    }

    let cached = keys
        .iter()
        .find_map(|key| cache.reasoning_efforts_by_model.get(key).cloned());
    if cached.is_some() || elapsed <= MODELS_UNKNOWN_REFRESH_TTL {
        return Some(cached);
    }

    None
}

fn model_lookup_keys(model: &str) -> Vec<String> {
    let key = model.to_lowercase();
    let mut keys = vec![key.clone()];

    let dashed_key = key.replace('.', "-");
    if dashed_key != key {
        keys.push(dashed_key);
    }

    if let Some(dotted_key) = dot_last_numeric_dash(&key)
        && !keys.contains(&dotted_key)
    {
        keys.push(dotted_key);
    }

    keys
}

fn dot_last_numeric_dash(key: &str) -> Option<String> {
    let (prefix, last_segment) = key.rsplit_once('-')?;
    let (_, previous_segment) = prefix.rsplit_once('-')?;
    if !last_segment.chars().all(|c| c.is_ascii_digit())
        || !previous_segment.chars().all(|c| c.is_ascii_digit())
    {
        return None;
    }
    Some(format!("{prefix}.{last_segment}"))
}

fn copilot_headers(
    identity: &ClientIdentityProfile,
    device_id: &str,
    machine_id: &str,
    session_id: &str,
    initiator: Option<&str>,
    is_vision: bool,
) -> HeaderMap {
    let mut h = HeaderMap::new();
    identity.apply_common_headers(&mut h);
    h.insert(
        "openai-intent",
        HeaderValue::from_static("conversation-agent"),
    );
    if let Ok(val) = HeaderValue::from_str(device_id) {
        h.insert("editor-device-id", val);
    }

    if let Ok(val) = HeaderValue::from_str(&uuid::Uuid::new_v4().to_string()) {
        h.insert("x-request-id", val);
    }

    if let Ok(val) = HeaderValue::from_str(machine_id) {
        h.insert("vscode-machineid", val);
    }
    if let Ok(val) = HeaderValue::from_str(session_id) {
        h.insert("vscode-sessionid", val);
    }

    // X-Initiator is set only on inference calls (`Some("user" | "agent")`), omitted on
    // catalog/embeddings/token-count requests (`FR-005`).
    if let Some(init) = initiator {
        h.insert(
            "X-Initiator",
            HeaderValue::from_static(if init == "agent" { "agent" } else { "user" }),
        );
    }

    if is_vision {
        h.insert("Copilot-Vision-Request", HeaderValue::from_static("true"));
    }

    h
}

/// Forward upstream response to client
pub async fn forward_response(resp: reqwest::Response) -> Result<Response, Error> {
    let status = resp.status();
    let headers = resp.headers().clone();

    let is_stream = headers
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .map(|v| v.contains("text/event-stream"))
        .unwrap_or(false);

    let mut builder = Response::builder().status(status);

    for (key, value) in headers.iter() {
        if !HOP_BY_HOP.contains(&key.as_str()) {
            builder = builder.header(key, value);
        }
    }

    if is_stream && !headers.contains_key("cache-control") {
        builder = builder.header("Cache-Control", "no-cache");
    }

    let body = if is_stream {
        let stream = resp.bytes_stream().map_err(std::io::Error::other);
        Body::from_stream(stream)
    } else {
        Body::from(resp.bytes().await?)
    };

    builder
        .body(body)
        .map_err(|e| Error::InvalidRequest(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_lookup_keys_include_dot_and_dash_spellings() {
        assert_eq!(
            model_lookup_keys("claude-opus-4.7"),
            vec!["claude-opus-4.7".to_string(), "claude-opus-4-7".to_string(),]
        );
        assert_eq!(
            model_lookup_keys("claude-opus-4-7"),
            vec!["claude-opus-4-7".to_string(), "claude-opus-4.7".to_string(),]
        );
    }

    #[test]
    fn fresh_unknown_model_cache_miss_is_cached_briefly() {
        let cache = ModelsCache {
            fetched_at: Instant::now(),
            reasoning_efforts_by_model: HashMap::new(),
        };
        let keys = vec!["brand-new-model".to_string()];

        assert_eq!(
            cached_reasoning_efforts_from_cache(&cache, &keys),
            Some(None)
        );
    }

    #[test]
    fn older_unknown_model_cache_miss_triggers_refresh() {
        let cache = ModelsCache {
            fetched_at: Instant::now() - MODELS_UNKNOWN_REFRESH_TTL - Duration::from_secs(1),
            reasoning_efforts_by_model: HashMap::new(),
        };
        let keys = vec!["brand-new-model".to_string()];

        assert_eq!(cached_reasoning_efforts_from_cache(&cache, &keys), None);
    }

    #[test]
    fn classifies_revoked_403_vs_policy_403() {
        assert!(is_session_revoked_403(b""));
        assert!(is_session_revoked_403(b"   \n "));
        assert!(is_session_revoked_403(
            br#"{"error":{"message":"IDE token expired or revoked"}}"#
        ));
        assert!(!is_session_revoked_403(
            br#"{"error":{"message":"Access to this endpoint is forbidden. Please review our Terms of Service."}}"#
        ));
        assert!(!is_session_revoked_403(
            br#"{"error":{"message":"Model not supported by organization policy"}}"#
        ));
        assert!(!is_session_revoked_403(
            br#"{"error":{"message":"Monthly quota exceeded"}}"#
        ));
    }

    #[test]
    fn sanitized_usage_strips_personal_and_org_fields() {
        let raw = serde_json::json!({
            "login": "secret-owner",
            "is_staff": false,
            "analytics_tracking_id": "track-123",
            "organization_login_list": ["private-org-a", "private-org-b"],
            "organization_list": [{"login": "private-org-a", "name": "Private Org"}],
            "billable_owner": {"universal_key": "ea:dotcom:42", "account_type": "organization"},
            "endpoints": {"api": "https://api.business.githubcopilot.com"},
            "copilot_plan": "business",
            "access_type_sku": "copilot_for_business_seat",
            "chat_enabled": true,
            "token_based_billing": true,
            "quota_reset_date": "2027-01-01",
            "quota_snapshots": {
                "premium_interactions": {
                    "entitlement": 300.0,
                    "remaining": 240.0,
                    "percent_remaining": 80.0,
                    "unlimited": false,
                    "secret_internal_field": "drop-me"
                }
            }
        });

        let snap: SanitizedUsageSnapshot = serde_json::from_value(raw).unwrap();
        let out = serde_json::to_value(&snap).unwrap();
        assert!(out.get("login").is_none());
        assert!(out.get("organization_login_list").is_none());
        assert!(out.get("organization_list").is_none());
        assert!(out.get("billable_owner").is_none());
        assert!(out.get("analytics_tracking_id").is_none());
        assert!(out.get("endpoints").is_none());
        assert!(out["quota_snapshots"]["premium_interactions"]
            .get("secret_internal_field")
            .is_none());
        assert_eq!(out["copilot_plan"], "business");
        assert_eq!(
            out["quota_snapshots"]["premium_interactions"]["remaining"],
            240.0
        );
    }
}
