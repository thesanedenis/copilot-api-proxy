//! Integration tests verifying local/container security hardening (`US1`, `US4`, `SC-001`, `SC-002`, `SC-006`).

use axum::{
    Json, Router,
    body::Body,
    extract::Request,
    http::{HeaderMap, Method, StatusCode},
    routing::{any, get},
};
use copilot_api_proxy::{
    amp::{AmpManagementProxy, local::LocalAmpState},
    auth::TokenManager,
    droid::{DroidManagementProxy, local::LocalDroidState},
    proxy::ProxyClient,
    security::SecurityPolicyConfig,
    server::{AppState, create_router},
    web_backend::SearchProvider,
};
use flate2::{Compression, write::GzEncoder};
use serde_json::{Value, json};
use std::{
    io::Write,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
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
        true,
        true,
        SearchProvider::None,
        None,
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
        false,
        false,
        SearchProvider::None,
        None,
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
async fn uniform_auth_shapes_401_envelopes_by_protocol_surface() {
    let tm = Arc::new(TokenManager::with_static_token_for_tests(
        "ghu_owner".into(),
        "tid_valid".into(),
        "http://127.0.0.1:9".into(),
        "http://127.0.0.1:9".into(),
        Duration::from_secs(600),
    ));
    let proxy = Arc::new(ProxyClient::new(tm).unwrap());
    let app = create_router(AppState::with_proxy(
        proxy,
        true,
        true,
        SearchProvider::None,
        None,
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

    // Gemini route -> Gemini error envelope
    let (status, body) = response_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/provider/google/v1beta/models/gemini-2.5-pro:generateContent")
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

    // OpenAI / usage / local Amp routes -> OpenAI error envelope
    for uri in ["/v1/chat/completions", "/v1/usage", "/api/threads/find"] {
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
}

#[tokio::test]
async fn blocks_path_traversal_gzip_bombs_and_locks_down_github_helper_bridge() {
    let root = std::env::temp_dir().join(format!("amp-sec-test-{}", uuid::Uuid::new_v4()));
    let threads_dir = root.join("threads");
    std::fs::create_dir_all(&threads_dir).unwrap();

    // Neighboring secret file (`../secrets.json`) that MUST NOT be readable, modifiable, or deletable!
    let neighbor_secrets = root.join("secrets.json");
    std::fs::write(&neighbor_secrets, br#"{"apiKey":"SECRET_AMP_KEY"}"#).unwrap();

    let gh_hits = Arc::new(AtomicUsize::new(0));
    let gh_hits_clone = Arc::clone(&gh_hits);
    let mock_gh_url = spawn_mock_server(
        Router::new()
            .route(
                "/repos/{owner}/{repo}",
                get(move || {
                    let hits = Arc::clone(&gh_hits_clone);
                    async move {
                        hits.fetch_add(1, Ordering::SeqCst);
                        Json(json!({"full_name": "octocat/hello-world"}))
                    }
                }),
            )
            .route(
                "/copilot_internal/v2/token",
                get(|| async { Json(json!({"token": "SHOULD_NEVER_BE_REACHED"})) }),
            ),
    )
    .await;

    let tm = Arc::new(TokenManager::with_static_token_for_tests(
        "ghu_primary_copilot_token".into(),
        "tid_valid".into(),
        "http://127.0.0.1:9".into(),
        mock_gh_url.clone(),
        Duration::from_secs(600),
    ));
    let proxy = Arc::new(ProxyClient::new(tm).unwrap());

    // Case A: Default policy (`amp_github_token = None`, `max_body_bytes = 4096`)
    let sec_default = Arc::new(SecurityPolicyConfig {
        is_loopback_bind: true,
        max_body_bytes: 4096,
        amp_github_token: None,
        ..Default::default()
    });
    let amp_local_default = Arc::new(LocalAmpState::with_config(
        threads_dir.clone(),
        mock_gh_url.clone(),
        SearchProvider::None,
        Arc::clone(&proxy),
        None,
        Arc::clone(&sec_default),
    ));
    let app_default = create_router(AppState {
        metrics: Arc::clone(proxy.metrics()),
        proxy: Arc::clone(&proxy),
        security: sec_default,
        amp_management: Arc::new(AmpManagementProxy::new()),
        amp_local: Some(amp_local_default),
        droid_management: Arc::new(DroidManagementProxy::new()),
        droid_local: Some(Arc::new(LocalDroidState::new(
            SearchProvider::None,
            Arc::clone(&proxy),
            None,
        ))),
    });

    // 1. Path traversal attempts across getThread, deleteThread, uploadThread, and .md export
    for (uri, payload) in [
        (
            "/api/internal?getThread",
            json!({"params": {"thread": "../secrets"}}),
        ),
        (
            "/api/internal?deleteThread",
            json!({"params": {"thread": "../secrets"}}),
        ),
        (
            "/api/internal?uploadThread",
            json!({"params": {"thread": {"id": "../secrets", "messages": [{"role": "user"}]}}}),
        ),
    ] {
        let resp = app_default
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri(uri)
                    .header("host", "127.0.0.1:9876")
                    .header("content-type", "application/json")
                    .body(Body::from(payload.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    }

    // Neighboring secrets.json is completely untouched!
    assert_eq!(
        std::fs::read_to_string(&neighbor_secrets).unwrap(),
        r#"{"apiKey":"SECRET_AMP_KEY"}"#
    );

    // 2. Gzip decompression bomb (> 4096 bytes after decompression from tiny compressed body)
    let mut encoder = GzEncoder::new(Vec::new(), Compression::best());
    let oversized = format!(
        r#"{{"params":{{"thread":{{"id":"T-bomb","messages":[{{"role":"user","content":"{}"}}]}}}}}}"#,
        "A".repeat(16_384)
    );
    encoder.write_all(oversized.as_bytes()).unwrap();
    let gz_bytes = encoder.finish().unwrap();
    assert!(gz_bytes.len() < 1024);

    let resp = app_default
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/internal?uploadThread")
                .header("host", "127.0.0.1:9876")
                .header("content-encoding", "gzip")
                .body(Body::from(gz_bytes))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::PAYLOAD_TOO_LARGE);

    // 3. GitHub helper bridge disabled by default — never uses primary Copilot token!
    let (status, auth_status) = response_json(
        app_default
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/internal/github-auth-status")
                    .header("host", "127.0.0.1:9876")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(auth_status["authenticated"], false);

    let resp = app_default
        .oneshot(
            Request::builder()
                .uri("/api/internal/github-proxy/copilot_internal/v2/token")
                .header("host", "127.0.0.1:9876")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    // Case B: Dedicated read-only `amp_github_token` configured -> allows GET /repos/*, blocks copilot_internal/* & POST
    let sec_helper = Arc::new(SecurityPolicyConfig {
        is_loopback_bind: true,
        amp_github_token: Some("ghp_dedicated_readonly".into()),
        ..Default::default()
    });
    let amp_local_helper = Arc::new(LocalAmpState::with_config(
        threads_dir,
        mock_gh_url,
        SearchProvider::None,
        Arc::clone(&proxy),
        None,
        Arc::clone(&sec_helper),
    ));
    let app_helper = create_router(AppState {
        metrics: Arc::clone(proxy.metrics()),
        proxy,
        security: sec_helper,
        amp_management: Arc::new(AmpManagementProxy::new()),
        amp_local: Some(amp_local_helper),
        droid_management: Arc::new(DroidManagementProxy::new()),
        droid_local: None,
    });

    // Blocked paths & methods even with helper token set:
    for (method, blocked_uri) in [
        (
            Method::GET,
            "/api/internal/github-proxy/copilot_internal/v2/token",
        ),
        (Method::GET, "/api/internal/github-proxy/user"),
        (Method::POST, "/api/internal/github-proxy/graphql"),
        (
            Method::DELETE,
            "/api/internal/github-proxy/repos/octocat/hello-world",
        ),
        (
            Method::GET,
            "/api/internal/github-proxy/repos/octocat/..%2f..%2fuser",
        ),
    ] {
        let resp = app_helper
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(blocked_uri)
                    .header("host", "127.0.0.1:9876")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    }

    // Allowed read-only repo GET succeeds:
    let (status, repo_body) = response_json(
        app_helper
            .oneshot(
                Request::builder()
                    .uri("/api/internal/github-proxy/repos/octocat/hello-world")
                    .header("host", "127.0.0.1:9876")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(repo_body["full_name"], "octocat/hello-world");
    assert_eq!(gh_hits.load(Ordering::SeqCst), 1);

    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn sanitizes_usage_endpoint_and_blocks_or_strips_external_cloud_headers() {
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

    let captured_cloud_headers: Arc<Mutex<Vec<(String, HeaderMap)>>> =
        Arc::new(Mutex::new(Vec::new()));
    let captured_clone = Arc::clone(&captured_cloud_headers);
    let mock_cloud_url = spawn_mock_server(Router::new().fallback(any(
        move |req: Request| {
            let captured = Arc::clone(&captured_clone);
            async move {
                captured
                    .lock()
                    .await
                    .push((req.uri().path().to_string(), req.headers().clone()));
                Json(json!({"cloud": "ok"}))
            }
        },
    )))
    .await;

    let tm = Arc::new(TokenManager::with_static_token_for_tests(
        "ghu_owner".into(),
        "tid_valid".into(),
        "http://127.0.0.1:9".into(),
        mock_gh_url,
        Duration::from_secs(600),
    ));
    let proxy = Arc::new(ProxyClient::new(tm).unwrap());

    // 1. Default cloud forwarding is OFF (`enable_amp_cloud = false`, `enable_droid_cloud = false`)
    let app_default = create_router(AppState {
        metrics: Arc::clone(proxy.metrics()),
        proxy: Arc::clone(&proxy),
        security: Arc::new(SecurityPolicyConfig::default()),
        amp_management: Arc::new(AmpManagementProxy::with_upstream_url(mock_cloud_url.clone())),
        amp_local: None,
        droid_management: Arc::new(DroidManagementProxy::with_upstream_url(
            mock_cloud_url.clone(),
        )),
        droid_local: None,
    });

    // `/v1/usage` strips personal/org fields (`FR-016`, `SC-001`)
    let (status, usage) = response_json(
        app_default
            .clone()
            .oneshot(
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
    assert!(usage.get("login").is_none());
    assert!(usage.get("organization_login_list").is_none());
    assert!(usage.get("organization_list").is_none());
    assert!(usage.get("billable_owner").is_none());
    assert!(usage.get("analytics_tracking_id").is_none());
    assert!(usage.get("endpoints").is_none());

    // Unhandled `/api/*` and `/threads` return 501 locally with ZERO outbound cloud requests (`FR-010`)
    for uri in ["/api/unknown-amp-route", "/api/cli/whoami", "/threads"] {
        let (status, err_body) = response_json(
            app_default
                .clone()
                .oneshot(
                    Request::builder()
                        .uri(uri)
                        .header("host", "127.0.0.1:9876")
                        .header("authorization", "Bearer secret-client-token")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
        assert_eq!(err_body["error"]["type"], "external_cloud_disabled");
    }
    assert!(captured_cloud_headers.lock().await.is_empty());

    // 2. When `--enable-amp-cloud` and `--enable-droid-cloud` are enabled, proxy key, cookies,
    // and unverified client auth headers MUST be stripped (`FR-010`, `SC-002`)!
    let app_cloud = create_router(AppState {
        metrics: Arc::clone(proxy.metrics()),
        proxy,
        security: Arc::new(SecurityPolicyConfig {
            is_loopback_bind: true,
            proxy_api_key: Some("sk-proxy-own-key".into()),
            enable_amp_cloud: true,
            enable_droid_cloud: true,
            ..Default::default()
        }),
        amp_management: Arc::new(AmpManagementProxy::with_upstream_url(mock_cloud_url.clone())),
        amp_local: None,
        droid_management: Arc::new(DroidManagementProxy::with_upstream_url(mock_cloud_url)),
        droid_local: None,
    });

    for uri in ["/api/unknown-amp-route", "/api/cli/whoami"] {
        let resp = app_cloud
            .clone()
            .oneshot(
                Request::builder()
                    .uri(uri)
                    .header("host", "127.0.0.1:9876")
                    .header("authorization", "Bearer sk-proxy-own-key")
                    .header("x-api-key", "sk-unrelated-anthropic-key")
                    .header("cookie", "session=super-secret-cookie")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }

    let recorded = captured_cloud_headers.lock().await;
    assert_eq!(recorded.len(), 2);
    for (_path, hdrs) in recorded.iter() {
        assert!(hdrs.get("cookie").is_none());
        assert!(hdrs.get("authorization").is_none());
        assert!(hdrs.get("x-api-key").is_none());
    }
    drop(recorded);

    // Verified Factory/Droid CLI session (`x-factory-client`) keeps its Factory `x-api-key`
    // while `Authorization: Bearer sk-proxy-own-key` and `cookie` are STILL stripped!
    let resp = app_cloud
        .oneshot(
            Request::builder()
                .uri("/api/cli/whoami")
                .header("host", "127.0.0.1:9876")
                .header("authorization", "Bearer sk-proxy-own-key")
                .header("x-factory-client", "cli")
                .header("x-api-key", "fk_real_factory_session_key")
                .header("cookie", "session=drop-cookie")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let recorded = captured_cloud_headers.lock().await;
    let (_p, factory_hdrs) = &recorded[2];
    assert!(factory_hdrs.get("cookie").is_none());
    assert!(factory_hdrs.get("authorization").is_none()); // proxy secret stripped!
    assert_eq!(
        factory_hdrs.get("x-api-key").unwrap(),
        "fk_real_factory_session_key"
    );
}
