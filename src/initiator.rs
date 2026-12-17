//! Strict per-turn initiator classification and vision detection.
//!
//! Determines `X-Initiator` strictly from the active/final turn of each request:
//! - Genuine human prompts (including follow-up human turns in ongoing multi-turn
//!   conversations) are classified as `"user"`.
//! - Assistant/tool continuations, role-less Responses API tool/reasoning items,
//!   and synthetic `tool_result` user messages are classified as `"agent"`.

use serde_json::Value;

/// Result of analyzing a request body for initiator and vision detection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RequestAnalysis {
    pub initiator: &'static str,
    pub is_vision: bool,
}

/// Role-less item `type` values in OpenAI Responses API `input` arrays that
/// represent autonomous agent/tool continuations.
const RESPONSES_AGENT_ITEM_TYPES: &[&str] = &[
    "function_call",
    "function_call_output",
    "custom_tool_call",
    "custom_tool_call_output",
    "mcp_call",
    "mcp_call_result",
    "mcp_approval_response",
    "reasoning",
    "computer_call",
    "computer_call_output",
    "local_shell_call",
    "local_shell_call_output",
];

/// Infer the initiator from Claude/Anthropic format message history.
///
/// Inspects the active/final turn:
/// - `"assistant"` / `"tool"` / `"function"` role → `"agent"`
/// - `"user"` role carrying any `tool_result` content block → `"agent"`
/// - Genuine human `"user"` prompt → `"user"`
pub fn infer_initiator_claude(messages: &[Value]) -> &'static str {
    match last_active_item(messages) {
        None => "user",
        Some(last) => {
            let role = last.get("role").and_then(|v| v.as_str()).unwrap_or("");
            if matches!(role, "assistant" | "tool" | "function") {
                "agent"
            } else if role == "user" && user_message_has_claude_tool_result(last) {
                "agent"
            } else {
                "user"
            }
        }
    }
}

/// Analyze OpenAI chat completions request for strict final-turn initiator and vision.
pub fn analyze_openai_chat_completions(body: &[u8]) -> RequestAnalysis {
    let Ok(value) = serde_json::from_slice::<Value>(body) else {
        return RequestAnalysis {
            initiator: "user",
            is_vision: false,
        };
    };
    let Some(messages) = value.get("messages").and_then(|v| v.as_array()) else {
        return RequestAnalysis {
            initiator: "user",
            is_vision: false,
        };
    };

    let initiator = match last_active_item(messages) {
        None => "user",
        Some(last) => {
            let role = last.get("role").and_then(|v| v.as_str()).unwrap_or("");
            if matches!(role, "assistant" | "tool" | "function") {
                "agent"
            } else if role == "user" && user_message_is_synthetic_tool_only(last) {
                "agent"
            } else {
                "user"
            }
        }
    };

    let is_vision = messages.iter().any(|msg| {
        msg.get("content")
            .and_then(|c| c.as_array())
            .is_some_and(|parts| {
                parts.iter().any(|p| {
                    matches!(
                        p.get("type").and_then(|t| t.as_str()),
                        Some("image_url" | "image" | "input_image")
                    )
                })
            })
    });

    RequestAnalysis {
        initiator,
        is_vision,
    }
}

/// Analyze OpenAI Responses API request for strict final-turn initiator and vision.
pub fn analyze_openai_responses(body: &[u8]) -> RequestAnalysis {
    let Ok(value) = serde_json::from_slice::<Value>(body) else {
        return RequestAnalysis {
            initiator: "user",
            is_vision: false,
        };
    };
    let Some(input) = value.get("input") else {
        return RequestAnalysis {
            initiator: "user",
            is_vision: false,
        };
    };
    if input.is_string() {
        return RequestAnalysis {
            initiator: "user",
            is_vision: false,
        };
    }
    let Some(items) = input.as_array() else {
        return RequestAnalysis {
            initiator: "user",
            is_vision: false,
        };
    };

    let initiator = match last_active_item(items) {
        None => "user",
        Some(last) => {
            if let Some(item_type) = last.get("type").and_then(|v| v.as_str())
                && RESPONSES_AGENT_ITEM_TYPES.contains(&item_type)
            {
                "agent"
            } else {
                let role = last.get("role").and_then(|v| v.as_str()).unwrap_or("");
                if matches!(role, "assistant" | "tool" | "function") {
                    "agent"
                } else if role == "user" && user_message_is_synthetic_tool_only(last) {
                    "agent"
                } else {
                    "user"
                }
            }
        }
    };

    let is_vision = items.iter().any(|item| {
        if item.get("type").and_then(|t| t.as_str()) == Some("input_image") {
            return true;
        }
        item.get("content")
            .and_then(|c| c.as_array())
            .is_some_and(|parts| {
                parts.iter().any(|p| {
                    matches!(
                        p.get("type").and_then(|t| t.as_str()),
                        Some("input_image" | "image_url" | "image")
                    )
                })
            })
    });

    RequestAnalysis {
        initiator,
        is_vision,
    }
}

/// Return the last item that is not a `system` or `developer` instruction message.
fn last_active_item(items: &[Value]) -> Option<&Value> {
    items.iter().rfind(|item| {
        !matches!(
            item.get("role").and_then(|v| v.as_str()),
            Some("system" | "developer")
        )
    })
}

/// In Anthropic Messages, tool execution results travel in `role: "user"` messages
/// as `type: "tool_result"` content blocks (optionally alongside `<system-reminder>` text).
fn user_message_has_claude_tool_result(msg: &Value) -> bool {
    msg.get("content")
        .and_then(|c| c.as_array())
        .is_some_and(|parts| {
            parts
                .iter()
                .any(|p| p.get("type").and_then(|t| t.as_str()) == Some("tool_result"))
        })
}

/// In OpenAI Chat/Responses, check if a `role: "user"` message consists purely of
/// synthetic `tool_result` blocks.
fn user_message_is_synthetic_tool_only(msg: &Value) -> bool {
    msg.get("content")
        .and_then(|c| c.as_array())
        .filter(|parts| !parts.is_empty())
        .is_some_and(|parts| {
            parts.iter().all(|p| {
                matches!(
                    p.get("type").and_then(|t| t.as_str()),
                    Some("tool_result" | "function_call_output")
                )
            })
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_claude_user_only() {
        let messages = vec![json!({"role": "user", "content": "Hello"})];
        assert_eq!(infer_initiator_claude(&messages), "user");
    }

    #[test]
    fn test_claude_ending_with_assistant() {
        let messages = vec![
            json!({"role": "user", "content": "Hello"}),
            json!({"role": "assistant", "content": "Hi there"}),
        ];
        assert_eq!(infer_initiator_claude(&messages), "agent");
    }

    #[test]
    fn test_claude_ending_with_tool_role() {
        let messages = vec![
            json!({"role": "user", "content": "Hello"}),
            json!({"role": "tool", "content": "result"}),
        ];
        assert_eq!(infer_initiator_claude(&messages), "agent");
    }

    #[test]
    fn test_claude_new_human_turn_after_assistant_is_user() {
        let messages = vec![
            json!({"role": "user", "content": "Hello"}),
            json!({"role": "assistant", "content": "Hi"}),
            json!({"role": "user", "content": "How are you?"}),
        ];
        assert_eq!(infer_initiator_claude(&messages), "user");
    }

    #[test]
    fn test_claude_tool_result_in_user_message_is_agent() {
        let messages = vec![
            json!({"role": "user", "content": "Run cargo test"}),
            json!({"role": "assistant", "content": [{"type": "tool_use", "id": "t1", "name": "bash", "input": {}}]}),
            json!({
                "role": "user",
                "content": [
                    {"type": "tool_result", "tool_use_id": "t1", "content": "ok"},
                    {"type": "text", "text": "<system-reminder>check output</system-reminder>"}
                ]
            }),
        ];
        assert_eq!(infer_initiator_claude(&messages), "agent");
    }

    #[test]
    fn test_claude_empty() {
        let messages: Vec<Value> = vec![];
        assert_eq!(infer_initiator_claude(&messages), "user");
    }

    #[test]
    fn test_openai_user_only_and_multi_turn_human() {
        let single = json!({"messages": [{"role": "user", "content": "Hello"}]});
        assert_eq!(
            analyze_openai_chat_completions(single.to_string().as_bytes()).initiator,
            "user"
        );

        let multi_human = json!({
            "messages": [
                {"role": "user", "content": "Hello"},
                {"role": "assistant", "content": "Hi"},
                {"role": "user", "content": "Next human prompt"}
            ]
        });
        assert_eq!(
            analyze_openai_chat_completions(multi_human.to_string().as_bytes()).initiator,
            "user"
        );
    }

    #[test]
    fn test_openai_with_assistant_or_tool_last() {
        let with_assistant = json!({
            "messages": [
                {"role": "user", "content": "Hello"},
                {"role": "assistant", "content": "Hi"}
            ]
        });
        assert_eq!(
            analyze_openai_chat_completions(with_assistant.to_string().as_bytes()).initiator,
            "agent"
        );

        let with_tool = json!({
            "messages": [
                {"role": "user", "content": "Hello"},
                {"role": "assistant", "tool_calls": []},
                {"role": "tool", "tool_call_id": "123", "content": "result"}
            ]
        });
        assert_eq!(
            analyze_openai_chat_completions(with_tool.to_string().as_bytes()).initiator,
            "agent"
        );
    }

    #[test]
    fn test_openai_invalid_and_vision() {
        let invalid = analyze_openai_chat_completions(b"not json");
        assert_eq!(invalid.initiator, "user");
        assert!(!invalid.is_vision);

        let vision = json!({
            "messages": [{
                "role": "user",
                "content": [
                    {"type": "text", "text": "What's in this image?"},
                    {"type": "image_url", "image_url": {"url": "https://example.com/image.png"}}
                ]
            }]
        });
        let result = analyze_openai_chat_completions(vision.to_string().as_bytes());
        assert_eq!(result.initiator, "user");
        assert!(result.is_vision);
    }

    #[test]
    fn test_responses_roleless_tool_items_are_agent_and_new_user_is_user() {
        for item_type in RESPONSES_AGENT_ITEM_TYPES {
            let body = json!({
                "input": [
                    {"role": "user", "content": "Run tool"},
                    {"type": item_type, "call_id": "c1", "output": "done"}
                ]
            });
            let result = analyze_openai_responses(body.to_string().as_bytes());
            assert_eq!(
                result.initiator, "agent",
                "Expected role-less item type {item_type} to classify as agent"
            );
        }

        let cont = json!({
            "previous_response_id": "resp_123",
            "input": [{"type": "function_call_output", "call_id": "c1", "output": "42"}]
        });
        assert_eq!(
            analyze_openai_responses(cont.to_string().as_bytes()).initiator,
            "agent"
        );

        let next_user = json!({
            "input": [
                {"role": "user", "content": "Run tool"},
                {"type": "function_call", "call_id": "c1", "name": "ls", "arguments": "{}"},
                {"type": "function_call_output", "call_id": "c1", "output": "src"},
                {"role": "assistant", "content": [{"type": "output_text", "text": "Done"}]},
                {"role": "user", "content": [{"type": "input_text", "text": "Now explain main.rs"}]}
            ]
        });
        assert_eq!(
            analyze_openai_responses(next_user.to_string().as_bytes()).initiator,
            "user"
        );
    }

    #[test]
    fn test_responses_vision_and_string() {
        let s = json!({"input": "Hello, world!"});
        assert_eq!(
            analyze_openai_responses(s.to_string().as_bytes()).initiator,
            "user"
        );

        let v = json!({
            "input": [{
                "role": "user",
                "content": [
                    {"type": "input_text", "text": "What's in this image?"},
                    {"type": "input_image", "image_url": "https://example.com/image.png"}
                ]
            }]
        });
        let res = analyze_openai_responses(v.to_string().as_bytes());
        assert_eq!(res.initiator, "user");
        assert!(res.is_vision);
    }
}
