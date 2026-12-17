# AGENTS.md

## Project Overview

**copilot-api-proxy** is a self-maintained, container-hardened Rust reverse proxy around GitHub Copilot providing three LLM protocol surfaces plus Kubernetes observability:

1. **OpenAI-compatible routes** (`/v1/*`, `/v1/v1/*`, and root aliases `/chat/completions`, `/responses`, `/embeddings`, `/models`) forwarded as raw bytes
2. **Anthropic Messages routes** (`/v1/messages`, `/v1/messages/count_tokens`, plus `/messages*` and `/v1/v1/messages*`) using native Copilot `/v1/messages` passthrough for Claude models and OpenAI `/chat/completions` translation for non-Claude models
3. **Google Gemini native routes** (`/v1beta/models/{model}:{generateContent,streamGenerateContent,countTokens}`, `/v1beta/publishers/google/models/...`, and `/v1/v1beta/*`) translated over Copilot `/chat/completions`
4. **Operational & observability endpoints** (`/healthz`, `/readyz`, `/metrics`, and PII-redacted `/v1/usage`)

### Design Principles

- **Raw-byte passthrough first**: OpenAI `/v1/*` routes avoid intermediate JSON deserialization/reserialization (inspecting bytes read-only only for `X-Initiator`, vision detection, and zero-quota LiteLLM health-probe short-circuiting).
- **Minimal, zero-bloat surface**: No third-party IDE cloud management proxies, no local thread/session filesystems, and no desktop daemon managers — only `auth` and `server`.
- **Fail-closed security**: Mandatory proxy access secret on non-loopback binds (`0.0.0.0`), browser `Origin` / `Sec-Fetch-Site: cross-site` rejection, loopback `Host` DNS-rebinding guard, constant-time key comparison, and strict PII/org redaction on `/v1/usage`.
- **Bounded observability**: Zero-dependency Prometheus `0.0.4` metrics (`src/metrics.rs`) normalize all inbound paths into a fixed set of canonical route labels so dynamic model names or arbitrary URLs never cause cardinality spikes.

---

## Common Commands

### Build, Test & Run

```bash
# Run full unit + integration test suite
cargo test --locked

# Build optimized release binary
cargo build --release --locked

# Run interactive GitHub OAuth device flow (local file, --output <PATH>, or --print-token for Docker/K8s)
cargo run -- auth
cargo run -- auth --print-token

# Start proxy on loopback (127.0.0.1:9876 — `server` is the default when no subcommand is given)
cargo run
cargo run -- server

# Start proxy in container/network mode with dedicated metrics port
cargo run -- server --host 0.0.0.0 --port 9876 --metrics-port 9090 --api-key "$PROXY_API_KEY"
```

### Helm Chart Verification

```bash
# Lint and render all CI profiles
for f in charts/copilot-api-proxy/ci/*.yaml; do
  helm lint charts/copilot-api-proxy -f "$f"
  helm template test charts/copilot-api-proxy -f "$f" >/dev/null
done

# Package locally
helm package charts/copilot-api-proxy --destination /tmp/opencode
```

---

## Architecture

### Request Flow

```text
Client / LiteLLM Request
    |
    v
TraceLayer -> track_http_metrics_middleware -> enforce_security_middleware -> RequestBodyLimitLayer
    |
    +-- GET /healthz, /readyz, /metrics  --> Health, session readiness & Prometheus 0.0.4 exposition
    +-- GET /v1/usage (/usage)           --> Redacted allowlist snapshot from /copilot_internal/user
    +-- POST /v1beta/{*path}             --> Gemini <-> OpenAI /chat/completions adapter + local countTokens
    +-- POST /v1/messages* (/messages*)  --> Native Claude passthrough to Copilot /v1/messages
    |                                        (with beta/body sanitizer & effort clamping)
    |                                        OR non-Claude conversion via Copilot /chat/completions
    '-- ANY /v1/{*path} (+ root aliases) --> Raw-byte Copilot CAPI passthrough
                                             (with zero-quota LiteLLM v1.110.4 probe interception)
```

### Repository Layout

```text
src/
├── main.rs          # CLI entry point (`auth` and `server` subcommands)
├── lib.rs           # Library module exports
├── config.rs        # 4-step credential precedence, atomic 0600 token storage, runtime device/machine IDs
├── auth.rs          # GitHub device flow, ClientIdentityProfile, token exchange & proactive/reactive refresh
├── security.rs      # Origin/Host DNS-rebinding guard, uniform Bearer/x-api-key/x-goog-api-key/?key= auth
├── health_probe.rs  # /healthz, /readyz & zero-quota LiteLLM v1.110.4 synthetic probe interceptor
├── metrics.rs       # Zero-dependency Prometheus 0.0.4 metrics registry & HTTP RED middleware
├── server.rs        # Main Axum router, dedicated metrics router, /v1 + /v1/v1 + /v1beta + root aliases
├── proxy.rs         # Copilot HTTP client, 401 & revoked-403 single-flight retry, model cache, /v1/usage
├── initiator.rs     # Strict final-turn X-Initiator classification (`user` vs `agent`) & vision detection
├── llm.rs           # Shared OpenAI, Anthropic (alias/thinking/effort clamping), and Gemini handlers
├── claude.rs        # Anthropic <-> OpenAI conversion, native Claude beta/body sanitizer & 529 shaping
├── gemini.rs        # Google Gemini v1beta <-> OpenAI conversion & Gemini error shaping
├── token_counter.rs # Local tiktoken estimation for Anthropic and Gemini count_tokens
└── error.rs         # Shared internal Error enum with OpenAI-compatible JSON responses

tests/
├── litellm_and_copilot_compat.rs # CAPI headers, 401/403 recovery, Claude sanitizer, LiteLLM probes
├── security_hardening.rs         # Loopback/K8s guards, protocol-shaped 401s, Gemini v1beta, /v1/usage
└── metrics_export.rs             # Prometheus 0.0.4 exposition, cardinality bounds, metrics auth

charts/copilot-api-proxy/         # Argo CD-ready Helm chart (Deployment, Services, Ingress, HPA, PDB, ServiceMonitor)
```

---

## Critical Implementation Details

1. **Copilot Identity Headers (`src/auth.rs`, `src/proxy.rs`)**:
   Both `/copilot_internal/v2/token` exchange and upstream CAPI calls apply `ClientIdentityProfile`:
   - `copilot-integration-id: vscode-chat`
   - `editor-version: vscode/1.115.0`
   - `editor-plugin-version: copilot-chat/0.44.0`
   - `user-agent: GitHubCopilotChat/0.44.0`
   - `x-github-api-version: 2026-08-01`
   - `openai-intent: conversation-agent` (on CAPI requests)
   - `X-Initiator: user|agent` on inference calls (omitted on `/models`, `/embeddings`, `/v1/messages/count_tokens`)
   - `Copilot-Vision-Request: true` when image inputs are present

2. **Strict Final-Turn `X-Initiator` Attribution (`src/initiator.rs`, `src/gemini.rs`)**:
   Determined strictly from the active/final non-system item:
   - `assistant`, `tool`, `function`, Gemini `model`, role-less Responses items (`function_call`, `function_call_output`, `custom_tool_call*`, `mcp_*`, `reasoning`, `computer_call*`, `local_shell_call*`), `tool_result`, or `functionResponse` → `agent`
   - Genuine human prompt (including follow-up human turns in multi-turn conversations) → `user`

3. **Token Refresh & Mid-Session Revocation Recovery (`src/auth.rs`, `src/proxy.rs`)**:
   `TokenManager` refreshes proactively at `min(refresh_in, expires_in) - 60s`. On upstream `401` or session-revoked `403` (distinguished from quota/policy `403`s), `ProxyClient` performs one synchronized `force_refresh_with_trigger` and retries the request once.

4. **Protocol-Shaped Errors (`src/security.rs`, `src/claude.rs`, `src/gemini.rs`, `src/error.rs`)**:
   - `/v1/messages*` & `/messages*` return Anthropic `{ "type": "error", "error": { "type", "message" } }`
   - `/v1beta/*` & `/v1/v1beta/*` return Google Gemini `{ "error": { "code", "message", "status" } }`
   - All other routes return OpenAI `{ "error": { "message", "type", "param", "code" } }`

---

## CI/CD Pipeline (`.gitlab-ci.yml`)

Three stages (`prepare` → `verify-and-build` → `publish`) running on the rootless Kubernetes runner pool (`k8s`, `on-prem`, `linux`; `privileged: false`, `allow_privilege_escalation: false`, `cap_drop: ["ALL"]`):

- `prepare:ca-bundle`: exports the enterprise CA bundle so Cargo, `curl`, Crane, and Helm trust TLS upstreams and `gitlab-registry-agv.ndc.se`.
- `rust:test-and-build`: runs `cargo test --locked`, builds the stripped release binary, verifies the non-loopback startup guard, and packs the rootfs tarball.
- `helm:lint-and-template`: verifies fail-fast credential checks (`templates/_checks.tpl`), runs `helm lint` + `helm template` across all `charts/copilot-api-proxy/ci/*.yaml` profiles, and validates rendered manifests with `kubeconform -strict`.
- `oci:push-registry`: builds and pushes the rootless `USER 65532:65532` container image via `crane mutate` to `gitlab-registry-agv.ndc.se/<project-path>`.
- `helm:push-chart`: packages and pushes the OCI Helm chart to `gitlab-registry-agv.ndc.se/<project-path>/chart/copilot-api-proxy` (`0.2.0+<short-sha>`, floating `0.2.0` on `main`, and SemVer Git tags).
