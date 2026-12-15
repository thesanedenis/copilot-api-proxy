# Phase 1 Data Model: Upstream Copilot Compatibility & Credential Security Hardening

**Feature**: `001-fix-copilot-security-compat`  
**Date**: 2026-12-15  
**Spec**: [spec.md](./spec.md) | **Research**: [research.md](./research.md)

---

## 1. `AccountCredentialSource` (`src/config.rs`)

Represents the resolved long-lived GitHub account credential used to mint short-lived Copilot session tokens.

| Field | Type | Validation / Invariants |
|-------|------|-------------------------|
| `token` | `String` (redacted in `Debug`) | Non-empty trimmed string; never logged or returned in HTTP responses |
| `source` | `Enum { CopilotEnv, CopilotSecretFile, SavedDeviceFile, AmbientGithubEnv }` | Evaluated strictly in that priority order (`FR-011`) |

**Validation Rules**:
- File-backed sources (`CopilotSecretFile`, `SavedDeviceFile`) trim trailing newlines/whitespace and fail with `Error::Config` if empty or unreadable (when explicitly configured via `COPILOT_GITHUB_TOKEN_FILE`).
- When writing `SavedDeviceFile` during `copilot-api-proxy auth`, parent dir MUST have mode `0700` and temp file MUST be created with `0600` before atomic `rename` (`FR-012`).
- If `exchange_token` fails with HTTP `401`/`403`/`404` while `source == AmbientGithubEnv`, the error message explicitly warns that ambient `GITHUB_TOKEN` may be a non-Copilot PAT/OAuth token and advises `copilot-api-proxy auth` or `COPILOT_GITHUB_TOKEN`.

---

## 2. `ClientIdentityProfile` (`src/auth.rs`, `src/proxy.rs`)

Single source of truth for upstream VS Code Copilot Chat emulation metadata (`FR-001`, `FR-002`).

| Field | Default Value | Env Override | Sent On |
|-------|---------------|--------------|---------|
| `integration_id` | `"vscode-chat"` | — (fixed) | Token exchange, usage lookup, all CAPI requests |
| `editor_version` | `"vscode/1.115.0"` | `COPILOT_EDITOR_VERSION` | Token exchange, usage lookup, all CAPI requests |
| `plugin_version` | `"copilot-chat/0.44.0"` | `COPILOT_PLUGIN_VERSION` | Token exchange, usage lookup, all CAPI requests |
| `user_agent` | `"GitHubCopilotChat/0.44.0"` | Derived from `plugin_version` if overridden | Token exchange, usage lookup, all CAPI requests |
| `api_version` | `"2026-08-01"` | `COPILOT_API_VERSION` | Token exchange, usage lookup, all CAPI requests |
| `device_id` | Persisted or ephemeral UUID v4 | `COPILOT_DEVICE_ID` | CAPI requests (`editor-device-id`) |
| `machine_id` | Persisted or ephemeral UUID v4 | `COPILOT_MACHINE_ID` | CAPI requests (`vscode-machineid`) |
| `session_id` | Per-process UUID v4 | — | CAPI requests (`vscode-sessionid`) |

**Container Invariant (`FR-015`)**:
- `device_id` and `machine_id` resolution NEVER panics if `dirs::home_dir()` or `dirs::cache_dir()` returns `None` or if disk write fails on a read-only container root filesystem; falls back silently to an in-memory UUID v4 for the process lifetime.

---

## 3. `CopilotSessionState` (`src/auth.rs`)

Represents the cached short-lived upstream Copilot bearer token and endpoint state (`FR-003`, `FR-018`).

| Field | Type | Description |
|-------|------|-------------|
| `token` | `String` (redacted in `Debug`) | Short-lived CAPI bearer token (`tid=...`) |
| `api_base` | `String` | Plan-specific endpoint from `endpoints["api"]` (fallback `https://api.individual.githubcopilot.com`), trailing `/` stripped |
| `refresh_at` | `SystemTime` | Proactive background refresh timestamp (`now + min(refresh_in, expires_in) - 60`, min `1s`) |
| `expires_at` | `SystemTime` | Hard expiration timestamp (`expires_at` from exchange response, or `now + refresh_in`) |

**State Transitions**:
1. **Startup (`Initializing -> Healthy`)**: `TokenManager::new()` performs initial `exchange_token()`. Fails fast if initial exchange fails.
2. **Proactive Refresh (`Healthy -> Healthy`)**: Background task sleeps until `refresh_at`, fetches a new `CopilotSessionState`, and swaps under `RwLock` write guard; on transient failure, retries every `30s` while keeping existing token usable until `expires_at`.
3. **Reactive Revocation Recovery (`Healthy -> Refreshing -> Healthy`)**: On upstream `401` or session-revoked `403`, `force_refresh(stale_token)` acquires write lock, skips if `current.token != stale_token` (already refreshed by a concurrent request), otherwise exchanges once and updates state (`FR-003`).
4. **Readiness Evaluation (`/readyz` & `FR-018`)**: `is_healthy()` returns `true` iff state is `Some` and `SystemTime::now() < expires_at`. If expired, `ensure_healthy()` attempts a single refresh before reporting `false` (`503`).

---

## 4. `SecurityPolicyConfig` (`src/security.rs`, `src/main.rs`)

Runtime security policy governing network binding, inbound authentication, body limits, and external cloud forwarding (`FR-007`–`FR-010`, `FR-013`).

| Field | Type | Source / Default |
|-------|------|------------------|
| `is_loopback_bind` | `bool` | Derived from `--host` (`127.0.0.0/8`, `::1`, `localhost`) |
| `proxy_api_key` | `Option<String>` | `--api-key` → `PROXY_API_KEY` → `PROXY_API_KEY_FILE` → `ANTHROPIC_API_KEY` |
| `allow_unauthenticated_network` | `bool` | `--allow-unauthenticated-network` (default `false`) |
| `max_body_bytes` | `usize` | `--max-body-mb` / `MAX_BODY_SIZE_MB` (default `32 * 1024 * 1024`) |
| `enable_amp_cloud` | `bool` | `--enable-amp-cloud` / `ENABLE_AMP_CLOUD` (default `false`) |
| `enable_droid_cloud` | `bool` | `--enable-droid-cloud` / `ENABLE_DROID_CLOUD` (default `false`) |
| `amp_github_token` | `Option<String>` | `AMP_GITHUB_TOKEN` → `AMP_GITHUB_TOKEN_FILE` (default `None`) |
| `intercept_litellm_probes` | `bool` | `!--disable-litellm-probe-intercept` (default `true`) |

**Validation Gate**:
- `!is_loopback_bind && proxy_api_key.is_none() && !allow_unauthenticated_network` ⇒ **Startup Error** (`Error::Config`), preventing accidental unauthenticated exposure on `0.0.0.0` in LAN or Kubernetes (`FR-009`).

---

## 5. `TurnAttributionClassification` (`src/initiator.rs`, `src/gemini.rs`)

Per-request classification derived strictly from the active/final turn (`FR-005`).

| Field | Type | Values |
|-------|------|--------|
| `initiator` | `&'static str` | `"user"` or `"agent"` |
| `is_vision` | `bool` | `true` if any message/item contains image input (`image_url`, `input_image`, Anthropic `image`, Gemini `inlineData`) |

**Classification Rules (Final Turn Only)**:
- **Agent (`"agent"`)**:
  - Final message has role `"assistant"`, `"tool"`, `"function"`, or Gemini `"model"`.
  - Final Responses `input` item has role-less agent `type` (`function_call`, `function_call_output`, `custom_tool_call`, `custom_tool_call_output`, `mcp_call`, `mcp_approval_response`, `reasoning`, `computer_call`, `computer_call_output`, `local_shell_call`, `local_shell_call_output`).
  - Final `"user"` message contains `tool_result` (Anthropic/OpenAI synthetic) or `functionResponse` (Gemini).
  - First-turn request matches verified automated subagent identity (`x-factory-client` + `AGENT_TASK_PATTERNS`, or `x-amp-thread-id` + `AMP_SUBAGENT_PATTERNS`).
- **User (`"user"`)**:
  - All other requests (including a new human `user` prompt appended to a multi-turn conversation that already contains earlier `assistant` or `tool` messages).

---

## 6. `SafeStorageIdentifier` (`src/amp/local.rs`, `src/droid/local.rs`)

Validated file stem confining local persistence within `threads_dir` / `factory_home` (`FR-006`).

**Validation Rules**:
- Length `1..=128` bytes.
- Every byte satisfies `b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')`.
- Must NOT equal `"."` or `".."`, and must NOT contain `".."` path segments, `'/'`, `'\\'`, or `'\0'`.
- Resolved `base_dir.join(format!("{id}.json"))` must have `path.parent() == Some(base_dir)` and, if the file already exists on disk, `symlink_metadata(&path)?.file_type().is_symlink()` must be `false`.

---

## 7. `SanitizedUsageSnapshot` (`src/proxy.rs` / `src/server.rs`)

Redacted projection of upstream `GET /copilot_internal/user` returned by `GET /v1/usage` (`FR-016`).

| Retained Fields (Allowlist) | Stripped Sensitive Fields (Never Serialized) |
|-----------------------------|----------------------------------------------|
| `copilot_plan: Option<String>` | `login` |
| `access_type_sku: Option<String>` | `organization_login_list` |
| `chat_enabled: Option<bool>` | `organization_list` |
| `token_based_billing: Option<bool>` | `billable_owner` |
| `quota_reset_date: Option<String>` | `analytics_tracking_id` |
| `quota_reset_date_utc: Option<String>` | `endpoints` |
| `limited_user_reset_date: Option<String>` | `is_staff` / internal flags |
| `quota_snapshots: Option<SanitizedQuotaMap>` | Any unknown top-level identity fields |
| `limited_user_quotas: Option<Value>` | |
| `monthly_quotas: Option<Value>` | |

---

## 8. `HealthProbeIntercept` (`src/llm.rs` / `src/health_probe.rs`)

Represents a detected synthetic model health-check probe from LiteLLM v1.110.4 (`FR-018`).

| Field | Type | Description |
|-------|------|-------------|
| `surface` | `Enum { OpenAiChat, OpenAiResponses, AnthropicMessages }` | Target protocol format to synthesize |
| `model` | `String` | Requested model name echoed back in synthetic response |
| `trigger` | `Enum { ExplicitHeader, LiteLlmSignature }` | Detection path for observability/debug logging |

**Trigger Conditions**:
- `ExplicitHeader`: `x-litellm-health-check` or `x-copilot-health-probe` equals `"1"` / `"true"`.
- `LiteLlmSignature`: `intercept_litellm_probes == true`, `stream == false`, no `tools`/`functions`, explicit output cap `1..=16`, and single `user` turn with trimmed text in `{"Hey how's it going?", "Hey, how's it going?", "What's 1 + 1?", "test from litellm", "ping"}`.
