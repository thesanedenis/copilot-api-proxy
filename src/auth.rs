//! Authentication: GitHub OAuth device flow, client identity profile, token exchange,
//! and session lifecycle management.

use crate::config::{AccountCredentialSource, CredentialSourceKind};
use crate::error::Error;
use reqwest::header::{HeaderMap, HeaderValue};
use serde::Deserialize;
use std::fmt;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::RwLock;
use tokio::task::JoinHandle;

const CLIENT_ID: &str = "Iv1.b507a08c87ecfe98";
const DEFAULT_GITHUB_API_BASE: &str = "https://api.github.com";

pub const DEFAULT_COPILOT_INTEGRATION_ID: &str = "vscode-chat";
pub const DEFAULT_EDITOR_VERSION: &str = "vscode/1.115.0";
pub const DEFAULT_PLUGIN_VERSION: &str = "copilot-chat/0.44.0";
pub const DEFAULT_USER_AGENT: &str = "GitHubCopilotChat/0.44.0";
pub const DEFAULT_GITHUB_API_VERSION: &str = "2026-08-01";

// ============================================================================
// Client Identity Profile (`FR-001`, `FR-002`)
// ============================================================================

/// Coordinated upstream VS Code Copilot Chat identity headers shared across
/// token exchange, usage lookups, and CAPI runtime calls (`data-model.md` §2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientIdentityProfile {
    pub integration_id: &'static str,
    pub editor_version: String,
    pub plugin_version: String,
    pub user_agent: String,
    pub api_version: String,
}

impl Default for ClientIdentityProfile {
    fn default() -> Self {
        Self::from_env()
    }
}

impl ClientIdentityProfile {
    pub fn from_env() -> Self {
        let editor_version = std::env::var("COPILOT_EDITOR_VERSION")
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| DEFAULT_EDITOR_VERSION.to_string());

        let plugin_version = std::env::var("COPILOT_PLUGIN_VERSION")
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| DEFAULT_PLUGIN_VERSION.to_string());

        let user_agent = if let Some(ver) = plugin_version.strip_prefix("copilot-chat/") {
            format!("GitHubCopilotChat/{ver}")
        } else {
            DEFAULT_USER_AGENT.to_string()
        };

        let api_version = std::env::var("COPILOT_API_VERSION")
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| DEFAULT_GITHUB_API_VERSION.to_string());

        Self {
            integration_id: DEFAULT_COPILOT_INTEGRATION_ID,
            editor_version,
            plugin_version,
            user_agent,
            api_version,
        }
    }

    pub fn apply_common_headers(&self, headers: &mut HeaderMap) {
        headers.insert(
            "copilot-integration-id",
            HeaderValue::from_static(self.integration_id),
        );
        if let Ok(val) = HeaderValue::from_str(&self.editor_version) {
            headers.insert("editor-version", val);
        }
        if let Ok(val) = HeaderValue::from_str(&self.plugin_version) {
            headers.insert("editor-plugin-version", val);
        }
        if let Ok(val) = HeaderValue::from_str(&self.user_agent) {
            headers.insert("user-agent", val);
        }
        if let Ok(val) = HeaderValue::from_str(&self.api_version) {
            headers.insert("x-github-api-version", val);
        }
    }
}

// ============================================================================
// Device Flow
// ============================================================================

/// Run the GitHub OAuth Device Flow.
///
/// Interactive instructions are written to `stderr` so `auth --print-token`
/// keeps `stdout` clean for scripting/piping.
pub async fn run_device_flow() -> Result<String, Error> {
    let device = get_device_code().await?;

    eprintln!();
    eprintln!("Please authenticate with GitHub Copilot:");
    eprintln!("  1. Go to: {}", device.verification_uri);
    eprintln!("  2. Enter code: {}", device.user_code);
    eprintln!();

    poll_for_token(&device.device_code, device.interval).await
}

/// Verify that a GitHub OAuth token can successfully exchange for a GitHub Copilot
/// session token and return the resolved upstream Copilot API base URL.
pub async fn verify_copilot_token(github_token: &str) -> Result<String, Error> {
    let github_api_base = std::env::var("COPILOT_GITHUB_API_URL")
        .unwrap_or_else(|_| DEFAULT_GITHUB_API_BASE.to_string());
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()?;
    let credential = AccountCredentialSource {
        token: github_token.to_string(),
        source: CredentialSourceKind::CopilotEnv,
    };
    let identity = ClientIdentityProfile::from_env();
    let resp = exchange_token(&client, &github_api_base, &credential, &identity).await?;
    let api_base = resp
        .endpoints
        .get("api")
        .cloned()
        .unwrap_or_else(|| "https://api.individual.githubcopilot.com".to_string())
        .trim_end_matches('/')
        .to_string();
    Ok(api_base)
}

#[derive(Deserialize)]
struct DeviceCodeResponse {
    device_code: String,
    user_code: String,
    verification_uri: String,
    interval: u64,
}

async fn get_device_code() -> Result<DeviceCodeResponse, Error> {
    reqwest::Client::new()
        .post("https://github.com/login/device/code")
        .header("Accept", "application/json")
        .form(&[("client_id", CLIENT_ID)])
        .send()
        .await?
        .json()
        .await
        .map_err(|e| Error::Auth(format!("Failed to parse device code: {}", e)))
}

async fn poll_for_token(device_code: &str, interval: u64) -> Result<String, Error> {
    let client = reqwest::Client::new();
    let mut current_interval = interval;

    loop {
        tokio::time::sleep(Duration::from_secs(current_interval)).await;

        #[derive(Deserialize)]
        struct Resp {
            access_token: Option<String>,
            error: Option<String>,
        }

        let resp: Resp = client
            .post("https://github.com/login/oauth/access_token")
            .header("Accept", "application/json")
            .form(&[
                ("client_id", CLIENT_ID),
                ("device_code", device_code),
                ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
            ])
            .send()
            .await?
            .json()
            .await
            .map_err(|e| Error::Auth(format!("Failed to parse token: {}", e)))?;

        if let Some(token) = resp.access_token {
            return Ok(token);
        }

        match resp.error.as_deref() {
            Some("authorization_pending") => continue,
            Some("slow_down") => {
                current_interval += 5;
                continue;
            }
            Some(e) => return Err(Error::Auth(format!("Authorization failed: {}", e))),
            None => continue,
        }
    }
}

// ============================================================================
// Token Exchange
// ============================================================================

#[derive(Deserialize)]
struct TokenExchangeResponse {
    token: String,
    refresh_in: i64,
    #[serde(default)]
    expires_at: Option<i64>,
    #[serde(default)]
    endpoints: std::collections::HashMap<String, String>,
}

async fn exchange_token(
    client: &reqwest::Client,
    github_api_base: &str,
    credential: &AccountCredentialSource,
    identity: &ClientIdentityProfile,
) -> Result<TokenExchangeResponse, Error> {
    let mut headers = HeaderMap::new();
    identity.apply_common_headers(&mut headers);

    let url = format!(
        "{}/copilot_internal/v2/token",
        github_api_base.trim_end_matches('/')
    );
    let resp = client
        .get(&url)
        .header("Authorization", format!("token {}", credential.token))
        .header("Accept", "application/json")
        .headers(headers)
        .send()
        .await?;

    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        let preview = &body[..body.floor_char_boundary(200)];
        let ambient_hint = if credential.source == CredentialSourceKind::AmbientGithubEnv
            && matches!(status.as_u16(), 401 | 403 | 404)
        {
            " (Note: credential was loaded from ambient GITHUB_TOKEN, which may be a PAT or non-Copilot OAuth token rejected by /copilot_internal/v2/token. Run `copilot-api-proxy auth` or set COPILOT_GITHUB_TOKEN / COPILOT_GITHUB_TOKEN_FILE.)"
        } else {
            ""
        };
        return Err(Error::Auth(format!(
            "Token exchange failed with HTTP {status}: {preview}{ambient_hint}"
        )));
    }

    resp.json()
        .await
        .map_err(|e| Error::Auth(format!("Token exchange JSON parse failed: {}", e)))
}

// ============================================================================
// Token Manager
// ============================================================================

struct CopilotToken {
    token: String,
    api_base: String,
    refresh_at: SystemTime,
    expires_at: SystemTime,
}

impl fmt::Debug for CopilotToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CopilotToken")
            .field("token", &"[REDACTED]")
            .field("api_base", &self.api_base)
            .field("refresh_at", &self.refresh_at)
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

/// Thread-safe token manager with proactive background refresh and reactive revocation recovery.
pub struct TokenManager {
    pub(crate) github_token: String,
    pub(crate) github_api_base: String,
    pub(crate) identity: ClientIdentityProfile,
    credential: AccountCredentialSource,
    client: reqwest::Client,
    copilot_token: Arc<RwLock<Option<CopilotToken>>>,
    pub(crate) metrics: Arc<crate::metrics::MetricsRegistry>,
    refresh_handle: JoinHandle<()>,
}

impl fmt::Debug for TokenManager {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TokenManager")
            .field("github_token", &"[REDACTED]")
            .field("github_api_base", &self.github_api_base)
            .field("identity", &self.identity)
            .finish()
    }
}

impl TokenManager {
    pub async fn new(github_token: String) -> Result<Self, Error> {
        Self::from_credential(AccountCredentialSource {
            token: github_token,
            source: CredentialSourceKind::CopilotEnv,
        })
        .await
    }

    pub async fn from_credential(credential: AccountCredentialSource) -> Result<Self, Error> {
        let github_api_base = std::env::var("COPILOT_GITHUB_API_URL")
            .ok()
            .map(|u| u.trim_end_matches('/').to_string())
            .filter(|u| !u.is_empty())
            .unwrap_or_else(|| DEFAULT_GITHUB_API_BASE.to_string());
        Self::with_github_api_base(credential, github_api_base, ClientIdentityProfile::from_env())
            .await
    }

    pub async fn with_github_api_base(
        credential: AccountCredentialSource,
        github_api_base: String,
        identity: ClientIdentityProfile,
    ) -> Result<Self, Error> {
        Self::with_github_api_base_and_metrics(
            credential,
            github_api_base,
            identity,
            Arc::new(crate::metrics::MetricsRegistry::new()),
        )
        .await
    }

    pub async fn with_github_api_base_and_metrics(
        credential: AccountCredentialSource,
        github_api_base: String,
        identity: ClientIdentityProfile,
        metrics: Arc<crate::metrics::MetricsRegistry>,
    ) -> Result<Self, Error> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()?;
        let initial = match Self::fetch_token(&client, &github_api_base, &credential, &identity).await
        {
            Ok(tok) => {
                metrics.record_token_exchange("initial", true);
                tok
            }
            Err(err) => {
                metrics.record_token_exchange("initial", false);
                return Err(err);
            }
        };
        let copilot_token = Arc::new(RwLock::new(Some(initial)));
        let refresh_handle = Self::spawn_refresh(
            client.clone(),
            github_api_base.clone(),
            credential.clone(),
            identity.clone(),
            Arc::clone(&copilot_token),
            Arc::clone(&metrics),
        );

        Ok(Self {
            github_token: credential.token.clone(),
            github_api_base,
            identity,
            credential,
            client,
            copilot_token,
            metrics,
            refresh_handle,
        })
    }

    /// Construct a pre-seeded `TokenManager` without initial network exchange (for unit/router tests).
    pub fn with_static_token_for_tests(
        github_token: String,
        copilot_token_value: String,
        api_base: String,
        github_api_base: String,
        ttl: Duration,
    ) -> Self {
        let credential = AccountCredentialSource {
            token: github_token.clone(),
            source: CredentialSourceKind::CopilotEnv,
        };
        let identity = ClientIdentityProfile::from_env();
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
            .expect("test reqwest client");
        let now = SystemTime::now();
        let copilot_token = Arc::new(RwLock::new(Some(CopilotToken {
            token: copilot_token_value,
            api_base: api_base.trim_end_matches('/').to_string(),
            refresh_at: now + ttl,
            expires_at: now + ttl,
        })));
        let refresh_handle = tokio::spawn(async {
            futures::future::pending::<()>().await;
        });
        Self {
            github_token,
            github_api_base: github_api_base.trim_end_matches('/').to_string(),
            identity,
            credential,
            client,
            copilot_token,
            metrics: Arc::new(crate::metrics::MetricsRegistry::new()),
            refresh_handle,
        }
    }

    pub async fn get_token(&self) -> Result<String, Error> {
        self.copilot_token
            .read()
            .await
            .as_ref()
            .map(|t| t.token.clone())
            .ok_or_else(|| Error::Auth("No token available".into()))
    }

    pub async fn get_api_base(&self) -> Result<String, Error> {
        self.copilot_token
            .read()
            .await
            .as_ref()
            .map(|t| t.api_base.clone())
            .ok_or_else(|| Error::Auth("No token available".into()))
    }

    /// Returns `(is_healthy, remaining_expiry_seconds)` for Prometheus scrape gauges.
    pub async fn session_metrics_state(&self) -> (bool, f64) {
        let guard = self.copilot_token.read().await;
        let Some(tok) = guard.as_ref() else {
            return (false, 0.0);
        };
        match tok.expires_at.duration_since(SystemTime::now()) {
            Ok(rem) => (true, rem.as_secs_f64()),
            Err(_) => (false, 0.0),
        }
    }

    /// Returns `true` iff a cached Copilot session token exists and has not passed `expires_at` (`FR-009`, `FR-018`).
    pub async fn is_healthy(&self) -> bool {
        let guard = self.copilot_token.read().await;
        guard
            .as_ref()
            .is_some_and(|t| SystemTime::now() < t.expires_at)
    }

    /// Returns `true` if `is_healthy()` holds, or attempts a single synchronized refresh if expired (`FR-009`, `FR-018`).
    pub async fn ensure_healthy(&self) -> bool {
        if self.is_healthy().await {
            return true;
        }
        let mut guard = self.copilot_token.write().await;
        if guard
            .as_ref()
            .is_some_and(|t| SystemTime::now() < t.expires_at)
        {
            return true;
        }
        match Self::fetch_token(
            &self.client,
            &self.github_api_base,
            &self.credential,
            &self.identity,
        )
        .await
        {
            Ok(new_tok) => {
                self.metrics.record_token_exchange("readiness", true);
                *guard = Some(new_tok);
                true
            }
            Err(err) => {
                self.metrics.record_token_exchange("readiness", false);
                tracing::warn!("Session readiness refresh failed: {err}");
                false
            }
        }
    }

    /// Force an immediate token refresh (after receiving 401 or session-revoked 403 from upstream).
    pub async fn force_refresh(&self, stale_token: &str) -> Result<(), Error> {
        self.force_refresh_with_trigger(stale_token, "reactive_401")
            .await
    }

    pub async fn force_refresh_with_trigger(
        &self,
        stale_token: &str,
        trigger: &'static str,
    ) -> Result<(), Error> {
        let mut guard = self.copilot_token.write().await;

        if let Some(current) = guard.as_ref()
            && current.token != stale_token
        {
            tracing::debug!("Token already refreshed by another request, skipping");
            return Ok(());
        }

        tracing::info!("Forcing Copilot token refresh ({trigger})");
        match Self::fetch_token(
            &self.client,
            &self.github_api_base,
            &self.credential,
            &self.identity,
        )
        .await
        {
            Ok(new) => {
                self.metrics.record_token_exchange(trigger, true);
                *guard = Some(new);
                tracing::info!("Forced Copilot token refresh succeeded");
                Ok(())
            }
            Err(err) => {
                self.metrics.record_token_exchange(trigger, false);
                Err(err)
            }
        }
    }

    async fn fetch_token(
        client: &reqwest::Client,
        github_api_base: &str,
        credential: &AccountCredentialSource,
        identity: &ClientIdentityProfile,
    ) -> Result<CopilotToken, Error> {
        let resp = exchange_token(client, github_api_base, credential, identity).await?;
        let now = SystemTime::now();
        let now_epoch = now
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);

        let expires_in = resp
            .expires_at
            .map(|exp| exp.saturating_sub(now_epoch))
            .unwrap_or(resp.refresh_in);

        // Proactive refresh: `now + min(refresh_in, expires_in) - 60`, clamped to >= 1s
        let proactive_secs = resp
            .refresh_in
            .min(expires_in)
            .saturating_sub(60)
            .max(1) as u64;
        let hard_expiry_secs = expires_in.max(1) as u64;

        let api_base = match resp.endpoints.get("api") {
            Some(url) => {
                let url = url.trim_end_matches('/').to_string();
                tracing::info!("Copilot API base: {}", url);
                url
            }
            None => {
                let url = "https://api.individual.githubcopilot.com".to_string();
                tracing::warn!(
                    "Token exchange response missing 'api' endpoint, falling back to {}",
                    url
                );
                url
            }
        };

        Ok(CopilotToken {
            token: resp.token,
            api_base,
            refresh_at: now + Duration::from_secs(proactive_secs),
            expires_at: now + Duration::from_secs(hard_expiry_secs),
        })
    }

    fn spawn_refresh(
        client: reqwest::Client,
        github_api_base: String,
        credential: AccountCredentialSource,
        identity: ClientIdentityProfile,
        token: Arc<RwLock<Option<CopilotToken>>>,
        metrics: Arc<crate::metrics::MetricsRegistry>,
    ) -> JoinHandle<()> {
        tokio::spawn(async move {
            loop {
                let refresh_at = match token.read().await.as_ref() {
                    Some(t) => t.refresh_at,
                    None => break,
                };

                let now = SystemTime::now();
                if let Ok(duration) = refresh_at.duration_since(now) {
                    tokio::time::sleep(duration).await;
                }

                match Self::fetch_token(&client, &github_api_base, &credential, &identity).await {
                    Ok(new) => {
                        metrics.record_token_exchange("background", true);
                        tracing::info!("Refreshed Copilot token");
                        *token.write().await = Some(new);
                    }
                    Err(e) => {
                        metrics.record_token_exchange("background", false);
                        tracing::error!("Token refresh failed: {}", e);
                        tokio::time::sleep(Duration::from_secs(30)).await;
                    }
                }
            }
        })
    }
}

impl Drop for TokenManager {
    fn drop(&mut self) {
        self.refresh_handle.abort();
    }
}
