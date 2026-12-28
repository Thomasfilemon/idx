//! On-demand public fundamentals for IDX equities. The FY2025 snapshot is independent.

use std::{
    collections::HashMap,
    env::VarError,
    sync::Mutex,
    time::{Duration, Instant},
};

use axum::{
    extract::{rejection::QueryRejection, Query, Request, State},
    http::{header, HeaderValue, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
    Json,
};
use idx::{
    http::count_request_attempts,
    model::{Fundamentals, Symbol},
    output::json::{Envelope, SCHEMA_FUNDAMENTALS},
    service,
};
use serde::Deserialize;
use tokio::sync::Semaphore;

use super::{error, provider_error, public_envelope, timed_out, AppState, TIMEOUT};

pub(super) const PATH: &str = "/api/fundamentals/live";
pub(super) const ENABLED_ENV: &str = "IDX_API_PUBLIC_FUNDAMENTALS_ENABLED";
const ATTEMPTS: &str = "x-idx-upstream-attempts";
const CACHE_TTL: Duration = Duration::from_secs(300);
const CACHE_CAPACITY: usize = 128;
const MAX_STALE_AGE: chrono::Duration = chrono::Duration::hours(24);

pub(super) fn configured(value: Result<String, VarError>) -> anyhow::Result<bool> {
    match value.as_deref() {
        Err(VarError::NotPresent) => Ok(false),
        Ok("true") => Ok(true),
        Ok("false") => Ok(false),
        _ => anyhow::bail!("{ENABLED_ENV} must be true or false"),
    }
}

type CachedReport = (Instant, Envelope<Fundamentals>);

pub(super) struct Access {
    slots: Semaphore,
    reports: Mutex<HashMap<Symbol, CachedReport>>,
}

impl Access {
    pub(super) fn new() -> Self {
        Self {
            slots: Semaphore::new(1),
            reports: Mutex::new(HashMap::new()),
        }
    }

    fn cached(&self, ticker: &Symbol, now: Instant) -> Option<Response> {
        let mut reports = self.reports.lock().expect("fundamentals cache mutex");
        let (saved_at, report) = reports.get(ticker)?;
        let remaining = CACHE_TTL.saturating_sub(now.saturating_duration_since(*saved_at));
        if remaining.is_zero() {
            reports.remove(ticker);
            return None;
        }
        let mut report = report.clone();
        drop(reports);
        report.cached = true;
        let mut response = cacheable(report, remaining);
        response
            .headers_mut()
            .insert("x-idx-fundamentals-cache", HeaderValue::from_static("hit"));
        Some(response)
    }

    fn remember(&self, now: Instant, report: Envelope<Fundamentals>) {
        let ticker = report.data.symbol.clone();
        let mut reports = self.reports.lock().expect("fundamentals cache mutex");
        if reports.len() == CACHE_CAPACITY && !reports.contains_key(&ticker) {
            reports.retain(|_, (saved_at, _)| now.saturating_duration_since(*saved_at) < CACHE_TTL);
            if reports.len() == CACHE_CAPACITY {
                let oldest = reports
                    .iter()
                    .min_by_key(|(symbol, (saved_at, _))| (*saved_at, *symbol))
                    .map(|(symbol, _)| symbol.clone())
                    .expect("a full fundamentals cache has entries");
                reports.remove(&oldest);
            }
        }
        reports.insert(ticker, (now, report));
    }
}

fn cacheable(report: Envelope<Fundamentals>, remaining: Duration) -> Response {
    let mut response = Json(report).into_response();
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_str(&format!("public, max-age={}", remaining.as_secs()))
            .expect("valid cache duration"),
    );
    response
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct LiveQuery {
    symbol: String,
}

fn invalid() -> super::ApiError {
    error(
        StatusCode::BAD_REQUEST,
        "invalid_fundamentals_query",
        "Supply one IDX equity symbol.",
    )
}

// Outside the shared budget so its early rejections and method errors also
// carry the route's policy. Fresh success is the only cache opt-in.
pub(super) async fn cache_policy(req: Request, next: Next) -> Response {
    let is_live = req.uri().path() == PATH;
    let mut response = next.run(req).await;
    if is_live {
        let success = response.status() == StatusCode::OK;
        let headers = response.headers_mut();
        if !success || !headers.contains_key(header::CACHE_CONTROL) {
            headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        }
        if !headers.contains_key(ATTEMPTS) {
            headers.insert(ATTEMPTS, HeaderValue::from_static("0"));
        }
    }
    response
}

fn usable(data: &Fundamentals) -> bool {
    let mixed_currency = matches!(
        (&data.currency, &data.financial_currency),
        (Some(trading), Some(financial)) if !trading.eq_ignore_ascii_case(financial)
    );
    [
        data.valuation.market_cap,
        data.per_share.eps_ttm,
        data.valuation.pe_trailing,
        data.profitability.roe_pct,
        data.profitability.roa_pct,
        data.dividend.yield_pct,
        data.health.debt_to_equity,
    ]
    .into_iter()
    .flatten()
    .any(f64::is_finite)
        || (!mixed_currency && data.valuation.price_to_book.is_some_and(f64::is_finite))
}

pub(super) async fn get(
    State(state): State<AppState>,
    query: Result<Query<LiveQuery>, QueryRejection>,
) -> Response {
    let Some(access) = state.live_fundamentals.as_ref() else {
        return error(
            StatusCode::NOT_FOUND,
            "fundamentals_disabled",
            "Public live fundamentals are disabled.",
        )
        .into_response();
    };
    let Ok(Query(query)) = query else {
        return invalid().into_response();
    };
    let Ok(symbol) = Symbol::parse(&query.symbol) else {
        return invalid().into_response();
    };
    if symbol.is_index() {
        return invalid().into_response();
    }
    // The issuer universe is the authoritative list. Also reject derivative
    // codes (e.g. rights or warrants) even if a custom universe includes them.
    if !symbol.as_str().bytes().all(|b| b.is_ascii_uppercase())
        || !state.universe.iter().any(|issuer| issuer.symbol == symbol)
    {
        return error(
            StatusCode::BAD_REQUEST,
            "fundamentals_unsupported",
            "The symbol is not an equity in the IDX issuer universe.",
        )
        .into_response();
    }
    if let Some(response) = access.cached(&symbol, Instant::now()) {
        return response;
    }
    let Ok(_slot) = access.slots.try_acquire() else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "fundamentals_busy",
            "Another live fundamentals request is in progress.",
        )
        .into_response();
    };

    // The request that just released the slot may have populated this ticker.
    if let Some(response) = access.cached(&symbol, Instant::now()) {
        return response;
    }

    let (result, attempts) = count_request_attempts(tokio::time::timeout(
        TIMEOUT,
        service::fundamentals(state.provider.as_ref(), &symbol),
    ))
    .await;
    let mut response = match result {
        Ok(Ok(data))
            if data.data.symbol == symbol
                && usable(&data.data)
                && (!data.stale || chrono::Utc::now() - data.fetched_at <= MAX_STALE_AGE) =>
        {
            let report = public_envelope(SCHEMA_FUNDAMENTALS, data);
            if report.stale {
                Json(report).into_response()
            } else {
                access.remember(Instant::now(), report.clone());
                cacheable(report, CACHE_TTL)
            }
        }
        Ok(Ok(_)) => error(
            StatusCode::SERVICE_UNAVAILABLE,
            "fundamentals_unavailable",
            "The provider has no usable live report.",
        )
        .into_response(),
        Ok(Err(err)) => provider_error(err).into_response(),
        Err(_) => timed_out().into_response(),
    };
    response
        .headers_mut()
        .insert(ATTEMPTS, HeaderValue::from(attempts as u64));
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::router;
    use axum::{body::Body, http::Request, Router};
    use http_body_util::BodyExt;
    use idx::{
        error::IdxError,
        model::{Fundamentals, History, Interval, Period, Quote, StaleReason},
        output::json::Envelope,
        providers::{Provider, Sourced},
        universe::Issuer,
    };
    use serde_json::Value;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    use tower::ServiceExt;

    const LIVE: &str = "/api/fundamentals/live?symbol=BBCA";
    const REGRESSION: [&str; 7] = ["BBCA", "BBRI", "BMRI", "TLKM", "ASII", "PWON", "SIDO"];

    enum Mode {
        Complete,
        Partial,
        Failed,
        FailOnce,
        Empty,
        ExpiredStale,
        Pending,
    }

    struct Fixture {
        calls: AtomicUsize,
        mode: Mode,
        fetched_at: chrono::DateTime<chrono::Utc>,
        started: tokio::sync::Notify,
    }

    #[async_trait::async_trait]
    impl Provider for Fixture {
        fn name(&self) -> &'static str {
            "fixture"
        }

        async fn quotes(&self, _: &[Symbol]) -> idx::Result<Sourced<Vec<Quote>>> {
            Err(IdxError::NotFound("fixture has no quotes".into()))
        }

        async fn history(
            &self,
            _: &Symbol,
            _: Period,
            _: Interval,
        ) -> idx::Result<Sourced<History>> {
            Err(IdxError::NotFound("fixture has no history".into()))
        }

        async fn fundamentals(&self, symbol: &Symbol) -> idx::Result<Sourced<Fundamentals>> {
            let call = self.calls.fetch_add(1, Ordering::Relaxed);
            self.started.notify_one();
            if matches!(self.mode, Mode::Pending) {
                return std::future::pending().await;
            }
            if matches!(self.mode, Mode::Failed)
                || (call == 0 && matches!(self.mode, Mode::FailOnce))
            {
                return Err(IdxError::Network("https://fixture/?token=private".into()));
            }
            let mut data = Fundamentals::empty(symbol.clone(), "fixture:summary");
            data.currency = Some("IDR".into());
            if !matches!(self.mode, Mode::Empty) {
                data.valuation.market_cap = Some(1000.0);
            }
            if matches!(self.mode, Mode::Complete) {
                data.financial_currency = Some("IDR".into());
                data.per_share.eps_ttm = Some(10.0);
                data.valuation.pe_trailing = Some(11.0);
                data.valuation.price_to_book = Some(2.0);
                data.profitability.roe_pct = Some(18.0);
                data.profitability.roa_pct = Some(3.0);
                data.dividend.yield_pct = Some(2.5);
                data.health.debt_to_equity = Some(0.6);
                data.most_recent_quarter = Some("2026-09-30".parse().unwrap());
            }
            let mut sourced = Sourced::fresh(data, self.name());
            sourced.fetched_at = self.fetched_at;
            if matches!(self.mode, Mode::Partial | Mode::ExpiredStale) {
                sourced.cached = true;
                sourced.stale = true;
                sourced.stale_reason = Some(StaleReason::FetchFailed);
                sourced.warnings.push("private provider details".into());
            }
            Ok(sourced)
        }
    }

    fn fixture(mode: Mode, access: Option<Arc<Access>>) -> (Arc<Fixture>, Router) {
        let fetched_at = if matches!(mode, Mode::ExpiredStale) {
            chrono::Utc::now() - MAX_STALE_AGE - chrono::Duration::seconds(5)
        } else {
            chrono::Utc::now()
        };
        let provider = Arc::new(Fixture {
            calls: AtomicUsize::new(0),
            mode,
            fetched_at,
            started: tokio::sync::Notify::new(),
        });
        let mut universe = idx::universe::load(None).unwrap();
        universe.push(Issuer {
            symbol: Symbol::parse("BBCA-W").unwrap(),
            name: None,
        });
        let app = router(provider.clone(), universe, vec![], access);
        (provider, app)
    }

    async fn request(app: Router, uri: &str) -> Response {
        app.oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
            .await
            .unwrap()
    }

    fn expect_no_store(response: &Response) {
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    }

    async fn json(response: Response) -> Value {
        serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap()
    }

    #[test]
    fn flag_is_opt_in_and_rejects_invalid_values() {
        assert!(!configured(Err(VarError::NotPresent)).unwrap());
        assert!(!configured(Ok("false".into())).unwrap());
        assert!(configured(Ok("true".into())).unwrap());
        for value in ["", "TRUE", "yes", "1"] {
            assert!(configured(Ok(value.into())).is_err());
        }
    }

    #[tokio::test]
    async fn disabled_and_invalid_requests_never_fetch() {
        let (provider, app) = fixture(Mode::Complete, None);
        let response = request(app, LIVE).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        expect_no_store(&response);
        assert_eq!(
            json(response).await["error"]["code"],
            "fundamentals_disabled"
        );
        assert_eq!(provider.calls.load(Ordering::Relaxed), 0);

        let (provider, app) = fixture(Mode::Complete, Some(Arc::new(Access::new())));
        for (uri, code) in [
            (PATH, "invalid_fundamentals_query"),
            (
                "/api/fundamentals/live?symbol=BBCA,BBRI",
                "invalid_fundamentals_query",
            ),
            (
                "/api/fundamentals/live?symbol=%5EJKSE",
                "invalid_fundamentals_query",
            ),
            (
                "/api/fundamentals/live?symbol=D05.SI",
                "invalid_fundamentals_query",
            ),
            (
                "/api/fundamentals/live?symbol=BBCA&symbol=BBRI",
                "invalid_fundamentals_query",
            ),
            (
                "/api/fundamentals/live?symbol=BBCA&extra=1",
                "invalid_fundamentals_query",
            ),
            (
                "/api/fundamentals/live?symbol=ZZZZ",
                "fundamentals_unsupported",
            ),
            (
                "/api/fundamentals/live?symbol=LQ45",
                "fundamentals_unsupported",
            ),
            (
                "/api/fundamentals/live?symbol=XISR",
                "fundamentals_unsupported",
            ),
            (
                "/api/fundamentals/live?symbol=BBCA-W",
                "fundamentals_unsupported",
            ),
        ] {
            let response = request(app.clone(), uri).await;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            expect_no_store(&response);
            assert_eq!(response.headers()[ATTEMPTS], "0");
            assert_eq!(json(response).await["error"]["code"], code);
        }
        assert_eq!(provider.calls.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn middleware_rate_and_query_errors_are_not_cacheable() {
        let (provider, app) = fixture(Mode::Complete, Some(Arc::new(Access::new())));
        let oversized = request(app.clone(), &format!("{PATH}?symbol={}", "A".repeat(2049))).await;
        assert_eq!(oversized.status(), StatusCode::URI_TOO_LONG);
        expect_no_store(&oversized);
        for _ in 0..crate::REQUESTS_PER_MINUTE {
            let response = request(app.clone(), PATH).await;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            expect_no_store(&response);
        }
        let response = request(app, LIVE).await;
        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
        expect_no_store(&response);
        assert!(response.headers().contains_key(header::RETRY_AFTER));
        assert_eq!(provider.calls.load(Ordering::Relaxed), 0);
    }

    fn upstream_fixture() -> (
        Box<dyn Provider>,
        Arc<idx::http::FixtureBackend>,
        tempfile::TempDir,
    ) {
        use idx::{
            cache::Cache,
            http::{CacheMode, Fetcher, FixtureBackend},
            providers::{self, ProviderKind},
        };
        let dir = tempfile::tempdir().unwrap();
        let backend = Arc::new(
            FixtureBackend::new()
                .route("fc.yahoo.com", 429, "")
                .route(
                    "csautosuggest",
                    200,
                    include_str!("../../../tests/fixtures/msn/autosuggest_bbca.json"),
                )
                .route(
                    "Finance/Equities",
                    200,
                    include_str!("../../../tests/fixtures/msn/equities_bbca.json"),
                )
                .route(
                    "Finance/Quotes",
                    200,
                    include_str!("../../../tests/fixtures/msn/quotes_bbca.json"),
                ),
        );
        let fetcher = Arc::new(Fetcher::new(
            backend.clone(),
            Cache::new(dir.path()),
            CacheMode::Normal,
        ));
        let provider = providers::build(ProviderKind::Auto, fetcher, Default::default()).unwrap();
        (provider, backend, dir)
    }

    #[tokio::test]
    async fn upstream_cache_reuses_msn_payload_but_retries_yahoo_on_warm_fallback() {
        let (provider, backend, _dir) = upstream_fixture();
        let symbol = Symbol::parse("BBCA").unwrap();
        let cold = service::fundamentals(provider.as_ref(), &symbol)
            .await
            .unwrap();
        assert!(usable(&cold.data));
        assert_eq!(cold.provider, "msn");
        let first = backend.call_count();
        let warm = service::fundamentals(provider.as_ref(), &symbol)
            .await
            .unwrap();
        assert!((warm.fetched_at - cold.fetched_at).num_seconds().abs() <= 1);
        assert!(warm.cached);
        assert_eq!(first, 4);
        assert_eq!(backend.call_count() - first, 1);
        assert_eq!(backend.calls_matching("fc.yahoo.com"), 2);
        eprintln!(
            "Fallback fixture: cold {first} backend calls, warm {}",
            backend.call_count() - first
        );
    }

    #[tokio::test]
    async fn independent_origin_requests_reuse_normalized_fallback_without_backend_work() {
        let (provider, backend, _dir) = upstream_fixture();
        let access = Arc::new(Access::new());
        let app = router(
            Arc::from(provider),
            vec![Issuer {
                symbol: Symbol::parse("BBCA").unwrap(),
                name: None,
            }],
            vec![],
            Some(access.clone()),
        );
        let cold = request(app.clone(), LIVE).await;
        assert_eq!(cold.status(), StatusCode::OK);
        let cold = json(cold).await;
        let first = backend.call_count();
        assert_eq!(first, 4);
        // Warm canonical aliases need neither the shared provider slot nor a
        // new fallback, even when another ticker could be refreshing.
        let slot = access.slots.try_acquire().unwrap();
        let warm = request(app.clone(), "/api/fundamentals/live?symbol=bbca.jk").await;
        assert_eq!(warm.status(), StatusCode::OK);
        assert_eq!(warm.headers()["x-idx-fundamentals-cache"], "hit");
        assert_eq!(warm.headers()[ATTEMPTS], "0");
        let warm = json(warm).await;
        assert_eq!(warm["data"], cold["data"]);
        assert_eq!(warm["fetched_at"], cold["fetched_at"]);
        assert_eq!(warm["cached"], true);
        assert_eq!(backend.call_count(), first);
        drop(slot);

        // Advance the lookup clock without a real sleep.
        let symbol = Symbol::parse("BBCA").unwrap();
        let inserted = access.reports.lock().unwrap()[&symbol].0;
        assert!(access
            .cached(&symbol, inserted + CACHE_TTL - Duration::from_secs(1))
            .is_some());
        assert!(access.cached(&symbol, inserted + CACHE_TTL).is_none());
        let refreshed = request(app, LIVE).await;
        assert_eq!(refreshed.status(), StatusCode::OK);
        assert!(!refreshed.headers().contains_key("x-idx-fundamentals-cache"));
        assert_eq!(backend.call_count() - first, 1);
    }

    #[tokio::test]
    async fn cache_is_ticker_specific_and_stale_replies_are_not_reused() {
        let (provider, app) = fixture(Mode::Complete, Some(Arc::new(Access::new())));
        let bbca = request(app.clone(), LIVE).await;
        assert_eq!(bbca.status(), StatusCode::OK);
        let tlkm = request(app.clone(), "/api/fundamentals/live?symbol=TLKM").await;
        assert_eq!(json(tlkm).await["data"]["symbol"], "TLKM");
        let repeat = request(app, LIVE).await;
        assert_eq!(repeat.headers()["x-idx-fundamentals-cache"], "hit");
        assert_eq!(json(repeat).await["data"]["symbol"], "BBCA");
        assert_eq!(provider.calls.load(Ordering::Relaxed), 2);

        let (provider, app) = fixture(Mode::Partial, Some(Arc::new(Access::new())));
        for _ in 0..2 {
            let response = request(app.clone(), LIVE).await;
            assert_eq!(response.status(), StatusCode::OK);
            expect_no_store(&response);
            assert_eq!(json(response).await["stale"], true);
        }
        assert_eq!(provider.calls.load(Ordering::Relaxed), 2);
    }

    #[tokio::test]
    async fn full_and_partial_reports_match_shared_cli_service() {
        for mode in [Mode::Complete, Mode::Partial] {
            let (provider, app) = fixture(mode, Some(Arc::new(Access::new())));
            for ticker in REGRESSION {
                let cli = service::fundamentals(provider.as_ref(), &Symbol::parse(ticker).unwrap())
                    .await
                    .unwrap();
                let mut expected =
                    serde_json::to_value(Envelope::from_sourced(SCHEMA_FUNDAMENTALS, cli)).unwrap();
                let cache = if expected["stale"] == true {
                    expected["warnings"] =
                        serde_json::json!(["Some provider data may be incomplete or stale."]);
                    assert!(expected["data"]["per_share"]["eps_ttm"].is_null());
                    assert_eq!(expected["stale_reason"], "fetch_failed");
                    "no-store"
                } else {
                    "public, max-age=300"
                };
                let uri = format!("{PATH}?symbol={}.jk", ticker.to_ascii_lowercase());
                let response = request(app.clone(), &uri).await;
                assert_eq!(response.status(), StatusCode::OK);
                assert_eq!(response.headers()[header::CACHE_CONTROL], cache);
                assert_eq!(response.headers()[ATTEMPTS], "0");
                assert_eq!(json(response).await, expected);
            }
            assert_eq!(provider.calls.load(Ordering::Relaxed), 2 * REGRESSION.len());
        }
    }

    #[test]
    fn cache_evicts_the_oldest_and_prunes_expired_entries_at_capacity() {
        let universe = idx::universe::load(None).unwrap();
        let access = Access::new();
        let now = Instant::now();
        let report = |symbol: &Symbol| {
            let mut data = Fundamentals::empty(symbol.clone(), "fixture:summary");
            data.valuation.market_cap = Some(1000.0);
            public_envelope(SCHEMA_FUNDAMENTALS, Sourced::fresh(data, "fixture"))
        };
        for (i, issuer) in universe.iter().take(CACHE_CAPACITY).enumerate() {
            access.remember(
                now + Duration::from_millis(i as u64),
                report(&issuer.symbol),
            );
        }
        let later = now + Duration::from_secs(1);
        assert!(access.cached(&universe[0].symbol, later).is_some());
        access.remember(later, report(&universe[CACHE_CAPACITY].symbol));
        assert!(access.cached(&universe[0].symbol, later).is_none());
        assert!(access.cached(&universe[1].symbol, later).is_some());
        assert!(access
            .cached(&universe[CACHE_CAPACITY].symbol, later)
            .is_some());
        assert_eq!(access.reports.lock().unwrap().len(), CACHE_CAPACITY);

        access.remember(
            later + CACHE_TTL,
            report(&universe[CACHE_CAPACITY + 1].symbol),
        );
        assert_eq!(access.reports.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn empty_and_expired_stale_reports_fail_closed() {
        for mode in [Mode::Empty, Mode::ExpiredStale] {
            let (_, app) = fixture(mode, Some(Arc::new(Access::new())));
            let response = request(app, LIVE).await;
            assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
            expect_no_store(&response);
            assert_eq!(
                json(response).await["error"]["code"],
                "fundamentals_unavailable"
            );
        }
    }

    #[tokio::test]
    async fn timed_out_request_releases_slot() {
        let access = Arc::new(Access::new());
        let (provider, app) = fixture(Mode::Pending, Some(access.clone()));
        let response = request(app, LIVE).await;
        assert_eq!(response.status(), StatusCode::GATEWAY_TIMEOUT);
        expect_no_store(&response);
        assert_eq!(json(response).await["error"]["code"], "timeout");
        assert_eq!(provider.calls.load(Ordering::Relaxed), 1);
        assert!(access.slots.try_acquire().is_ok());
    }

    #[tokio::test]
    async fn three_overlaps_are_bounded_and_cancellation_releases_slot() {
        let access = Arc::new(Access::new());
        let (provider, app) = fixture(Mode::Pending, Some(access.clone()));
        let pending = tokio::spawn(request(app.clone(), LIVE));
        provider.started.notified().await;
        let (same, different, historical, health) = tokio::join!(
            request(app.clone(), LIVE),
            request(app.clone(), "/api/fundamentals/live?symbol=TLKM"),
            request(app.clone(), "/api/fundamentals?symbol=BBCA"),
            request(app, "/healthz"),
        );
        for response in [same, different] {
            assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
            expect_no_store(&response);
            assert_eq!(json(response).await["error"]["code"], "fundamentals_busy");
        }
        assert_eq!(historical.status(), StatusCode::OK);
        assert_eq!(health.status(), StatusCode::OK);
        assert_eq!(provider.calls.load(Ordering::Relaxed), 1);
        pending.abort();
        assert!(pending.await.unwrap_err().is_cancelled());
        assert!(access.slots.try_acquire().is_ok());
    }

    #[tokio::test]
    async fn failures_are_sanitized_and_release_the_slot_for_retry() {
        for (mode, retry_status) in [
            (Mode::Failed, StatusCode::BAD_GATEWAY),
            (Mode::FailOnce, StatusCode::OK),
        ] {
            let (provider, app) = fixture(mode, Some(Arc::new(Access::new())));
            let response = request(app.clone(), LIVE).await;
            assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
            expect_no_store(&response);
            let body = json(response).await;
            assert_eq!(body["error"]["code"], "provider");
            assert!(!body.to_string().contains("private"));
            assert_eq!(request(app, LIVE).await.status(), retry_status);
            assert_eq!(provider.calls.load(Ordering::Relaxed), 2);
        }
    }
}
