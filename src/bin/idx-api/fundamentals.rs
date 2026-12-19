//! A bounded fiscal-year pilot. The CLI's provider chain is deliberately not
//! called here until public display and caching of a live feed are licensed.

use std::sync::OnceLock;

use axum::{
    extract::{rejection::QueryRejection, Query},
    http::{header, HeaderValue, StatusCode},
    Json,
};
use chrono::NaiveDate;
use idx::model::{BalanceSheet, IncomeStatement, StatementPeriod, Symbol};
use serde::{Deserialize, Serialize};

use super::{error, internal, ApiError};

const DATA: &str = include_str!("../../../data/fundamentals-fy2025.json");
const SCHEMA: &str = "idx.fundamentals.snapshot.v1";
const CACHE_CONTROL: &str = "public, max-age=3600";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct FundamentalsQuery {
    symbol: String,
}

#[derive(Deserialize)]
struct Dataset {
    period_end: NaiveDate,
    market_as_of: NaiveDate,
    verified_on: NaiveDate,
    issuers: Vec<IssuerSnapshot>,
}

#[derive(Deserialize)]
struct IssuerSnapshot {
    symbol: Symbol,
    income: IncomeStatement,
    balance: BalanceSheet,
    close_idr: Option<f64>,
    market_cap_idr: Option<f64>,
    sources: Sources,
}

#[derive(Deserialize, Serialize)]
struct Sources {
    statements: String,
    shares: Option<String>,
    equity: Option<String>,
}

#[derive(Serialize)]
pub(super) struct Response {
    schema: &'static str,
    stale: bool,
    data: Report,
}

#[derive(Serialize)]
struct Report {
    symbol: Symbol,
    snapshot: Option<Snapshot>,
}

#[derive(Serialize)]
struct Snapshot {
    kind: &'static str,
    period: StatementPeriod,
    period_end: NaiveDate,
    market_as_of: Option<NaiveDate>,
    verified_on: NaiveDate,
    sources: &'static Sources,
    metrics: Metrics,
}

#[derive(Serialize)]
struct Metrics {
    eps_basic_idr_per_share: Option<f64>,
    pe_fiscal_close_multiple: Option<f64>,
    price_to_book_multiple: Option<f64>,
    market_cap_idr: Option<f64>,
}

fn positive(value: Option<f64>) -> Option<f64> {
    value.filter(|n| n.is_finite() && *n > 0.0)
}

fn multiple(numerator: Option<f64>, denominator: Option<f64>) -> Option<f64> {
    let value = positive(numerator)? / positive(denominator)?;
    value.is_finite().then_some(value)
}

impl IssuerSnapshot {
    fn metrics(&self) -> Metrics {
        let eps = self.income.eps_basic.filter(|n| n.is_finite());
        let market_cap = positive(self.market_cap_idr);
        Metrics {
            eps_basic_idr_per_share: eps,
            pe_fiscal_close_multiple: multiple(self.close_idr, eps),
            price_to_book_multiple: multiple(market_cap, self.balance.stockholders_equity),
            market_cap_idr: market_cap,
        }
    }
}

pub(super) async fn get(
    query: Result<Query<FundamentalsQuery>, QueryRejection>,
) -> Result<([(header::HeaderName, HeaderValue); 1], Json<Response>), ApiError> {
    let invalid = || {
        error(
            StatusCode::BAD_REQUEST,
            "invalid_fundamentals_query",
            "Supply one IDX stock symbol.",
        )
    };
    let Query(query) = query.map_err(|_| invalid())?;
    let symbol = Symbol::parse(&query.symbol).map_err(|_| invalid())?;
    if symbol.as_str().starts_with('^') {
        return Err(invalid());
    }

    static DATASET: OnceLock<Result<Dataset, serde_json::Error>> = OnceLock::new();
    let dataset = DATASET
        .get_or_init(|| serde_json::from_str(DATA))
        .as_ref()
        .map_err(|err| {
            tracing::error!(target: "idx_api", %err, "invalid bundled fundamentals dataset");
            internal()
        })?;
    let snapshot = dataset
        .issuers
        .iter()
        .find(|issuer| issuer.symbol == symbol)
        .map(|issuer| Snapshot {
            kind: "historical_pilot",
            period: StatementPeriod::Annual,
            period_end: dataset.period_end,
            market_as_of: issuer.sources.shares.as_ref().map(|_| dataset.market_as_of),
            verified_on: dataset.verified_on,
            sources: &issuer.sources,
            metrics: issuer.metrics(),
        });

    Ok((
        [(
            header::CACHE_CONTROL,
            HeaderValue::from_static(CACHE_CONTROL),
        )],
        Json(Response {
            schema: SCHEMA,
            stale: false,
            data: Report { symbol, snapshot },
        }),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valuation_rejects_invalid_or_missing_denominators() {
        assert_eq!(multiple(Some(4000.0), Some(200.0)), Some(20.0));
        for invalid in [None, Some(0.0), Some(-1.0), Some(f64::NAN)] {
            assert_eq!(multiple(Some(4000.0), invalid), None);
        }
        assert_eq!(multiple(Some(f64::INFINITY), Some(200.0)), None);
        assert_eq!(multiple(None, Some(200.0)), None);
    }
}
