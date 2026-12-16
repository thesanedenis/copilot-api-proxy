//! Orchestrator liveness/readiness probes (`/healthz`, `/readyz`) and zero-quota
//! local interception of synthetic LiteLLM v1.110.4 model health-check probes (`FR-009`, `FR-018`).

use crate::security::shaped_security_error;
use crate::server::AppState;
use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::Value;

/// Protocol surface targeted by a synthetic health-check probe (`FR-018`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeSurface {
    OpenAiChat,
    OpenAiResponses,
    AnthropicMessages,
}

/// How a synthetic health-check probe was identified.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeTrigger {
    ExplicitHeader,
    LiteLlmSignature,
}

/// Detected synthetic health probe (`data-model.md` §8).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HealthProbeIntercept {
    pub surface: ProbeSurface,
    pub model: String,
    pub trigger: ProbeTrigger,
}

const LITELLM_HEALTH_PROMPTS: &[&str] = &[
    "hey how's it going?",
    "hey, how's it going?",
    "what's 1 + 1?",
    "test from litellm",
    "ping",
];

/// `GET /healthz` — unauthenticated process liveness probe (`FR-009`).
pub async fn healthz_handler() -> Response {
    (StatusCode::OK, Json(serde_json::json!({ "status": "ok" }))).into_response()
}

/// `GET /readyz` — unauthenticated session readiness probe (`FR-009`).
pub async fn readyz_handler(State(state): State<AppState>) -> Response {
    if state.proxy.ensure_session_healthy().await {
        (
            StatusCode::OK,
            Json(serde_json::json!({ "status": "ready" })),
        )
            .into_response()
    } else {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({
                "status": "not_ready",
                "reason": "copilot_session_unavailable"
            })),
        )
            .into_response()
    }
}

fn has_explicit_probe_header(headers: &HeaderMap) -> bool {
    for name in ["x-litellm-health-check", "x-copilot-health-probe"] {
        if let Some(val) = headers.get(name).and_then(|v| v.to_str().ok())
            && matches!(val.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes")
        {
            return true;
        }
    }
    false
}

fn extract_single_text(content: Option<&Value>, block_types: &[&str]) -> Option<String> {
    let content = content?;
    if let Some(s) = content.as_str() {
        return Some(s.trim().to_string());
    }
    let arr = content.as_array()?;
    if arr.len() != 1 {
        return None;
    }
    let item = &arr[0];
    let kind = item.get("type").and_then(|v| v.as_str())?;
    if !block_types.contains(&kind) {
        return None;
    }
    item.get("text")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
}

fn is_empty_or_absent_array(value: &Value, key: &str) -> bool {
    match value.get(key) {
        None | Some(Value::Null) => true,
        Some(Value::Array(arr)) => arr.is_empty(),
        _ => false,
    }
}

fn matches_litellm_prompt(text: &str) -> bool {
    let normalized = text.trim().to_ascii_lowercase();
    LITELLM_HEALTH_PROMPTS.contains(&normalized.as_str())
}

/// Detect whether an inbound LLM request is a synthetic LiteLLM v1.110.4 health probe (`FR-018`).
pub fn detect_health_probe(
    surface: ProbeSurface,
    headers: &HeaderMap,
    body: &[u8],
    intercept_litellm_probes: bool,
) -> Option<HealthProbeIntercept> {
    let parsed: Option<Value> = serde_json::from_slice(body).ok();
    let model = parsed
        .as_ref()
        .and_then(|v| v.get("model"))
        .and_then(|v| v.as_str())
        .unwrap_or("copilot-healthcheck")
        .to_string();

    if has_explicit_probe_header(headers) {
        return Some(HealthProbeIntercept {
            surface,
            model,
            trigger: ProbeTrigger::ExplicitHeader,
        });
    }

    if !intercept_litellm_probes {
        return None;
    }

    let value = parsed?;
    if !value.is_object() {
        return None;
    }

    // Must be non-streaming (`stream == false` or absent) and carry no tools/functions.
    if value
        .get("stream")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
    {
        return None;
    }
    if !is_empty_or_absent_array(&value, "tools") || !is_empty_or_absent_array(&value, "functions")
    {
        return None;
    }

    match surface {
        ProbeSurface::OpenAiChat => {
            let cap = value
                .get("max_tokens")
                .or_else(|| value.get("max_completion_tokens"))
                .and_then(|v| v.as_u64())?;
            if !(1..=16).contains(&cap) {
                return None;
            }
            let msgs = value.get("messages")?.as_array()?;
            if msgs.len() != 1 || msgs[0].get("role").and_then(|v| v.as_str()) != Some("user") {
                return None;
            }
            let text = extract_single_text(msgs[0].get("content"), &["text"])?;
            if !matches_litellm_prompt(&text) {
                return None;
            }
        }
        ProbeSurface::OpenAiResponses => {
            let cap = value
                .get("max_output_tokens")
                .or_else(|| value.get("max_tokens"))
                .and_then(|v| v.as_u64())?;
            if !(1..=16).contains(&cap) {
                return None;
            }
            let input = value.get("input")?;
            let text = if let Some(s) = input.as_str() {
                s.trim().to_string()
            } else if let Some(items) = input.as_array() {
                if items.len() != 1
                    || items[0].get("role").and_then(|v| v.as_str()) != Some("user")
                {
                    return None;
                }
                extract_single_text(items[0].get("content"), &["input_text", "text"])?
            } else {
                return None;
            };
            if !matches_litellm_prompt(&text) {
                return None;
            }
        }
        ProbeSurface::AnthropicMessages => {
            if value.get("system").is_some_and(|s| !s.is_null()) {
                return None;
            }
            let cap = value.get("max_tokens").and_then(|v| v.as_u64())?;
            if !(1..=16).contains(&cap) {
                return None;
            }
            let msgs = value.get("messages")?.as_array()?;
            if msgs.len() != 1 || msgs[0].get("role").and_then(|v| v.as_str()) != Some("user") {
                return None;
            }
            let text = extract_single_text(msgs[0].get("content"), &["text"])?;
            if !matches_litellm_prompt(&text) {
                return None;
            }
        }
    }

    Some(HealthProbeIntercept {
        surface,
        model,
        trigger: ProbeTrigger::LiteLlmSignature,
    })
}

/// Respond locally to a matched health probe based on `TokenManager` session readiness (`FR-018`).
pub async fn respond_to_health_probe(state: &AppState, probe: HealthProbeIntercept) -> Response {
    tracing::debug!(
        surface = ?probe.surface,
        trigger = ?probe.trigger,
        model = %probe.model,
        "Intercepted synthetic health probe locally (zero upstream quota)"
    );

    let surface_label = match probe.surface {
        ProbeSurface::OpenAiChat => "openai_chat",
        ProbeSurface::OpenAiResponses => "openai_responses",
        ProbeSurface::AnthropicMessages => "anthropic_messages",
    };
    let trigger_label = match probe.trigger {
        ProbeTrigger::ExplicitHeader => "explicit_header",
        ProbeTrigger::LiteLlmSignature => "litellm_signature",
    };

    let healthy = state.proxy.ensure_session_healthy().await;
    state
        .metrics
        .record_probe_intercept(surface_label, trigger_label, healthy);

    if !healthy {
        let err_path = match probe.surface {
            ProbeSurface::AnthropicMessages => "/v1/messages",
            ProbeSurface::OpenAiChat => "/v1/chat/completions",
            ProbeSurface::OpenAiResponses => "/v1/responses",
        };
        return shaped_security_error(
            StatusCode::SERVICE_UNAVAILABLE,
            err_path,
            "Copilot upstream session credential is unavailable or expired.",
        );
    }

    let payload = match probe.surface {
        ProbeSurface::OpenAiChat => serde_json::json!({
            "id": "chatcmpl-healthprobe",
            "object": "chat.completion",
            "created": 0,
            "model": probe.model,
            "choices": [{
                "index": 0,
                "message": {
                    "role": "assistant",
                    "content": "ok"
                },
                "finish_reason": "stop"
            }],
            "usage": {
                "prompt_tokens": 0,
                "completion_tokens": 0,
                "total_tokens": 0
            }
        }),
        ProbeSurface::OpenAiResponses => serde_json::json!({
            "id": "resp_healthprobe",
            "object": "response",
            "status": "completed",
            "model": probe.model,
            "output": [{
                "type": "message",
                "role": "assistant",
                "status": "completed",
                "content": [{
                    "type": "output_text",
                    "text": "ok",
                    "annotations": []
                }]
            }],
            "usage": {
                "input_tokens": 0,
                "output_tokens": 0,
                "total_tokens": 0
            }
        }),
        ProbeSurface::AnthropicMessages => serde_json::json!({
            "id": "msg_healthprobe",
            "type": "message",
            "role": "assistant",
            "model": probe.model,
            "content": [{
                "type": "text",
                "text": "ok"
            }],
            "stop_reason": "end_turn",
            "stop_sequence": null,
            "usage": {
                "input_tokens": 0,
                "output_tokens": 0
            }
        }),
    };

    (StatusCode::OK, Json(payload)).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn matches_litellm_chat_probe_and_ignores_real_user_chats() {
        let headers = HeaderMap::new();
        let probe_body = json!({
            "model": "gpt-5.4",
            "messages": [{"role": "user", "content": "Hey how's it going?"}],
            "max_tokens": 16
        });
        let detected = detect_health_probe(
            ProbeSurface::OpenAiChat,
            &headers,
            probe_body.to_string().as_bytes(),
            true,
        );
        assert_eq!(
            detected,
            Some(HealthProbeIntercept {
                surface: ProbeSurface::OpenAiChat,
                model: "gpt-5.4".to_string(),
                trigger: ProbeTrigger::LiteLlmSignature,
            })
        );

        // Real chat (streaming or normal max_tokens) MUST NOT be intercepted!
        let real_chat = json!({
            "model": "gpt-5.4",
            "stream": true,
            "messages": [{"role": "user", "content": "Hey how's it going?"}],
            "max_tokens": 16
        });
        assert!(detect_health_probe(
            ProbeSurface::OpenAiChat,
            &headers,
            real_chat.to_string().as_bytes(),
            true
        )
        .is_none());

        let high_tokens = json!({
            "model": "gpt-5.4",
            "messages": [{"role": "user", "content": "What's 1 + 1?"}],
            "max_tokens": 512
        });
        assert!(detect_health_probe(
            ProbeSurface::OpenAiChat,
            &headers,
            high_tokens.to_string().as_bytes(),
            true
        )
        .is_none());
    }
}
