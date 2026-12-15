# Quickstart & Validation Guide: Upstream Copilot Compatibility & Credential Security Hardening

**Feature**: `001-fix-copilot-security-compat`  
**Date**: 2026-12-15  
**Contracts**: [cli-and-env.md](./contracts/cli-and-env.md) | [http-endpoints.md](./contracts/http-endpoints.md) | [upstream-copilot.md](./contracts/upstream-copilot.md)

---

## Prerequisites

- Rust toolchain supporting Edition 2024 (`rustc >= 1.85`, `cargo`)
- A GitHub account with an active GitHub Copilot subscription (Pro, Pro+, Business, or Enterprise)
- Optional: LiteLLM Proxy `v1.110.4` (`ghcr.io/berriai/litellm:v1.110.4`) for gateway integration checks

---

## 1. Run Automated Verification Suite

Run unit and integration tests covering turn attribution, path-traversal confinement, cross-origin/DNS-rebinding guards, uniform auth, 401/403 session refresh, native Claude sanitization, usage PII redaction, container read-only safety, and LiteLLM probe interception:

```bash
cargo test
```

Expected outcome: All test suites compile and pass with 0 failures.

---

## 2. Local Workstation Mode Validation (`127.0.0.1`)

1. Authenticate once (creates `~/.local/share/copilot-api-proxy/github_token` atomically with `0600` permissions):
   ```bash
   cargo run -- auth
   stat -c "%a %n" ~/.local/share/copilot-api-proxy/github_token
   ```
   Expected outcome: Permissions print `600`.

2. Start in local workstation mode (even if an unrelated `GITHUB_TOKEN=ghp_dummy` exists in your shell):
   ```bash
   GITHUB_TOKEN=ghp_unrelated_repo_token cargo run -- server --amp-local --droid-local
   ```
   Expected outcome: Proxy prefers the saved Copilot credential over ambient `GITHUB_TOKEN` and starts cleanly on `127.0.0.1:9876`.

3. Verify browser Cross-Origin & DNS-Rebinding rejection (`FR-008`):
   ```bash
   curl -i -H "Origin: https://evil.example" http://127.0.0.1:9876/v1/models
   curl -i -H "Host: evil-rebind.example:9876" http://127.0.0.1:9876/v1/models
   ```
   Expected outcome: Both return `HTTP/1.1 403 Forbidden`.

4. Verify Path Traversal & GitHub Helper Bridge lockdown (`FR-006`, `FR-007`):
   ```bash
   curl -i -X POST "http://127.0.0.1:9876/api/internal?getThread" \
     -H "Content-Type: application/json" \
     -d '{"params":{"thread":"../secrets"}}'
   curl -i http://127.0.0.1:9876/api/internal/github-proxy/copilot_internal/v2/token
   ```
   Expected outcome: Thread traversal returns `400 Bad Request`; GitHub helper returns `403 Forbidden`.

5. Verify `/v1/usage` PII & org-membership sanitization (`FR-016`):
   ```bash
   curl -s http://127.0.0.1:9876/v1/usage | jq 'keys'
   ```
   Expected outcome: Contains plan/quota keys only; `login`, `organization_list`, `organization_login_list`, `billable_owner`, `analytics_tracking_id`, and `endpoints` are absent.

---

## 3. Container / Kubernetes Pod Simulation (`0.0.0.0` + Read-Only Root)

1. Verify non-loopback startup is blocked without an access key (`FR-009`):
   ```bash
   cargo run -- server --host 0.0.0.0 --port 9876
   ```
   Expected outcome: Exits with a configuration error requiring `--api-key` / `PROXY_API_KEY`.

2. Start simulating a locked-down Kubernetes container (no `HOME`, mounted secret files, `0.0.0.0` bind):
   ```bash
   env -i PATH="$PATH" \
     COPILOT_GITHUB_TOKEN_FILE="$HOME/.local/share/copilot-api-proxy/github_token" \
     PROXY_API_KEY="sk-proxy-cluster-secret" \
     cargo run -- server --host 0.0.0.0 --port 9876
   ```
   Expected outcome: Starts cleanly without panicking on missing `HOME`/cache directories (`FR-015`).

3. Verify unauthenticated Kubernetes probes vs authenticated inference (`FR-009`):
   ```bash
   curl -i http://127.0.0.1:9876/healthz
   curl -i http://127.0.0.1:9876/readyz
   curl -i http://127.0.0.1:9876/v1/models
   curl -i -H "Authorization: Bearer sk-proxy-cluster-secret" http://127.0.0.1:9876/v1/models
   ```
   Expected outcome: `/healthz` and `/readyz` return `200 OK`; unauthenticated `/v1/models` returns `401 Unauthorized`; authenticated `/v1/models` returns `200 OK` with extended-context model metadata.

---

## 4. LiteLLM `v1.110.4` Backend Integration Check (`FR-017`, `FR-018`)

Reference `config.yaml` for **LiteLLM `v1.110.4`** pointing to `copilot-api-proxy`:

```yaml
model_list:
  # Native Anthropic /v1/messages route (preserves thinking, prompt caching & effort)
  - model_name: claude-opus-4-7
    litellm_params:
      model: anthropic/claude-opus-4.7
      api_base: http://copilot-api-proxy:9876
      api_key: os.environ/COPILOT_PROXY_API_KEY

  - model_name: claude-sonnet-4-6
    litellm_params:
      model: anthropic/claude-sonnet-4.6
      api_base: http://copilot-api-proxy:9876
      api_key: os.environ/COPILOT_PROXY_API_KEY

  # Native OpenAI /v1/responses route for GPT-5 / Codex models
  - model_name: gpt-5.4
    litellm_params:
      model: openai/gpt-5.4
      api_base: http://copilot-api-proxy:9876/v1
      api_key: os.environ/COPILOT_PROXY_API_KEY
    model_info:
      mode: responses
      supported_endpoints: ["/v1/chat/completions", "/v1/responses"]

  # Standard OpenAI /v1/chat/completions & /v1/embeddings routes
  - model_name: gpt-5-mini
    litellm_params:
      model: openai/gpt-5-mini
      api_base: http://copilot-api-proxy:9876/v1
      api_key: os.environ/COPILOT_PROXY_API_KEY

  - model_name: text-embedding-3-small
    litellm_params:
      model: openai/text-embedding-3-small
      api_base: http://copilot-api-proxy:9876/v1
      api_key: os.environ/COPILOT_PROXY_API_KEY

general_settings:
  master_key: os.environ/LITELLM_MASTER_KEY
```

Verify zero-quota synthetic health-check interception (`FR-018`):
```bash
curl -s http://127.0.0.1:9876/v1/chat/completions \
  -H "Authorization: Bearer sk-proxy-cluster-secret" \
  -H "Content-Type: application/json" \
  -d '{"model":"gpt-5.4","messages":[{"role":"user","content":"Hey how'\''s it going?"}],"max_tokens":16}'
```
Expected outcome: Returns immediate `200 OK` (`id: "chatcmpl-healthprobe"`) locally with zero upstream calls recorded in proxy logs and zero Copilot premium requests consumed.
