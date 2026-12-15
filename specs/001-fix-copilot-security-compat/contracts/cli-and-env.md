# Contract: CLI & Environment Configuration

**Feature**: `001-fix-copilot-security-compat`  
**Date**: 2026-12-15

---

## 1. CLI Subcommands & Flags (`copilot-api-proxy server`)

```text
copilot-api-proxy server [OPTIONS]
```

| Flag | Env Equivalent | Default | Contract |
|------|----------------|---------|----------|
| `--host <HOST>` | `HOST` | `127.0.0.1` | Listen address. Non-loopback values (`0.0.0.0`, `::`, LAN IP) require a configured proxy access secret unless `--allow-unauthenticated-network` is passed (`FR-009`). |
| `-p, --port <PORT>` | `PORT` | `9876` | TCP port. |
| `--api-key <KEY>` | `PROXY_API_KEY` | unset | Shared access secret enforced uniformly across all non-probe HTTP routes (`FR-009`). |
| `--max-body-mb <MB>` | `MAX_BODY_SIZE_MB` | `32` | Maximum inbound request body size and maximum decompressed gzip payload size in MiB (`FR-013`). |
| `--amp-local` | `AMP_LOCAL` | `false` | Serve supported Amp `/api/*` and `/news.rss` locally from sandboxed `AMP_THREADS_DIR`. |
| `--droid-local` | `DROID_LOCAL` | `false` | Serve supported Droid control-plane routes locally from `FACTORY_HOME_OVERRIDE` / `~/.factory`. |
| `--enable-amp-cloud` | `ENABLE_AMP_CLOUD` | `false` | Explicitly allow forwarding unmatched Amp management routes to `AMP_UPSTREAM_URL` (`ampcode.com`) when `--amp-local` is off (`FR-010`). |
| `--enable-droid-cloud` | `ENABLE_DROID_CLOUD` | `false` | Explicitly allow forwarding non-LLM Droid control-plane routes to `FACTORY_UPSTREAM_URL` (`api.factory.ai`) when `--droid-local` is off (`FR-010`). |
| `--allow-unauthenticated-network` | `ALLOW_UNAUTHENTICATED_NETWORK` | `false` | Explicit operator override permitting non-loopback bind without `--api-key` / `PROXY_API_KEY`; logs prominent `WARN` at startup (`FR-009`). |
| `--disable-litellm-probe-intercept` | `DISABLE_LITELLM_PROBE_INTERCEPT` | `false` | Disable implicit signature-based local interception of LiteLLM v1.110.4 synthetic health probes (explicit `x-litellm-health-check: true` header still honored). |
| `--search-provider <PROVIDER>` | — | `jina` | Local search backend (`jina`, `tavily`, `brave`, `searxng`, `model`, `none`). |
| `--search-model <MODEL>` | — | `gpt-5-mini` | Model used when `--search-provider=model`. |
| `--log-level <LEVEL>` | `RUST_LOG` | `info` | Log filter level (`trace`, `debug`, `info`, `warn`, `error`). |

---

## 2. Credential & Secret Resolution Precedence

### 2.1. Primary GitHub Copilot Credential (`FR-011`)

Evaluated in strict order (first non-empty trimmed value wins):

1. `COPILOT_GITHUB_TOKEN` (environment variable)
2. `COPILOT_GITHUB_TOKEN_FILE` (file path, e.g., Kubernetes `Secret` volume `/var/run/secrets/copilot/github_token`)
3. Saved device-flow token file (`COPILOT_TOKEN_PATH` if set, otherwise `~/.local/share/copilot-api-proxy/github_token` if home directory exists)
4. `GITHUB_TOKEN` (generic ambient fallback; if upstream `/copilot_internal/v2/token` rejects it with `401`/`403`/`404`, startup error explicitly notes that ambient `GITHUB_TOKEN` was used and may not be a Copilot-entitled OAuth token)

### 2.2. Proxy Access Secret (`FR-009`)

Evaluated in strict order:

1. `--api-key` CLI argument
2. `PROXY_API_KEY` environment variable
3. `PROXY_API_KEY_FILE` file path (Kubernetes `Secret` mount)
4. `ANTHROPIC_API_KEY` environment variable (backward-compatible alias, now enforced uniformly across **all** functional routes rather than `/v1/messages` alone)

### 2.3. Local Amp GitHub Helper Token (`FR-007`)

Evaluated in strict order (never falls back to `COPILOT_GITHUB_TOKEN`, saved `github_token`, or `GITHUB_TOKEN`):

1. `AMP_GITHUB_TOKEN` environment variable
2. `AMP_GITHUB_TOKEN_FILE` file path

### 2.4. Upstream Client Identity Overrides (`FR-001`, `FR-002`, `FR-015`)

| Variable | Default | Purpose |
|----------|---------|---------|
| `COPILOT_EDITOR_VERSION` | `vscode/1.115.0` | Overrides `editor-version` header |
| `COPILOT_PLUGIN_VERSION` | `copilot-chat/0.44.0` | Overrides `editor-plugin-version` and derives `GitHubCopilotChat/<ver>` `user-agent` |
| `COPILOT_API_VERSION` | `2026-08-01` | Overrides `x-github-api-version` header |
| `COPILOT_ALLOWED_ANTHROPIC_BETAS` | built-in allowlist | Comma-separated extra beta flags permitted on native `/v1/messages` |
| `COPILOT_DEVICE_ID` | persisted or ephemeral UUID | Explicit device ID for stateless containers |
| `COPILOT_MACHINE_ID` | persisted or ephemeral UUID | Explicit machine ID for stateless containers |
