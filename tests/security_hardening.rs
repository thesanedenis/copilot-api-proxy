//! Integration tests verifying local/container security hardening, request body limits,
//! `/v1/usage` redaction, and Google Gemini `/v1beta` multi-protocol compatibility.

use axum::{
    Json, Router,
    body::Body,
    extract::Request,
    http::{Method, StatusCode},
    routing::{get, post},
};
use copilot_api_proxy::{
    auth::TokenManager,
    proxy::ProxyClient,
    security::SecurityPolicyConfig,
    server::{AppState, create_router},
};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use tower::ServiceExt;

async fn spawn_mock_server(router: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    format!("http://{addr}")
}

async fn response_json(resp: axum::response::Response) -> (StatusCode, Value) {
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let val = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| json!({ "raw": String::from_utf8_lossy(&bytes) }));
    (status, val)
}

#[tokio::test]
async fn blocks_origin_and_dns_rebinding_on_loopback_while_allowing_k8s_host_on_non_loopback() {
    let capi_url = spawn_mock_server(Router::new().route(
        "/models",
        get(|| async { Json(json!({"data": [{"id": "gpt-5.4"}]})) }),
    ))
    .await;

    let tm = Arc::new(TokenManager::with_static_token_for_tests(
        "ghu_owner".into(),
        "tid_valid".into(),
        capi_url,
        "http://127.0.0.1:9".into(),
        Duration::from_secs(600),
    ));
    let proxy = Arc::new(ProxyClient::new(tm).unwrap());

    // 1. Loopback router (zero-config local CLI mode)
    let loopback_app = create_router(AppState::with_proxy(
        Arc::clone(&proxy),
        SecurityPolicyConfig {
            is_loopback_bind: true,
            proxy_api_key: None,
            ..Default::default()
        },
    ));

    // Browser Origin header MUST be rejected with 403
    let resp = loopback_app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v1/models")
                .header("host", "127.0.0.1:9876")
                .header("origin", "https://evil.example")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    // DNS-rebinding Host header MUST be rejected with 403 on loopback
    let resp = loopback_app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v1/models")
                .header("host", "rebind-attacker.example:9876")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    // Legitimate localhost CLI request succeeds
    let resp = loopback_app
        .oneshot(
            Request::builder()
                .uri("/v1/models")
                .header("host", "localhost:9876")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    // 2. Kubernetes Pod router (`0.0.0.0` bind + mandatory proxy API key)
    let k8s_app = create_router(AppState::with_proxy(
        proxy,
        SecurityPolicyConfig {
            is_loopback_bind: false,
            proxy_api_key: Some("sk-k8s-secret".into()),
            ..Default::default()
        },
    ));

    // Kubelet probes `/healthz` and `/readyz` work WITHOUT secret on cluster Service Host
    for probe_path in ["/healthz", "/readyz"] {
        let resp = k8s_app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(probe_path)
                    .header("host", "copilot-proxy.ai.svc.cluster.local:9876")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }

    // Unauthenticated call on cluster Service Host returns 401
    let resp = k8s_app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v1/models")
                .header("host", "copilot-proxy.ai.svc.cluster.local:9876")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    // Authenticated call on cluster Service Host succeeds (both Bearer and x-api-key)
    for (hdr, val) in [
        ("authorization", "Bearer sk-k8s-secret"),
        ("x-api-key", "sk-k8s-secret"),
    ] {
        let resp = k8s_app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/v1/models")
                    .header("host", "copilot-proxy.ai.svc.cluster.local:9876")
                    .header(hdr, val)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }
}

#[tokio::test]
async fn uniform_auth_shapes_401_envelopes_and_serves_gemini_v1beta_routes() {
    let capi_url = spawn_mock_server(Router::new().route(
        "/chat/completions",
        post(|| async {
            Json(json!({
                "id": "chatcmpl-gemini",
                "choices": [{
                    "index": 0,
                    "message": {"role": "assistant", "content": "Hello from Gemini adapter"},
                    "finish_reason": "stop"
                }],
                "usage": {"prompt_tokens": 5, "completion_tokens": 4}
            }))
        }),
    ))
    .await;

    let tm = Arc::new(TokenManager::with_static_token_for_tests(
        "ghu_owner".into(),
        "tid_valid".into(),
        capi_url,
        "http://127.0.0.1:9".into(),
        Duration::from_secs(600),
    ));
    let proxy = Arc::new(ProxyClient::new(tm).unwrap());
    let app = create_router(AppState::with_proxy(
        proxy,
        SecurityPolicyConfig {
            is_loopback_bind: true,
            proxy_api_key: Some("sk-uniform".into()),
            ..Default::default()
        },
    ));

    // Anthropic route -> Anthropic error envelope
    let (status, body) = response_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/v1/messages")
                    .header("host", "127.0.0.1:9876")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["type"], "error");
    assert_eq!(body["error"]["type"], "authentication_error");

    // Gemini `/v1beta` route -> Gemini error envelope
    let (status, body) = response_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/v1beta/models/gemini-2.5-pro:generateContent")
                    .header("host", "127.0.0.1:9876")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["error"]["status"], "UNAUTHENTICATED");

    // OpenAI / usage routes -> OpenAI error envelope
    for uri in ["/v1/chat/completions", "/v1/usage"] {
        let (status, body) = response_json(
            app.clone()
                .oneshot(
                    Request::builder()
                        .uri(uri)
                        .header("host", "127.0.0.1:9876")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(body["error"]["type"], "authentication_error");
    }

    // Gemini `/v1beta/models/...:generateContent` works with both `x-goog-api-key` and `?key=`
    let gemini_payload = json!({
        "contents": [{"role": "user", "parts": [{"text": "Hello"}]}]
    });

    let (status, gen_resp) = response_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/v1beta/models/gemini-2.5-pro:generateContent?key=sk-uniform")
                    .header("host", "127.0.0.1:9876")
                    .header("content-type", "application/json")
                    .body(Body::from(gemini_payload.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        gen_resp["candidates"][0]["content"]["parts"][0]["text"],
        "Hello from Gemini adapter"
    );

    // Gemini `/v1beta/models/...:countTokens` works locally with `x-goog-api-key`
    let (status, tok_resp) = response_json(
        app.oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1beta/models/gemini-2.5-pro:countTokens")
                .header("host", "127.0.0.1:9876")
                .header("x-goog-api-key", "sk-uniform")
                .header("content-type", "application/json")
                .body(Body::from(gemini_payload.to_string()))
                .unwrap(),
        )
        .await
        .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(tok_resp["totalTokens"].as_u64().unwrap_or(0) >= 1);
}

#[tokio::test]
async fn enforces_max_body_limit_and_sanitizes_usage_endpoint() {
    let mock_gh_url = spawn_mock_server(Router::new().route(
        "/copilot_internal/user",
        get(|| async {
            Json(json!({
                "login": "personal-handle",
                "organization_login_list": ["secret-corp"],
                "organization_list": [{"login": "secret-corp", "name": "Secret Corp"}],
                "billable_owner": {"universal_key": "org:99", "account_type": "organization"},
                "analytics_tracking_id": "trk-secret",
                "endpoints": {"api": "https://api.business.githubcopilot.com"},
                "copilot_plan": "business",
                "quota_reset_date": "2027-01-01",
                "quota_snapshots": {
                    "premium_interactions": {
                        "entitlement": 300.0,
                        "remaining": 299.0,
                        "percent_remaining": 99.6,
                        "unlimited": false
                    }
                }
            }))
        }),
    ))
    .await;

    let tm = Arc::new(TokenManager::with_static_token_for_tests(
        "ghu_owner".into(),
        "tid_valid".into(),
        "http://127.0.0.1:9".into(),
        mock_gh_url,
        Duration::from_secs(600),
    ));
    let proxy = Arc::new(ProxyClient::new(tm).unwrap());

    let app = create_router(AppState::with_proxy(
        proxy,
        SecurityPolicyConfig {
            max_body_bytes: 1024,
            ..Default::default()
        },
    ));

    // 1. Oversized request body returns 413 Payload Too Large
    let oversized = vec![b'x'; 2048];
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/chat/completions")
                .header("host", "127.0.0.1:9876")
                .header("content-type", "application/json")
                .body(Body::from(oversized))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::PAYLOAD_TOO_LARGE);

    // 2. `/v1/usage` strips personal/org fields
    let (status, usage) = response_json(
        app.oneshot(
            Request::builder()
                .uri("/v1/usage")
                .header("host", "127.0.0.1:9876")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(usage["copilot_plan"], "business");
    assert_eq!(
        usage["quota_snapshots"]["premium_interactions"]["remaining"],
        299.0
    );
    let serialized = serde_json::to_string(&usage).unwrap();
    for forbidden in [
        "personal-handle",
        "secret-corp",
        "Secret Corp",
        "billable_owner",
        "analytics_tracking_id",
        "api.business.githubcopilot.com",
    ] {
        assert!(
            !serialized.contains(forbidden),
            "Sanitized /v1/usage leaked forbidden token: {forbidden}"
        );
    }
}
