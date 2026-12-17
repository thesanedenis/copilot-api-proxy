//! Shared LLM surface handlers for OpenAI, Anthropic Messages, and Google Gemini (`/v1beta`).

use crate::claude::{
    analyze_claude_request, build_native_claude_upstream_headers, convert_claude_request,
    convert_openai_response, error_from_proxy, extract_anthropic_model, is_native_claude_model,
    sanitize_native_claude_body,
};
use crate::error::Error;
use crate::gemini::{
    convert_gemini_request, convert_openai_to_gemini_response, gemini_error_from_proxy,
    gemini_error_response, handle_gemini_count_tokens, parse_gemini_action,
};
use crate::health_probe::{ProbeSurface, detect_health_probe, respond_to_health_probe};
use crate::initiator::{
    RequestAnalysis, analyze_openai_chat_completions, analyze_openai_responses,
};
use crate::proxy::forward_response;
use crate::server::AppState;
use crate::token_counter::handle_count_tokens;
use axum::body::Bytes;
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::Response;

fn analyze_openai_request(path: &str, method: &Method, body: &[u8]) -> Option<RequestAnalysis> {
    if *method != Method::POST {
        return None;
    }
    match path {
        "chat/completions" => Some(analyze_openai_chat_completions(body)),
        "responses" => Some(analyze_openai_responses(body)),
        _ => None,
    }
}

pub async fn handle_openai_passthrough(
    state: &AppState,
    method: Method,
    api_path: &str,
    query: Option<&str>,
    headers: &HeaderMap,
    body: Bytes,
) -> Result<Response, Error> {
    if method == Method::POST {
        let probe_surface = match api_path {
            "chat/completions" => Some(ProbeSurface::OpenAiChat),
            "responses" => Some(ProbeSurface::OpenAiResponses),
            _ => None,
        };
        if let Some(surface) = probe_surface
            && let Some(probe) = detect_health_probe(
                surface,
                headers,
                &body,
                state.security.intercept_litellm_probes,
            )
        {
            return Ok(respond_to_health_probe(state, probe).await);
        }
    }

    let content_type = headers.get("content-type").and_then(|v| v.to_str().ok());
    let query = query.map(|q| format!("?{}", q)).unwrap_or_default();
    let analysis = analyze_openai_request(api_path, &method, &body);

    let resp = state
        .proxy
        .forward(
            &format!("/{}{}", api_path, query),
            method,
            body,
            content_type,
            analysis.map(|a| a.initiator),
            analysis.map(|a| a.is_vision).unwrap_or(false),
        )
        .await?;
    forward_response(resp).await
}

/// Model aliases: (substring_to_replace, replacement).
/// Applied in order; first match wins.
const ANTHROPIC_MODEL_ALIASES: &[(&str, &str)] = &[
    ("claude-opus-4.6", "claude-opus-4.7"),
    ("claude-opus-4-6", "claude-opus-4-7"),
];

fn budget_tokens_to_effort(budget_tokens: u64) -> &'static str {
    if budget_tokens < 4_000 {
        "low"
    } else if budget_tokens < 16_000 {
        "medium"
    } else if budget_tokens < 28_000 {
        "high"
    } else {
        "xhigh"
    }
}

fn effort_rank(effort: &str) -> Option<usize> {
    match effort {
        "none" => Some(0),
        "low" => Some(1),
        "medium" => Some(2),
        "high" => Some(3),
        "xhigh" => Some(4),
        _ => None,
    }
}

fn choose_supported_effort(desired: &str, supported: Option<&[String]>) -> String {
    let Some(supported) = supported.filter(|values| !values.is_empty()) else {
        return desired.to_string();
    };
    if supported.iter().any(|value| value == desired) {
        return desired.to_string();
    }

    let desired_rank = effort_rank(desired);
    if let Some(desired_rank) = desired_rank
        && let Some((effort, _)) = supported
            .iter()
            .filter_map(|effort| effort_rank(effort).map(|rank| (effort, rank)))
            .filter(|(_, rank)| *rank <= desired_rank)
            .max_by_key(|(_, rank)| *rank)
    {
        return effort.clone();
    }

    if let Some((effort, _)) = supported
        .iter()
        .filter_map(|effort| effort_rank(effort).map(|rank| (effort, rank)))
        .min_by_key(|(_, rank)| rank.abs_diff(desired_rank.unwrap_or(0)))
    {
        return effort.clone();
    }

    supported[0].clone()
}

fn remap_anthropic_model(body: Bytes, supported_reasoning_efforts: Option<&[String]>) -> Bytes {
    let Ok(mut value) = serde_json::from_slice::<serde_json::Value>(&body) else {
        return body;
    };
    let obj = match value.as_object_mut() {
        Some(o) => o,
        None => return body,
    };

    // 1. Model alias remapping.
    let mut model_changed = false;
    if let Some(model) = obj.get("model").and_then(|v| v.as_str()) {
        let mut remapped = model.to_string();
        for (from, to) in ANTHROPIC_MODEL_ALIASES {
            if remapped.contains(from) {
                remapped = remapped.replace(from, to);
                break;
            }
        }
        if remapped != model {
            tracing::debug!(
                target: "llm",
                old_model = model,
                new_model = %remapped,
                "remapping deprecated Anthropic model"
            );
            obj.insert("model".to_string(), serde_json::Value::String(remapped));
            model_changed = true;
        }
    }

    // 2. Thinking type conversion: "enabled" -> "adaptive" + output_config.effort.
    let mut thinking_changed = false;
    if let Some(thinking) = obj.get_mut("thinking").and_then(|v| v.as_object_mut())
        && thinking.get("type").and_then(|v| v.as_str()) == Some("enabled")
    {
        let budget = thinking
            .get("budget_tokens")
            .and_then(|v| v.as_u64())
            .unwrap_or(10_000);
        thinking.insert(
            "type".to_string(),
            serde_json::Value::String("adaptive".to_string()),
        );
        thinking.remove("budget_tokens");
        let desired_effort = budget_tokens_to_effort(budget);
        let effort = choose_supported_effort(desired_effort, supported_reasoning_efforts);
        tracing::debug!(
            target: "llm",
            budget_tokens = budget,
            desired_effort,
            effort = %effort,
            supported_reasoning_efforts = ?supported_reasoning_efforts,
            "converting thinking.type enabled -> adaptive"
        );
        thinking_changed = true;
        let effort_val = serde_json::json!({ "effort": effort.clone() });
        obj.entry("output_config".to_string())
            .and_modify(|v| {
                if let Some(cfg) = v.as_object_mut() {
                    cfg.insert(
                        "effort".to_string(),
                        serde_json::Value::String(effort.clone()),
                    );
                }
            })
            .or_insert(effort_val);
    }

    // 3. Clamp an existing output_config.effort too.
    let mut output_config_changed = false;
    if let Some(output_config) = obj.get_mut("output_config").and_then(|v| v.as_object_mut())
        && let Some(current_effort) = output_config.get("effort").and_then(|v| v.as_str())
    {
        let clamped_effort = choose_supported_effort(current_effort, supported_reasoning_efforts);
        if clamped_effort != current_effort {
            tracing::debug!(
                target: "llm",
                old_effort = current_effort,
                new_effort = %clamped_effort,
                supported_reasoning_efforts = ?supported_reasoning_efforts,
                "clamping output_config.effort to supported model value"
            );
            output_config.insert(
                "effort".to_string(),
                serde_json::Value::String(clamped_effort),
            );
            output_config_changed = true;
        }
    }

    if (model_changed || thinking_changed || output_config_changed)
        && let Ok(bytes) = serde_json::to_vec(&value)
    {
        return Bytes::from(bytes);
    }
    body
}

fn remapped_anthropic_model_name(body: &[u8]) -> Option<String> {
    let value: serde_json::Value = serde_json::from_slice(body).ok()?;
    let model = value.get("model").and_then(|v| v.as_str())?;
    let mut remapped = model.to_string();
    for (from, to) in ANTHROPIC_MODEL_ALIASES {
        if remapped.contains(from) {
            remapped = remapped.replace(from, to);
            break;
        }
    }
    Some(remapped)
}

fn needs_supported_reasoning_effort_lookup(body: &[u8]) -> bool {
    serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .and_then(|value| {
            let has_enabled_thinking = value
                .get("thinking")
                .and_then(|thinking| thinking.get("type"))
                .and_then(|value| value.as_str())
                .map(|kind| kind == "enabled")
                .unwrap_or(false);
            let has_output_effort = value
                .get("output_config")
                .and_then(|config| config.get("effort"))
                .and_then(|value| value.as_str())
                .is_some();
            Some(has_enabled_thinking || has_output_effort)
        })
        .unwrap_or(false)
}

async fn remap_anthropic_model_for_copilot(state: &AppState, body: Bytes) -> Bytes {
    let supported_reasoning_efforts = if needs_supported_reasoning_effort_lookup(&body) {
        if let Some(model) = remapped_anthropic_model_name(&body) {
            match state.proxy.supported_reasoning_efforts(&model).await {
                Ok(efforts) => efforts,
                Err(err) => {
                    tracing::warn!(
                        target: "llm",
                        model = %model,
                        error = %err,
                        "failed to fetch Copilot model reasoning efforts; using budget-derived effort"
                    );
                    None
                }
            }
        } else {
            None
        }
    } else {
        None
    };
    remap_anthropic_model(body, supported_reasoning_efforts.as_deref())
}

pub async fn handle_anthropic_compat(
    state: &AppState,
    method: Method,
    api_path: &str,
    query: Option<&str>,
    headers: &HeaderMap,
    body: Bytes,
) -> Result<Response, Error> {
    let query = query.map(|q| format!("?{}", q)).unwrap_or_default();
    let content_type = headers.get("content-type").and_then(|v| v.to_str().ok());

    match api_path {
        "messages/count_tokens" => {
            if method != Method::POST {
                return Ok(error_from_proxy(Error::InvalidRequest(
                    "Only POST is supported for messages/count_tokens".to_string(),
                )));
            }
            let body = remap_anthropic_model_for_copilot(state, body).await;
            if let Some(model) = extract_anthropic_model(&body)
                && is_native_claude_model(&model)
            {
                let claude_headers = build_native_claude_upstream_headers(headers);
                let forwarded_body = sanitize_native_claude_body(&body)
                    .map(Bytes::from)
                    .unwrap_or(body);
                let resp = match state
                    .proxy
                    .forward_with_headers(
                        &format!("/v1/messages/count_tokens{query}"),
                        method,
                        forwarded_body,
                        content_type,
                        None,
                        false,
                        Some(&claude_headers),
                    )
                    .await
                {
                    Ok(resp) => resp,
                    Err(err) => return Ok(error_from_proxy(err)),
                };
                return forward_response(resp).await;
            }
            handle_count_tokens(body).await
        }
        "messages" => {
            if method != Method::POST {
                return Ok(error_from_proxy(Error::InvalidRequest(
                    "Only POST is supported for messages".to_string(),
                )));
            }

            if let Some(probe) = detect_health_probe(
                ProbeSurface::AnthropicMessages,
                headers,
                &body,
                state.security.intercept_litellm_probes,
            ) {
                return Ok(respond_to_health_probe(state, probe).await);
            }

            let body = remap_anthropic_model_for_copilot(state, body).await;
            let metadata = match analyze_claude_request(&body) {
                Ok(metadata) => metadata,
                Err(err) => return Ok(error_from_proxy(err)),
            };
            if is_native_claude_model(&metadata.model) {
                let claude_headers = build_native_claude_upstream_headers(headers);
                let forwarded_body = sanitize_native_claude_body(&body)
                    .map(Bytes::from)
                    .unwrap_or(body);
                let resp = match state
                    .proxy
                    .forward_with_headers(
                        &format!("/v1/messages{}", query),
                        method,
                        forwarded_body,
                        content_type,
                        Some(&metadata.initiator),
                        metadata.is_vision,
                        Some(&claude_headers),
                    )
                    .await
                {
                    Ok(resp) => resp,
                    Err(err) => return Ok(error_from_proxy(err)),
                };
                return forward_response(resp).await;
            }

            let converted = match convert_claude_request(body) {
                Ok(converted) => converted,
                Err(err) => return Ok(error_from_proxy(err)),
            };
            let resp = match state
                .proxy
                .forward(
                    &format!("/chat/completions{}", query),
                    method,
                    converted.body,
                    Some("application/json"),
                    Some(&converted.initiator),
                    converted.is_vision,
                )
                .await
            {
                Ok(resp) => resp,
                Err(err) => return Ok(error_from_proxy(err)),
            };
            match convert_openai_response(resp, converted.model, converted.stream).await {
                Ok(response) => Ok(response),
                Err(err) => Ok(error_from_proxy(err)),
            }
        }
        _ => {
            handle_openai_passthrough(
                state,
                method,
                api_path,
                query
                    .strip_prefix('?')
                    .filter(|s| !s.is_empty()),
                headers,
                body,
            )
            .await
        }
    }
}

/// Dispatch standard Google Gemini `/v1beta/{*path}` actions (`generateContent`,
/// `streamGenerateContent`, `countTokens`), supporting both `models/{model}:{action}`
/// and `publishers/google/models/{model}:{action}` path conventions.
pub async fn handle_gemini_v1beta(
    state: &AppState,
    method: Method,
    v1beta_subpath: &str,
    body: Bytes,
) -> Result<Response, Error> {
    if method != Method::POST {
        return Ok(gemini_error_response(
            StatusCode::METHOD_NOT_ALLOWED,
            "INVALID_ARGUMENT",
            "Only POST is supported on Gemini v1beta action endpoints.",
        ));
    }

    let Some((model, action)) = parse_gemini_action(v1beta_subpath) else {
        return Ok(gemini_error_response(
            StatusCode::NOT_FOUND,
            "NOT_FOUND",
            &format!("Unsupported Gemini v1beta path: /v1beta/{v1beta_subpath}"),
        ));
    };

    match action {
        "generateContent" | "streamGenerateContent" => {
            let stream = action == "streamGenerateContent";
            handle_gemini_generate_content(state, method, model, body, stream).await
        }
        "countTokens" => match handle_gemini_count_tokens(model, body).await {
            Ok(resp) => Ok(resp),
            Err(err) => Ok(gemini_error_from_proxy(err)),
        },
        _ => Ok(gemini_error_response(
            StatusCode::NOT_FOUND,
            "NOT_FOUND",
            &format!("Unsupported Gemini action: {action}"),
        )),
    }
}

pub async fn handle_gemini_generate_content(
    state: &AppState,
    method: Method,
    model: &str,
    body: Bytes,
    stream: bool,
) -> Result<Response, Error> {
    let converted = match convert_gemini_request(model, body, stream) {
        Ok(c) => c,
        Err(e) => return Ok(gemini_error_from_proxy(e)),
    };
    let resp = match state
        .proxy
        .forward(
            "/chat/completions",
            method,
            converted.body,
            Some("application/json"),
            Some(converted.initiator),
            converted.is_vision,
        )
        .await
    {
        Ok(r) => r,
        Err(e) => return Ok(gemini_error_from_proxy(e)),
    };
    match convert_openai_to_gemini_response(resp, converted.model, converted.stream).await {
        Ok(r) => Ok(r),
        Err(e) => Ok(gemini_error_from_proxy(e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn remapped_value(
        value: serde_json::Value,
        supported_reasoning_efforts: Option<&[String]>,
    ) -> serde_json::Value {
        let body = serde_json::to_vec(&value).unwrap();
        let remapped = remap_anthropic_model(Bytes::from(body), supported_reasoning_efforts);
        serde_json::from_slice(&remapped).unwrap()
    }

    #[test]
    fn thinking_effort_is_clamped_to_copilot_supported_values() {
        let supported = vec!["medium".to_string()];
        let value = remapped_value(
            serde_json::json!({
                "model": "claude-opus-4.7",
                "max_tokens": 1024,
                "thinking": {
                    "type": "enabled",
                    "budget_tokens": 20_000
                },
                "messages": []
            }),
            Some(&supported),
        );

        assert_eq!(value["thinking"]["type"], "adaptive");
        assert!(value["thinking"].get("budget_tokens").is_none());
        assert_eq!(value["output_config"]["effort"], "medium");
    }

    #[test]
    fn alias_uses_remapped_model_supported_effort_limit() {
        let supported = vec!["medium".to_string()];
        let value = remapped_value(
            serde_json::json!({
                "model": "claude-opus-4.6",
                "max_tokens": 1024,
                "thinking": {
                    "type": "enabled",
                    "budget_tokens": 40_000
                },
                "messages": []
            }),
            Some(&supported),
        );

        assert_eq!(value["model"], "claude-opus-4.7");
        assert_eq!(value["output_config"]["effort"], "medium");
    }

    #[test]
    fn non_opus_models_keep_budget_based_effort() {
        let value = remapped_value(
            serde_json::json!({
                "model": "claude-sonnet-4.5",
                "max_tokens": 1024,
                "thinking": {
                    "type": "enabled",
                    "budget_tokens": 20_000
                },
                "messages": []
            }),
            None,
        );

        assert_eq!(value["output_config"]["effort"], "high");
    }

    #[test]
    fn unsupported_xhigh_effort_falls_back_to_high_when_available() {
        let supported = vec!["low".to_string(), "medium".to_string(), "high".to_string()];
        assert_eq!(
            choose_supported_effort("xhigh", Some(&supported)),
            "high".to_string()
        );
    }

    #[test]
    fn existing_output_config_effort_is_clamped() {
        let supported = vec!["medium".to_string()];
        let value = remapped_value(
            serde_json::json!({
                "model": "claude-opus-4.7",
                "max_tokens": 1024,
                "thinking": {
                    "type": "adaptive"
                },
                "output_config": {
                    "effort": "high"
                },
                "messages": []
            }),
            Some(&supported),
        );

        assert_eq!(value["thinking"]["type"], "adaptive");
        assert_eq!(value["output_config"]["effort"], "medium");
    }

    #[test]
    fn output_config_effort_triggers_supported_effort_lookup() {
        let value = serde_json::json!({
            "model": "claude-opus-4.7",
            "output_config": {
                "effort": "high"
            },
            "messages": []
        });
        let body = serde_json::to_vec(&value).unwrap();

        assert!(needs_supported_reasoning_effort_lookup(&body));
    }
}
