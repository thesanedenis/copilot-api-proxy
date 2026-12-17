//! Integration tests verifying Prometheus `0.0.4` metrics exposition (`/metrics` & dedicated metrics router).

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
    server::{AppState, create_metrics_router, create_router},
};
use serde_json::json;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use tower::ServiceExt;

async fn spawn_mock_server(router: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    format!("http://{addr}")
}

#[tokio::test]
async fn exports_prometheus_metrics_with_bounded_labels_and_zero_pii() {
    let capi_calls = Arc::new(AtomicUsize::new(0));
    let capi_ref = Arc::clone(&capi_calls);

    let mock_capi_url = spawn_mock_server(
        Router::new()
            .route(
                "/chat/completions",
                post(move |headers: HeaderMap| {
                    let calls = Arc::clone(&capi_ref);
                    async move {
                        let n = calls.fetch_add(1, Ordering::SeqCst) + 1;
                        let auth = headers
                            .get("authorization")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("");
                        if auth == "Bearer tid_1" && n == 1 {
                            return StatusCode::FORBIDDEN.into_response();
                        }
                        Json(json!({
                            "id": "chatcmpl-ok",
                            "choices": [{"index": 0, "message": {"role": "assistant", "content": "hi"}, "finish_reason": "stop"}]
                        }))
                        .into_response()
                    }
                }),
            )
            .route(
                "/responses",
                post(|| async {
                    Json(json!({"id": "resp_ok", "object": "response", "status": "completed"}))
                }),
            ),
    )
    .await;

    let ex_calls = Arc::new(AtomicUsize::new(0));
    let ex_ref = Arc::clone(&ex_calls);
    let capi_for_gh = mock_capi_url.clone();
    let mock_gh_url = spawn_mock_server(
        Router::new()
            .route(
                "/copilot_internal/v2/token",
                get(move || {
                    let ex = Arc::clone(&ex_ref);
                    let api = capi_for_gh.clone();
                    async move {
                        let idx = ex.fetch_add(1, Ordering::SeqCst) + 1;
                        Json(json!({
                            "token": format!("tid_{idx}"),
                            "refresh_in": 3600,
                            "endpoints": {"api": api}
                        }))
                    }
                }),
            )
            .route(
                "/copilot_internal/user",
                get(|| async {
                    Json(json!({
                        "login": "secret-github-owner",
                        "organization_login_list": ["secret-org"],
                        "copilot_plan": "business",
                        "quota_snapshots": {
                            "premium_interactions": {
                                "entitlement": 300.0,
                                "remaining": 245.0,
                                "percent_remaining": 81.6
                            }
                        }
                    }))
                }),
            ),
    )
    .await;

    let tm = Arc::new(
        TokenManager::with_github_api_base(
            AccountCredentialSource {
                token: "ghu_secret_token".into(),
                source: CredentialSourceKind::CopilotSecretFile,
            },
            mock_gh_url,
            ClientIdentityProfile::default(),
        )
        .await
        .unwrap(),
    );
    let proxy = Arc::new(ProxyClient::new(tm).unwrap());
    let state = AppState::with_proxy(
        proxy,
        SecurityPolicyConfig {
            is_loopback_bind: false,
            proxy_api_key: Some("sk-k8s-key".into()),
            metrics_require_auth: false,
            ..Default::default()
        },
    );
    let app = create_router(state.clone());
    let dedicated_metrics_app = create_metrics_router(state);

    // 1. Unauthorized call + Cross-Origin call increment security rejection counters
    let _ = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v1/models")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let _ = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v1/models")
                .header("origin", "https://evil.example")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    // 2. LiteLLM health probe intercepted locally
    let _ = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/chat/completions")
                .header("authorization", "Bearer sk-k8s-key")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"model": "gpt-5.4", "messages": [{"role": "user", "content": "Hey how's it going?"}], "max_tokens": 16})
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();

    // 3. Real user turn (triggers 403 -> reactive_403 token refresh -> 200 OK!)
    let chat_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/chat/completions")
                .header("authorization", "Bearer sk-k8s-key")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "model": "gpt-5.4",
                        "messages": [{
                            "role": "user",
                            "content": [
                                {"type": "text", "text": "Describe image"},
                                {"type": "image_url", "image_url": {"url": "https://example.com/a.png"}}
                            ]
                        }]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(chat_resp.status(), StatusCode::OK);

    // 4. Agent tool-loop turn on `/v1/responses`
    let _ = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/responses")
                .header("authorization", "Bearer sk-k8s-key")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "model": "gpt-5.4",
                        "input": [{"type": "function_call_output", "call_id": "c1", "output": "ok"}]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();

    // 5. Dynamic unknown UUID path + Gemini `/v1beta` model path + `/v1/usage` lookup
    let _ = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/unknown/T-super-unique-thread-9999")
                .header("authorization", "Bearer sk-k8s-key")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let _ = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1beta/models/gemini-2.5-pro-custom-999:countTokens")
                .header("authorization", "Bearer sk-k8s-key")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"contents": [{"role": "user", "parts": [{"text": "hello"}]}]})
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let _ = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v1/usage")
                .header("authorization", "Bearer sk-k8s-key")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    // 6. Scrape `/metrics` WITHOUT auth on main port (and verify dedicated metrics router matches)
    let metrics_resp = app
        .oneshot(
            Request::builder()
                .uri("/metrics")
                .header("host", "copilot-proxy.monitoring.svc.cluster.local:9876")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(metrics_resp.status(), StatusCode::OK);
    assert_eq!(
        metrics_resp.headers().get("content-type").unwrap(),
        "text/plain; version=0.0.4; charset=utf-8"
    );

    let text = String::from_utf8(
        axum::body::to_bytes(metrics_resp.into_body(), usize::MAX)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();

    assert!(text.contains(&format!(
        "copilot_proxy_build_info{{version=\"{}\"}} 1",
        env!("CARGO_PKG_VERSION")
    )));
    assert!(text.contains("copilot_proxy_session_healthy 1"));
    assert!(text.contains("copilot_proxy_token_exchanges_total{trigger=\"initial\",outcome=\"success\"} 1"));
    assert!(text.contains("copilot_proxy_token_exchanges_total{trigger=\"reactive_403\",outcome=\"success\"} 1"));
    assert!(text.contains("copilot_proxy_upstream_requests_total{endpoint=\"/chat/completions\",initiator=\"user\",vision=\"true\",status=\"403\"} 1"));
    assert!(text.contains("copilot_proxy_upstream_requests_total{endpoint=\"/chat/completions\",initiator=\"user\",vision=\"true\",status=\"200\"} 1"));
    assert!(text.contains("copilot_proxy_upstream_requests_total{endpoint=\"/responses\",initiator=\"agent\",vision=\"false\",status=\"200\"} 1"));
    assert!(text.contains("copilot_proxy_health_probes_intercepted_total{surface=\"openai_chat\",trigger=\"litellm_signature\",outcome=\"healthy\"} 1"));
    assert!(text.contains("copilot_proxy_security_rejections_total{reason=\"unauthorized_api_key\"} 1"));
    assert!(text.contains("copilot_proxy_security_rejections_total{reason=\"cross_origin\"} 1"));
    assert!(text.contains("copilot_proxy_quota_entitlement{category=\"premium_interactions\"} 300"));
    assert!(text.contains("copilot_proxy_quota_remaining{category=\"premium_interactions\"} 245"));

    // High-cardinality dynamic IDs and personal/secret identifiers MUST NEVER appear in `/metrics`!
    assert!(!text.contains("T-super-unique-thread-9999"));
    assert!(!text.contains("secret-github-owner"));
    assert!(!text.contains("secret-org"));
    assert!(!text.contains("ghu_secret_token"));
    assert!(!text.contains("sk-k8s-key"));

    // Dedicated metrics router also serves `/metrics`
    let ded_resp = dedicated_metrics_app
        .oneshot(Request::builder().uri("/metrics").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(ded_resp.status(), StatusCode::OK);
}

#[tokio::test]
async fn metrics_require_auth_blocks_unauthenticated_scrape_when_enabled() {
    let tm = Arc::new(TokenManager::with_static_token_for_tests(
        "ghu_owner".into(),
        "tid_ok".into(),
        "http://127.0.0.1:9".into(),
        "http://127.0.0.1:9".into(),
        std::time::Duration::from_secs(600),
    ));
    let proxy = Arc::new(ProxyClient::new(tm).unwrap());
    let app = create_router(AppState::with_proxy(
        proxy,
        SecurityPolicyConfig {
            is_loopback_bind: false,
            proxy_api_key: Some("sk-metrics-locked".into()),
            metrics_require_auth: true,
            ..Default::default()
        },
    ));

    let unauth = app
        .clone()
        .oneshot(Request::builder().uri("/metrics").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

    let authed = app
        .oneshot(
            Request::builder()
                .uri("/metrics")
                .header("authorization", "Bearer sk-metrics-locked")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(authed.status(), StatusCode::OK);
}

#[tokio::test]
async fn dedicated_metrics_router_allows_internal_scrape_while_blocking_browser_origin() {
    let tm = Arc::new(TokenManager::with_static_token_for_tests(
        "ghu_owner".into(),
        "tid_ok".into(),
        "http://127.0.0.1:9".into(),
        "http://127.0.0.1:9".into(),
        std::time::Duration::from_secs(600),
    ));
    let proxy = Arc::new(ProxyClient::new(tm).unwrap());
    let state = AppState::with_proxy(
        proxy,
        SecurityPolicyConfig {
            is_loopback_bind: false,
            proxy_api_key: Some("sk-ingress-locked".into()),
            metrics_require_auth: true,
            ..Default::default()
        },
    );
    let metrics_app = create_metrics_router(state);

    // Unauthenticated Prometheus scrape succeeds on the isolated metrics listener
    // even when `--metrics-require-auth` locks `/metrics` on the main ingress listener.
    let scrape = metrics_app
        .clone()
        .oneshot(Request::builder().uri("/metrics").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(scrape.status(), StatusCode::OK);

    // Cross-origin browser reads remain blocked on the metrics listener too.
    let browser_req = metrics_app
        .oneshot(
            Request::builder()
                .uri("/metrics")
                .header("origin", "https://evil.example")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(browser_req.status(), StatusCode::FORBIDDEN);
}
