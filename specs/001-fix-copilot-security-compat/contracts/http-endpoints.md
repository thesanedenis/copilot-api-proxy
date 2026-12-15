# Contract: Inbound HTTP Endpoints & Security Middleware

**Feature**: `001-fix-copilot-security-compat`  
**Date**: 2026-12-15

---

## 1. Global Request Security Pipeline (`FR-008`, `FR-009`, `FR-013`)

Every incoming HTTP request passes through the security layer before route dispatch:

1. **Cross-Origin Browser Block (`FR-008`)**:
   - Any request containing an `Origin` header or `Sec-Fetch-Site: cross-site` is immediately rejected with `403 Forbidden` on all interfaces.
2. **Loopback DNS-Rebinding Guard (`FR-008`)**:
   - When the server is bound to a loopback address (`127.0.0.0/8`, `::1`, `localhost`), the `Host` header (authority host without `:port`) MUST be `localhost`, `127.0.0.1` (or `127.*`), `::1`, or `[::1]`. Any other `Host` returns `403 Forbidden`.
   - When bound to a non-loopback address (e.g., `0.0.0.0` inside a Kubernetes `Pod`), cluster `Service`/Ingress `Host` values are permitted and protected by mandatory access-key authentication.
3. **Orchestrator Probe Bypass (`FR-009`)**:
   - `GET /healthz` and `GET /readyz` bypass proxy access-key checks so Kubernetes `kubelet` probes work without secrets.
4. **Uniform Proxy Access-Key Authentication (`FR-009`)**:
   - Active whenever a proxy access secret is configured.
   - Accepted inbound credential locations:
     - `Authorization: Bearer <secret>` (case-insensitive `Bearer` scheme)
     - `x-api-key: <secret>`
     - `x-goog-api-key: <secret>` (on Gemini compatibility paths)
   - Constant-time comparison. On mismatch or absence, returns `401 Unauthorized` formatted for the target route family:
     - **Anthropic routes** (`/v1/messages*`, `/v1/v1/messages*`, `/messages*`, `/api/provider/anthropic/*`, `/api/llm/a/*`):
       ```json
       {"type":"error","error":{"type":"authentication_error","message":"Invalid or missing API key."}}
       ```
     - **Gemini routes** (`/api/provider/google/*`, `/api/llm/g/*`):
       ```json
       {"error":{"code":401,"message":"Invalid or missing API key.","status":"UNAUTHENTICATED"}}
       ```
     - **OpenAI & general routes** (all other paths):
       ```json
       {"error":{"message":"Invalid or missing API key.","type":"authentication_error","param":null,"code":"invalid_api_key"}}
       ```
5. **Body & Decompression Ceiling (`FR-013`)**:
   - `RequestBodyLimitLayer` enforces `max_body_bytes` (default `32 MiB`).
   - Gzip-compressed local bodies enforce `Read::take(max_body_bytes + 1)` and return `413 Payload Too Large` if exceeded.

---

## 2. Health, Readiness & Usage Endpoints (`FR-009`, `FR-016`)

| Method & Path | Auth Required | Success Response | Failure Response |
|---------------|---------------|------------------|------------------|
| `GET /healthz` | No | `200 OK` `{"status":"ok"}` | — |
| `GET /readyz` | No | `200 OK` `{"status":"ready"}` when cached Copilot session token is present and unexpired (or refresh succeeds) | `503 Service Unavailable` `{"status":"not_ready","reason":"copilot_session_unavailable"}` |
| `GET /v1/usage` (alias `GET /usage`, `GET /v1/v1/usage`) | Yes (if key set) | `200 OK` with `SanitizedUsageSnapshot` JSON (`copilot_plan`, `access_type_sku`, `chat_enabled`, `token_based_billing`, reset dates, and quota counters only; `login`, `organization_*`, `billable_owner`, `analytics_tracking_id`, `endpoints` stripped) | Upstream status or `502` |

---

## 3. Multi-Protocol Inference & Discovery Routes for LiteLLM v1.110.4 (`FR-017`)

To tolerate LiteLLM v1.110.4 `api_base` set with `/v1` (`http://proxy:9876/v1`), without `/v1` (`http://proxy:9876`), or providers appending `/v1` on top of `/v1`, all three prefix forms map to the same handler:

| Canonical Route | Accepted Prefix Aliases | Behavior |
|-----------------|-------------------------|----------|
| `POST /v1/chat/completions` | `/chat/completions`, `/v1/v1/chat/completions` | Per-turn initiator + vision analysis, LiteLLM probe check, raw-byte passthrough to Copilot `/chat/completions` |
| `POST /v1/responses` | `/responses`, `/v1/v1/responses` | Per-turn initiator (including role-less tool items) + vision analysis, LiteLLM probe check, raw-byte passthrough to Copilot `/responses` preserving named SSE events without `[DONE]` |
| `POST /v1/embeddings` | `/embeddings`, `/v1/v1/embeddings` | Raw-byte passthrough to Copilot `/embeddings` |
| `GET /v1/models` | `/models`, `/v1/v1/models` | Passthrough to Copilot `/models` with `X-GitHub-Api-Version: 2026-08-01` |
| `POST /v1/messages` | `/messages`, `/v1/v1/messages` | LiteLLM probe check; native Claude passthrough (with beta filtering, `stream_options` stripping, `529` preservation) or non-Claude OpenAI translation |
| `POST /v1/messages/count_tokens` | `/messages/count_tokens`, `/v1/v1/messages/count_tokens` | Native Claude passthrough or local `tiktoken` estimation |
| `ANY /v1/{*path}` | `/v1/v1/{*path}` | Generic Copilot passthrough |

---

## 4. Synthetic LiteLLM v1.110.4 Health-Probe Contract (`FR-018`)

When a request on `/chat/completions`, `/responses`, or `/messages` matches `HealthProbeIntercept`:
- **Healthy Copilot Session (`200 OK`)**:
  - **Chat Completions**: `{"id":"chatcmpl-healthprobe","object":"chat.completion","created":0,"model":"<model>","choices":[{"index":0,"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}],"usage":{"prompt_tokens":0,"completion_tokens":0,"total_tokens":0}}`
  - **Responses**: `{"id":"resp_healthprobe","object":"response","status":"completed","model":"<model>","output":[{"type":"message","role":"assistant","status":"completed","content":[{"type":"output_text","text":"ok","annotations":[]}]}],"usage":{"input_tokens":0,"output_tokens":0,"total_tokens":0}}`
  - **Anthropic Messages**: `{"id":"msg_healthprobe","type":"message","role":"assistant","model":"<model>","content":[{"type":"text","text":"ok"}],"stop_reason":"end_turn","stop_sequence":null,"usage":{"input_tokens":0,"output_tokens":0}}`
- **Unhealthy Copilot Session (`503 Service Unavailable`)**:
  - Returns protocol-matched `503` error envelope so LiteLLM v1.110.4 marks the deployment unhealthy and triggers router failover.

---

## 5. Local Management & Cloud Fallback Contracts (`FR-006`, `FR-007`, `FR-010`)

- **Local Thread/Session Storage (`--amp-local`, `--droid-local`)**:
  - Any invalid `SafeStorageIdentifier` (containing `..`, `/`, `\`, NUL, or resolving to a symlink) returns `400 Bad Request` before any filesystem read/write/delete.
- **Amp Local GitHub Helper (`/api/internal/github-proxy/{*path}`)**:
  - Without `AMP_GITHUB_TOKEN` / `AMP_GITHUB_TOKEN_FILE`: `github-auth-status` returns `{"authenticated":false}` (or RPC `{"ok":true,"result":{"authenticated":false}}`) and `/api/internal/github-proxy/*` returns `403 Forbidden`.
  - With dedicated token: permits **only** `GET` / `HEAD` on `repos/{owner}/{repo}` (and subpaths) and `search/{code|issues|repositories|commits}`; any other path (`copilot_internal/*`, `user*`, `orgs/*`, `graphql`, etc.) or method returns `403 Forbidden`.
- **External Cloud Fallback (`ampcode.com` / `api.factory.ai`)**:
  - Disabled by default (`501 Not Implemented` JSON error with `external_cloud_disabled`, zero outbound calls).
  - Enabled only with `--enable-amp-cloud` / `--enable-droid-cloud`, stripping proxy access keys, cookies, and non-target credentials.
