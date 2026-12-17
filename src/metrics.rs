//! Prometheus text-format (`0.0.4`) metrics registry and HTTP middleware.
//!
//! Designed with zero external crate dependencies and strictly bounded label
//! cardinality (no raw paths, thread IDs, session IDs, or personal identifiers).

use crate::server::AppState;
use axum::extract::{Request, State};
use axum::http::{Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::RwLock;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::time::Instant;

/// Histogram buckets (in seconds) tuned for both sub-millisecond local probes
/// and long-running streaming LLM inference calls.
const DURATION_BUCKETS: &[f64] = &[
    0.005, 0.025, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0, 60.0, 120.0, 300.0,
];

#[derive(Default)]
struct HistogramValue {
    bucket_counts: [AtomicU64; DURATION_BUCKETS.len()],
    count: AtomicU64,
    sum_micros: AtomicU64,
}

impl HistogramValue {
    fn observe(&self, secs: f64) {
        let clamped = secs.max(0.0);
        for (i, &bound) in DURATION_BUCKETS.iter().enumerate() {
            if clamped <= bound {
                self.bucket_counts[i].fetch_add(1, Ordering::Relaxed);
            }
        }
        self.count.fetch_add(1, Ordering::Relaxed);
        let micros = (clamped * 1_000_000.0) as u64;
        self.sum_micros.fetch_add(micros, Ordering::Relaxed);
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct HttpCounterKey {
    method: &'static str,
    route: &'static str,
    status_class: &'static str,
    status: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct HttpHistKey {
    method: &'static str,
    route: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct UpstreamCounterKey {
    endpoint: &'static str,
    initiator: &'static str,
    vision: &'static str,
    status: String,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct TokenExchangeKey {
    trigger: &'static str,
    outcome: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct ProbeInterceptKey {
    surface: &'static str,
    trigger: &'static str,
    outcome: &'static str,
}

#[derive(Debug, Clone, Default)]
struct QuotaGaugeEntry {
    entitlement: Option<f64>,
    remaining: Option<f64>,
    percent_remaining: Option<f64>,
}

/// Process-scoped or `AppState`-scoped Prometheus metrics registry.
pub struct MetricsRegistry {
    started_at: Instant,
    in_flight_requests: AtomicI64,
    http_requests: RwLock<BTreeMap<HttpCounterKey, u64>>,
    http_durations: RwLock<BTreeMap<HttpHistKey, HistogramValue>>,
    upstream_requests: RwLock<BTreeMap<UpstreamCounterKey, u64>>,
    upstream_durations: RwLock<BTreeMap<&'static str, HistogramValue>>,
    token_exchanges: RwLock<BTreeMap<TokenExchangeKey, u64>>,
    security_rejections: RwLock<BTreeMap<&'static str, u64>>,
    probe_intercepts: RwLock<BTreeMap<ProbeInterceptKey, u64>>,
    quota_gauges: RwLock<BTreeMap<String, QuotaGaugeEntry>>,
}

impl Default for MetricsRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl MetricsRegistry {
    pub fn new() -> Self {
        Self {
            started_at: Instant::now(),
            in_flight_requests: AtomicI64::new(0),
            http_requests: RwLock::new(BTreeMap::new()),
            http_durations: RwLock::new(BTreeMap::new()),
            upstream_requests: RwLock::new(BTreeMap::new()),
            upstream_durations: RwLock::new(BTreeMap::new()),
            token_exchanges: RwLock::new(BTreeMap::new()),
            security_rejections: RwLock::new(BTreeMap::new()),
            probe_intercepts: RwLock::new(BTreeMap::new()),
            quota_gauges: RwLock::new(BTreeMap::new()),
        }
    }

    pub fn inc_in_flight(&self) {
        self.in_flight_requests.fetch_add(1, Ordering::Relaxed);
    }

    pub fn dec_in_flight(&self) {
        self.in_flight_requests.fetch_sub(1, Ordering::Relaxed);
    }

    pub fn record_http_request(&self, method: &Method, path: &str, status: StatusCode, elapsed: f64) {
        let method_label = normalize_method(method);
        let route_label = normalize_inbound_route(path);
        let code = status.as_u16();
        let status_class = match code / 100 {
            1 => "1xx",
            2 => "2xx",
            3 => "3xx",
            4 => "4xx",
            _ => "5xx",
        };

        if let Ok(mut map) = self.http_requests.write() {
            *map.entry(HttpCounterKey {
                method: method_label,
                route: route_label,
                status_class,
                status: code,
            })
            .or_insert(0) += 1;
        }

        let hist_key = HttpHistKey {
            method: method_label,
            route: route_label,
        };
        if let Ok(map) = self.http_durations.read()
            && let Some(hist) = map.get(&hist_key)
        {
            hist.observe(elapsed);
            return;
        }
        if let Ok(mut map) = self.http_durations.write() {
            map.entry(hist_key).or_default().observe(elapsed);
        }
    }

    pub fn record_upstream_request(
        &self,
        upstream_path: &str,
        initiator: Option<&str>,
        is_vision: bool,
        status: Option<u16>,
        elapsed: f64,
    ) {
        let endpoint = normalize_upstream_endpoint(upstream_path);
        let initiator_label = match initiator {
            Some("agent") => "agent",
            Some("user") => "user",
            _ => "none",
        };
        let vision_label = if is_vision { "true" } else { "false" };
        let status_label = status
            .map(|c| c.to_string())
            .unwrap_or_else(|| "error".to_string());

        if let Ok(mut map) = self.upstream_requests.write() {
            *map.entry(UpstreamCounterKey {
                endpoint,
                initiator: initiator_label,
                vision: vision_label,
                status: status_label,
            })
            .or_insert(0) += 1;
        }

        if let Ok(map) = self.upstream_durations.read()
            && let Some(hist) = map.get(endpoint)
        {
            hist.observe(elapsed);
            return;
        }
        if let Ok(mut map) = self.upstream_durations.write() {
            map.entry(endpoint).or_default().observe(elapsed);
        }
    }

    pub fn record_token_exchange(&self, trigger: &'static str, success: bool) {
        let outcome = if success { "success" } else { "failure" };
        if let Ok(mut map) = self.token_exchanges.write() {
            *map.entry(TokenExchangeKey { trigger, outcome }).or_insert(0) += 1;
        }
    }

    pub fn record_security_rejection(&self, reason: &'static str) {
        if let Ok(mut map) = self.security_rejections.write() {
            *map.entry(reason).or_insert(0) += 1;
        }
    }

    pub fn record_probe_intercept(
        &self,
        surface: &'static str,
        trigger: &'static str,
        healthy: bool,
    ) {
        let outcome = if healthy { "healthy" } else { "unhealthy" };
        if let Ok(mut map) = self.probe_intercepts.write() {
            *map.entry(ProbeInterceptKey {
                surface,
                trigger,
                outcome,
            })
            .or_insert(0) += 1;
        }
    }

    pub fn update_quota_snapshot(&self, snapshot: &crate::proxy::SanitizedUsageSnapshot) {
        let Some(ref categories) = snapshot.quota_snapshots else {
            return;
        };
        if let Ok(mut map) = self.quota_gauges.write() {
            for (name, cat) in categories {
                if name.len() <= 64
                    && name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
                {
                    map.insert(
                        name.clone(),
                        QuotaGaugeEntry {
                            entitlement: cat.entitlement,
                            remaining: cat.remaining.or(cat.quota_remaining),
                            percent_remaining: cat.percent_remaining,
                        },
                    );
                }
            }
        }
    }

    /// Render all registered metrics in Prometheus `0.0.4` text exposition format.
    pub fn render(&self, session_healthy: bool, session_expiry_secs: f64) -> String {
        let mut out = String::with_capacity(4096);

        // Build info
        let _ = writeln!(
            out,
            "# HELP copilot_proxy_build_info Build metadata for copilot-api-proxy.\n\
             # TYPE copilot_proxy_build_info gauge\n\
             copilot_proxy_build_info{{version=\"{}\"}} 1",
            escape_label(env!("CARGO_PKG_VERSION"))
        );

        // Uptime
        let uptime = self.started_at.elapsed().as_secs_f64();
        let _ = writeln!(
            out,
            "# HELP copilot_proxy_uptime_seconds Process uptime in seconds.\n\
             # TYPE copilot_proxy_uptime_seconds gauge\n\
             copilot_proxy_uptime_seconds {uptime:.3}"
        );

        // In-flight HTTP requests
        let in_flight = self.in_flight_requests.load(Ordering::Relaxed).max(0);
        let _ = writeln!(
            out,
            "# HELP copilot_proxy_in_flight_requests Number of HTTP requests currently being processed.\n\
             # TYPE copilot_proxy_in_flight_requests gauge\n\
             copilot_proxy_in_flight_requests {in_flight}"
        );

        // Session health & remaining TTL
        let healthy_val = if session_healthy { 1 } else { 0 };
        let _ = writeln!(
            out,
            "# HELP copilot_proxy_session_healthy 1 if cached Copilot session token is present and unexpired, 0 otherwise.\n\
             # TYPE copilot_proxy_session_healthy gauge\n\
             copilot_proxy_session_healthy {healthy_val}\n\
             # HELP copilot_proxy_session_expiry_seconds Remaining lifetime of cached Copilot session token in seconds.\n\
             # TYPE copilot_proxy_session_expiry_seconds gauge\n\
             copilot_proxy_session_expiry_seconds {session_expiry_secs:.3}"
        );

        // Inbound HTTP request counters
        let _ = writeln!(
            out,
            "# HELP copilot_proxy_http_requests_total Total inbound HTTP requests by normalized route and status.\n\
             # TYPE copilot_proxy_http_requests_total counter"
        );
        if let Ok(map) = self.http_requests.read() {
            for (k, v) in map.iter() {
                let _ = writeln!(
                    out,
                    "copilot_proxy_http_requests_total{{method=\"{}\",route=\"{}\",status_class=\"{}\",status=\"{}\"}} {v}",
                    k.method, k.route, k.status_class, k.status
                );
            }
        }

        // Inbound HTTP duration histograms
        let _ = writeln!(
            out,
            "# HELP copilot_proxy_http_request_duration_seconds Inbound HTTP request duration in seconds.\n\
             # TYPE copilot_proxy_http_request_duration_seconds histogram"
        );
        if let Ok(map) = self.http_durations.read() {
            for (k, hist) in map.iter() {
                let total_count = hist.count.load(Ordering::Relaxed);
                let sum_secs = hist.sum_micros.load(Ordering::Relaxed) as f64 / 1_000_000.0;
                for (i, &bound) in DURATION_BUCKETS.iter().enumerate() {
                    let bcount = hist.bucket_counts[i].load(Ordering::Relaxed);
                    let _ = writeln!(
                        out,
                        "copilot_proxy_http_request_duration_seconds_bucket{{method=\"{}\",route=\"{}\",le=\"{bound}\"}} {bcount}",
                        k.method, k.route
                    );
                }
                let _ = writeln!(
                    out,
                    "copilot_proxy_http_request_duration_seconds_bucket{{method=\"{}\",route=\"{}\",le=\"+Inf\"}} {total_count}\n\
                     copilot_proxy_http_request_duration_seconds_sum{{method=\"{}\",route=\"{}\"}} {sum_secs:.6}\n\
                     copilot_proxy_http_request_duration_seconds_count{{method=\"{}\",route=\"{}\"}} {total_count}",
                    k.method, k.route, k.method, k.route, k.method, k.route
                );
            }
        }

        // Upstream CAPI requests
        let _ = writeln!(
            out,
            "# HELP copilot_proxy_upstream_requests_total Total upstream GitHub Copilot CAPI requests by endpoint, X-Initiator, vision flag, and status.\n\
             # TYPE copilot_proxy_upstream_requests_total counter"
        );
        if let Ok(map) = self.upstream_requests.read() {
            for (k, v) in map.iter() {
                let _ = writeln!(
                    out,
                    "copilot_proxy_upstream_requests_total{{endpoint=\"{}\",initiator=\"{}\",vision=\"{}\",status=\"{}\"}} {v}",
                    k.endpoint,
                    k.initiator,
                    k.vision,
                    escape_label(&k.status)
                );
            }
        }

        // Upstream CAPI latency histograms
        let _ = writeln!(
            out,
            "# HELP copilot_proxy_upstream_duration_seconds Upstream GitHub Copilot CAPI response header latency in seconds.\n\
             # TYPE copilot_proxy_upstream_duration_seconds histogram"
        );
        if let Ok(map) = self.upstream_durations.read() {
            for (&endpoint, hist) in map.iter() {
                let total_count = hist.count.load(Ordering::Relaxed);
                let sum_secs = hist.sum_micros.load(Ordering::Relaxed) as f64 / 1_000_000.0;
                for (i, &bound) in DURATION_BUCKETS.iter().enumerate() {
                    let bcount = hist.bucket_counts[i].load(Ordering::Relaxed);
                    let _ = writeln!(
                        out,
                        "copilot_proxy_upstream_duration_seconds_bucket{{endpoint=\"{endpoint}\",le=\"{bound}\"}} {bcount}"
                    );
                }
                let _ = writeln!(
                    out,
                    "copilot_proxy_upstream_duration_seconds_bucket{{endpoint=\"{endpoint}\",le=\"+Inf\"}} {total_count}\n\
                     copilot_proxy_upstream_duration_seconds_sum{{endpoint=\"{endpoint}\"}} {sum_secs:.6}\n\
                     copilot_proxy_upstream_duration_seconds_count{{endpoint=\"{endpoint}\"}} {total_count}"
                );
            }
        }

        // Token exchanges
        let _ = writeln!(
            out,
            "# HELP copilot_proxy_token_exchanges_total Total GitHub-to-Copilot session token exchanges by trigger and outcome.\n\
             # TYPE copilot_proxy_token_exchanges_total counter"
        );
        if let Ok(map) = self.token_exchanges.read() {
            for (k, v) in map.iter() {
                let _ = writeln!(
                    out,
                    "copilot_proxy_token_exchanges_total{{trigger=\"{}\",outcome=\"{}\"}} {v}",
                    k.trigger, k.outcome
                );
            }
        }

        // Security rejections
        let _ = writeln!(
            out,
            "# HELP copilot_proxy_security_rejections_total Inbound requests rejected by security middleware.\n\
             # TYPE copilot_proxy_security_rejections_total counter"
        );
        if let Ok(map) = self.security_rejections.read() {
            for (reason, v) in map.iter() {
                let _ = writeln!(
                    out,
                    "copilot_proxy_security_rejections_total{{reason=\"{reason}\"}} {v}"
                );
            }
        }

        // Intercepted LiteLLM health probes
        let _ = writeln!(
            out,
            "# HELP copilot_proxy_health_probes_intercepted_total Synthetic LiteLLM health-check probes answered locally with zero upstream quota.\n\
             # TYPE copilot_proxy_health_probes_intercepted_total counter"
        );
        if let Ok(map) = self.probe_intercepts.read() {
            for (k, v) in map.iter() {
                let _ = writeln!(
                    out,
                    "copilot_proxy_health_probes_intercepted_total{{surface=\"{}\",trigger=\"{}\",outcome=\"{}\"}} {v}",
                    k.surface, k.trigger, k.outcome
                );
            }
        }

        // Passively observed quota snapshots (populated when `/v1/usage` is queried)
        if let Ok(map) = self.quota_gauges.read()
            && !map.is_empty()
        {
            let _ = writeln!(
                out,
                "# HELP copilot_proxy_quota_entitlement Last observed monthly Copilot quota entitlement from /v1/usage.\n\
                 # TYPE copilot_proxy_quota_entitlement gauge"
            );
            for (cat, q) in map.iter() {
                if let Some(val) = q.entitlement {
                    let _ = writeln!(
                        out,
                        "copilot_proxy_quota_entitlement{{category=\"{}\"}} {val}",
                        escape_label(cat)
                    );
                }
            }

            let _ = writeln!(
                out,
                "# HELP copilot_proxy_quota_remaining Last observed remaining monthly Copilot quota from /v1/usage.\n\
                 # TYPE copilot_proxy_quota_remaining gauge"
            );
            for (cat, q) in map.iter() {
                if let Some(val) = q.remaining {
                    let _ = writeln!(
                        out,
                        "copilot_proxy_quota_remaining{{category=\"{}\"}} {val}",
                        escape_label(cat)
                    );
                }
            }

            let _ = writeln!(
                out,
                "# HELP copilot_proxy_quota_percent_remaining Last observed remaining Copilot quota percentage from /v1/usage.\n\
                 # TYPE copilot_proxy_quota_percent_remaining gauge"
            );
            for (cat, q) in map.iter() {
                if let Some(val) = q.percent_remaining {
                    let _ = writeln!(
                        out,
                        "copilot_proxy_quota_percent_remaining{{category=\"{}\"}} {val}",
                        escape_label(cat)
                    );
                }
            }
        }

        out
    }
}

fn escape_label(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}

fn normalize_method(method: &Method) -> &'static str {
    match *method {
        Method::GET => "GET",
        Method::POST => "POST",
        Method::PUT => "PUT",
        Method::PATCH => "PATCH",
        Method::DELETE => "DELETE",
        Method::HEAD => "HEAD",
        Method::OPTIONS => "OPTIONS",
        _ => "OTHER",
    }
}

/// Normalize arbitrary request paths into a small fixed set of canonical route labels
/// so dynamic model names or path segments never create unbounded Prometheus series.
pub fn normalize_inbound_route(path: &str) -> &'static str {
    if path.starts_with("/v1beta/") || path.starts_with("/v1/v1beta/") {
        if path.ends_with(":generateContent") {
            return "/v1beta/generateContent";
        }
        if path.ends_with(":streamGenerateContent") {
            return "/v1beta/streamGenerateContent";
        }
        if path.ends_with(":countTokens") {
            return "/v1beta/countTokens";
        }
        return "/v1beta/other";
    }

    let trimmed = path
        .strip_prefix("/v1/v1/")
        .or_else(|| path.strip_prefix("/v1/"))
        .or_else(|| path.strip_prefix('/'))
        .unwrap_or(path);

    match trimmed {
        "healthz" => "/healthz",
        "readyz" => "/readyz",
        "metrics" => "/metrics",
        "usage" => "/v1/usage",
        "chat/completions" => "/v1/chat/completions",
        "responses" => "/v1/responses",
        "embeddings" => "/v1/embeddings",
        "models" => "/v1/models",
        "messages" => "/v1/messages",
        "messages/count_tokens" => "/v1/messages/count_tokens",
        _ if path.starts_with("/v1/") => "/v1/other",
        _ => "/other",
    }
}

fn normalize_upstream_endpoint(upstream_path: &str) -> &'static str {
    let without_query = upstream_path.split('?').next().unwrap_or(upstream_path);
    match without_query {
        "/chat/completions" => "/chat/completions",
        "/responses" => "/responses",
        "/v1/messages" => "/v1/messages",
        "/v1/messages/count_tokens" => "/v1/messages/count_tokens",
        "/embeddings" => "/embeddings",
        "/models" => "/models",
        _ => "/other",
    }
}

/// `GET /metrics` handler returning Prometheus `0.0.4` exposition payload.
pub async fn metrics_handler(State(state): State<AppState>) -> Response {
    let (healthy, expiry_secs) = state.proxy.session_metrics_state().await;
    let body = state.metrics.render(healthy, expiry_secs);
    (
        StatusCode::OK,
        [(
            header::CONTENT_TYPE,
            "text/plain; version=0.0.4; charset=utf-8",
        )],
        body,
    )
        .into_response()
}

/// Outer Axum middleware recording in-flight gauge, HTTP request counters, and latency histograms.
pub async fn track_http_metrics_middleware(
    State(state): State<AppState>,
    req: Request,
    next: Next,
) -> Response {
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let started = Instant::now();

    state.metrics.inc_in_flight();
    let resp = next.run(req).await;
    state.metrics.dec_in_flight();

    state
        .metrics
        .record_http_request(&method, &path, resp.status(), started.elapsed().as_secs_f64());
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn route_normalization_bounds_dynamic_path_segments() {
        assert_eq!(normalize_inbound_route("/v1/v1/messages"), "/v1/messages");
        assert_eq!(normalize_inbound_route("/messages"), "/v1/messages");
        assert_eq!(normalize_inbound_route("/responses"), "/v1/responses");
        assert_eq!(
            normalize_inbound_route("/v1beta/models/gemini-2.5-pro:generateContent"),
            "/v1beta/generateContent"
        );
        assert_eq!(
            normalize_inbound_route(
                "/v1beta/publishers/google/models/gemini-2.5-flash:streamGenerateContent"
            ),
            "/v1beta/streamGenerateContent"
        );
        assert_eq!(
            normalize_inbound_route("/v1beta/models/gemini-2.5-pro:countTokens"),
            "/v1beta/countTokens"
        );
        assert_eq!(
            normalize_inbound_route("/unknown/random-uuid-9999"),
            "/other"
        );
        assert_eq!(normalize_inbound_route("/metrics"), "/metrics");
    }
}
