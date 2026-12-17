# copilot-api-proxy

Production-grade Rust reverse proxy for the **GitHub Copilot API** exposing **OpenAI**, **Anthropic Messages**, and **Google Gemini (`/v1beta`)** compatible endpoints — built for **LiteLLM**, coding agents, local CLI workflows, and **Kubernetes / Argo CD** deployments.

## Features

- **OpenAI raw-byte passthrough** (`/v1/chat/completions`, `/v1/responses`, `/v1/embeddings`, `/v1/models`, and root/double-`/v1` LiteLLM aliases)
- **Anthropic Messages API** (`/v1/messages`, `/v1/messages/count_tokens`):
  - Native passthrough to Copilot `/v1/messages` for Claude models (`claude`, `sonnet`, `haiku`, `opus`) with automatic `anthropic-beta` header filtering, deprecated model remapping (`claude-opus-4.6` → `claude-opus-4.7`), adaptive thinking effort clamping, and body sanitization
  - Full request/response + SSE streaming translation via Copilot `/chat/completions` and local `tiktoken` counting for non-Claude models
- **Google Gemini native API** (`/v1beta/models/{model}:generateContent`, `:streamGenerateContent`, `:countTokens`, plus `publishers/google/models/...`) translated over Copilot `/chat/completions`
- **Strict per-turn `X-Initiator` attribution**: marks genuine human turns as `user` and assistant/tool continuations (`tool_result`, `function_call_output`, `mcp_call`, `reasoning`, `functionResponse`, etc.) as `agent`
- **Resilient token lifecycle**: proactive background refresh + synchronized single-flight recovery on upstream `401` and session-revoked `403` responses
- **Zero-quota LiteLLM `v1.110.4` probe interception**: answers synthetic LiteLLM health probes locally from cached session readiness without burning Copilot quota
- **Hardened security**:
  - Mandatory API-key enforcement on non-loopback binds (`0.0.0.0`) unless `--allow-unauthenticated-network` is explicitly set
  - Browser `Origin` / `Sec-Fetch-Site: cross-site` blocking and loopback `Host` DNS-rebinding protection
  - Constant-time verification supporting `Authorization: Bearer <key>`, `x-api-key: <key>`, and (on `/v1beta/*`) `x-goog-api-key: <key>` or `?key=<key>`
  - Redacted `GET /v1/usage` endpoint stripping personal GitHub handles, org lists, and internal URLs
- **Built-in Prometheus metrics (`0.0.4`)**: zero-dependency `GET /metrics` exposition + optional isolated `--metrics-port` listener
- **Kubernetes & Argo CD ready**: rootless `USER 65532:65532` container image (`readOnlyRootFilesystem: true`) and OCI Helm chart under [`charts/copilot-api-proxy`](charts/copilot-api-proxy/README.md)

---

## Quick Start

### 1. Authenticate (local workstation)

```bash
cargo run -- auth
```

Runs the GitHub OAuth device flow and atomically writes the token to `~/.local/share/copilot-api-proxy/github_token` (`0600`). In containers/Kubernetes, mount a secret file via `COPILOT_GITHUB_TOKEN_FILE` or set `COPILOT_GITHUB_TOKEN` instead.

### 2. Start the server

```bash
# Local loopback (127.0.0.1:9876)
cargo run -- server

# Network / container bind with mandatory API key and dedicated Prometheus port
cargo run -- server --host 0.0.0.0 --port 9876 --metrics-port 9090 --api-key "$PROXY_API_KEY"
```

---

## Supported Endpoints

| Protocol / Surface | Routes | Behavior |
| --- | --- | --- |
| **OpenAI** | `/v1/*`, `/v1/v1/*`, `/chat/completions`, `/responses`, `/embeddings`, `/models` | Raw-byte passthrough to Copilot CAPI (`api.individual.githubcopilot.com` or token-provided `endpoints.api`) |
| **Anthropic Messages** | `/v1/messages`, `/v1/messages/count_tokens` (+ `/messages*`, `/v1/v1/messages*`) | Native Copilot `/v1/messages` passthrough for Claude models; OpenAI translation + `tiktoken` estimator for non-Claude models |
| **Google Gemini** | `POST /v1beta/models/{model}:generateContent`, `:streamGenerateContent`, `:countTokens` (+ `/v1beta/publishers/google/models/...`, `/v1/v1beta/...`) | Request/response & SSE translation over Copilot `/chat/completions`; local `countTokens` |
| **Quota / Usage** | `GET /v1/usage`, `GET /usage`, `GET /v1/v1/usage` | Redacted plan & quota snapshot from `/copilot_internal/user` |
| **Probes & Metrics** | `GET /healthz`, `GET /readyz`, `GET /metrics` | Liveness (`200`), Copilot session readiness (`200`/`503`), and Prometheus `0.0.4` metrics |

---

## Usage Examples

### OpenAI Chat Completions & Responses

```bash
curl -X POST http://127.0.0.1:9876/v1/chat/completions \
  -H "Content-Type: application/json" \
  -d '{"model":"gpt-5.4","messages":[{"role":"user","content":"Hello!"}]}'

curl -X POST http://127.0.0.1:9876/v1/responses \
  -H "Content-Type: application/json" \
  -d '{"model":"gpt-5.4","input":"Summarize Rust ownership in one sentence."}'
```

### Anthropic Messages

```bash
curl -X POST http://127.0.0.1:9876/v1/messages \
  -H "Content-Type: application/json" \
  -H "anthropic-version: 2023-06-01" \
  -d '{
    "model": "claude-sonnet-4.5",
    "max_tokens": 512,
    "messages": [{"role": "user", "content": "Hello!"}]
  }'
```

### Google Gemini (`/v1beta`)

```bash
curl -X POST "http://127.0.0.1:9876/v1beta/models/gemini-2.5-pro:generateContent" \
  -H "Content-Type: application/json" \
  -d '{"contents":[{"role":"user","parts":[{"text":"Hello!"}]}]}'
```

---

## Configuration

### CLI Options (`copilot-api-proxy server`)

| Flag | Env Fallback | Default | Description |
| --- | --- | --- | --- |
| `--host <HOST>` | — | `127.0.0.1` | Bind address (`0.0.0.0` requires an API key unless `--allow-unauthenticated-network` is set) |
| `-p, --port <PORT>` | — | `9876` | Main HTTP listener port |
| `--log-level <LEVEL>` | `RUST_LOG` | `info` | Log filter (`error`, `warn`, `info`, `debug`, `trace`) |
| `--api-key <KEY>` | `PROXY_API_KEY`, `PROXY_API_KEY_FILE`, `ANTHROPIC_API_KEY` | Unset | Shared access secret enforced uniformly across all functional routes |
| `--max-body-mb <MB>` | `MAX_BODY_SIZE_MB` | `32` | Maximum request body size in MiB |
| `--metrics-port <PORT>` | `METRICS_PORT` | Unset | Dedicated TCP port serving `/metrics`, `/healthz`, and `/readyz` |
| `--metrics-require-auth` | `METRICS_REQUIRE_AUTH` | `false` | Require proxy API key on `GET /metrics` on the main port |
| `--disable-litellm-probe-intercept` | `DISABLE_LITELLM_PROBE_INTERCEPT` | `false` | Forward synthetic LiteLLM health probes upstream instead of answering locally |
| `--allow-unauthenticated-network` | `ALLOW_UNAUTHENTICATED_NETWORK` | `false` | Override non-loopback startup guard when running without an API key |

### GitHub Copilot Credential Precedence

1. `COPILOT_GITHUB_TOKEN` — explicit environment variable (highest priority)
2. `COPILOT_GITHUB_TOKEN_FILE` — mounted secret file path (recommended for Kubernetes)
3. `COPILOT_TOKEN_PATH` or `~/.local/share/copilot-api-proxy/github_token` — saved `auth` device-flow token
4. `GITHUB_TOKEN` — ambient fallback (only used if 1–3 are absent)

### Optional Non-Claude Model Mapping Env Vars

When non-Claude model aliases (`haiku`, `sonnet`, `opus`) are routed through the Anthropic translation path:

- `SMALL_MODEL` (default `gpt-4o-mini`)
- `MIDDLE_MODEL` / `BIG_MODEL` (default `gpt-4o`)
- `MIN_TOKENS_LIMIT` (default `100`), `MAX_TOKENS_LIMIT` (default `4096`)

---

## Prometheus Metrics

`GET /metrics` exports low-cardinality Prometheus `0.0.4` metrics:

- `copilot_proxy_build_info{version}`
- `copilot_proxy_uptime_seconds`
- `copilot_proxy_in_flight_requests`
- `copilot_proxy_session_healthy`, `copilot_proxy_session_expiry_seconds`
- `copilot_proxy_http_requests_total{method, route, status_class, status}`
- `copilot_proxy_http_request_duration_seconds{method, route, le}`
- `copilot_proxy_upstream_requests_total{endpoint, initiator, vision, status}`
- `copilot_proxy_upstream_duration_seconds{endpoint, le}`
- `copilot_proxy_token_exchanges_total{trigger, outcome}`
- `copilot_proxy_security_rejections_total{reason}`
- `copilot_proxy_health_probes_intercepted_total{surface, trigger, outcome}`
- `copilot_proxy_quota_entitlement{category}`, `copilot_proxy_quota_remaining{category}`, `copilot_proxy_quota_percent_remaining{category}` (updated passively when `/v1/usage` is queried)

---

## Kubernetes Deployment (Helm + Argo CD)

The Helm chart in [`charts/copilot-api-proxy`](charts/copilot-api-proxy/README.md) is tested in GitLab CI (`helm lint`, `helm template`, `kubeconform -strict`) and published as an OCI artifact alongside the container image:

```bash
helm registry login gitlab-registry-agv.ndc.se
helm upgrade --install copilot-proxy \
  oci://gitlab-registry-agv.ndc.se/internal/platform-engineering-team/copilot-api-proxy/chart/copilot-api-proxy \
  --version "0.2.0" \
  --namespace copilot-proxy --create-namespace \
  --set auth.existingSecretName=copilot-proxy-api-key \
  --set github.existingSecretName=copilot-proxy-github-token
```

See [`charts/copilot-api-proxy/README.md`](charts/copilot-api-proxy/README.md) for the complete `values.yaml` reference and an Argo CD `Application` manifest.

## License

MIT
