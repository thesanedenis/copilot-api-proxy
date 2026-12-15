# Contract: Upstream GitHub & Copilot Wire Protocol

**Feature**: `001-fix-copilot-security-compat`  
**Date**: 2026-12-15

---

## 1. Session Token Exchange (`GET https://api.github.com/copilot_internal/v2/token`) (`FR-001`, `FR-002`)

**Required Outbound Headers**:
```http
Authorization: token <account_github_token>
Accept: application/json
copilot-integration-id: vscode-chat
editor-version: vscode/1.115.0
editor-plugin-version: copilot-chat/0.44.0
user-agent: GitHubCopilotChat/0.44.0
x-github-api-version: 2026-08-01
```

**Expected Response Fields**:
- `token`: short-lived bearer credential
- `refresh_in`: seconds until proactive refresh
- `expires_at` *(optional)*: unix epoch seconds of hard expiry
- `endpoints.api` *(optional)*: plan-specific CAPI base URL (`https://api.individual.githubcopilot.com`, `https://api.business.githubcopilot.com`, `https://api.enterprise.githubcopilot.com`)

---

## 2. Upstream CAPI Runtime Requests (`{api_base}/{path}`) (`FR-001`–`FR-005`)

**Standard Outbound Headers**:
```http
Authorization: Bearer <copilot_session_token>
copilot-integration-id: vscode-chat
editor-version: vscode/1.115.0
editor-plugin-version: copilot-chat/0.44.0
user-agent: GitHubCopilotChat/0.44.0
x-github-api-version: 2026-08-01
openai-intent: conversation-agent
editor-device-id: <device_uuid>
vscode-machineid: <machine_uuid>
vscode-sessionid: <session_uuid>
x-request-id: <per_request_uuid>
X-Initiator: user | agent          (set on inference calls; omitted on /models, /embeddings, /v1/messages/count_tokens)
Copilot-Vision-Request: true       (included iff is_vision == true)
```

### 2.1. Revocation & Expiry Recovery (`FR-003`)

When an upstream CAPI request returns:
- `401 Unauthorized`, OR
- `403 Forbidden` where the response body is empty or does not match an explicit non-auth business error (`quota`, `rate_limit`, `model_not_supported`, `policy`),

`ProxyClient` calls `TokenManager::force_refresh(&used_token)` once and replays the request **at most once** with the refreshed token and `api_base`.

---

## 3. Native Claude `/v1/messages` Passthrough Contract (`FR-004`)

### 3.1. Additional Forwarded Headers
- `anthropic-version`: preserved from caller if present, otherwise defaulted to `2023-06-01`.
- `anthropic-beta`: parsed from caller headers (comma-separated and multi-header), filtered against the Copilot-supported allowlist:
  - `interleaved-thinking-2025-05-14`
  - `prompt-caching-2024-07-31`
  - `token-efficient-tools-2025-02-19`
  - `per-turn-control-2026-07-01`
  - `mid-conversation-output-config-2026-07-01`
  - `advanced-tool-use-2025-11-20`
  - `effort-2025-11-24`
  - `redact-thinking-2026-02-12`
  - `files-api-2025-04-14`
  - plus any entries configured in `COPILOT_ALLOWED_ANTHROPIC_BETAS`.
  - Unsupported values (e.g., `context-1m-*`, `computer-*`, `output-128k-*`, `message-threads-*`) are dropped before forwarding.

### 3.2. Body Sanitization Pipeline (in order)
1. Remap deprecated model aliases (`claude-opus-4.6` → `claude-opus-4.7`) and normalize `thinking.type: "enabled"` → `"adaptive"` + clamped `output_config.effort`.
2. Strip gateway-injected OpenAI-only or Copilot-rejected top-level fields: `stream_options`, `citations`, `context_management`.
3. Merge mixed `tool_result` + `text` content blocks in `user` messages (`merge_tool_result_blocks`) and flatten mixed `search_result` + non-`search_result` blocks inside `tool_result.content`.

---

## 4. Per-Turn `X-Initiator` Decision Matrix (`FR-005`)

| Surface | Final Turn Shape | Resolved `X-Initiator` |
|---------|------------------|------------------------|
| Chat Completions | `[user]` | `user` |
| Chat Completions | `[user, assistant, user("new human prompt")]` | `user` |
| Chat Completions | `[user, assistant(tool_calls), tool]` | `agent` |
| Chat Completions | `[user]` with `x-factory-client` + worker/task marker | `agent` |
| Chat Completions | `[system(Oracle), user]` with `x-amp-thread-id` | `agent` |
| Responses API | `input: "Hello"` or `input: [{role:"user", content:"Hello"}]` | `user` |
| Responses API | `input: [..., {role:"assistant",...}, {role:"user", content:"Next question"}]` | `user` |
| Responses API | `input: [..., {type:"function_call",...}, {type:"function_call_output",...}]` | `agent` |
| Responses API | `input: [{type:"function_call_output",...}]` (continuation) | `agent` |
| Responses API | `input: [..., {type:"mcp_call" \| "reasoning" \| "custom_tool_call_output"}]` | `agent` |
| Anthropic Messages | `messages: [..., {role:"assistant",...}, {role:"user", content:"Next question"}]` | `user` |
| Anthropic Messages | `messages: [..., {role:"assistant",...}, {role:"user", content:[{type:"tool_result",...}]}]` | `agent` |
| Gemini Native | `contents: [..., {role:"model",...}, {role:"user", parts:[{text:"Next question"}]}]` | `user` |
| Gemini Native | `contents: [..., {role:"model",...}, {role:"user", parts:[{functionResponse:...}]}]` | `agent` |
