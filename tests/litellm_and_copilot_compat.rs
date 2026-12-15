//! Integration tests verifying late-2026 GitHub Copilot CAPI wire compatibility,
//! mid-session 401/403 revocation recovery, per-turn initiator headers, and
//! LiteLLM v1.110.4 multi-protocol + zero-quota health-probe behavior (`US2`, `US3`).

use axum::{
    Json, Router,
    body::Body,
    extract::Request,
    http::{HeaderMap, Method, StatusCode},
    response::IntoResponse,
    routing::{get, post},
};
use copilot_api_proxy::{
    auth::{ClientIdentityProfile, TokenManager},
    config::{AccountCredentialSource, CredentialSourceKind},
    proxy::ProxyClient,
    security::SecurityPolicyConfig,
    server::{AppState, create_router},
    web_backend::SearchProvider,
};
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use tokio::sync::Mutex;
use tower::ServiceExt;

async fn spawn_mock_server(router: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    format!("http://{addr}")
}

#[derive(Clone, Debug)]
struct CapturedUpstreamCall {
    path_and_query: String,
    headers: HeaderMap,
    body: Value,
}

#[tokio::test]
async fn token_exchange_sends_vscode_chat_identity_and_recovers_from_401_and_revoked_403() {
    let exchange_calls = Arc::new(AtomicUsize::new(0));
    let exchange_headers: Arc<Mutex<Vec<HeaderMap>>> = Arc::new(Mutex::new(Vec::new()));
    let capi_calls = Arc::new(AtomicUsize::new(0));

    let ex_calls_ref = Arc::clone(&exchange_calls);
    let ex_hdrs_ref = Arc::clone(&exchange_headers);
    let capi_calls_ref = Arc::clone(&capi_calls);

    // Mock CAPI server:
    // - `tid_1`: fails with empty-body `403 Forbidden` (server-side revoked token!)
    // - `tid_2`: succeeds on first call, then returns `401` on next call, and `/policy-denied` returns policy `403`
    // - `tid_3`: succeeds (`200 OK`)
    let mock_capi_url = spawn_mock_server(
        Router::new()
            .route(
                "/chat/completions",
                post(move |headers: HeaderMap| {
                    let count = Arc::clone(&capi_calls_ref);
                    async move {
                        let call_num = count.fetch_add(1, Ordering::SeqCst) + 1;
                        let auth = headers
                            .get("authorization")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("");
                        match (auth, call_num) {
                            ("Bearer tid_1", _) => {
                                // Server-revoked session token: HTTP 403 with empty body (`FR-003`)
                                StatusCode::FORBIDDEN.into_response()
                            }
                            ("Bearer tid_2", 2) => Json(json!({
                                "id": "chatcmpl-1",
                                "choices": [{"index": 0, "message": {"role": "assistant", "content": "recovered from 403"}, "finish_reason": "stop"}]
                            }))
                            .into_response(),
                            ("Bearer tid_2", _) => StatusCode::UNAUTHORIZED.into_response(),
                            ("Bearer tid_3", _) => Json(json!({
                                "id": "chatcmpl-2",
                                "choices": [{"index": 0, "message": {"role": "assistant", "content": "recovered from 401"}, "finish_reason": "stop"}]
                            }))
                            .into_response(),
                            _ => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
                        }
                    }
                }),
            )
            .route(
                "/responses",
                post(|| async {
                    (
                        StatusCode::FORBIDDEN,
                        Json(json!({
                            "error": {"message": "Model not supported by organization policy"}
                        })),
                    )
                }),
            ),
    )
    .await;

    let capi_for_exchange = mock_capi_url.clone();
    let mock_github_url = spawn_mock_server(Router::new().route(
        "/copilot_internal/v2/token",
        get(move |headers: HeaderMap| {
            let ex_calls = Arc::clone(&ex_calls_ref);
            let ex_hdrs = Arc::clone(&ex_hdrs_ref);
            let api_url = capi_for_exchange.clone();
            async move {
                let idx = ex_calls.fetch_add(1, Ordering::SeqCst) + 1;
                ex_hdrs.lock().await.push(headers);
                Json(json!({
                    "token": format!("tid_{idx}"),
                    "refresh_in": 3600,
                    "endpoints": { "api": api_url }
                }))
            }
        }),
    ))
    .await;

    let tm = Arc::new(
        TokenManager::with_github_api_base(
            AccountCredentialSource {
                token: "ghu_valid".into(),
                source: CredentialSourceKind::SavedDeviceFile,
            },
            mock_github_url,
            ClientIdentityProfile::default(),
        )
        .await
        .unwrap(),
    );
    assert_eq!(exchange_calls.load(Ordering::SeqCst), 1);

    // Verify `/copilot_internal/v2/token` received `copilot-integration-id: vscode-chat` & `2026-08-01` (`FR-001`, `FR-002`)
    {
        let hdrs = exchange_headers.lock().await;
        let first = &hdrs[0];
        assert_eq!(first.get("copilot-integration-id").unwrap(), "vscode-chat");
        assert_eq!(first.get("editor-version").unwrap(), "vscode/1.115.0");
        assert_eq!(
            first.get("editor-plugin-version").unwrap(),
            "copilot-chat/0.44.0"
        );
        assert_eq!(first.get("user-agent").unwrap(), "GitHubCopilotChat/0.44.0");
        assert_eq!(first.get("x-github-api-version").unwrap(), "2026-08-01");
    }

    let proxy = Arc::new(ProxyClient::new(tm).unwrap());
    let app = create_router(AppState::with_proxy(
        proxy,
        false,
        false,
        SearchProvider::None,
        None,
        SecurityPolicyConfig::default(),
    ));

    // 1. Mid-session revoked `403` (empty body on `tid_1`) refreshes once to `tid_2` and succeeds (`SC-003`)!
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/chat/completions")
                .header("host", "127.0.0.1:9876")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"model": "gpt-5.4", "messages": [{"role": "user", "content": "Solve task"}]}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body_bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let val: Value = serde_json::from_slice(&body_bytes).unwrap();
    assert_eq!(
        val["choices"][0]["message"]["content"],
        "recovered from 403"
    );
    assert_eq!(exchange_calls.load(Ordering::SeqCst), 2);

    // 2. Policy `403` MUST NOT trigger token refresh (`Edge Cases`)!
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/responses")
                .header("host", "127.0.0.1:9876")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"model": "gpt-5.4", "input": "Explain lifetimes"}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    assert_eq!(exchange_calls.load(Ordering::SeqCst), 2);

    // 3. `401` on `tid_2` refreshes once to `tid_3` and succeeds!
    let resp = app
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/chat/completions")
                .header("host", "127.0.0.1:9876")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"model": "gpt-5.4", "messages": [{"role": "user", "content": "Second prompt"}]}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(exchange_calls.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn ambient_github_token_rejection_includes_diagnostic_hint() {
    let mock_github_url = spawn_mock_server(Router::new().route(
        "/copilot_internal/v2/token",
        get(|| async {
            (
                StatusCode::FORBIDDEN,
                Json(json!({"message": "Resource not accessible by personal access token"})),
            )
        }),
    ))
    .await;

    let err = TokenManager::with_github_api_base(
        AccountCredentialSource {
            token: "ghp_classic_pat".into(),
            source: CredentialSourceKind::AmbientGithubEnv,
        },
        mock_github_url,
        ClientIdentityProfile::default(),
    )
    .await
    .unwrap_err();

    let msg = err.to_string();
    assert!(msg.contains("ambient GITHUB_TOKEN"), "Got: {msg}");
    assert!(msg.contains("COPILOT_GITHUB_TOKEN"), "Got: {msg}");
}

#[tokio::test]
async fn litellm_v1_110_4_multiprotocol_routes_claude_betas_529_initiator_and_zero_quota_probes() {
    let captured: Arc<Mutex<Vec<CapturedUpstreamCall>>> = Arc::new(Mutex::new(Vec::new()));
    let cap_ref = Arc::clone(&captured);

    let mock_capi_url = spawn_mock_server(
        Router::new()
            .route(
                "/v1/messages",
                post({
                    let cap = Arc::clone(&cap_ref);
                    move |uri: axum::http::Uri, headers: HeaderMap, body: axum::body::Bytes| {
                        let cap = Arc::clone(&cap);
                        async move {
                            let parsed: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                            cap.lock().await.push(CapturedUpstreamCall {
                                path_and_query: uri
                                    .path_and_query()
                                    .map(|pq| pq.as_str().to_string())
                                    .unwrap_or_default(),
                                headers,
                                body: parsed.clone(),
                            });
                            if parsed.get("model").and_then(|v| v.as_str()) == Some("claude-overloaded") {
                                return (
                                    StatusCode::from_u16(529).unwrap(),
                                    Json(json!({
                                        "type": "error",
                                        "error": {"type": "overloaded_error", "message": "Overloaded"}
                                    })),
                                )
                                    .into_response();
                            }
                            Json(json!({
                                "id": "msg_upstream",
                                "type": "message",
                                "role": "assistant",
                                "model": parsed["model"],
                                "content": [{"type": "text", "text": "hello"}],
                                "stop_reason": "end_turn",
                                "usage": {"input_tokens": 10, "output_tokens": 2}
                            }))
                            .into_response()
                        }
                    }
                }),
            )
            .route(
                "/responses",
                post({
                    let cap = Arc::clone(&cap_ref);
                    move |uri: axum::http::Uri, headers: HeaderMap, body: axum::body::Bytes| {
                        let cap = Arc::clone(&cap);
                        async move {
                            let parsed: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                            cap.lock().await.push(CapturedUpstreamCall {
                                path_and_query: uri.path().to_string(),
                                headers,
                                body: parsed.clone(),
                            });
                            if parsed.get("stream").and_then(|v| v.as_bool()) == Some(true) {
                                // Named Responses SSE events WITHOUT `[DONE]` (`FR-017`, LiteLLM v1.110.0+ PR #47980)
                                let sse = "event: response.created\ndata: {\"type\":\"response.created\"}\n\nevent: response.completed\ndata: {\"type\":\"response.completed\"}\n\n";
                                return (
                                    StatusCode::OK,
                                    [("content-type", "text/event-stream")],
                                    sse,
                                )
                                    .into_response();
                            }
                            Json(json!({"id": "resp_1", "object": "response", "status": "completed"}))
                                .into_response()
                        }
                    }
                }),
            )
            .route(
                "/embeddings",
                post({
                    let cap = Arc::clone(&cap_ref);
                    move |uri: axum::http::Uri, headers: HeaderMap, body: axum::body::Bytes| {
                        let cap = Arc::clone(&cap);
                        async move {
                            let parsed: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                            cap.lock().await.push(CapturedUpstreamCall {
                                path_and_query: uri.path().to_string(),
                                headers,
                                body: parsed,
                            });
                            Json(json!({"object": "list", "data": [{"embedding": [0.1, 0.2], "index": 0}]}))
                        }
                    }
                }),
            )
            .route(
                "/models",
                get({
                    let cap = Arc::clone(&cap_ref);
                    move |uri: axum::http::Uri, headers: HeaderMap| {
                        let cap = Arc::clone(&cap);
                        async move {
                            cap.lock().await.push(CapturedUpstreamCall {
                                path_and_query: uri.path().to_string(),
                                headers,
                                body: Value::Null,
                            });
                            Json(json!({"object": "list", "data": [{"id": "claude-opus-4.7"}]}))
                        }
                    }
                }),
            ),
    )
    .await;

    let tm = Arc::new(TokenManager::with_static_token_for_tests(
        "ghu_owner".into(),
        "tid_live".into(),
        mock_capi_url,
        "http://127.0.0.1:9".into(),
        std::time::Duration::from_secs(600),
    ));
    let proxy = Arc::new(ProxyClient::new(tm).unwrap());
    let app = create_router(AppState::with_proxy(
        proxy,
        false,
        false,
        SearchProvider::None,
        None,
        SecurityPolicyConfig {
            is_loopback_bind: false,
            proxy_api_key: Some("sk-litellm-backend-key".into()),
            ..Default::default()
        },
    ));

    // 1. Zero-quota LiteLLM v1.110.4 synthetic health probes across Chat, Responses, and Anthropic (`FR-018`, `SC-007`)
    for (uri, payload) in [
        (
            "/v1/chat/completions",
            json!({"model": "gpt-5.4", "messages": [{"role": "user", "content": "Hey how's it going?"}], "max_tokens": 16}),
        ),
        (
            "/responses",
            json!({"model": "gpt-5.4", "input": [{"role": "user", "content": [{"type": "input_text", "text": "What's 1 + 1?"}]}], "max_output_tokens": 16}),
        ),
        (
            "/v1/v1/messages",
            json!({"model": "claude-sonnet-4.6", "messages": [{"role": "user", "content": "Hey how's it going?"}], "max_tokens": 16}),
        ),
    ] {
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri(uri)
                    .header("authorization", "Bearer sk-litellm-backend-key")
                    .header("content-type", "application/json")
                    .body(Body::from(payload.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }
    // ZERO upstream CAPI calls were made for all 3 health probes!
    assert_eq!(captured.lock().await.len(), 0);

    // 2. Native Claude via duplicated `/v1/v1/messages?beta=true` (`x-api-key` auth, beta filter, `stream_options` removal, per-turn `"user"` initiator on follow-up human turn)
    let claude_req = json!({
        "model": "claude-sonnet-4.6",
        "max_tokens": 256,
        "stream_options": {"include_usage": true},
        "citations": {"enabled": true},
        "messages": [
            {"role": "user", "content": "Hello"},
            {"role": "assistant", "content": "Hi!"},
            {"role": "user", "content": "Explain ownership"}
        ]
    });
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/v1/messages?beta=true")
                .header("x-api-key", "sk-litellm-backend-key")
                .header(
                    "anthropic-beta",
                    "prompt-caching-2024-07-31,context-1m-2025-08-07,per-turn-control-2026-07-01",
                )
                .header("content-type", "application/json")
                .body(Body::from(claude_req.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    // 3. Upstream `529 overloaded_error` passthrough on `/messages` root alias (`FR-004`, `FR-017`)
    let resp_529 = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/messages")
                .header("x-api-key", "sk-litellm-backend-key")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"model": "claude-overloaded", "max_tokens": 64, "messages": [{"role": "user", "content": "test"}]})
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp_529.status().as_u16(), 529);

    // 4. Streaming `/responses` with role-less `function_call_output` preserves SSE without `[DONE]` and sets `X-Initiator: agent`
    let resp_sse = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/responses")
                .header("authorization", "Bearer sk-litellm-backend-key")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "model": "gpt-5.4",
                        "stream": true,
                        "input": [
                            {"role": "user", "content": "Run ls"},
                            {"type": "function_call", "call_id": "c1", "name": "ls", "arguments": "{}"},
                            {"type": "function_call_output", "call_id": "c1", "output": "Cargo.toml"}
                        ]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp_sse.status(), StatusCode::OK);
    let sse_bytes = axum::body::to_bytes(resp_sse.into_body(), usize::MAX)
        .await
        .unwrap();
    let sse_text = String::from_utf8_lossy(&sse_bytes);
    assert!(sse_text.contains("event: response.completed"));
    assert!(!sse_text.contains("[DONE]"));

    // 5. `/models` and `/v1/embeddings` omit `X-Initiator`
    for (m, uri, payload) in [
        (Method::GET, "/models", None),
        (
            Method::POST,
            "/v1/embeddings",
            Some(json!({"model": "text-embedding-3-small", "input": "hello"}).to_string()),
        ),
    ] {
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(m)
                    .uri(uri)
                    .header("authorization", "Bearer sk-litellm-backend-key")
                    .header("content-type", "application/json")
                    .body(payload.map(Body::from).unwrap_or_else(Body::empty))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }

    let calls = captured.lock().await;
    assert_eq!(calls.len(), 5);

    // Call 0: `/v1/messages?beta=true`
    assert_eq!(calls[0].path_and_query, "/v1/messages?beta=true");
    assert_eq!(calls[0].headers.get("x-initiator").unwrap(), "user");
    assert_eq!(
        calls[0].headers.get("anthropic-version").unwrap(),
        "2023-06-01"
    );
    assert_eq!(
        calls[0].headers.get("anthropic-beta").unwrap(),
        "prompt-caching-2024-07-31,per-turn-control-2026-07-01"
    );
    assert!(calls[0].headers.get("x-api-key").is_none());
    assert!(calls[0].body.get("stream_options").is_none());
    assert!(calls[0].body.get("citations").is_none());

    // Call 2: `/responses` tool continuation -> `X-Initiator: agent`
    assert_eq!(calls[2].path_and_query, "/responses");
    assert_eq!(calls[2].headers.get("x-initiator").unwrap(), "agent");

    // Calls 3 & 4: `/models` and `/embeddings` -> `X-Initiator` omitted
    assert!(calls[3].headers.get("x-initiator").is_none());
    assert!(calls[4].headers.get("x-initiator").is_none());
}

#[tokio::test]
async fn expired_session_with_broken_exchange_returns_503_on_readyz_and_litellm_probes() {
    let broken_gh_url = spawn_mock_server(
        Router::new().route(
            "/copilot_internal/v2/token",
            get(|| async { StatusCode::UNAUTHORIZED }),
        ),
    )
    .await;

    // Seed with 1ms TTL and wait briefly so session expires and refresh fails
    let tm = Arc::new(TokenManager::with_static_token_for_tests(
        "ghu_revoked".into(),
        "tid_expired".into(),
        "http://127.0.0.1:9".into(),
        broken_gh_url,
        std::time::Duration::from_millis(1),
    ));
    tokio::time::sleep(std::time::Duration::from_millis(10)).await;

    let proxy = Arc::new(ProxyClient::new(tm).unwrap());
    let app = create_router(AppState::with_proxy(
        proxy,
        false,
        false,
        SearchProvider::None,
        None,
        SecurityPolicyConfig::default(),
    ));

    // `/readyz` returns 503
    let ready_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/readyz")
                .header("host", "127.0.0.1:9876")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ready_resp.status(), StatusCode::SERVICE_UNAVAILABLE);

    // LiteLLM synthetic probe returns 503 so LiteLLM v1.110.4 router fails over (`SC-007`)
    let probe_resp = app
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/messages")
                .header("host", "127.0.0.1:9876")
                .header("x-litellm-health-check", "true")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"model": "claude-sonnet-4.6", "max_tokens": 16, "messages": [{"role": "user", "content": "ping"}]})
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(probe_resp.status(), StatusCode::SERVICE_UNAVAILABLE);
}
