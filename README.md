# copilot-api-proxy

A reverse proxy for GitHub Copilot that exposes OpenAI-compatible `/v1/*` routes, an Anthropic-compatible `/v1/messages` surface with native Claude model passthrough, Amp provider and management routes, and Droid LLM routes that can be backed by Copilot while forwarding Factory control-plane traffic upstream by default. OpenAI requests are forwarded mostly unchanged; native Claude models on Anthropic routes are forwarded directly while non-Claude Anthropic and Gemini compatibility routes translate to Copilot's OpenAI-style upstream. Optional `--amp-local` and `--droid-local` modes serve supported management APIs locally with strict fallback blocking for unsupported upstream routes.

> [!WARNING]
> This is a reverse-engineered proxy of GitHub Copilot API. It is not supported by GitHub, and may break unexpectedly. Use at your own risk.

> [!WARNING]
> **GitHub Security Notice:**
> Excessive automated or scripted use of Copilot (including rapid or bulk requests, such as via automated tools) may trigger GitHub's abuse-detection systems.
> You may receive a warning from GitHub Security, and further anomalous activity could result in temporary suspension of your Copilot access.
>
> GitHub prohibits use of their servers for excessive automated bulk activity or any activity that places undue burden on their infrastructure.
>
> Please review:
>
> - [GitHub Acceptable Use Policies](https://docs.github.com/site-policy/acceptable-use-policies/github-acceptable-use-policies#4-spam-and-inauthentic-activity-on-github)
> - [GitHub Copilot Terms](https://docs.github.com/site-policy/github-terms/github-terms-for-additional-products-and-features#github-copilot)
>
> Use this proxy responsibly to avoid account restrictions.

## Features

- OpenAI-compatible passthrough on `/v1/*` (plus `/v1/v1/*` and root aliases `/chat/completions`, `/responses`, `/embeddings`, `/models`, `/messages` for LiteLLM `api_base` flexibility)
- Anthropic-compatible `/v1/messages` and `/v1/messages/count_tokens` with native Claude model passthrough, allowlisted `anthropic-beta` forwarding, `stream_options` stripping, and `529 overloaded_error` passthrough
- First-class multi-protocol backend support for **LiteLLM `v1.110.4`** (including zero-quota local interception of synthetic LiteLLM `/health` probes)
- Container & Kubernetes ready: unauthenticated `/healthz`, `/readyz`, and Prometheus `/metrics` (`0.0.4` exposition format + optional dedicated `--metrics-port`), mandatory API-key enforcement on non-loopback binds (`0.0.0.0`), secret-file mounts, sanitized `/v1/usage`, and stateless operation on read-only filesystems without `HOME`
- Local security hardening: Cross-Origin (`Origin`) and loopback DNS-Rebinding (`Host`) blocking, sandboxed thread/session storage IDs, bounded gzip decompression (`32 MiB` default), and opt-in external cloud forwarding (`--enable-amp-cloud`, `--enable-droid-cloud`)
- Amp provider routes for OpenAI, Anthropic, and Gemini clients, plus optional `--amp-local` mode
- Droid LLM routes for OpenAI Responses, Anthropic Messages, and Gemini generateContent-compatible requests, plus optional `--droid-local` mode
- Pluggable web search backends for local modes: `jina`, `tavily`, `brave`, `searxng`, `model`, or `none`
- Streaming, tool/function calling, `1M` extended-context catalog (`x-github-api-version: 2026-08-01`), and vision support
- Strict per-turn `X-Initiator` classification across Chat, Responses (including role-less tool items), Anthropic, and Gemini requests
- GitHub OAuth device flow authentication with atomic `0600` credential persistence and automatic recovery from mid-session `401` and revoked-token `403` responses
- User-level service install via `service-manager`

## Requirements

- A GitHub account with an active Copilot subscription

## Installation

### From source

```bash
cargo build --release
```

The binary will be at `target/release/copilot-api-proxy`.

## Quick Start

### 1. Authenticate once

```bash
copilot-api-proxy auth
```

The command prints the GitHub device-flow URL and user code in the terminal, then stores the GitHub token at `~/.local/share/copilot-api-proxy/github_token`.

### 2. Start the proxy

```bash
# Default port: 9876
copilot-api-proxy server

# Custom port
copilot-api-proxy server --port 8080

# With debug logging
copilot-api-proxy server --log-level debug

# Local Amp API subset from local thread data
copilot-api-proxy server --amp-local

# Local Amp mode with an explicit search backend
copilot-api-proxy server --amp-local --search-provider jina

# Local Amp mode using Copilot Responses API web search
copilot-api-proxy server --amp-local --search-provider model --search-model gpt-5-mini

# Local Droid control-plane subset
copilot-api-proxy server --droid-local

# Both local compatibility layers
copilot-api-proxy server --amp-local --droid-local
```

### 3. Point clients at the proxy

Use `http://localhost:9876` as the base URL for OpenAI-compatible and Anthropic-compatible clients. Amp clients can use the same server for provider and management routes.

For Droid:

```bash
FACTORY_API_BASE_URL=http://localhost:9876 \
FACTORY_APP_BASE_URL=http://localhost:9876 \
droid exec "say hello"
```

By default, this proxy handles Droid LLM calls locally through Copilot and forwards Droid control-plane routes to Factory. Add `--droid-local` if you want a strict local control-plane subset instead.

## API Surfaces

| Route | Method | Behavior |
|-------|--------|----------|
| `/v1/{*path}` | Any | Forwards to `https://api.individual.githubcopilot.com/{*path}` after stripping `/v1/`. `/chat/completions` and `/responses` get initiator and vision inference. |
| `/v1/messages` | POST | Native Claude models are forwarded directly to Copilot `/v1/messages`; other models are converted to OpenAI chat/completions and back. |
| `/v1/messages/count_tokens` | POST | Native Claude models are forwarded to Copilot `/v1/messages/count_tokens`; other models use local `tiktoken-rs` estimation. |
| `/api/provider/openai/{version}/{*path}` | Any | Amp OpenAI provider routes proxied through Copilot. |
| `/api/provider/anthropic/{version}/messages` | POST | Native Claude models forwarded via Copilot `/v1/messages` (except lightweight user-initiated haiku which is rewritten to `gpt-5-mini`); other models converted through Copilot `/chat/completions`. |
| `/api/provider/anthropic/{version}/messages/count_tokens` | POST | Native Claude models forwarded to Copilot `/v1/messages/count_tokens`; other models use local token estimation. |
| `/api/provider/google/{version}/models/{model}:{action}` | POST | Gemini `generateContent`, `streamGenerateContent`, and `countTokens` translated through Copilot. |
| `/api/llm/o/v1/{*path}` | Any | Droid OpenAI-like LLM routes handled locally through Copilot. `droid` currently uses `/api/llm/o/v1/responses` for GPT-family models. |
| `/api/llm/a/v1/messages` and `/api/llm/a/v1/messages/count_tokens` | POST | Droid Anthropic-like LLM routes handled locally through Copilot. |
| `/api/llm/g/v1/generate` | POST | Droid Gemini LLM route handled locally by translating Gemini-native requests through Copilot. |
| `/api/cli/*`, `/api/organization/*`, `/api/sessions/*`, `/api/telemetry/*` | Varies | Droid control-plane routes proxied to `https://api.factory.ai` or `FACTORY_UPSTREAM_URL` by default. Under `--droid-local`, the supported local subset is served directly and unsupported routes return `501 Not Implemented`. |
| `/api/threads/find`, `/api/threads/{id}.md`, `/api/internal`, `/api/telemetry`, `/api/durable-thread-workers/*`, `/api/users/*`, `/api/attachments` | Varies | Handled locally only when `--amp-local` is enabled. |
| `/news.rss` | Any | Proxied to Amp upstream by default. Served as a small local RSS stub when `--amp-local` is enabled. |
| Other unsupported Amp management routes such as `/api/*` fallbacks and `/threads.rss` | Any | Proxied to `https://ampcode.com` or `AMP_UPSTREAM_URL` by default. Under `--amp-local`, these routes return `501 Not Implemented` instead of proxying upstream. |
| Browser-facing root routes such as `/auth*`, `/threads*`, `/docs*`, and `/settings*` | Any | Redirected to `https://ampcode.com` or `AMP_UPSTREAM_URL` so browser cookies stay on the Amp domain, including under `--amp-local`. |

## Usage Examples

### OpenAI Chat Completions

```bash
curl -X POST http://localhost:9876/v1/chat/completions \
  -H "Content-Type: application/json" \
  -d '{
    "model": "gpt-4o-mini-2024-07-18",
    "messages": [{"role": "user", "content": "Hello"}]
  }'
```

### OpenAI Responses API

```bash
curl -X POST http://localhost:9876/v1/responses \
  -H "Content-Type: application/json" \
  -d '{"model": "gpt-5", "input": "Hello"}'
```

### Anthropic Messages API

```bash
curl -X POST http://localhost:9876/v1/messages \
  -H "Content-Type: application/json" \
  -d '{
    "model": "claude-sonnet-4-20250514",
    "max_tokens": 1024,
    "messages": [{"role": "user", "content": "Hello"}]
  }'
```

### Anthropic Token Counting

```bash
curl -X POST http://localhost:9876/v1/messages/count_tokens \
  -H "Content-Type: application/json" \
  -d '{
    "model": "claude-sonnet-4-20250514",
    "messages": [{"role": "user", "content": "Hello"}]
  }'
```

### Gemini Provider Route

```bash
curl -X POST \
  "http://localhost:9876/api/provider/google/v1beta/models/gemini-2.5-pro:generateContent" \
  -H "Content-Type: application/json" \
  -d '{
    "contents": [{"role": "user", "parts": [{"text": "Hello"}]}]
  }'
```

### List Models

```bash
curl http://localhost:9876/v1/models
```

## System Service

Install as a user-level service:

```bash
# Install the service (default port: 9876)
copilot-api-proxy service install

# Install with custom port
copilot-api-proxy service install --port 8080

# Uninstall the service
copilot-api-proxy service uninstall
```

## Configuration

### Token Storage & Credential Precedence

- Default token path: `~/.local/share/copilot-api-proxy/github_token` (`COPILOT_TOKEN_PATH` override)
- Directory permissions: `0700`
- File permissions: `0600` (written atomically via temporary file + `sync_all` + rename)
- Credential load precedence:
  1. `COPILOT_GITHUB_TOKEN` env var
  2. `COPILOT_GITHUB_TOKEN_FILE` mounted secret file (ideal for Kubernetes `Secret` volumes)
  3. Saved device-flow token file
  4. `GITHUB_TOKEN` ambient env var (last-resort fallback so unrelated developer PATs do not shadow a valid saved Copilot login)

### Environment Variables

| Variable | Description | Default |
|----------|-------------|---------|
| `COPILOT_GITHUB_TOKEN` | Primary GitHub Copilot credential | Unset |
| `COPILOT_GITHUB_TOKEN_FILE` | Path to file containing GitHub Copilot credential | Unset |
| `GITHUB_TOKEN` | Last-resort fallback GitHub credential | Unset |
| `PROXY_API_KEY` | Shared secret enforced uniformly across all functional routes (`Bearer` or `x-api-key`) | Unset |
| `PROXY_API_KEY_FILE` | Path to file containing shared proxy access secret | Unset |
| `ANTHROPIC_API_KEY` | Legacy alias for `PROXY_API_KEY` (enforced across all routes when set) | Unset |
| `MAX_BODY_SIZE_MB` | Max request body & decompressed gzip size in MiB (`--max-body-mb`) | `32` |
| `METRICS_PORT` | Optional dedicated TCP port serving `/metrics`, `/healthz`, and `/readyz` (`--metrics-port`) | Unset (served on main port) |
| `METRICS_REQUIRE_AUTH` | Require proxy API key on `GET /metrics` on the main port (`--metrics-require-auth`) | `false` |
| `ENABLE_AMP_CLOUD` | Allow forwarding unhandled Amp management routes to `AMP_UPSTREAM_URL` (`--enable-amp-cloud`) | `false` |
| `ENABLE_DROID_CLOUD` | Allow forwarding non-LLM Droid control-plane routes to `FACTORY_UPSTREAM_URL` (`--enable-droid-cloud`) | `false` |
| `AMP_GITHUB_TOKEN` | Dedicated read-only GitHub token for `--amp-local` `repos/*` & `search/*` helper bridge | Unset (bridge disabled) |
| `AMP_GITHUB_TOKEN_FILE` | File path for `AMP_GITHUB_TOKEN` | Unset |
| `COPILOT_API_VERSION` | Upstream `x-github-api-version` header | `2026-08-01` |
| `COPILOT_EDITOR_VERSION` | Upstream `editor-version` header | `vscode/1.115.0` |
| `COPILOT_PLUGIN_VERSION` | Upstream `editor-plugin-version` header | `copilot-chat/0.44.0` |
| `BIG_MODEL` | Upstream model used for translated Anthropic `opus` requests | `claude-opus-4.5` |
| `MIDDLE_MODEL` | Upstream model used for translated Anthropic `sonnet` requests | `claude-sonnet-4.5` |
| `SMALL_MODEL` | Upstream model used for translated Anthropic `haiku` requests | `claude-haiku-4.5` |
| `MAX_TOKENS_LIMIT` | Maximum translated Anthropic `max_tokens` forwarded upstream | `4096` |
| `MIN_TOKENS_LIMIT` | Minimum translated Anthropic `max_tokens` forwarded upstream | `100` |
| `AMP_API_KEY` | API key injected when `--enable-amp-cloud` proxies Amp management routes | Amp secrets file or unset |
| `AMP_UPSTREAM_URL` | Base URL for Amp management routes when `--enable-amp-cloud` is set | `https://ampcode.com` |
| `AMP_THREADS_DIR` | Override the local Amp thread directory used by `--amp-local` | `~/.local/share/amp/threads` |
| `FACTORY_API_BASE_URL` | Base URL that Droid uses for Factory API calls when you point Droid at this proxy | Unset |
| `FACTORY_APP_BASE_URL` | Base URL that Droid uses for Factory app/web routes when you point Droid at this proxy | Unset |
| `FACTORY_TELEMETRY_INGEST_URL` | Base URL that Droid uses for telemetry ingest | Unset |
| `FACTORY_WORKOS_BASE_URL` | Base URL that Droid uses for WorkOS-related requests | Unset |
| `FACTORY_UPSTREAM_URL` | Base URL for Droid control-plane routes when `--enable-droid-cloud` is set | `https://api.factory.ai` |
| `DROID_LOCAL_USER_ID` | User ID returned by `--droid-local` `whoami` | `u_local` |
| `DROID_LOCAL_ORG_ID` | Org ID returned by `--droid-local` `whoami` and feature flags | `o_local` |
| `JINA_API_KEY` | Optional API key for Jina search/reader backend | Unset |
| `TAVILY_API_KEY` | API key for `--search-provider tavily` | Unset |
| `BRAVE_API_KEY` | API key for `--search-provider brave` | Unset |
| `SEARXNG_URL` | Base URL for `--search-provider searxng` | Unset |
| `RUST_LOG` | Overrides the logger filter entirely | Unset |

### Logging

If `RUST_LOG` is unset, `copilot-api-proxy server --log-level <level>` builds the filter `copilot_api_proxy=<level>,tower_http=<level>`.

```bash
# Debug logging for the proxy and HTTP layer
copilot-api-proxy server --log-level debug

# Explicit env-based filter
RUST_LOG=copilot_api_proxy=debug,tower_http=debug copilot-api-proxy server
```

### Proxy Authentication, Kubernetes Readiness & LiteLLM `v1.110.4` Backend

To require a shared secret across **all** proxy routes (mandatory when binding to `0.0.0.0` in containers/Kubernetes):

```bash
COPILOT_GITHUB_TOKEN_FILE=/var/run/secrets/copilot/github_token \
PROXY_API_KEY=sk-proxy-secret \
copilot-api-proxy server --host 0.0.0.0 --port 9876
```

- Clients authenticate with either `Authorization: Bearer <key>` or `x-api-key: <key>`.
- `GET /healthz`, `GET /readyz`, and `GET /metrics` remain unauthenticated by default for Kubernetes `livenessProbe`, `readinessProbe`, and Prometheus scraping (or pass `--metrics-port 9090` / `--metrics-require-auth`).
- Exported Prometheus metrics include `copilot_proxy_http_requests_total`, `copilot_proxy_http_request_duration_seconds`, `copilot_proxy_upstream_requests_total` (split by `endpoint`, `initiator="user|agent|none"`, `vision`, `status`), `copilot_proxy_upstream_duration_seconds`, `copilot_proxy_token_exchanges_total`, `copilot_proxy_session_healthy`, `copilot_proxy_session_expiry_seconds`, `copilot_proxy_security_rejections_total`, `copilot_proxy_health_probes_intercepted_total`, and passive `copilot_proxy_quota_*` gauges.
- `GET /v1/usage` returns sanitized plan and numerical quota data only (stripping personal GitHub login, organization memberships, and internal URLs).
- Synthetic active health-check probes from **LiteLLM `v1.110.4`** (`GET /health` / `background_health_checks`) are answered locally based on Copilot session readiness so zero monthly premium requests are burned.

Reference **LiteLLM `v1.110.4`** `config.yaml`:

```yaml
model_list:
  - model_name: claude-opus-4-7
    litellm_params:
      model: anthropic/claude-opus-4.7
      api_base: http://copilot-api-proxy:9876
      api_key: os.environ/COPILOT_PROXY_API_KEY

  - model_name: gpt-5.4
    litellm_params:
      model: openai/gpt-5.4
      api_base: http://copilot-api-proxy:9876/v1
      api_key: os.environ/COPILOT_PROXY_API_KEY
    model_info:
      mode: responses
      supported_endpoints: ["/v1/chat/completions", "/v1/responses"]

  - model_name: text-embedding-3-small
    litellm_params:
      model: openai/text-embedding-3-small
      api_base: http://copilot-api-proxy:9876/v1
      api_key: os.environ/COPILOT_PROXY_API_KEY

general_settings:
  master_key: os.environ/LITELLM_MASTER_KEY
```

### Amp Local Mode

`--amp-local` serves a subset of Amp management APIs from local data instead of forwarding them upstream:

- `/api/threads/find`
- `/api/threads/{id}.md`
- `/api/internal`
- `/api/telemetry`
- `/api/durable-thread-workers/*`
- `/api/users/*`
- `/api/attachments`

In addition:

- `/news.rss` is served by a local stub feed
- any other would-be Amp upstream fallback returns `501 Not Implemented` and logs an `amp_proxy` error instead of proxying upstream

That means unsupported root-level routes such as `/threads*`, `/auth*`, `/docs*`, `/settings*`, and `/threads.rss` no longer silently escape to `ampcode.com` under `--amp-local`.

Available search backends for local mode:

- `jina` uses Jina Search + Reader and optionally `JINA_API_KEY`
- `tavily` requires `TAVILY_API_KEY`
- `brave` requires `BRAVE_API_KEY` and uses Jina Reader for page extraction
- `searxng` requires `SEARXNG_URL` and uses Jina Reader for page extraction
- `model` uses Copilot `/v1/responses` with the `web_search` tool; `--search-model` defaults to `gpt-5-mini`
- `none` disables web search/page extraction

### Droid Local Mode

`--droid-local` serves a strict local subset of Droid control-plane APIs instead of forwarding them to Factory:

- `GET /api/cli/whoami`
- `GET /api/sessions`
- `GET /api/organization/managed-settings`
- `GET /api/feature-flags`
- `POST /api/sessions/create`
- `POST /api/sessions/{id}/update-settings`
- `POST /api/sessions/{id}/message/create`
- `POST /api/sessions/{id}/update-title`
- `POST /api/sessions/{id}/droid-status`
- `POST /api/telemetry/cli-ingest`
- `POST /api/telemetry/otlp/traces/ingest`
- `POST /api/llm/custom/usage`
- `POST /api/llm/failed-requests`

In both modes, Droid LLM routes stay local:

- `/api/llm/o/v1/*`
- `/api/llm/a/v1/*`
- `/api/llm/g/v1/generate`

Under `--droid-local`, unsupported non-LLM Droid routes return `501 Not Implemented` instead of proxying upstream.

## Kubernetes Deployment (Helm + Argo CD)

A production-ready Helm chart lives at [`charts/copilot-api-proxy`](charts/copilot-api-proxy/README.md). It deploys a stateless `Deployment` + `Service` with:

- `runAsNonRoot: true` / `runAsUser: 65532` / `readOnlyRootFilesystem: true` matching the Dockerfile's non-root user
- Required-credential guards that fail `helm template`/`install` fast (instead of crash-looping) when no GitHub Copilot credential or proxy access key is configured
- `COPILOT_GITHUB_TOKEN_FILE` / `PROXY_API_KEY_FILE` / `AMP_GITHUB_TOKEN_FILE` wired from either an `existingSecretName` (recommended, e.g. via an `ExternalSecret`) or a chart-managed `Secret`
- A dedicated `--metrics-port` container port + `Service` for Prometheus scraping, separate from authenticated inference traffic, plus optional `ServiceMonitor`
- Optional `Ingress`, `HorizontalPodAutoscaler`, and `PodDisruptionBudget`

The chart is linted, rendered against three representative value combinations, and schema-validated with [`kubeconform`](https://github.com/yannh/kubeconform) in `.gitlab-ci.yml`, then published as an OCI artifact to the same GitLab project registry as the container image:

```bash
helm registry login gitlab-registry-agv.ndc.se
helm upgrade --install copilot-proxy \
  oci://gitlab-registry-agv.ndc.se/internal/platform-engineering-team/copilot-api-proxy/chart/copilot-api-proxy \
  --version "0.1.0+<commit-short-sha>" \
  --set auth.existingSecretName=copilot-proxy-api-key \
  --set github.existingSecretName=copilot-proxy-github-token
```

See the chart's own README for the full `values.yaml` reference and an example Argo CD `Application` (OCI Helm source).

## How It Works

1. `auth` runs GitHub's OAuth device flow and stores the GitHub token locally.
2. The server exchanges that GitHub token for a Copilot API token.
3. `TokenManager` refreshes the Copilot token in the background before expiry.
4. OpenAI-compatible `/v1/*` requests are forwarded to `api.individual.githubcopilot.com` with Copilot headers injected.
5. Native Claude models on Anthropic routes are forwarded directly to Copilot's `/v1/messages` endpoint; non-Claude Anthropic models and Gemini compatibility routes translate request and response formats around the same Copilot upstream.
6. Amp provider routes are handled locally when supported; Amp management routes are proxied to `ampcode.com` by default, while `--amp-local` serves the supported local subset, stubs `/news.rss`, and rejects other Amp fallbacks with `501 Not Implemented`.
7. Droid LLM routes are always handled locally through Copilot-compatible adapters. Droid control-plane routes are proxied to Factory by default, while `--droid-local` serves the supported local subset and rejects unsupported upstream fallbacks with `501 Not Implemented`.

### Per-Turn Initiator Attribution

For OpenAI chat/responses requests, Anthropic Messages, and Gemini requests, `X-Initiator` is determined strictly from the **active/final turn**:

- Genuine new human prompts (including follow-up human turns in multi-turn conversations) are marked `X-Initiator: user`
- Assistant/tool continuations, role-less Responses API tool items (`function_call_output`, `mcp_call`, `reasoning`, etc.), `tool_result` / `functionResponse` blocks, and verified Factory/Amp subagent workers are marked `X-Initiator: agent`
- Vision inputs set `Copilot-Vision-Request: true`

## License

MIT
