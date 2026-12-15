# Phase 0 Research: Upstream Copilot Compatibility & Credential Security Hardening

**Feature**: `001-fix-copilot-security-compat`  
**Date**: 2026-12-15  
**Spec**: [spec.md](./spec.md)

---

## R1: Upstream Copilot Client Identity & API Version Contract (`FR-001`, `FR-002`)

- **Decision**: Centralize a single `ClientIdentityProfile` shared across `src/auth.rs` (`/copilot_internal/v2/token`) and `src/proxy.rs` (`/copilot_internal/user` and all CAPI inference/catalog calls):
  - `copilot-integration-id: vscode-chat` (added to `/copilot_internal/v2/token` exchange as well as runtime calls)
  - `editor-version: vscode/1.115.0`
  - `editor-plugin-version: copilot-chat/0.44.0`
  - `user-agent: GitHubCopilotChat/0.44.0`
  - `x-github-api-version: 2026-08-01`
  - Support optional env overrides (`COPILOT_EDITOR_VERSION`, `COPILOT_PLUGIN_VERSION`, `COPILOT_API_VERSION`) so operators in Kubernetes/LiteLLM deployments can bump versions via ConfigMap without rebuilding the binary.
- **Rationale**:
  1. Omitting `Copilot-Integration-Id: vscode-chat` during `/copilot_internal/v2/token` causes CAPI to mint tokens scoped to `copilot-language-server`, triggering HTTP `400 The requested model is not available for integrator` on multimodal and newer frontier models.
  2. `vscode/1.114.0` paired with `copilot-chat/0.26.7` (March 2025) is internally inconsistent; aligning to `vscode/1.115.0` + `copilot-chat/0.44.0` matches the official archived `microsoft/vscode-copilot-chat` lockstep pair.
  3. `x-github-api-version: 2026-08-01` unlocks the rich Copilot `/models` catalog view (`billing.long_context` and up to 1M-token context windows) instead of legacy 200K caps.
- **Alternatives considered**:
  - Keeping hardcoded constants scattered in `auth.rs` and `proxy.rs`: rejected because drift between token exchange and runtime headers caused integrator-scope bugs and requires recompilation when upstream bumps minimum IDE versions.
  - Switching device flow `CLIENT_ID` away from `Iv1.b507a08c87ecfe98` to OpenCode's `Ov23li8tweQw6odWQebz`: rejected because Business/Enterprise model allowlists and `/v1/responses` access differ by OAuth app ID, and existing users already hold `ghu_*` tokens minted for `Iv1.b507a08c87ecfe98`.

---

## R2: Mid-Session Token Revocation (`401` + `403`) & Token Health Tracking (`FR-003`)

- **Decision**:
  1. Parse optional `expires_at: Option<i64>` alongside `refresh_in: i64` in `TokenExchangeResponse`, scheduling background refresh at `min(expires_at - now, refresh_in) - 60` seconds (clamped to `>= 1s`) and storing `expires_at` on `CopilotToken` so local readiness checks know whether the cached session token is currently valid.
  2. In `ProxyClient::forward_inner`, trigger a single synchronized `force_refresh(&token)` + retry not only on `401 Unauthorized`, but also on `403 Forbidden` when the response indicates a revoked/invalid session token (empty body or auth/token rejection message, excluding explicit quota/policy/model-entitlement JSON errors). Because `force_refresh(&stale_token)` compares `current.token != stale_token` under a write lock and `forward_inner` retries at most once per inbound request, genuine policy/entitlement `403`s never loop.
- **Rationale**: Since September 2026, GitHub Copilot invalidates short-lived `tid=...` tokens server-side mid-session (especially on Pro+ and Business/Enterprise plans with up to 24h `refresh_in`) and answers `403 Forbidden` with an empty body on `/chat/completions`, `/responses`, and `/v1/messages`. Without refreshing on `403`, a pod stays broken for hours until local `refresh_at`.
- **Alternatives considered**:
  - Retrying every `403` unconditionally multiple times: rejected to avoid unnecessary token-exchange churn on model-entitlement or quota `403`s; inspecting status + single retry per request bounds overhead to at most one exchange when a `403` occurs.

---

## R3: Strict Per-Turn `X-Initiator` Attribution Across All Protocol Surfaces (`FR-005`)

- **Decision**: Remove conversation-wide "sticky inference" (`messages.iter().any(...)` and Gemini `contents.iter().any(...)`) completely and determine `X-Initiator` strictly from the **active/final turn** of the request across all four formats:
  1. **OpenAI Chat Completions (`analyze_openai_chat_completions`)**: Inspect the last non-system message in `messages`:
     - `role == "assistant" | "tool" | "function"` → `"agent"`
     - `role == "user"` whose content parts are exclusively synthetic/tool-result parts (`tool_result`) → `"agent"`
     - First-turn verified Factory worker (`x-factory-client` + worker/subagent marker) or Amp subagent (`x-amp-thread-id` + subagent system/user marker) → `"agent"`
     - Otherwise → `"user"`.
  2. **OpenAI Responses API (`analyze_openai_responses`)**: Inspect the last item in `input` (when `input` is an array):
     - Role-less agent continuation item `type` in `["function_call", "function_call_output", "custom_tool_call", "custom_tool_call_output", "mcp_call", "mcp_approval_response", "reasoning", "computer_call", "computer_call_output", "local_shell_call", "local_shell_call_output"]` → `"agent"`
     - `role == "assistant" | "tool"` → `"agent"`
     - `role == "user"` with only `tool_result` parts, or first-turn verified Factory/Amp subagent → `"agent"`
     - String `input` or genuine final `user` message → `"user"`.
  3. **Anthropic Messages (`infer_initiator_claude`)**: Inspect the last message in `messages`:
     - `role == "assistant" | "tool"` → `"agent"`
     - `role == "user"` containing any `type == "tool_result"` block (note: tool results in Anthropic Messages always travel in `role: "user"` blocks, optionally accompanied by `<system-reminder>` text blocks merged by `merge_tool_result_blocks`) → `"agent"`
     - First-turn verified Factory/Amp subagent → `"agent"`
     - Genuine human `user` message without `tool_result` blocks → `"user"`.
  4. **Gemini Native (`convert_gemini_request`)**: Inspect the last item in `contents`:
     - `role == "model"` or `parts` containing `"functionResponse"` → `"agent"`
     - Otherwise → `"user"`.
  5. **Non-inference calls** (`GET /models`, `POST /embeddings`, `POST /v1/messages/count_tokens`): pass `initiator = None` and omit `X-Initiator` (or use `"agent"` only where required) rather than falsely marking model discovery as `"user"`.
- **Rationale**: Matches official VS Code Copilot Chat, OpenCode, and LiteLLM behavior; eliminates the patched May/August 2026 `X-Initiator` spoofing anomaly (which risks account suspension and output-token throttling) while fixing `/v1/responses` role-less tool outputs (used heavily by LiteLLM v1.110.4's Messages→Responses bridge and Codex models) so tool loops consume 0 extra premium requests.
- **Alternatives considered**:
  - Trusting an incoming client `X-Initiator` header: rejected because misconfigured clients behind LiteLLM could spoof `agent` on human turns and jeopardize the Copilot seat.
  - Keeping an opt-in `--sticky-initiator` flag: explicitly rejected during specification clarification (`Session 2026-12-15`, Q1).

---

## R4: Native Claude `/v1/messages` Capability Headers, Sanitization & Error Fidelity (`FR-004`)

- **Decision**:
  1. Extend `ProxyClient::forward` (or add `forward_with_headers`) to accept an optional `extra_headers: Option<&HeaderMap>` injected after base `copilot_headers`.
  2. On native Claude `/v1/messages` and `/v1/messages/count_tokens` passthrough:
     - Forward `anthropic-version` (defaulting to `"2023-06-01"` if omitted by caller).
     - Parse incoming `anthropic-beta` headers (supporting multiple header lines and comma-separated tokens), filter against a Copilot-compatible beta allowlist (`interleaved-thinking-2025-05-14`, `prompt-caching-2024-07-31`, `token-efficient-tools-2025-02-19`, `per-turn-control-2026-07-01`, `mid-conversation-output-config-2026-07-01`, `advanced-tool-use-2025-11-20`, `effort-2025-11-24`, `redact-thinking-2026-02-12`, `files-api-2025-04-14`, plus configurable `COPILOT_ALLOWED_ANTHROPIC_BETAS` additions), and emit a single deduplicated `anthropic-beta` header if non-empty. Drop unsupported Anthropic/LiteLLM betas (`context-1m-*`, `computer-*`, `output-128k-*`, `message-threads-*`) that cause Copilot `/v1/messages` to return HTTP 400.
     - Sanitize native `/v1/messages` request JSON body before forwarding: strip gateway-injected `stream_options` (OpenAI-only field that triggers `400 stream_options: Extra inputs are not permitted` on Copilot `/v1/messages`), strip top-level `citations` and unsupported `context_management` fields, and flatten mixed `search_result` + non-`search_result` arrays inside `tool_result.content`.
     - Preserve upstream HTTP status codes (including `529 overloaded_error`) and response headers verbatim via `forward_response` on native passthrough, and map `529` to `"overloaded_error"` in `convert_openai_response` for translated non-Claude models.
- **Rationale**: LiteLLM v1.110.4 (`PR #49409`, `PR #46063`, `PR #48466`) and Claude Code 2.1.x+ send expanded `anthropic-beta` sets, rely on `529 overloaded_error` for router fallback/retry logic, and some OpenAI-style gateways inject `stream_options: {"include_usage": true}` onto streaming calls.
- **Alternatives considered**:
  - Forwarding all `anthropic-beta` values unfiltered: rejected because Copilot rejects unrecognized Anthropic betas (such as `context-1m-2025-08-07` or `message-threads-2026-08-12`) with HTTP 400.
  - Dropping all `anthropic-beta` values: rejected because Claude Code's mid-conversation `output_config`, `interleaved-thinking`, and `prompt-caching` fail or silently disable caching without their beta headers.

---

## R5: LiteLLM v1.110.4 Multi-Protocol Surface & Base-URL Prefix Normalization (`FR-017`)

- **Decision**:
  - Support canonical `/v1/{*path}` routes AND normalize both:
    - **Duplicated `/v1/v1/{*path}`** (occurs when an operator sets `api_base: http://copilot-proxy:9876/v1` on a LiteLLM provider integration that itself prepends `/v1`, such as `/v1/messages`), and
    - **Root LLM aliases** (`/chat/completions`, `/responses`, `/embeddings`, `/models`, `/messages`, `/messages/count_tokens`, `/usage`) when `api_base: http://copilot-proxy:9876` is configured without `/v1`.
  - Keep `/v1/responses` and `/v1/embeddings` as raw-byte passthrough to Copilot `/responses` and `/embeddings`, preserving Copilot's native Responses SSE framing (`event: ...` without appending Chat's `data: [DONE]`, as required by LiteLLM v1.110.4 `PR #47980`).
- **Rationale**: Eliminates `404` misconfigurations in LiteLLM v1.110.4 `model_list` when mixing `openai/*` and `anthropic/*` deployments against the same Kubernetes `Service` URL.
- **Alternatives considered**:
  - Requiring different `api_base` URLs per model family in LiteLLM: error-prone in Helm/GitOps configurations and unnecessary when route normalization is trivial and unambiguous.

---

## R6: Local Zero-Quota Interception of LiteLLM v1.110.4 Active Health-Check Probes (`FR-018`)

- **Decision**: Implement a lightweight `health_probe` interceptor evaluated before forwarding on `/chat/completions`, `/responses`, and `/messages`:
  1. **Explicit trigger**: Request carries header `x-litellm-health-check: true` or `x-copilot-health-probe: true`.
  2. **Implicit LiteLLM v1.110.4 signature trigger** (enabled by default, disableable via `--disable-litellm-probe-intercept`):
     - `stream` is `false` or absent,
     - `tools` / `functions` are absent or empty,
     - Token cap (`max_tokens`, `max_completion_tokens`, or `max_output_tokens`) is present and `<= 16`, AND
     - Exactly 1 user message/input item whose trimmed text matches LiteLLM's built-in health prompts (`"Hey how's it going?"`, `"Hey, how's it going?"`, `"What's 1 + 1?"`, `"test from litellm"`, `"ping"`).
  3. **Health evaluation**: Check `token_manager.has_valid_token().await`:
     - If healthy: return an immediate `200 OK` minimal valid JSON payload matching the route's protocol (OpenAI `chat.completion`, OpenAI `response` object, or Anthropic `message` object) with `0` upstream inference calls.
     - If unhealthy (no valid token / expired beyond grace window): attempt a single `force_refresh`; if that fails, return `503 Service Unavailable` in the route's native error envelope so LiteLLM v1.110.4 marks the deployment unhealthy and fails over in Kubernetes.
- **Rationale**: Directly inspects `litellm/proxy/health_check.py` behavior in LiteLLM v1.110.4 (`_get_random_llm_message` + default `max_tokens=16`). Prevents `GET /health`, Admin UI "Run All Checks", and `background_health_checks: true` from draining 300 monthly Copilot premium requests or tripping GitHub's automated-polling abuse detector, while keeping real user chats untouched.
- **Alternatives considered**:
  - Matching text alone without checking `stream == false`, `no tools`, and `max_tokens <= 16`: rejected because a real user typing `"What's 1 + 1?"` in a normal chat client (where `max_tokens` is unset or `>= 512` and `stream: true`) could be falsely intercepted.

---

## R7: Uniform Auth Middleware, Loopback/DNS-Rebinding Protection & Kubernetes Probes (`FR-008`, `FR-009`)

- **Decision**: Add a dedicated `src/security.rs` tower/Axum middleware layer + startup guard:
  1. **Startup bind guard**: Parse `host` at startup (`is_loopback_host(host)` checks `127.0.0.1`, `::1`, `localhost`, or `127.0.0.0/8`). If `!is_loopback` and no proxy access secret is configured, abort startup with an actionable error unless `--allow-unauthenticated-network` is explicitly passed (which logs a `WARN` banner).
  2. **Unauthenticated Kubernetes probe routes**: `GET /healthz` (always `200 {"status":"ok"}` when server loop is alive) and `GET /readyz` (`200 {"status":"ready"}` when `TokenManager` holds an active non-expired Copilot session token, `503 {"status":"not_ready"}` otherwise). Exempt `/healthz` and `/readyz` from proxy access-key auth while still rejecting browser `Origin` headers.
  3. **Browser Cross-Origin & DNS-Rebinding Guard**:
     - Reject any request carrying an `Origin` header (or `Sec-Fetch-Site: cross-site`) with `403 Forbidden` across all interfaces (CLI tools, SDKs, and LiteLLM never send browser `Origin`).
     - When bound to loopback, validate the `Host` header (stripping `:port`) against `localhost`, `127.0.0.1`, `[::1]`, `::1` (and `127.*`), rejecting foreign `Host` headers (e.g. `attacker-rebind.com:9876`) with `403 Forbidden`. On non-loopback binds (e.g. `0.0.0.0` in Kubernetes), allow cluster `Service`/Ingress `Host` headers because access-key authentication is enforced.
  4. **Uniform Proxy Access-Key Enforcement**:
     - Resolve optional access secret from `--api-key` → `PROXY_API_KEY` → `PROXY_API_KEY_FILE` → `ANTHROPIC_API_KEY`.
     - When configured, verify every non-probe request against either `Authorization: Bearer <secret>` or `x-api-key: <secret>` (and `x-goog-api-key` for Gemini routes) using constant-time byte comparison.
     - Return protocol-appropriate `401` error envelopes: Anthropic `{ "type": "error", "error": { "type": "authentication_error", ... } }` on `/v1/messages*`, `/messages*`, `/api/provider/anthropic/*`, and `/api/llm/a/*`; Gemini `{ "error": { "code": 401, "status": "UNAUTHENTICATED", ... } }` on Gemini routes; OpenAI `{ "error": { "type": "authentication_error", ... } }` everywhere else.
     - Strip the proxy's own access secret before any upstream forwarding.
- **Rationale**: Satisfies zero-config local CLI ergonomics on `127.0.0.1`, full Kubernetes `Service` + `Secret` + `livenessProbe`/`readinessProbe` compatibility on `0.0.0.0`, and LiteLLM v1.110.4 dual `Bearer` / `x-api-key` error-envelope expectations.
- **Alternatives considered**:
  - Checking `ANTHROPIC_API_KEY` only inside `handle_anthropic_compat`: leaves `/v1/chat/completions`, `/v1/responses`, `/v1/usage`, and `/api/*` completely open—the exact flaw being remediated.

---

## R8: Sandboxed Local Storage Identifiers & Configurable Body / Decompression Limits (`FR-006`, `FR-013`)

- **Decision**:
  1. Introduce `resolve_confined_json_path(base_dir: &Path, id: &str) -> Result<PathBuf, InvalidStorageId>` used by every local Amp thread handler (`getThread`, `uploadThread`, `setThreadMeta`, `archiveThread`, `deleteThread`, `/api/threads/{id}.md`, and label helpers) and Droid local session ID handlers:
     - Reject empty IDs, IDs `> 128` bytes, `.` or `..`, any `/` or `\`, NUL, or ASCII control characters; require `[A-Za-z0-9._-]+`.
     - Verify `joined.parent() == Some(base_dir)` and reject symlinks (`symlink_metadata` check when target exists) so symlink escapes out of `threads_dir` are impossible.
  2. Add `--max-body-mb` / `MAX_BODY_SIZE_MB` (default `32` MiB, i.e., `33_554_432` bytes) applied both to `RequestBodyLimitLayer` and as a hard `Read::take(max_body_bytes + 1)` cap inside `maybe_decompress` in `src/amp/local.rs` (returning `413 Payload Too Large` when exceeded).
- **Rationale**: Closes the critical `../secrets` / `../../opencode/auth` file read/write/delete vulnerability and zip-bomb OOM vector while raising the default body ceiling from `10 MiB` to `32 MiB` so `1M`-context and multimodal requests from LiteLLM v1.110.4 do not fail with `413`.
- **Alternatives considered**:
  - `fs::canonicalize` alone: fails for non-existent files during `uploadThread`; combining strict `[A-Za-z0-9._-]+` character validation + `symlink_metadata` check works for both reads and creates without TOCTOU path traversal.

---

## R9: Amp Local GitHub Bridge Lockdown & Opt-In External Cloud Forwarding (`FR-007`, `FR-010`)

- **Decision**:
  1. **Amp Local GitHub Bridge (`src/amp/local.rs`)**:
     - Replace `crate::config::load_github_token()` in `src/amp/local.rs` with `load_amp_github_helper_token()`, reading **only** `AMP_GITHUB_TOKEN` or `AMP_GITHUB_TOKEN_FILE` (never the primary Copilot token).
     - When unset (default), `github-auth-status` returns `{"authenticated": false}` and `/api/internal/github-proxy/*` returns `403 Forbidden`.
     - When set, enforce `Method::GET | Method::HEAD` only, reject `..`, `%2e`, `\`, query-smuggled hosts, and allowlist strictly `repos/{owner}/{repo}` (and subpaths) and `search/{code|issues|repositories|commits}`, explicitly blocking `copilot_internal/*`, `user*`, `orgs/*`, `graphql`, `authorizations*`, and redirects (`redirect::Policy::none()`).
  2. **External Cloud Management Forwarding (`src/amp/mod.rs`, `src/droid/mod.rs`)**:
     - Disable forwarding to `ampcode.com` and `api.factory.ai` by default unless explicitly enabled via `--enable-amp-cloud` (`ENABLE_AMP_CLOUD=true`) or `--enable-droid-cloud` (`ENABLE_DROID_CLOUD=true`). When disabled, unmatched Amp/Droid management routes return a clean local `501 Not Implemented` / `404 Not Found` JSON error with zero external network egress (and browser `/threads*`, `/auth*`, `/docs*`, `/settings*` redirects only fire when `--enable-amp-cloud` is enabled).
     - When explicitly enabled, always strip `cookie`, `set-cookie`, `proxy-authorization`, any header matching the configured local proxy access secret, `x-goog-api-key`, and strip `authorization` / `x-api-key` unless an explicit upstream Amp key is injected (for Amp) or `x-factory-client` is present (for Droid).
- **Rationale**: Implements all user clarifications (`Q3` and `Q4`): zero reuse of the Copilot credential on `/api/internal/github-proxy/*`, zero surprise egress from Kubernetes pods to `ampcode.com` or `api.factory.ai`, and zero leakage of proxy/LLM credentials or cookies.
- **Alternatives considered**:
  - Removing `AmpManagementProxy` and `DroidManagementProxy` structs altogether: keeping them behind explicit opt-in flags preserves optional cloud management for desktop CLI users who want it without risking default or cluster deployments.

---

## R10: Credential Precedence, Atomic `0600` Storage, Container Safety & `/v1/usage` Sanitization (`FR-011`, `FR-012`, `FR-015`, `FR-016`)

- **Decision**:
  1. **GitHub Copilot Credential Precedence (`src/config.rs`)**:
     1) `COPILOT_GITHUB_TOKEN` (non-empty env var)
     2) `COPILOT_GITHUB_TOKEN_FILE` (mounted K8s Secret file path)
     3) Saved device-flow token file (`COPILOT_TOKEN_PATH` override or `~/.local/share/copilot-api-proxy/github_token` when home dir exists)
     4) Ambient `GITHUB_TOKEN` env var (last-resort fallback; logs a clear hint if `/copilot_internal/v2/token` rejects a `ghp_`/`github_pat_`/`gho_` token with `403`/`404`).
  2. **Atomic `0600` Token Persistence**: Write to a sibling temporary file opened with `OpenOptions::new().create(true).truncate(true).write(true).mode(0o600)` (Unix) inside a `0700` parent directory, `sync_all()`, and `fs::rename()` atomically onto the target token path.
  3. **Container / Read-Only Filesystem Safety**: Replace `.expect("No home directory")` and `.expect("No cache directory")` in `src/config.rs`, `src/amp/local.rs`, and `src/droid/local.rs` with `Option<PathBuf>` helpers; if `dirs::home_dir()` / `dirs::cache_dir()` is `None` or unwritable (`readOnlyRootFilesystem: true`), generate ephemeral `Uuid::new_v4()` values for `device_id` and `machine_id` without panicking or warning spam.
  4. **Sanitized `/v1/usage` (`FR-016`)**: Parse upstream `/copilot_internal/user` JSON into a strict allowlist struct (`SanitizedUsageResponse`) containing only `copilot_plan`, `access_type_sku`, `chat_enabled`, `token_based_billing`, `quota_reset_date`, `quota_reset_date_utc`, `limited_user_reset_date`, `quota_snapshots`, `limited_user_quotas`, and `monthly_quotas`—dropping `login`, `organization_login_list`, `organization_list`, `billable_owner`, `analytics_tracking_id`, and `endpoints`.
- **Rationale**: Directly prevents startup panics in non-root Kubernetes pods (`HOME` unset / read-only rootfs), eliminates ambient `GITHUB_TOKEN` collisions in developer shells, closes the `fs::write` permission race window, and strips owner PII/org memberships on `/v1/usage`.
- **Alternatives considered**:
  - Using `secrecy` crate vs internal redaction wrapper: avoiding unnecessary new dependencies keeps `Cargo.toml` minimal while ensuring `TokenManager` implements a custom `Debug` (never printing `github_token` or `copilot_token`) and sanitizing `/v1/usage` via explicit serde allowlist projection.
