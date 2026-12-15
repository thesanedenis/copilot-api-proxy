# Implementation Plan: Upstream Copilot Compatibility & Credential Security Hardening

**Branch**: `001-fix-copilot-security-compat` | **Date**: 2026-12-15 | **Spec**: [spec.md](./spec.md)

**Input**: Feature specification from `/specs/001-fix-copilot-security-compat/spec.md`

## Summary

Harden `copilot-api-proxy` against local, browser, and container/cluster credential-compromise vectors while updating its GitHub Copilot upstream wire protocol for late-2026 CAPI compatibility and seamless operation as a multi-protocol Kubernetes backend behind **LiteLLM `v1.110.4`**.

Key technical pillars (detailed in [research.md](./research.md)):
1. **Upstream Copilot Wire Compatibility (`FR-001`–`FR-005`)**: Unify `ClientIdentityProfile` (`Copilot-Integration-Id: vscode-chat` on token exchange + runtime, `vscode/1.115.0`, `copilot-chat/0.44.0`, `x-github-api-version: 2026-08-01`), add synchronized single-retry recovery on mid-session `403` token revocation alongside `401`, forward filtered `anthropic-beta` & `anthropic-version` headers while stripping `stream_options`/`citations`/`context_management` on native Claude `/v1/messages` (preserving `529 overloaded_error`), and replace conversation-wide sticky attribution with strict final-turn `X-Initiator` classification across Chat, Responses (including role-less tool items), Anthropic, and Gemini surfaces.
2. **Credential, Storage & Network Security (`FR-006`–`FR-013`, `FR-016`)**: Confine local thread/session IDs strictly inside storage directories (`SafeStorageIdentifier`), lock down `/api/internal/github-proxy/*` behind a separate read-only `AMP_GITHUB_TOKEN` + strict `repos/*` & `search/*` `GET`/`HEAD` allowlist, make external `ampcode.com` / `api.factory.ai` cloud forwarding opt-in with secret/cookie stripping, add global Cross-Origin (`Origin`) + loopback DNS-Rebinding (`Host`) + uniform dual-header (`Bearer` / `x-api-key`) auth middleware, create token files atomically with `0600` permissions, prioritize `COPILOT_GITHUB_TOKEN` / `COPILOT_GITHUB_TOKEN_FILE` + saved token ahead of ambient `GITHUB_TOKEN`, bound gzip decompression to configurable `--max-body-mb` (`32 MiB`), and redact account PII/org lists from `/v1/usage`.
3. **Kubernetes & LiteLLM `v1.110.4` Backend Readiness (`FR-009`, `FR-015`, `FR-017`, `FR-018`)**: Expose unauthenticated `/healthz` and `/readyz` probes, enforce mandatory access key on non-loopback binds (`0.0.0.0`), eliminate panics when `HOME`/cache dirs are missing or read-only, normalize `/v1`, `/v1/v1`, and bare root LLM routes for `api_base` flexibility, and intercept synthetic LiteLLM `v1.110.4` active health-check probes locally with zero upstream Copilot quota burn.

## Technical Context

**Language/Version**: Rust (Edition 2024, `rustc >= 1.85`)

**Primary Dependencies**: `axum 0.8`, `tower 0.5`, `tower-http 0.6` (`trace`, `limit`), `reqwest 0.13` (`json`, `stream`, `form`), `tokio 1.42`, `serde` / `serde_json 1.0`, `flate2 1`, `tiktoken-rs 0.9`, `clap 4.5`, `dirs 6.0`, `uuid 1.18`, `tracing 0.1` (zero new external crates required)

**Storage**: Optional local filesystem only — atomic `0600` credential file (`~/.local/share/copilot-api-proxy/github_token` or mounted K8s `Secret` file), optional sandboxed JSON files in `AMP_THREADS_DIR` / `FACTORY_HOME_OVERRIDE`, or purely stateless in-memory operation in read-only containers

**Testing**: `cargo test` (unit tests embedded in `src/**` + full router/mock-upstream integration tests in `tests/`)

**Target Platform**: Linux & macOS developer workstations (`127.0.0.1`) and locked-down Linux containers / Kubernetes Pods (`0.0.0.0`, `runAsNonRoot`, `readOnlyRootFilesystem`, mounted `Secret` volumes)

**Project Type**: CLI & HTTP reverse-proxy web service (`copilot-api-proxy`)

**Performance Goals**: Sub-millisecond proxy overhead on passthrough routes; `<1 ms` local response on `/healthz`, `/readyz`, and intercepted LiteLLM health probes; zero full-body re-serialization on generic OpenAI/Responses streaming passthrough

**Constraints**: Default `32 MiB` configurable request & decompression body cap (supporting `1M`-token context + multimodal payloads without OOM); at most 1 upstream token re-exchange retry per failed request; zero outbound calls to third-party management clouds by default; zero panics when user home/cache directories do not exist

**Scale/Scope**: ~16 source modules in a single Rust crate; serves local coding agents (OpenCode, Claude Code, Amp, Droid) and upstream **LiteLLM `v1.110.4`** gateway deployments in Kubernetes (Helm/ArgoCD/Operator artifacts deferred to next phase)

## Constitution Check

*GATE: Must pass before Phase 0 research. Re-check after Phase 1 design.*

Note: `.specify/memory/constitution.md` is currently an unpopulated template (`[PROJECT_NAME] Constitution`). Project governance and architectural invariants are defined in `AGENTS.md` and verified below:

| Architectural Principle (`AGENTS.md` & Spec) | Pre-Research Check | Post-Design Re-Check |
|----------------------------------------------|--------------------|----------------------|
| **1. Raw-byte passthrough default on OpenAI/Responses routes** | PASS — `/v1/chat/completions`, `/v1/responses`, `/v1/embeddings` forward raw bytes unchanged unless matched by a local synthetic health probe. | PASS — Confirmed in `contracts/http-endpoints.md`; named Responses SSE streams are never rewritten or suffixed with `[DONE]`. |
| **2. Explicit route ownership (`server.rs`, `api.rs`, `amp/`, `droid/`)** | PASS — Route split preserved; root `/v1` normalization and `/healthz` + `/readyz` stay in `server.rs`. | PASS — Security middleware wraps router cleanly in `src/security.rs` without blurring Amp/Droid module boundaries. |
| **3. Minimal request inspection** | PASS — Body inspection remains limited to initiator/vision classification, native Claude field/beta adaptation, and non-streaming `<=16`-token LiteLLM probe check. | PASS — Streaming and large payloads skip unnecessary rewriting. |
| **4. Strict local/fallback isolation (no surprise upstream leaks)** | PASS — Cloud fallbacks (`ampcode.com`, `api.factory.ai`) and Amp GitHub bridge become opt-in with strict allowlists and credential stripping. | PASS — Confirmed in `contracts/http-endpoints.md` and `contracts/upstream-copilot.md`. |
| **5. Zero new external dependency bloat** | PASS — All crypto-safe constant-time comparisons, path confinement, and middleware use Rust `std` + existing `axum`/`tower`/`reqwest`. | PASS — `Cargo.toml` requires no new runtime dependencies. |

## Project Structure

### Documentation (this feature)

```text
specs/001-fix-copilot-security-compat/
├── plan.md                          # This file (/speckit.plan output)
├── research.md                      # Phase 0 research & technical decisions
├── data-model.md                    # Phase 1 domain & configuration models
├── quickstart.md                    # Phase 1 verification & LiteLLM v1.110.4 guide
├── contracts/
│   ├── cli-and-env.md               # CLI flags, env vars & K8s Secret precedence
│   ├── http-endpoints.md            # Inbound routes, auth, probes & error contracts
│   └── upstream-copilot.md          # Outbound GitHub/CAPI headers, retries & sanitizers
└── tasks.md                         # Phase 2 output (/speckit.tasks - created next)
```

### Source Code (repository root)

```text
src/
├── main.rs                          # CLI flags (--api-key, --max-body-mb, cloud opt-ins, startup bind guard)
├── lib.rs                           # Crate module exports (adds security, health_probe)
├── config.rs                        # Credential precedence, atomic 0600 writes, container-safe optional dirs, SafeStorageIdentifier
├── security.rs                      # [NEW] Origin/Host DNS-rebinding guard, uniform Bearer/x-api-key auth, protocol error shaping
├── health_probe.rs                  # [NEW] /healthz, /readyz & zero-quota LiteLLM v1.110.4 synthetic probe interceptor
├── auth.rs                          # ClientIdentityProfile, /v2/token integration header, expires_at + health/revocation state
├── proxy.rs                         # 401 + revoked-403 single-retry, extra_headers support, /v1/usage allowlist sanitizer
├── initiator.rs                     # Strict final-turn X-Initiator across Chat, Responses (role-less tool items) & Claude
├── claude.rs                        # Native /v1/messages beta allowlist filter, stream_options/citations sanitizer, 529 mapping
├── gemini.rs                        # Final-turn Gemini initiator classification (model / functionResponse)
├── llm.rs                           # Shared handlers wired with LiteLLM probe check & native Claude header forwarding
├── server.rs                        # /healthz, /readyz, /v1 + /v1/v1 + root LLM route normalization, configurable body limit
├── api.rs                           # Top-level /api/* dispatcher
├── amp/
│   ├── mod.rs                       # Opt-in --enable-amp-cloud gate & strict auth/cookie stripping
│   └── local.rs                     # SafeStorageIdentifier path confinement, bounded gzip, AMP_GITHUB_TOKEN read-only allowlist
├── droid/
│   ├── mod.rs                       # Opt-in --enable-droid-cloud gate & non-Factory auth/cookie stripping
│   └── local.rs                     # Container-safe factory_home fallback & session ID validation
├── token_counter.rs                 # Local token estimation
├── error.rs                         # Error types
└── web_backend/                     # Pluggable search backends

tests/
├── security_hardening.rs            # [NEW] Integration tests: Origin/Host, uniform auth, path traversal, github-proxy, usage PII
└── litellm_and_copilot_compat.rs    # [NEW] Integration tests: /v1 aliases, 401/403 refresh, Claude betas/529, Responses initiator, probes
```

**Structure Decision**: Retain the existing single-crate Rust layout under `src/`, adding two focused modules (`src/security.rs` for inbound HTTP security middleware and `src/health_probe.rs` for `/healthz`, `/readyz`, and LiteLLM `v1.110.4` synthetic probe interception) plus dedicated black-box router integration test suites under `tests/`.

## Complexity Tracking

> No Constitution Check violations occurred. All changes fit within the existing single-crate architecture with zero new external dependencies.
