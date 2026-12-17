# copilot-api-proxy

Production-grade Rust reverse proxy with **GitHub Copilot** as its default (and sole) upstream LLM backend, exposing **OpenAI**, **Anthropic Messages**, and **Google Gemini (`/v1beta`)** compatible APIs — purpose-built for **LiteLLM**, coding agents, container runtimes, and **Kubernetes / Argo CD**.

---

## How Upstream & Client Authentication Works

`copilot-api-proxy` separates **upstream LLM provider credentials** from **downstream client authentication**:

1. **Upstream provider (GitHub Copilot by default — single credential for all models)**:
   - You **do not** need separate API keys from OpenAI, Anthropic, or Google AI Studio.
   - All model families available in your GitHub Copilot subscription (GPT / `o`-series, Claude Sonnet/Haiku/Opus, Gemini, text embeddings) are served through a **single GitHub Copilot OAuth token** (`ghu_...`) obtained once via GitHub's OAuth Device Flow (`copilot-api-proxy auth`).
   - At startup and in the background, `TokenManager` exchanges `ghu_...` at `https://api.github.com/copilot_internal/v2/token` for short-lived Copilot session tokens, refreshes them proactively before expiry, and automatically recovers from mid-session `401` or revoked-session `403` responses.
   - *Note*: Standard Personal Access Tokens (`ghp_...` / `github_pat_...`) are rejected by GitHub's `/copilot_internal/v2/token` endpoint — always use the OAuth Device Flow token (`ghu_...`) produced by `copilot-api-proxy auth`.

2. **Downstream client access key (`PROXY_API_KEY`)**:
   - Protects the proxy itself when bound to a network/container interface (`0.0.0.0`).
   - Clients (LiteLLM, Claude Code, OpenCode, SDKs) pass this key via:
     - `Authorization: Bearer <PROXY_API_KEY>` (OpenAI / LiteLLM / Anthropic)
     - `x-api-key: <PROXY_API_KEY>` (Anthropic / OpenAI)
     - `x-goog-api-key: <PROXY_API_KEY>` or `?key=<PROXY_API_KEY>` (Google Gemini `/v1beta/*`)

---

## Initial Authentication & Deployment Guide

### 1. Plain Container (Docker / Podman)

Because containers run non-interactively as `65532:65532` without a persistent `$HOME`, run a **one-time interactive `auth` container** first to authorize your GitHub Copilot account via browser (`https://github.com/login/device`), then start the long-running server container.

#### Option A — Mounted secret files (recommended)

```bash
IMAGE="gitlab-registry-agv.ndc.se/internal/platform-engineering-team/copilot-api-proxy:latest"

# 1. Prepare a host directory writable by container UID 65532 (or pass --user $(id -u):$(id -g))
mkdir -p ./secrets && chmod 700 ./secrets

# 2. Run interactive GitHub Copilot OAuth Device Flow and save `ghu_...` token to ./secrets/github_token
#    Open https://github.com/login/device in any browser and enter the 8-character code shown.
docker run --rm -it \
  --user "$(id -u):$(id -g)" \
  -v "$(pwd)/secrets:/secrets" \
  "$IMAGE" auth --output /secrets/github_token

# 3. Generate a random access key for downstream clients (LiteLLM / SDKs)
openssl rand -hex 32 > ./secrets/proxy_api_key
chmod 600 ./secrets/github_token ./secrets/proxy_api_key

# 4. Run the hardened proxy container (read-only rootfs, non-root, secrets mounted read-only)
docker run -d --name copilot-api-proxy \
  --restart unless-stopped \
  --read-only \
  --tmpfs /tmp:rw,noexec,nosuid,size=64m \
  -p 9876:9876 \
  -p 9090:9090 \
  -v "$(pwd)/secrets:/var/run/secrets/copilot:ro" \
  -e COPILOT_GITHUB_TOKEN_FILE=/var/run/secrets/copilot/github_token \
  -e PROXY_API_KEY_FILE=/var/run/secrets/copilot/proxy_api_key \
  "$IMAGE" server --host 0.0.0.0 --port 9876 --metrics-port 9090
```

#### Option B — Environment variables (`--print-token`, zero host files)

```bash
IMAGE="gitlab-registry-agv.ndc.se/internal/platform-engineering-team/copilot-api-proxy:latest"

# 1. Run interactive Device Flow and print the `ghu_...` token directly to terminal
docker run --rm -it "$IMAGE" auth --print-token

# 2. Start the proxy passing both secrets via environment variables
docker run -d --name copilot-api-proxy \
  --restart unless-stopped \
  -p 9876:9876 \
  -e COPILOT_GITHUB_TOKEN="ghu_xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx" \
  -e PROXY_API_KEY="sk-your-random-proxy-secret" \
  "$IMAGE"
```

---

### 2. Kubernetes (Helm + Argo CD)

Kubernetes `Deployment` pods have no interactive TTY and use `readOnlyRootFilesystem: true`. Initial GitHub Copilot authorization is performed **once** from an ephemeral pod (or local Docker) to obtain the `ghu_...` token, which is then stored in Kubernetes `Secret`s (directly or via External Secrets Operator).

#### Step 1 — Obtain the GitHub Copilot `ghu_...` token

Run an ephemeral interactive pod inside the cluster (automatically uses cluster egress & CA trust) or run `docker run --rm -it <image> auth --print-token` locally:

```bash
kubectl create namespace copilot-proxy --dry-run=client -o yaml | kubectl apply -f -

kubectl run copilot-auth --rm -it --restart=Never \
  --namespace copilot-proxy \
  --image=gitlab-registry-agv.ndc.se/internal/platform-engineering-team/copilot-api-proxy:latest \
  -- auth --print-token
```

1. Open `https://github.com/login/device` in your browser and enter the displayed `XXXX-XXXX` user code under the GitHub account that holds an active Copilot license.
2. Wait for `Verified active GitHub Copilot entitlement (upstream: https://api....)` and copy the printed `ghu_...` token.

#### Step 2 — Store credentials in Kubernetes Secrets

**Direct `kubectl` Secret creation:**

```bash
# Upstream GitHub Copilot credential (`COPILOT_GITHUB_TOKEN_FILE`)
kubectl -n copilot-proxy create secret generic copilot-proxy-github-token \
  --from-literal=github-token='ghu_xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx'

# Downstream client access secret (`PROXY_API_KEY_FILE`)
kubectl -n copilot-proxy create secret generic copilot-proxy-api-key \
  --from-literal=api-key="$(openssl rand -hex 32)"
```

**Or GitOps via External Secrets Operator (Key Vault / Vault):**

```yaml
apiVersion: external-secrets.io/v1beta1
kind: ExternalSecret
metadata:
  name: copilot-proxy-github-token
  namespace: copilot-proxy
spec:
  refreshInterval: 1h
  secretStoreRef:
    kind: ClusterSecretStore
    name: vault-or-keyvault
  target:
    name: copilot-proxy-github-token
  data:
    - secretKey: github-token
      remoteRef:
        key: copilot-api-proxy-github-oauth-token
---
apiVersion: external-secrets.io/v1beta1
kind: ExternalSecret
metadata:
  name: copilot-proxy-api-key
  namespace: copilot-proxy
spec:
  refreshInterval: 1h
  secretStoreRef:
    kind: ClusterSecretStore
    name: vault-or-keyvault
  target:
    name: copilot-proxy-api-key
  data:
    - secretKey: api-key
      remoteRef:
        key: copilot-api-proxy-client-api-key
```

#### Step 3 — Deploy via Argo CD (or Helm CLI)

```yaml
apiVersion: argoproj.io/v1alpha1
kind: Application
metadata:
  name: copilot-api-proxy
  namespace: argocd
spec:
  project: default
  source:
    repoURL: gitlab-registry-agv.ndc.se/internal/platform-engineering-team/copilot-api-proxy/chart
    chart: copilot-api-proxy
    targetRevision: "0.2.0"
    helm:
      releaseName: copilot-proxy
      valuesObject:
        image:
          tag: "main"
        auth:
          existingSecretName: copilot-proxy-api-key
        github:
          existingSecretName: copilot-proxy-github-token
  destination:
    server: https://kubernetes.default.svc
    namespace: copilot-proxy
  syncPolicy:
    automated:
      prune: true
      selfHeal: true
    syncOptions:
      - CreateNamespace=true
```

#### Step 4 — Verify readiness & available Copilot models

```bash
kubectl -n copilot-proxy rollout status deployment/copilot-proxy-copilot-api-proxy

# Port-forward and verify live Copilot session exchange (`/readyz` returns 200 OK)
kubectl -n copilot-proxy port-forward svc/copilot-proxy-copilot-api-proxy 9876:9876
curl -i http://127.0.0.1:9876/readyz

# Inspect the upstream GitHub Copilot model catalog
curl -s http://127.0.0.1:9876/v1/models \
  -H "Authorization: Bearer <YOUR_PROXY_API_KEY>" | jq -r '.data[].id'
```

> **Token rotation**: If the GitHub OAuth token is ever revoked in GitHub account settings, re-run Step 1 (`auth --print-token`), update the `copilot-proxy-github-token` Secret, and run `kubectl -n copilot-proxy rollout restart deployment/copilot-proxy-copilot-api-proxy`.

---

### 3. Local Workstation (From Source / Binary)

```bash
# 1. Authenticate once (saves 0600 token to ~/.local/share/copilot-api-proxy/github_token)
cargo run -- auth

# 2. Start the GitHub Copilot proxy on 127.0.0.1:9876 (default command)
cargo run
```

---

## Connecting LiteLLM & SDK Clients

All downstream clients point at `copilot-api-proxy` and authenticate using `PROXY_API_KEY` (while `copilot-api-proxy` handles GitHub Copilot authentication upstream):

### LiteLLM (`config.yaml`)

```yaml
model_list:
  # OpenAI Chat Completions / Responses via GitHub Copilot
  - model_name: gpt-5.4
    litellm_params:
      model: openai/gpt-5.4
      api_base: http://copilot-proxy-copilot-api-proxy.copilot-proxy.svc.cluster.local:9876/v1
      api_key: os.environ/COPILOT_PROXY_API_KEY

  # Native Anthropic Messages via GitHub Copilot
  - model_name: claude-sonnet-4.5
    litellm_params:
      model: anthropic/claude-sonnet-4.5
      api_base: http://copilot-proxy-copilot-api-proxy.copilot-proxy.svc.cluster.local:9876
      api_key: os.environ/COPILOT_PROXY_API_KEY

  # Native Google Gemini v1beta via GitHub Copilot
  - model_name: gemini-2.5-pro
    litellm_params:
      model: gemini/gemini-2.5-pro
      api_base: http://copilot-proxy-copilot-api-proxy.copilot-proxy.svc.cluster.local:9876
      api_key: os.environ/COPILOT_PROXY_API_KEY
```

### Direct SDK / cURL Calls

```bash
# OpenAI Chat Completions
curl -X POST http://127.0.0.1:9876/v1/chat/completions \
  -H "Authorization: Bearer $PROXY_API_KEY" \
  -H "Content-Type: application/json" \
  -d '{"model":"gpt-5.4","messages":[{"role":"user","content":"Hello!"}]}'

# OpenAI Responses API
curl -X POST http://127.0.0.1:9876/v1/responses \
  -H "Authorization: Bearer $PROXY_API_KEY" \
  -H "Content-Type: application/json" \
  -d '{"model":"gpt-5.4","input":"Summarize Rust ownership in one sentence."}'

# Anthropic Messages API (Claude Code: ANTHROPIC_BASE_URL=http://127.0.0.1:9876 ANTHROPIC_API_KEY=$PROXY_API_KEY)
curl -X POST http://127.0.0.1:9876/v1/messages \
  -H "x-api-key: $PROXY_API_KEY" \
  -H "anthropic-version: 2023-06-01" \
  -H "Content-Type: application/json" \
  -d '{"model":"claude-sonnet-4.5","max_tokens":512,"messages":[{"role":"user","content":"Hello!"}]}'

# Google Gemini native API (`x-goog-api-key` or `?key=`)
curl -X POST "http://127.0.0.1:9876/v1beta/models/gemini-2.5-pro:generateContent" \
  -H "x-goog-api-key: $PROXY_API_KEY" \
  -H "Content-Type: application/json" \
  -d '{"contents":[{"role":"user","parts":[{"text":"Hello!"}]}]}'
```

---

## Supported Endpoints

| Protocol / Surface | Routes | Behavior |
| --- | --- | --- |
| **OpenAI** | `/v1/*`, `/v1/v1/*`, `/chat/completions`, `/responses`, `/embeddings`, `/models` | Raw-byte passthrough to GitHub Copilot CAPI (`endpoints.api` / `api.individual.githubcopilot.com`) |
| **Anthropic Messages** | `/v1/messages`, `/v1/messages/count_tokens` (+ `/messages*`, `/v1/v1/messages*`) | Native Copilot `/v1/messages` passthrough for Claude models; OpenAI translation + `tiktoken` estimator for non-Claude models |
| **Google Gemini** | `POST /v1beta/models/{model}:generateContent`, `:streamGenerateContent`, `:countTokens` (+ `/v1beta/publishers/google/models/...`, `/v1/v1beta/...`) | Request/response & SSE translation over Copilot `/chat/completions`; local `countTokens` |
| **Quota / Usage** | `GET /v1/usage`, `GET /usage`, `GET /v1/v1/usage` | Redacted plan & quota snapshot from `/copilot_internal/user` |
| **Probes & Metrics** | `GET /healthz`, `GET /readyz`, `GET /metrics` | Liveness (`200`), Copilot session readiness (`200`/`503`), and Prometheus `0.0.4` metrics |

---

## CLI & Environment Reference

### Commands

- `copilot-api-proxy [OPTIONS]` or `copilot-api-proxy server [OPTIONS]` — start the GitHub Copilot reverse proxy (default command).
- `copilot-api-proxy auth [--print-token] [-o, --output <FILE>] [--no-verify]` — run interactive GitHub Copilot OAuth Device Flow and verify Copilot entitlement.

### Server Options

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
2. `COPILOT_GITHUB_TOKEN_FILE` — mounted secret file path (recommended for Kubernetes & Docker)
3. `COPILOT_TOKEN_PATH` or `~/.local/share/copilot-api-proxy/github_token` — saved `auth` device-flow token
4. `GITHUB_TOKEN` — ambient fallback (only used if 1–3 are absent)

---

## Prometheus Metrics

`GET /metrics` exports low-cardinality Prometheus `0.0.4` metrics:

- `copilot_proxy_build_info{version}`
- `copilot_proxy_uptime_seconds`, `copilot_proxy_in_flight_requests`
- `copilot_proxy_session_healthy`, `copilot_proxy_session_expiry_seconds`
- `copilot_proxy_http_requests_total{method, route, status_class, status}`
- `copilot_proxy_http_request_duration_seconds{method, route, le}`
- `copilot_proxy_upstream_requests_total{endpoint, initiator, vision, status}`
- `copilot_proxy_upstream_duration_seconds{endpoint, le}`
- `copilot_proxy_token_exchanges_total{trigger, outcome}`
- `copilot_proxy_security_rejections_total{reason}`
- `copilot_proxy_health_probes_intercepted_total{surface, trigger, outcome}`
- `copilot_proxy_quota_entitlement{category}`, `copilot_proxy_quota_remaining{category}`, `copilot_proxy_quota_percent_remaining{category}`

## License

MIT
