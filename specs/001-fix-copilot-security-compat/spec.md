# Feature Specification: Upstream Copilot Compatibility & Credential Security Hardening

**Feature Branch**: `001-fix-copilot-security-compat`

**Created**: 2026-12-15

**Status**: Draft

**Input**: User description: "проверь поменялось ли что то в github copilot провайдере  что-то может сломать работу данного приложения и скомпрометировать креды пользователя. Мы должны создать план и пофиксить все проблемы в нашем репо."

## Clarifications

### Session 2026-12-15

- Q: How should new human messages in an ongoing multi-turn conversation be attributed — strictly per-turn or with an optional legacy quota-saving toggle? → A: Strictly per-turn only (new human prompts are always user-initiated; tool/assistant continuations and verified subagents are agent-initiated), removing the legacy sticky mode entirely.
- Q: Should proxy access-key authentication be mandatory everywhere or optional on loopback while preparing the service for future cluster/operator deployment? → A: Mandatory on non-loopback binds and optional on loopback (enforced uniformly across all routes when set), with container-ready runtime behavior now (unauthenticated liveness/readiness health endpoints, mounted-file or environment secret support, and no crashes on read-only filesystems without home/cache directories); deployment charts, GitOps manifests, and cluster operator components are deferred to the next phase.
- Q: How should the local Amp GitHub helper bridge handle credentials and allowed operations? → A: Disabled by default (`authenticated: false`); enabled only when a dedicated, separate GitHub read token is explicitly configured, and restricted to an allowlist of read-only repository and search queries while blocking all internal Copilot, user-profile, and write endpoints.
- Q: Should unhandled management requests be forwarded to external Amp and Factory cloud services by default or require explicit opt-in? → A: Blocked unless explicitly opted in (never forwarding unconfigured or cluster/non-loopback traffic silently to external third-party clouds), and stripping all unrelated client authorization secrets, proxy access keys, and cookies whenever external forwarding is explicitly enabled.
- Q: What account data should the usage inspection endpoint expose to callers? → A: Sanitized plan, reset-date, and numerical quota fields only, stripping account login, organization memberships, tracking identifiers, billing-owner keys, and internal upstream endpoint URLs.
- Q: Through which protocol surfaces will LiteLLM v1.110.4 connect to this proxy as an upstream backend? → A: Full multi-protocol native backend mode for LiteLLM v1.110.4 (native Anthropic messages, OpenAI chat completions, Responses, embeddings, and model discovery), accepting both bearer and API-key authentication headers, returning protocol-appropriate error envelopes (including upstream overload status passthrough), stripping gateway-injected incompatible fields and unsupported capability flags on message routes, and normalizing version-prefix variations in base URLs.
- Q: How should the proxy handle active model health-check probes sent by LiteLLM v1.110.4? → A: Intercept synthetic LiteLLM health-check probes locally (matched via an explicit probe marker or LiteLLM's standard non-streaming minimal health-probe pattern), returning an immediate synthetic success response in the requested protocol format when the cached Copilot session credential is healthy and a service-unavailable error when unhealthy, consuming zero upstream Copilot quota and sending zero polling traffic to GitHub.

## User Scenarios & Testing *(mandatory)*

### User Story 1 - Protect Local Credentials, Secret Files, and Loopback Endpoints (Priority: P1)

A developer running the proxy on their workstation wants assurance that untrusted websites open in their browser, other local containers/processes, or crafted local client payloads cannot steal their GitHub/Copilot credentials, read or overwrite neighboring tool secret files on disk, or perform unauthorized actions on their GitHub account.

**Why this priority**: Direct credential theft, arbitrary secret-file read/write/deletion, or unauthorized actions against the user's GitHub account represent immediate, high-severity security compromises.

**Independent Test**: Can be fully tested by attempting path-traversal thread operations, cross-origin browser requests, DNS-rebinding host requests, oversized compressed payloads, and local GitHub bridge requests against internal token endpoints, verifying that every unauthorized or out-of-bounds request is rejected without exposing credentials or touching files outside the thread directory.

**Acceptance Scenarios**:

1. **Given** local management mode is enabled, **When** a caller requests to read, update, archive, export, or delete a thread using an identifier containing parent-directory traversal or path separators, **Then** the system rejects the request and accesses zero files outside the configured thread storage directory.
2. **Given** local management mode is enabled without a separate dedicated GitHub helper token, **When** a caller checks GitHub helper status or attempts to proxy requests through the local GitHub helper bridge, **Then** the bridge reports unauthenticated status and rejects proxy requests without ever using the primary Copilot account credential; when a dedicated helper token is configured, only allowlisted read-only repository and search lookups succeed while internal Copilot, user-profile, and write endpoints remain blocked.
3. **Given** the proxy is running on the user's machine, **When** a web page in a browser sends a cross-origin request or a request with an untrusted host name (such as a DNS-rebinding domain) to any proxy endpoint, **Then** the system rejects the request before processing or forwarding it.
4. **Given** the user configures a local proxy access key (or runs the proxy on a non-loopback network interface in a container), **When** an unauthenticated caller sends a request to any inference, usage, or management endpoint, **Then** the system rejects the request with an authentication error across all functional routes while still answering lightweight liveness and readiness health checks.
5. **Given** the user completes the authentication flow to save their account token, **When** the credential file is created or updated on disk, **Then** the file is created with owner-only read/write access from the moment of creation without any temporary window of broader visibility.
6. **Given** the proxy starts inside a locked-down container with a read-only root filesystem and no home or cache directory, **When** credentials are supplied via environment or a mounted secret file, **Then** the service starts cleanly using ephemeral runtime identifiers without crashing on missing user directories.

---

### User Story 2 - Maintain Uninterrupted Upstream Provider Compatibility and Full Model Access (Priority: P1)

A developer using coding agents through the proxy wants all entitled frontier and multimodal models, extended context windows, prompt caching, mid-conversation reasoning effort controls, and long-running sessions to work reliably despite recent upstream GitHub Copilot gateway enforcement changes.

**Why this priority**: Upstream gateway changes to token scoping, mid-session token revocation responses, provider version gating, and native Claude capability negotiation directly break model inference or severely degrade context limits during everyday work.

**Independent Test**: Can be fully tested by running token exchange, model catalog discovery, multimodal inference, native Claude messages with capability flags, and simulated mid-session token revocation, verifying successful completion and automatic session recovery.

**Acceptance Scenarios**:

1. **Given** a valid Copilot subscription, **When** the proxy exchanges the account token for a short-lived session credential and sends inference requests, **Then** both steps present a consistent, current client integration identity and aligned client/extension version metadata so multimodal and frontier models are authorized without integrator-scope errors.
2. **Given** an active proxy session whose cached short-lived session credential is revoked server-side before its local refresh timer elapses, **When** an upstream inference call fails with an authentication or revoked-credential rejection, **Then** the system invalidates the stale session credential, acquires a fresh session credential once, and retries the request transparently.
3. **Given** an account entitled to extended-context models, **When** a client queries available models or sends long-context requests, **Then** the proxy negotiates a current upstream provider version so full context window limits and tier metadata are exposed rather than legacy capped limits.
4. **Given** a coding client or upstream AI gateway sending native Claude message requests with capability flags and gateway-injected options, **When** the proxy forwards the request to the native messages endpoint, **Then** compatible capability negotiation metadata is preserved while gateway-injected OpenAI-only streaming options and provider-unsupported capability flags or fields are stripped so the request succeeds without validation errors.
5. **Given** LiteLLM v1.110.4 is configured with this proxy as its upstream backend (with or without a trailing version segment in `api_base`), **When** LiteLLM routes chat completions, Responses streams, native Claude messages, embeddings, or model-list discovery using either bearer or API-key headers, **Then** all routes resolve cleanly, preserve native Responses streaming framing, and return protocol-matched error envelopes (including upstream overload status codes).
6. **Given** LiteLLM v1.110.4 runs active or background model health checks against configured deployments, **When** a synthetic health-check probe reaches the proxy, **Then** the proxy answers locally based on current Copilot session-credential health (returning a valid minimal protocol response when healthy and a service-unavailable error when unhealthy) without sending upstream inference calls or consuming premium requests.

---

### User Story 3 - Enforce Accurate Turn Attribution to Protect Account Standing and Quota (Priority: P2)

A developer conducting multi-turn coding sessions wants the proxy to classify user-initiated prompts versus autonomous agent/tool follow-ups accurately according to real turn authorship, avoiding both anomalous billing-bypass patterns that risk account suspension and accidental premium-quota drain during tool loops.

**Why this priority**: Upstream provider safeguards now monitor turn-attribution anomalies and throttle suspicious agent-flagged prompts, while misclassifying tool outputs in newer response formats unnecessarily burns the user's monthly premium request allowance.

**Independent Test**: Can be fully tested by replaying multi-turn conversations containing new human follow-up messages, tool-result turns, role-less tool output items, and automated subagent invocations across all supported request formats and verifying the resulting turn classification for each request.

**Acceptance Scenarios**:

1. **Given** an existing multi-turn conversation that already contains prior assistant responses, **When** the human user submits a genuine new prompt as the latest turn, **Then** the system classifies that request as user-initiated rather than permanently forcing agent attribution for the rest of the thread.
2. **Given** an active agent tool loop in any supported format (chat completions, responses, Anthropic messages, or Gemini content), **When** the latest turn consists of tool results, role-less function/tool call outputs, or verified automated subagent/worker task prompts, **Then** the system classifies the request as agent-initiated so autonomous follow-ups do not consume additional user premium requests.

---

### User Story 4 - Prevent Credential Leaks to Third-Party Services and Ambient Token Collisions (Priority: P3)

A developer who works with multiple developer tools and environment variables wants assurance that their local access keys and cookies are never accidentally forwarded to external management servers, and that unrelated GitHub environment tokens in their shell do not break proxy startup.

**Why this priority**: Prevents silent credential leakage to third-party cloud hosts on misrouted or unconfigured management calls and eliminates a common startup failure in developer shells and CI/container environments.

**Independent Test**: Can be fully tested by sending requests bearing client auth secrets/cookies to fallback management routes without configured upstream service keys, and by starting the proxy with both a saved Copilot credential and an unrelated ambient GitHub token in the environment.

**Acceptance Scenarios**:

1. **Given** external management proxying is not explicitly enabled (such as in default cluster/container deployments or without target cloud configuration), **When** a caller hits an unhandled management route, **Then** the system rejects the request locally with zero outbound traffic to external third-party clouds; when external forwarding is explicitly enabled, inbound proxy access keys, unrelated client authorization secrets, and cookies are stripped before forwarding.
2. **Given** the user has authenticated the proxy and also has a generic GitHub token set in their shell environment for unrelated repository tools, **When** the proxy starts, **Then** it prioritizes a dedicated Copilot token configuration or its saved Copilot credential over the generic ambient variable, and reports a clear actionable message if an incompatible token is explicitly supplied.

---

### Edge Cases

- What happens when an upstream access-denied rejection is caused by genuine model entitlement denial, organization policy restriction, or exhausted quota rather than a revoked session token? The proxy MUST retry at most once after refreshing a stale session token and MUST return the upstream error directly if the refreshed token is already current or the retry also fails, preventing retry storms.
- What happens when a compressed local management payload expands to an excessive size (compression bomb)? The system MUST enforce a strict decompressed size ceiling consistent with the server's request body limit and reject oversized payloads immediately.
- What happens when the operator binds the proxy to a non-loopback network interface (such as all interfaces on a local network) without configuring a local proxy access key? The system MUST block startup unless an access key is configured or an explicit insecure-bind override is provided, and emit a prominent security warning so credentials are never exposed on a network silently.
- What happens when a final user-turn message contains both a tool result and human-authored text or system reminders? Mixed tool-result turns in automated loops MUST be handled consistently without corrupting message semantics or misattributing genuine human turns.
- What happens when a client sends an unsupported capability flag alongside supported ones on native Claude routes? Unsupported flags MUST be filtered out while preserving supported flags so the upstream provider does not reject the entire request.
- What happens when a real human sends a short greeting (such as "Hey how's it going?") during normal chat versus a synthetic LiteLLM health probe? Implicit probe matching MUST require the exact combination of non-streaming single-message LiteLLM probe text and tight probe output-token cap (or an explicit health-probe request marker), ensuring normal conversational requests are never falsely intercepted.

## Requirements *(mandatory)*

### Functional Requirements

- **FR-001**: System MUST include consistent client integration identity and aligned, up-to-date client/extension version metadata on both session-token exchange requests and all upstream Copilot requests.
- **FR-002**: System MUST declare a current upstream provider version contract on catalog, usage, and inference requests so entitled extended-context limits and billing-tier metadata are not downgraded to legacy defaults.
- **FR-003**: System MUST invalidate the cached short-lived Copilot session credential, perform at most one synchronized re-exchange, and retry the upstream request once when an inference or model-discovery call is rejected due to an expired or server-revoked session credential.
- **FR-004**: System MUST forward compatible client capability-negotiation and protocol-version metadata on native Claude message routes while filtering provider-unsupported capability flags, stripping gateway-injected OpenAI-only streaming options or unsupported payload fields, and preserving Anthropic-formatted error envelopes and upstream overload status codes.
- **FR-005**: System MUST determine user versus agent turn attribution strictly from the active/final turn of each request (treating genuine human prompts as user-initiated, and assistant/tool continuations, role-less tool-call outputs, synthetic tool-result blocks, and verified subagent worker prompts as agent-initiated), completely removing legacy sticky conversation-wide agent attribution without keeping an opt-in bypass flag.
- **FR-006**: System MUST validate all local thread and session identifiers so that file reads, writes, metadata updates, exports, and deletions are strictly confined within the configured storage directory, rejecting traversal sequences, path separators, and symbolic-link escapes.
- **FR-007**: System MUST disable the local GitHub helper bridge by default (`authenticated: false`), never reusing the primary Copilot account credential for general GitHub proxying, and MUST enable the bridge only when a separate dedicated GitHub helper token is configured—strictly allowlisting read-only repository and search lookups while blocking all internal Copilot, account/profile, and mutating endpoints.
- **FR-008**: System MUST reject cross-origin browser requests on all interfaces and MUST reject requests targeting untrusted host names when bound to loopback addresses (protecting local workstations against DNS-rebinding while allowing cluster service hostnames on authenticated non-loopback binds).
- **FR-009**: When a proxy access secret is configured, System MUST enforce authentication uniformly across all inference, usage, and management endpoints—accepting the secret via either bearer authorization or API-key headers and returning protocol-appropriate authentication error envelopes—while exposing lightweight unauthenticated liveness and readiness probe endpoints for orchestrator health checks; when binding to a non-loopback address without an access secret, System MUST block startup unless explicitly overridden by the operator.
- **FR-010**: System MUST block fallback forwarding to external third-party management clouds unless explicitly enabled by the operator, and whenever external forwarding is enabled, System MUST strip the proxy's own access secret, unrelated client authorization headers/keys, and cookies unless the credentials belong to a verified client session intended for that target service.
- **FR-011**: System MUST resolve GitHub account credentials using a precedence order that prefers an explicit Copilot-dedicated configuration (environment variable or mounted secret file path) first, then the proxy's saved device-login credential file, and only falls back to a generic ambient GitHub credential when neither is present.
- **FR-012**: System MUST create and update stored credential files atomically with owner-only read/write permissions from initial file creation, avoiding any transient world- or group-readable window.
- **FR-013**: System MUST provide a configurable maximum request body size sufficient for extended-context (1M-token) and multimodal gateway requests while enforcing a strict upper bound on decompressed request payload sizes equal to or below that configured maximum.
- **FR-014**: System MUST update project documentation and operational guidance to reflect accurate turn-attribution behavior, credential precedence, container readiness, local security controls, and a reference LiteLLM v1.110.4 backend configuration.
- **FR-015**: System MUST operate without panicking or failing when home or cache directories are absent or read-only in containerized environments, falling back to ephemeral in-memory client device and machine identifiers when disk persistence is unavailable.
- **FR-016**: System MUST sanitize usage-inspection responses to return only subscription plan tier, quota reset timestamps, and numerical quota/entitlement counters, stripping personal account usernames, organization memberships, tracking identifiers, billing-owner keys, and internal service URLs.
- **FR-017**: System MUST support LiteLLM v1.110.4 multi-protocol upstream routing across chat completions, Responses (preserving native named-event streams without appending chat-style termination markers), native Claude messages, embeddings, and model discovery, normalizing missing or duplicated version prefixes so gateway base URLs with or without a trailing version segment resolve identically.
- **FR-018**: System MUST intercept synthetic LiteLLM health-check probes locally (via an explicit probe marker or strict matching of LiteLLM's non-streaming minimal health-check probe signature), returning a minimal protocol-valid response when the proxy holds a healthy Copilot session credential and a service-unavailable error when the session credential is missing or expired, without making upstream inference requests.

### Key Entities

- **Account Credential**: Long-lived GitHub account authorization obtained by the user via device login, used exclusively to acquire short-lived session credentials and account entitlement metadata.
- **Session Credential**: Short-lived upstream Copilot credential paired with a plan-specific service endpoint and integration scope, cached in memory and refreshed on expiry or revocation.
- **Client Identity Profile**: Coordinated set of editor version, plugin version, integration identifier, and provider version metadata presented consistently across token exchange and upstream requests.
- **Turn Attribution Classification**: Per-request determination (user-initiated vs. agent-initiated) derived from the latest turn's authorship and content type to align with provider billing and anti-abuse rules.
- **Local Storage Boundary**: Sandboxed directory root for local thread and session persistence within which all file identifiers must resolve.

## Success Criteria *(mandatory)*

### Measurable Outcomes

- **SC-001**: 100% of simulated path-traversal, cross-origin browser, DNS-rebinding, and local token-exfiltration requests against a running proxy instance are rejected without exposing credentials or modifying files outside the storage directory, and usage responses expose 0 personal logins, organization memberships, or internal endpoint URLs.
- **SC-002**: 0 client authorization tokens, access keys, or cookies are transmitted to external third-party management hosts when unconfigured or unrelated credentials are supplied on fallback routes.
- **SC-003**: Upstream mid-session credential expiry or revocation recovers automatically within 1 transparent retry, restoring successful request completion without manual proxy restart or re-login.
- **SC-004**: 100% of entitled multimodal, native Claude capability-negotiated, and extended-context model requests succeed without integrator-scope rejections, legacy context-cap downgrades, or unsupported-field errors in automated verification suites.
- **SC-005**: 100% of multi-turn verification scenarios classify genuine new human prompts as user-initiated and autonomous tool-result/subagent follow-ups across all supported request formats as agent-initiated.
- **SC-006**: Proxy startup succeeds in 100% of cases where a valid saved Copilot credential exists alongside an unrelated generic GitHub credential in the user's environment, as well as in locked-down read-only container environments lacking home or cache directories.
- **SC-007**: 100% of synthetic LiteLLM v1.110.4 model health-check probes complete with 0 upstream Copilot inference requests and 0 premium quota consumption while accurately reflecting healthy versus unhealthy proxy session state for gateway failover routing.

## Assumptions

- Primary target accounts are GitHub Copilot Individual (Pro/Pro+), Business, and Enterprise subscriptions authenticating via standard GitHub accounts (whose plan-specific inference endpoints are discovered dynamically during session setup); isolated data-residency enterprise tenants with separate login hosts remain out of scope unless requested as a dedicated feature.
- Future production deployment will target cluster orchestration using declarative packaging, GitOps delivery, and a dedicated cluster operator; authoring those external deployment artifacts and operator controllers is out of scope for this feature, while making the proxy service itself container- and cluster-ready (non-loopback auth enforcement, health/readiness probes, mounted-secret support, and read-only filesystem safety) is in scope now.
- Supported CLI and IDE coding clients connect locally over loopback without sending browser cross-origin metadata, so rejecting cross-origin browser traffic and foreign loopback host names protects local users by default without disrupting existing developer workflows.
- Proxy authentication remains optional on loopback by default to preserve zero-configuration local setup, while becoming mandatory across all functional routes whenever an access secret is configured or when binding to a non-loopback network interface (unless an explicit insecure override is provided).
- Fallback forwarding of management routes to external third-party cloud services is disabled unless explicitly enabled; when explicitly enabled by the operator, client-specific management credentials are forwarded only for verified sessions of that client while proxy access secrets, unrelated keys, and cookies are stripped.
