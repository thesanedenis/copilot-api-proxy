---

description: "Task list for Upstream Copilot Compatibility & Credential Security Hardening"
---

# Tasks: Upstream Copilot Compatibility & Credential Security Hardening

**Input**: Design documents from `/specs/001-fix-copilot-security-compat/`

**Prerequisites**: [plan.md](./plan.md) (required), [spec.md](./spec.md) (required for user stories), [research.md](./research.md), [data-model.md](./data-model.md), [contracts/](./contracts/), [quickstart.md](./quickstart.md)

**Tests**: Included — unit and router integration tests verify every security boundary, upstream CAPI wire contract, and LiteLLM `v1.110.4` compatibility requirement (`SC-001`–`SC-007`).

**Organization**: Tasks are grouped by user story (`US1`–`US4`) to enable independent implementation, verification, and incremental delivery.

## Format: `[ID] [P?] [Story] Description`

- **[P]**: Can run in parallel (different files, no dependencies on incomplete tasks in the same phase)
- **[Story]**: Which user story this task belongs to (`[US1]`, `[US2]`, `[US3]`, `[US4]`)
- Exact repository file paths are included in every task description

---

## Phase 1: Setup (Module Scaffolding & CLI Surface)

**Purpose**: Register new modules, expose CLI/environment configuration flags, and make user-directory resolution container-safe.

- [X] T001 Export `pub mod security;` and `pub mod health_probe;` in `src/lib.rs` and create initial module skeletons in `src/security.rs` and `src/health_probe.rs`
- [X] T002 Add CLI flags and environment bindings (`--api-key` / `PROXY_API_KEY`, `--max-body-mb` / `MAX_BODY_SIZE_MB`, `--enable-amp-cloud` / `ENABLE_AMP_CLOUD`, `--enable-droid-cloud` / `ENABLE_DROID_CLOUD`, `--allow-unauthenticated-network` / `ALLOW_UNAUTHENTICATED_NETWORK`, `--disable-litellm-probe-intercept` / `DISABLE_LITELLM_PROBE_INTERCEPT`) in `src/main.rs`
- [X] T003 [P] Replace `.expect("No home directory")` and `.expect("No cache directory")` panics with optional path helpers and env overrides (`COPILOT_DEVICE_ID`, `COPILOT_MACHINE_ID`) in `src/config.rs` so identifier loading "NEVER panics if dirs::home_dir() or dirs::cache_dir() returns None or if disk write fails on a read-only container root filesystem; falls back silently to an in-memory UUID v4 for the process lifetime"

---

## Phase 2: Foundational (Blocking Prerequisites)

**Purpose**: Core security policy config, shared upstream client identity profile, storage-path validation primitive, and `AppState` wiring required before story phases.

**⚠️ CRITICAL**: Complete this phase before starting User Story phases (`US1`–`US4`).

- [X] T004 Implement `SecurityPolicyConfig` in `src/security.rs` enforcing constraints: `is_loopback_bind` ("Derived from --host (127.0.0.0/8, ::1, localhost)"), `proxy_api_key` ("--api-key → PROXY_API_KEY → PROXY_API_KEY_FILE → ANTHROPIC_API_KEY"), `allow_unauthenticated_network` ("default false"), `max_body_bytes` ("default 32 * 1024 * 1024"), `enable_amp_cloud` ("default false"), `enable_droid_cloud` ("default false"), `amp_github_token` ("AMP_GITHUB_TOKEN → AMP_GITHUB_TOKEN_FILE (default None)"), `intercept_litellm_probes` ("default true"), and startup gate "`!is_loopback_bind && proxy_api_key.is_none() && !allow_unauthenticated_network` ⇒ Startup Error (`Error::Config`)"
- [X] T005 [P] Implement `ClientIdentityProfile` in `src/auth.rs` with defaults `integration_id = "vscode-chat"`, `editor_version = "vscode/1.115.0"` (`COPILOT_EDITOR_VERSION`), `plugin_version = "copilot-chat/0.44.0"` (`COPILOT_PLUGIN_VERSION`), `user_agent = "GitHubCopilotChat/0.44.0"` ("Derived from plugin_version if overridden"), and `api_version = "2026-08-01"` (`COPILOT_API_VERSION`), plus custom redacted `Debug` implementations on credential structs
- [X] T006 [P] Implement `SafeStorageIdentifier` and `resolve_confined_json_path(base_dir, id)` in `src/config.rs` enforcing constraints: "Length 1..=128 bytes", "Every byte satisfies `b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')`", "Must NOT equal `.` or `..`, and must NOT contain `..` path segments, `'/'`, `'\\'`, or `'\0'`", "`path.parent() == Some(base_dir)`", and "`symlink_metadata(&path)?.file_type().is_symlink()` must be `false`"
- [X] T007 Thread `SecurityPolicyConfig` into `AppState::new`, `LocalAmpState::new`, `LocalDroidState::new`, and `run_server` startup bind validation in `src/server.rs`, `src/amp/local.rs`, `src/droid/local.rs`, and `src/main.rs`

**Checkpoint**: Foundation ready — User Stories `US1`–`US4` can now be implemented and verified.

---

## Phase 3: User Story 1 - Protect Local Credentials, Secret Files, and Loopback Endpoints (Priority: P1) 🎯 MVP

**Goal**: Close all local/browser/container credential-theft and arbitrary file-access vectors while exposing container-ready health probes and sanitized usage output.

**Independent Test**: Start the proxy in local and simulated read-only container modes; verify path-traversal (`../secrets`), gzip bombs, browser `Origin` requests, foreign `Host` DNS-rebinding requests, unauthenticated functional calls (when key is set), and `/api/internal/github-proxy/copilot_internal/v2/token` are all rejected, `/healthz` and `/readyz` answer unauthenticated, `github_token` is created atomically with `0600`, and `/v1/usage` strips all personal/org fields.

### Implementation for User Story 1

- [X] T008 [P] [US1] Update `ensure_token_dir` and `write_token` in `src/config.rs` so "parent dir MUST have mode 0700 and temp file MUST be created with 0600 before atomic rename" (`OpenOptionsExt::mode(0o600)` + `sync_all` + `fs::rename`)
- [X] T009 [P] [US1] Implement Axum security middleware in `src/security.rs` enforcing global `Origin` / `Sec-Fetch-Site: cross-site` `403` rejection, loopback `Host` allowlist (`localhost`, `127.*`, `::1`, `[::1]`), `/healthz` & `/readyz` probe bypass, and constant-time uniform proxy access-key validation (`Authorization: Bearer`, `x-api-key`, `x-goog-api-key`) with Anthropic, Gemini, and OpenAI `401` error envelopes
- [X] T010 [P] [US1] Implement `GET /healthz` (`200 {"status":"ok"}`) and `GET /readyz` (`200 {"status":"ready"}` vs `503 {"status":"not_ready","reason":"copilot_session_unavailable"}`) handlers in `src/health_probe.rs`
- [X] T011 [P] [US1] Enforce `resolve_confined_json_path` across `getThread`, `uploadThread`, `setThreadMeta`, `archiveThread`, `deleteThread`, `/api/threads/{id}.md`, and label helpers, and bound `maybe_decompress` with `Read::take(max_body_bytes + 1)` returning `413 Payload Too Large` on overflow in `src/amp/local.rs`
- [X] T012 [US1] Lock down `github_token()`, `handle_direct_github_auth_status`, `github-auth-status` RPC, and `handle_github_proxy` in `src/amp/local.rs` to use `SecurityPolicyConfig.amp_github_token` only (never the Copilot token), disable redirects (`redirect::Policy::none()`), allow only `Method::GET | Method::HEAD` on `repos/{owner}/{repo}` and `search/{code|issues|repositories|commits}`, and return `403 Forbidden` for `copilot_internal/*`, `user*`, `orgs/*`, `graphql`, traversal encodings, and write methods
- [X] T013 [P] [US1] Update `resolve_factory_home` for missing-`HOME` container safety and validate session IDs via `SafeStorageIdentifier` in `handle_update_title` and `handle_mission_metadata` in `src/droid/local.rs`
- [X] T014 [P] [US1] Implement `SanitizedUsageSnapshot` deserialization/serialization in `src/proxy.rs` retaining only allowlisted fields (`copilot_plan`, `access_type_sku`, `chat_enabled`, `token_based_billing`, `quota_reset_date`, `quota_reset_date_utc`, `limited_user_reset_date`, `quota_snapshots`, `limited_user_quotas`, `monthly_quotas`) and stripping `login`, `organization_login_list`, `organization_list`, `billable_owner`, `analytics_tracking_id`, `endpoints`, and `is_staff`
- [X] T015 [US1] Wire security middleware, `/healthz`, `/readyz`, sanitized `/v1/usage`, configurable `RequestBodyLimitLayer::new(max_body_bytes)`, and unified auth (removing legacy single-route `validate_anthropic_headers` divergence) in `src/server.rs` and `src/llm.rs`
- [X] T016 [US1] Create router integration tests covering path-traversal blocking, gzip decompression limit, `Origin`/`Host` rejection, uniform `Bearer`/`x-api-key` auth across Anthropic/Gemini/OpenAI envelopes, `/healthz` & `/readyz` unauthenticated probes, GitHub bridge lockdown, missing-`HOME` startup, and `/v1/usage` PII redaction in `tests/security_hardening.rs`

**Checkpoint**: User Story 1 is complete and independently verifiable as the security MVP (`SC-001`, `SC-006`).

---

## Phase 4: User Story 2 - Maintain Uninterrupted Upstream Provider Compatibility and Full Model Access (Priority: P1)

**Goal**: Align token exchange and runtime wire contracts with late-2026 GitHub Copilot CAPI rules and enable full multi-protocol operation (including zero-quota health probes) behind LiteLLM `v1.110.4`.

**Independent Test**: Against a mock upstream Copilot server, verify `/copilot_internal/v2/token` sends `Copilot-Integration-Id: vscode-chat` and `x-github-api-version: 2026-08-01`, mid-session `401` and revoked-token `403` trigger exactly 1 token refresh + retry (while policy `403` returns without retry storm), native `/v1/messages` filters `anthropic-beta`, strips `stream_options`/`citations`/`context_management` and preserves `529 overloaded_error`, `/v1` + `/v1/v1` + root aliases resolve identically, and LiteLLM `v1.110.4` health probes return local `200`/`503` with 0 upstream inference calls.

### Implementation for User Story 2

- [X] T017 [P] [US2] Update `exchange_token`, `TokenExchangeResponse`, and `TokenManager` in `src/auth.rs` to send `ClientIdentityProfile` headers (including `copilot-integration-id: vscode-chat` and `x-github-api-version: 2026-08-01`), compute `refresh_at` as "now + min(refresh_in, expires_in) - 60, min 1s" and `expires_at` ("expires_at from exchange response, or now + refresh_in"), and expose `is_healthy()` ("returns true iff state is Some and SystemTime::now() < expires_at") and `ensure_healthy()`
- [X] T018 [US2] Update `ProxyClient` in `src/proxy.rs` to apply `ClientIdentityProfile` on `/copilot_internal/user` and CAPI requests, accept `extra_headers: Option<&HeaderMap>`, omit `X-Initiator` when `initiator.is_none()`, and trigger single synchronized `force_refresh(&token)` + replay on both `401 Unauthorized` and session-revoked `403 Forbidden` (skipping replay on explicit quota/entitlement/policy JSON `403` errors)
- [X] T019 [P] [US2] Add `build_native_claude_upstream_headers` (defaulting `anthropic-version: 2023-06-01` and filtering `anthropic-beta` against Copilot allowlist + `COPILOT_ALLOWED_ANTHROPIC_BETAS`), `sanitize_native_claude_body` (stripping `stream_options`, `citations`, `context_management` and flattening mixed `search_result` arrays in `tool_result.content`), and `StatusCode::from_u16(529)` → `"overloaded_error"` mapping in `src/claude.rs`
- [X] T020 [P] [US2] Implement `HealthProbeIntercept` in `src/health_probe.rs` matching `ExplicitHeader` ("`x-litellm-health-check` or `x-copilot-health-probe` equals `\"1\"` / `\"true\"`") and `LiteLlmSignature` ("`intercept_litellm_probes == true`, `stream == false`, no `tools`/`functions`, explicit output cap `1..=16`, and single `user` turn with trimmed text in `{\"Hey how's it going?\", \"Hey, how's it going?\", \"What's 1 + 1?\", \"test from litellm\", \"ping\"}`"), returning protocol-valid `OpenAiChat`, `OpenAiResponses`, or `AnthropicMessages` `200 OK` payloads when `TokenManager::ensure_healthy()` succeeds and `503` error envelopes when unhealthy
- [X] T021 [US2] Integrate `HealthProbeIntercept` and native Claude header/body sanitization into `handle_openai_passthrough`, `handle_anthropic_compat`, and Amp Anthropic handlers in `src/llm.rs` and `src/amp/mod.rs`
- [X] T022 [US2] Add LiteLLM `v1.110.4` base-URL prefix normalization in `src/server.rs` supporting `/v1/{*path}`, `/v1/v1/{*path}`, and root aliases (`/chat/completions`, `/responses`, `/embeddings`, `/models`, `/messages`, `/messages/count_tokens`, `/usage`) while preserving raw Responses SSE streams without `[DONE]`
- [X] T023 [US2] Create integration tests in `tests/litellm_and_copilot_compat.rs` verifying token-exchange headers, `2026-08-01` version propagation, `401` + revoked-`403` single-retry recovery, policy-`403` non-retry, native Claude beta allowlisting/`stream_options` removal/`529` passthrough, `/v1` + `/v1/v1` + root route aliases, Responses named-SSE preservation, and zero-quota LiteLLM `v1.110.4` health-probe interception (including normal human greeting non-interception)

**Checkpoint**: User Stories 1 and 2 are complete (`SC-003`, `SC-004`, `SC-007`).

---

## Phase 5: User Story 3 - Enforce Accurate Turn Attribution to Protect Account Standing and Quota (Priority: P2)

**Goal**: Determine `X-Initiator` strictly from the active/final turn across all four protocol surfaces, removing legacy conversation-wide sticky mode while recognizing all tool-loop and verified subagent turns.

**Independent Test**: Run unit and router tests across Chat Completions, Responses API, Anthropic Messages, and Gemini Native requests verifying `[user, assistant, user("new prompt")]` resolves to `"user"`, while final `assistant`/`tool` messages, role-less Responses tool items (`function_call_output`, `mcp_call`, `reasoning`, etc.), `tool_result` user blocks, Gemini `functionResponse` parts, and first-turn Factory/Amp subagent prompts resolve to `"agent"`.

### Implementation for User Story 3

- [X] T024 [P] [US3] Refactor `infer_initiator_claude`, `analyze_openai_chat_completions`, and `analyze_openai_responses` in `src/initiator.rs` to inspect only the active/final non-system turn—classifying role-less Responses agent `type` items (`["function_call", "function_call_output", "custom_tool_call", "custom_tool_call_output", "mcp_call", "mcp_approval_response", "reasoning", "computer_call", "computer_call_output", "local_shell_call", "local_shell_call_output"]`), `assistant`/`tool`/`function` roles, synthetic `tool_result` user messages, and first-turn verified Factory/Amp subagents as `"agent"`, and genuine human prompts as `"user"` (removing sticky mode completely)
- [X] T025 [P] [US3] Update `convert_gemini_request` in `src/gemini.rs` to classify `initiator` strictly from the final `contents` entry (`role == "model"` or `parts` containing `"functionResponse"` → `"agent"`, otherwise `"user"`)
- [X] T026 [US3] Update and expand unit/integration tests for strict per-turn attribution across Chat, Responses (all role-less tool item types), Anthropic Messages (pure `tool_result`, mixed `tool_result` + reminder, and genuine follow-up `user` turn), Gemini `functionResponse`, and Factory/Amp subagents in `src/initiator.rs`, `src/claude.rs`, `src/gemini.rs`, and `tests/litellm_and_copilot_compat.rs`

**Checkpoint**: User Story 3 is complete (`SC-005`).

---

## Phase 6: User Story 4 - Prevent Credential Leaks to Third-Party Services and Ambient Token Collisions (Priority: P3)

**Goal**: Prevent accidental forwarding of proxy/client secrets and cookies to external Amp/Factory clouds, block external cloud egress by default, and isolate Copilot credential loading from ambient `GITHUB_TOKEN` collisions.

**Independent Test**: Start the proxy with both a saved Copilot token and an invalid ambient `GITHUB_TOKEN=ghp_dummy` and verify startup succeeds using the saved token; send unmatched `/api/*` and `/threads` requests with default flags and verify `0` outbound cloud calls (`501` local error); enable `--enable-amp-cloud` / `--enable-droid-cloud` against a mock upstream and verify proxy access keys, cookies, and non-target auth headers are stripped.

### Implementation for User Story 4

- [X] T027 [P] [US4] Implement `AccountCredentialSource` in `src/config.rs` and wire diagnostic error context in `src/auth.rs` enforcing strict order `Enum { CopilotEnv, CopilotSecretFile, SavedDeviceFile, AmbientGithubEnv }` ("Non-empty trimmed string; never logged or returned in HTTP responses") with clear hint when `AmbientGithubEnv` fails `/copilot_internal/v2/token` exchange
- [X] T028 [P] [US4] Gate `AmpManagementProxy` upstream forwarding and browser redirects in `src/amp/mod.rs` behind `SecurityPolicyConfig.enable_amp_cloud` (returning local `501 external_cloud_disabled` when `false`), and strip `cookie`, `set-cookie`, `proxy-authorization`, `x-goog-api-key`, configured proxy access secret, and inbound `authorization` / `x-api-key` when no upstream Amp key is resolved
- [X] T029 [P] [US4] Gate `DroidManagementProxy` upstream forwarding in `src/droid/mod.rs` behind `SecurityPolicyConfig.enable_droid_cloud` (returning local `501 external_cloud_disabled` when `false`), and strip `cookie`, `set-cookie`, `proxy-authorization`, `x-goog-api-key`, configured proxy access secret, and inbound `authorization` / `x-api-key` whenever `x-factory-client` header is absent
- [X] T030 [US4] Add unit and integration tests for 4-step credential precedence (`COPILOT_GITHUB_TOKEN` → `COPILOT_GITHUB_TOKEN_FILE` → saved token → `GITHUB_TOKEN`), default `501` cloud-egress blocking, and outbound secret/cookie stripping under `--enable-amp-cloud` / `--enable-droid-cloud` in `src/config.rs` and `tests/security_hardening.rs`

**Checkpoint**: All four user stories (`US1`–`US4`) are complete (`SC-002`, `SC-006`).

---

## Phase 7: Polish & Cross-Cutting Concerns

**Purpose**: Synchronize repository documentation (`FR-014`) and execute full end-to-end validation.

- [X] T031 [P] Update architecture, header constants (`vscode/1.115.0`, `copilot-chat/0.44.0`, `2026-08-01`), strict per-turn initiator documentation, and opt-in cloud routing notes in `AGENTS.md` and `CLAUDE.md`
- [X] T032 [P] Update user documentation with credential precedence (`COPILOT_GITHUB_TOKEN` / `COPILOT_GITHUB_TOKEN_FILE`), local/Kubernetes security flags (`--api-key`, `/healthz`, `/readyz`, `--max-body-mb`), and the reference **LiteLLM `v1.110.4`** `config.yaml` setup in `README.md`
- [X] T033 Run full test suite (`cargo test`) and verify all scenarios in `specs/001-fix-copilot-security-compat/quickstart.md`

---

## Dependencies & Execution Order

### Phase Dependencies

- **Phase 1: Setup (`T001`–`T003`)**: Starts immediately.
- **Phase 2: Foundational (`T004`–`T007`)**: Depends on Phase 1 — **blocks** all User Story phases.
- **Phase 3: User Story 1 (`T008`–`T016`, P1 MVP)**: Depends on Phase 2; independent of `US2`–`US4`.
- **Phase 4: User Story 2 (`T017`–`T023`, P1)**: Depends on Phase 2 (`T018`/`T022` touch `proxy.rs`/`server.rs`, so run sequentially after or coordinate merges with `T014`/`T015`).
- **Phase 5: User Story 3 (`T024`–`T026`, P2)**: Depends on Phase 2; `src/initiator.rs` and `src/gemini.rs` are fully independent of `US1`, `US2`, and `US4` and can proceed in parallel right after Phase 2!
- **Phase 6: User Story 4 (`T027`–`T030`, P3)**: Depends on Phase 2; `src/amp/mod.rs` and `src/droid/mod.rs` cloud gates can proceed in parallel with `US2` and `US3`.
- **Phase 7: Polish (`T031`–`T033`)**: Depends on completion of `US1`–`US4`.

### User Story Dependency Graph

```text
Phase 1 (Setup: T001-T003)
   │
   ▼
Phase 2 (Foundational: T004-T007)
   ├──► Phase 3: US1 Local/Container Credential & Endpoint Security (P1 MVP)
   ├──► Phase 4: US2 Upstream Copilot CAPI & LiteLLM v1.110.4 Compatibility (P1)
   ├──► Phase 5: US3 Strict Per-Turn Attribution Across All Surfaces (P2)
   └──► Phase 6: US4 Cloud Egress Gate, Header Stripping & Token Precedence (P3)
            │
            ▼
       Phase 7 (Docs & Quickstart Validation: T031-T033)
```

---

## Parallel Execution Examples

### Parallel Example: Foundational Phase (Phase 2)

```text
Task T004: Implement SecurityPolicyConfig in src/security.rs
Task T005: Implement ClientIdentityProfile in src/auth.rs
Task T006: Implement SafeStorageIdentifier in src/config.rs
```

### Parallel Example: User Story 1 (Phase 3)

```text
Task T008: Atomic 0600 write_token in src/config.rs
Task T009: Origin/Host & uniform API-key middleware in src/security.rs
Task T010: /healthz and /readyz handlers in src/health_probe.rs
Task T011: Thread ID confinement & bounded gzip in src/amp/local.rs
Task T013: Session ID validation & container-safe home in src/droid/local.rs
Task T014: SanitizedUsageSnapshot in src/proxy.rs
```

### Parallel Example: User Story 2 (Phase 4)

```text
Task T017: TokenExchangeResponse expires_at + vscode-chat header in src/auth.rs
Task T019: Native Claude beta filter, stream_options sanitizer & 529 mapping in src/claude.rs
Task T020: LiteLLM v1.110.4 zero-quota HealthProbeIntercept in src/health_probe.rs
```

### Parallel Example: User Story 3 & User Story 4 (Phases 5 & 6)

```text
Task T024: Final-turn X-Initiator for Chat, Responses & Claude in src/initiator.rs
Task T025: Final-turn Gemini initiator in src/gemini.rs
Task T028: Amp cloud opt-in gate & header/cookie stripping in src/amp/mod.rs
Task T029: Droid cloud opt-in gate & header/cookie stripping in src/droid/mod.rs
```

---

## Implementation Strategy

### MVP First (User Story 1 Only)

1. Complete **Phase 1: Setup** (`T001`–`T003`)
2. Complete **Phase 2: Foundational** (`T004`–`T007`)
3. Complete **Phase 3: User Story 1** (`T008`–`T016`)
4. **STOP and VALIDATE**: Run `cargo test --test security_hardening` to confirm all local/browser/container credential compromises are closed (`SC-001`, `SC-006`).

### Incremental Delivery

1. **Foundation (`T001`–`T007`)** → Shared identity, security config, and path confinement primitives ready.
2. **Security MVP (`US1`, `T008`–`T016`)** → Safe for local workstation and locked-down Kubernetes Pod binds (`0.0.0.0` + `/healthz` + `/readyz`).
3. **Copilot & LiteLLM `v1.110.4` Compatibility (`US2`, `T017`–`T023`)** → Unlocks `1M` context, multimodal models, `403` token recovery, native Claude betas/`529`, `/v1` normalization, and zero-quota LiteLLM health checks.
4. **Compliant Turn Attribution (`US3`, `T024`–`T026`)** → Eliminates sticky-initiator account risk while keeping Responses/Anthropic/Gemini tool loops quota-free.
5. **Cloud Egress & Token Hygiene (`US4`, `T027`–`T030`) + Docs (`T031`–`T033`)** → Zero surprise third-party cloud traffic, zero ambient `GITHUB_TOKEN` startup failures, and updated operator guides.
