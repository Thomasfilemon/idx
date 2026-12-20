//! Private, opt-in feasibility experiment. The public FY2025 snapshot is independent.

use axum::{
    extract::{rejection::QueryRejection, Query, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use idx::{
    http::count_request_attempts, model::Symbol, output::json::SCHEMA_FUNDAMENTALS, service,
};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::sync::Semaphore;

use super::{error, provider_error, public_envelope, timed_out, unavailable, AppState, TIMEOUT};

const TOKEN_ENV: &str = "IDX_API_FUNDAMENTALS_LIVE_TOKEN";
const PILOT: [&str; 5] = ["BBCA", "BBRI", "BMRI", "TLKM", "ASII"];

pub(super) struct Access {
    digest: [u8; 32],
    slots: Semaphore,
}

impl Access {
    fn new(token: &str) -> anyhow::Result<Self> {
        anyhow::ensure!(
            token.len() == 64 && token.bytes().all(|b| b.is_ascii_hexdigit()),
            "{TOKEN_ENV} must be a 64-character hex token"
        );
        Ok(Self {
            digest: Sha256::digest(token.as_bytes()).into(),
            slots: Semaphore::new(1),
        })
    }

    pub(super) fn from_env() -> anyhow::Result<Option<Self>> {
        match std::env::var(TOKEN_ENV) {
            Ok(token) => Self::new(&token).map(Some),
            Err(std::env::VarError::NotPresent) => Ok(None),
            Err(_) => anyhow::bail!("Invalid {TOKEN_ENV}"),
        }
    }

    fn authorized(&self, headers: &HeaderMap) -> bool {
        let Some(token) = headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix("Bearer "))
        else {
            return false;
        };
        // Compare fixed-size digests without early-exit byte comparisons.
        let actual = Sha256::digest(token.as_bytes());
        self.digest
            .iter()
            .zip(actual.iter())
            .fold(0u8, |diff, (a, b)| diff | (a ^ b))
            == 0
    }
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
        "Supply one supported IDX pilot equity symbol.",
    )
}

fn private(response: impl IntoResponse) -> Response {
    let mut response = response.into_response();
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    response
}

pub(super) async fn get(
    State(state): State<AppState>,
    headers: HeaderMap,
    query: Result<Query<LiveQuery>, QueryRejection>,
) -> Response {
    let Some(access) = state.live_fundamentals.as_ref() else {
        return private(StatusCode::NOT_FOUND);
    };
    if !access.authorized(&headers) {
        return private(error(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "Staging experiment requires authorization.",
        ));
    }
    let Ok(Query(query)) = query else {
        return private(invalid());
    };
    let Ok(symbol) = Symbol::parse(&query.symbol) else {
        return private(invalid());
    };
    if symbol.is_index()
        || !PILOT.contains(&symbol.as_str())
        || !state.universe.iter().any(|issuer| issuer.symbol == symbol)
    {
        return private(invalid());
    }
    let Ok(_slot) = access.slots.try_acquire() else {
        return private(unavailable());
    };

    let (result, attempts) = count_request_attempts(tokio::time::timeout(
        TIMEOUT,
        service::fundamentals(state.provider.as_ref(), &symbol),
    ))
    .await;
    let response = match result {
        Ok(Ok(data)) => private(Json(public_envelope(SCHEMA_FUNDAMENTALS, data))),
        Ok(Err(err)) => private(provider_error(err)),
        Err(_) => private(timed_out()),
    };
    let mut response = response;
    response.headers_mut().insert(
        "x-idx-upstream-attempts",
        HeaderValue::from(attempts as u64),
    );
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

    const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    const LIVE: &str = "/api/fundamentals/live?symbol=BBCA";

    enum Mode {
        Complete,
        Partial,
        Failed,
        Pending,
    }

    struct Fixture {
        calls: AtomicUsize,
        mode: Mode,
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
            self.calls.fetch_add(1, Ordering::Relaxed);
            if matches!(self.mode, Mode::Pending) {
                return std::future::pending().await;
            }
            if matches!(self.mode, Mode::Failed) {
                return Err(IdxError::Network("https://fixture/?token=private".into()));
            }
            let mut data = Fundamentals::empty(symbol.clone(), "fixture:summary");
            data.currency = Some("IDR".into());
            data.valuation.market_cap = Some(1000.0);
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
            sourced.fetched_at = "2026-12-20T01:02:03Z".parse().unwrap();
            if matches!(self.mode, Mode::Partial) {
                sourced.cached = true;
                sourced.stale = true;
                sourced.stale_reason = Some(StaleReason::FetchFailed);
                sourced.warnings.push("private provider details".into());
            }
            Ok(sourced)
        }
    }

    fn fixture(mode: Mode, access: Option<Arc<Access>>) -> (Arc<Fixture>, Router) {
        let provider = Arc::new(Fixture {
            calls: AtomicUsize::new(0),
            mode,
        });
        let app = router(
            provider.clone(),
            vec![Issuer {
                symbol: Symbol::parse("BBCA").unwrap(),
                name: None,
            }],
            vec![],
            access,
        );
        (provider, app)
    }

    async fn request(app: Router, uri: &str, token: Option<&str>) -> Response {
        let mut builder = Request::builder().uri(uri);
        if let Some(token) = token {
            builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        app.oneshot(builder.body(Body::empty()).unwrap())
            .await
            .unwrap()
    }

    async fn json(response: Response) -> Value {
        serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap()
    }

    #[tokio::test]
    async fn disabled_unauthorized_and_invalid_requests_never_fetch() {
        let (provider, app) = fixture(Mode::Complete, None);
        assert_eq!(
            request(app, LIVE, Some(TOKEN)).await.status(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(provider.calls.load(Ordering::Relaxed), 0);
        let (provider, app) = fixture(Mode::Complete, Some(Arc::new(Access::new(TOKEN).unwrap())));
        for token in [None, Some("incorrect")] {
            let response = request(app.clone(), LIVE, token).await;
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
            assert_eq!(
                response.headers()[header::CACHE_CONTROL],
                "private, no-store"
            );
        }
        for uri in [
            "/api/fundamentals/live",
            "/api/fundamentals/live?symbol=BBCA,BBRI",
            "/api/fundamentals/live?symbol=%5EJKSE",
            "/api/fundamentals/live?symbol=D05.SI",
            "/api/fundamentals/live?symbol=UNVR",
            "/api/fundamentals/live?symbol=BBRI",
            "/api/fundamentals/live?symbol=BBCA&symbol=BBRI",
            "/api/fundamentals/live?symbol=BBCA&extra=1",
        ] {
            assert_eq!(
                request(app.clone(), uri, Some(TOKEN)).await.status(),
                StatusCode::BAD_REQUEST
            );
        }
        assert_eq!(provider.calls.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn full_and_partial_reports_match_shared_cli_service() {
        for mode in [Mode::Complete, Mode::Partial] {
            let (provider, app) = fixture(mode, Some(Arc::new(Access::new(TOKEN).unwrap())));
            let cli = service::fundamentals(provider.as_ref(), &Symbol::parse("BBCA").unwrap())
                .await
                .unwrap();
            let mut expected =
                serde_json::to_value(Envelope::from_sourced(SCHEMA_FUNDAMENTALS, cli)).unwrap();
            if expected["stale"] == true {
                expected["warnings"] =
                    serde_json::json!(["Some provider data may be incomplete or stale."]);
                assert!(expected["data"]["per_share"]["eps_ttm"].is_null());
                assert_eq!(expected["stale_reason"], "fetch_failed");
            }
            let response = request(app, "/api/fundamentals/live?symbol=bbca.jk", Some(TOKEN)).await;
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(
                response.headers()[header::CACHE_CONTROL],
                "private, no-store"
            );
            assert_eq!(response.headers()["x-idx-upstream-attempts"], "0");
            assert_eq!(json(response).await, expected);
            assert_eq!(provider.calls.load(Ordering::Relaxed), 2);
        }
    }

    #[tokio::test]
    async fn timed_out_request_releases_slot() {
        let access = Arc::new(Access::new(TOKEN).unwrap());
        let (provider, app) = fixture(Mode::Pending, Some(access.clone()));
        let response = request(app, LIVE, Some(TOKEN)).await;
        assert_eq!(response.status(), StatusCode::GATEWAY_TIMEOUT);
        assert_eq!(json(response).await["error"]["code"], "timeout");
        assert_eq!(provider.calls.load(Ordering::Relaxed), 1);
        assert!(access.slots.try_acquire().is_ok());
    }

    #[tokio::test]
    async fn failure_is_sanitized_and_single_slot_does_not_block_snapshot() {
        let access = Arc::new(Access::new(TOKEN).unwrap());
        let (provider, app) = fixture(Mode::Failed, Some(access.clone()));
        let permit = access.slots.acquire().await.unwrap();
        assert_eq!(
            request(app.clone(), LIVE, Some(TOKEN)).await.status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert_eq!(
            request(app.clone(), "/api/fundamentals?symbol=BBCA", None)
                .await
                .status(),
            StatusCode::OK
        );
        assert_eq!(
            request(app.clone(), "/healthz", None).await.status(),
            StatusCode::OK
        );
        assert_eq!(provider.calls.load(Ordering::Relaxed), 0);
        drop(permit);
        let response = request(app, LIVE, Some(TOKEN)).await;
        assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
        assert_eq!(response.headers()["x-idx-upstream-attempts"], "0");
        let body = json(response).await;
        assert_eq!(body["error"]["code"], "provider");
        assert!(!body.to_string().contains("private"));
    }
}
