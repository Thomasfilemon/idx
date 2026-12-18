//! Standalone HTTP API for Thomas IDX Lab.
use std::{
    collections::{BTreeMap, BTreeSet},
    net::SocketAddr,
    sync::Arc,
    time::{Duration, Instant},
};

use axum::{
    extract::{rejection::QueryRejection, Query, Request, State},
    http::{header, HeaderValue, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use chrono::{DateTime, Datelike, Months, NaiveDate, Timelike, Utc, Weekday};
use idx::{
    analysis::{
        screen as screening,
        technical::{daily_indicators, DailyIndicators},
    },
    cli::{build_context, GlobalOpts},
    error::IdxError,
    holidays,
    model::{Interval, MarketOverview, Period, ScreenRow, StaleReason, Symbol},
    output::json::{Envelope, SCHEMA_MARKET, SCHEMA_QUOTES},
    providers::Provider,
    service,
    universe::{self, Issuer},
};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::sync::{Mutex, RwLock, Semaphore};

const TIMEOUT: Duration = Duration::from_secs(25);
const MARKET_TTL: Duration = Duration::from_secs(180);
const CLOSED_MARKET_TTL: Duration = Duration::from_secs(900);
const CHART_INTERVAL: Duration = Duration::from_secs(900);
const CLOSED_CHART_INTERVAL: Duration = Duration::from_secs(3600);
const FAILURE_TTL: Duration = Duration::from_secs(60);
const COLD_CHART_RETRY: Duration = Duration::from_secs(180);
const LIVE_FRESH_MINUTES: i64 = 5;
const LIVE_MAX_MINUTES: i64 = 15;
const ABSOLUTE_MAX_DAYS: i64 = 7;
type ApiError = (StatusCode, Json<Value>);
type MarketResult = Result<Envelope<service::MarketWithMoverFallback>, ApiError>;

#[derive(Clone)]
struct ScreenSnapshot {
    id: String,
    expires: Instant,
    envelope: Envelope<service::MarketWithMoverFallback>,
}

#[derive(Default, serde::Serialize)]
struct FieldFreshness {
    sources: BTreeSet<String>,
    oldest_fetched_at: Option<DateTime<Utc>>,
    newest_fetched_at: Option<DateTime<Utc>>,
    oldest_source_record_update: Option<DateTime<Utc>>,
    newest_source_record_update: Option<DateTime<Utc>>,
    as_of_unverified: usize,
    stale: usize,
    retained: usize,
}

#[derive(Clone, Copy)]
enum ScreenAccess {
    Disabled,
    Preview([u8; 32]),
}

impl ScreenAccess {
    fn permits(self, headers: &axum::http::HeaderMap) -> bool {
        let Self::Preview(expected) = self else {
            return false;
        };
        let Some(value) = headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix("Bearer "))
        else {
            return false;
        };
        if value.len() != 64 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return false;
        }
        let supplied = Sha256::digest(value.as_bytes());
        supplied
            .iter()
            .zip(expected)
            .fold(0, |difference, (a, b)| difference | (a ^ b))
            == 0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
enum SnapshotStatus {
    Trading,
    LastSession,
    SessionBreak,
    Delayed,
}

#[derive(Clone, Copy, Debug)]
struct SnapshotValidity {
    status: SnapshotStatus,
    until: DateTime<Utc>,
    fresh_until: Option<DateTime<Utc>>,
}

#[derive(Default)]
struct MarketCache {
    entry: Option<(Instant, Option<bool>, MarketResult)>,
    last_full_attempt: Option<Instant>,
}

#[derive(Clone)]
struct AppState {
    provider: Arc<dyn Provider>,
    universe: Arc<[Issuer]>,
    index: Symbol,
    quote_slots: Arc<Semaphore>,
    history_slots: Arc<Semaphore>,
    market: Arc<Mutex<MarketCache>>,
    screen_snapshot: Arc<RwLock<Option<ScreenSnapshot>>>,
    upstream_budget: usize,
    screen_access: ScreenAccess,
    market_clock: fn() -> DateTime<Utc>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct QuoteQuery {
    symbols: String,
}

fn invalid_symbols() -> ApiError {
    error(
        StatusCode::BAD_REQUEST,
        "invalid_symbols",
        "Provide 1 to 20 valid stock symbols.",
    )
}

fn parse_symbols(raw: &str) -> Result<Vec<Symbol>, ApiError> {
    let mut symbols = Vec::new();
    for (i, part) in raw.split(',').enumerate() {
        let part = part.trim();
        if i >= 20 || part.is_empty() || part.chars().any(char::is_whitespace) {
            return Err(invalid_symbols());
        }
        let symbol = Symbol::parse(part).map_err(|_| invalid_symbols())?;
        if !symbols.contains(&symbol) {
            symbols.push(symbol);
        }
    }
    Ok(symbols)
}

fn error(status: StatusCode, code: &str, message: &str) -> ApiError {
    (
        status,
        Json(json!({ "error": { "code": code, "message": message } })),
    )
}

fn provider_error(err: IdxError) -> ApiError {
    tracing::warn!(kind = err.code(), "market data operation failed");
    match err {
        IdxError::NotFound(_) => error(StatusCode::NOT_FOUND, "not_found", "No data found."),
        IdxError::Blocked { .. } | IdxError::OfflineMiss(_) | IdxError::Unsupported { .. } => {
            unavailable()
        }
        IdxError::Network(_) | IdxError::Provider { .. } => error(
            StatusCode::BAD_GATEWAY,
            "provider",
            "Market data provider failed.",
        ),
        _ => internal(),
    }
}

fn internal() -> ApiError {
    error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "internal",
        "Internal server error.",
    )
}

fn unavailable() -> ApiError {
    error(
        StatusCode::SERVICE_UNAVAILABLE,
        "unavailable",
        "Market data temporarily unavailable.",
    )
}

fn timed_out() -> ApiError {
    error(
        StatusCode::GATEWAY_TIMEOUT,
        "timeout",
        "Market data operation timed out.",
    )
}

// Some provider warnings contain raw upstream errors. Keep their presence and
// count in the HTTP contract while keeping internal strings out of responses.
fn public_envelope<T>(schema: &str, mut data: idx::providers::Sourced<T>) -> Envelope<T> {
    for warning in &mut data.warnings {
        *warning = "Some provider data may be incomplete or stale.".into();
    }
    Envelope::from_sourced(schema, data)
}

async fn health() -> Json<Value> {
    Json(json!({ "ok": true, "service": "idx-api" }))
}

async fn quote(
    State(state): State<AppState>,
    query: Result<Query<QuoteQuery>, QueryRejection>,
) -> Result<Json<Envelope<Vec<idx::model::Quote>>>, ApiError> {
    let Query(query) = query.map_err(|_| invalid_symbols())?;
    let symbols = parse_symbols(&query.symbols)?;
    let _slot = state.quote_slots.try_acquire().map_err(|_| unavailable())?;
    let result = tokio::time::timeout(TIMEOUT, state.provider.quotes(&symbols))
        .await
        .map_err(|_| timed_out())?
        .map_err(provider_error)?;
    Ok(Json(public_envelope(SCHEMA_QUOTES, result)))
}

const SCHEMA_DAILY_HISTORY: &str = "idx.daily-history.v1";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HistoryQuery {
    #[serde(default)]
    indicators: bool,
    before: Option<NaiveDate>,
    symbol: String,
    range: String,
}

#[derive(serde::Serialize)]
struct DailyHistory {
    symbol: Symbol,
    range: String,
    currency: Option<String>,
    points: Vec<DailyPoint>,
    #[serde(skip_serializing_if = "Option::is_none")]
    interval: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_before: Option<NaiveDate>,
    #[serde(skip_serializing_if = "Option::is_none")]
    calculation: Option<Calculation>,
}

#[derive(serde::Serialize)]
struct Calculation {
    method: &'static str,
    basis: &'static str,
    window_start: NaiveDate,
    as_of: NaiveDate,
    calendar_years: Vec<i32>,
}

#[derive(serde::Serialize)]
struct DailyPoint {
    #[serde(skip_serializing_if = "Option::is_none")]
    indicators: Option<DailyIndicators>,
    date: NaiveDate,
    bar_time: DateTime<chrono::FixedOffset>,
    open: Option<f64>,
    high: Option<f64>,
    low: Option<f64>,
    close: f64,
    adjusted_close: Option<f64>,
    provisional: bool,
    volume: Option<u64>,
}

fn history_window(range: &str, today: NaiveDate) -> Option<(Period, NaiveDate)> {
    let (period, months) = match range {
        "3w" => return Some((Period::M1, today - chrono::Days::new(20))),
        "1mo" => (Period::M1, 1),
        "3mo" => (Period::M3, 3),
        "ytd" => return Some((Period::Ytd, today.with_ordinal(1)?)),
        "1y" => (Period::Y1, 12),
        "3y" => (Period::Y5, 36),
        _ => return None,
    };
    Some((period, today.checked_sub_months(Months::new(months))?))
}

async fn history(
    State(state): State<AppState>,
    query: Result<Query<HistoryQuery>, QueryRejection>,
) -> Result<Json<Envelope<DailyHistory>>, ApiError> {
    let invalid = || {
        error(
            StatusCode::BAD_REQUEST,
            "invalid_history_query",
            "Supply one IDX stock symbol and a range: 3w, 1mo, 3mo, ytd, 1y, 3y or all.",
        )
    };
    let Query(query) = query.map_err(|_| invalid())?;
    let symbol = Symbol::parse(&query.symbol).map_err(|_| invalid())?;
    if symbol.as_str().starts_with('^') {
        return Err(invalid());
    }
    let today = Utc::now()
        .with_timezone(&chrono::FixedOffset::east_opt(7 * 3600).expect("WIB"))
        .date_naive();
    let weekly = query.range == "all";
    let end = query.before.unwrap_or_else(|| today + chrono::Days::new(1));
    if end > today + chrono::Days::new(1) || end.year() < 1900 {
        return Err(invalid());
    }
    let (period, start) = if weekly {
        (
            Period::Max,
            end.checked_sub_months(Months::new(60))
                .ok_or_else(invalid)?,
        )
    } else {
        history_window(&query.range, today).ok_or_else(invalid)?
    };
    let interval = if weekly {
        Interval::Week1
    } else {
        Interval::Day1
    };
    // The visual range is independent of the provider history used for warm-up.
    let full_history = weekly || query.indicators || query.before.is_some();
    let period = if full_history { Period::Max } else { period };
    let _slot = state
        .history_slots
        .try_acquire()
        .map_err(|_| unavailable())?;
    let sourced = tokio::time::timeout(TIMEOUT, state.provider.history(&symbol, period, interval))
        .await
        .map_err(|_| timed_out())?
        .map_err(provider_error)?;
    if sourced.data.interval != interval || sourced.data.symbol != symbol {
        return Err(unavailable());
    }

    let fetched_at = sourced.fetched_at;
    let as_of = fetched_at
        .with_timezone(&idx::model::wib())
        .date_naive()
        .min(today);
    let window_start = NaiveDate::from_ymd_opt(1900, 1, 1).expect("valid date");
    let calculation = query.indicators.then(|| Calculation {
        method: if weekly {
            "idx.technical.weekly.v1"
        } else {
            "idx.technical.v2"
        },
        basis: "close",
        window_start,
        as_of,
        calendar_years: holidays::years(),
    });
    let result = sourced.map(|history| {
        let mut points = daily_points(
            history.candles,
            history.close_only,
            if full_history { window_start } else { start },
            today,
            fetched_at,
        );
        let next_before = if weekly {
            for point in &mut points {
                point.date = point.date
                    - chrono::Days::new(u64::from(point.date.weekday().num_days_from_monday()));
                point.provisional = point.date + chrono::Days::new(7) > as_of;
            }
            points.dedup_by_key(|point| point.date);
            if calculation.is_some() {
                attach_weekly_indicators(&mut points);
            }
            let more = points.iter().any(|p| p.date < start);
            points.retain(|point| point.date >= start && point.date < end);
            more.then_some(start)
        } else {
            if calculation.is_some() {
                attach_indicators(&mut points);
            }
            // Initial viewport is the requested range. Earlier pages contain up
            // to 500 actual observations, so long gaps never produce empty pages.
            if query.before.is_some() {
                points.retain(|point| point.date < end);
                let count = points.len().saturating_sub(500);
                let more = count > 0;
                points.drain(..count);
                more.then(|| points[0].date)
            } else {
                let more = points.iter().any(|point| point.date < start);
                points.retain(|point| point.date >= start && point.date < end);
                if more && !points.is_empty() {
                    Some(points[0].date)
                } else {
                    None
                }
            }
        };
        DailyHistory {
            symbol,
            range: query.range,
            calculation,
            interval: weekly.then_some("1wk"),
            next_before,
            points,
            currency: history.currency.and_then(|currency| {
                let code = currency.trim().to_ascii_uppercase();
                (code.len() == 3 && code.bytes().all(|byte| byte.is_ascii_uppercase()))
                    .then_some(code)
            }),
        }
    });
    Ok(Json(public_envelope(SCHEMA_DAILY_HISTORY, result)))
}

fn daily_points(
    candles: Vec<idx::model::Candle>,
    close_only: Vec<idx::model::CloseObservation>,
    start: NaiveDate,
    today: NaiveDate,
    fetched_at: DateTime<Utc>,
) -> Vec<DailyPoint> {
    let wib = idx::model::wib();
    let fetched_date = fetched_at.with_timezone(&wib).date_naive();
    let last_complete =
        holidays::covers(fetched_date.year()).then(|| holidays::latest_session(fetched_at));
    let full = candles.into_iter().map(|c| {
        let valid = [c.open, c.high, c.low]
            .iter()
            .all(|p| p.is_finite() && *p > 0.0)
            && c.low <= c.open.min(c.close)
            && c.high >= c.open.max(c.close);
        (
            c.time,
            c.close,
            c.adj_close,
            c.volume,
            valid.then_some((c.open, c.high, c.low)),
        )
    });
    let partial = close_only
        .into_iter()
        .map(|p| (p.time, p.close, p.adj_close, p.volume, None));
    let mut points: Vec<_> = full
        .chain(partial)
        .filter_map(|(time, close, adj, volume, ohl)| {
            let bar_time = time.with_timezone(&wib);
            let date = bar_time.date_naive();
            if !(start..=today.min(fetched_date)).contains(&date)
                || !close.is_finite()
                || close <= 0.0
            {
                return None;
            }
            Some(DailyPoint {
                indicators: None,
                date,
                bar_time,
                open: ohl.map(|p| p.0),
                high: ohl.map(|p| p.1),
                low: ohl.map(|p| p.2),
                close,
                adjusted_close: adj.filter(|value| value.is_finite() && *value > 0.0),
                provisional: last_complete.map_or(date == fetched_date, |last| date > last),
                volume: (volume > 0).then_some(volume),
            })
        })
        .collect();
    points.sort_by_key(|p| std::cmp::Reverse(p.bar_time));
    points.dedup_by_key(|p| p.date);
    points.reverse();
    points
}

#[cfg(test)]
fn indicator_window(points: &mut Vec<DailyPoint>, start: NaiveDate) {
    attach_indicators(points);
    points.retain(|p| p.date >= start);
}

// Only a verified exchange calendar can establish that a provider omitted a session.
// Outside its coverage, use the observed trading dates without inventing holidays.
fn daily_contiguous(previous: NaiveDate, current: NaiveDate) -> bool {
    let mut date = previous + chrono::Days::new(1);
    while date < current {
        if holidays::covers(date.year()) && holidays::is_trading_day(date) {
            return false;
        }
        date += chrono::Duration::days(1);
    }
    true
}

// Split at known missing sessions; unverified older dates use observed closes.
fn attach_indicators(points: &mut [DailyPoint]) {
    let eligible = |p: &DailyPoint| !p.provisional && holidays::is_trading_day(p.date);
    let mut remaining = points;
    while let Some((first, rest)) = remaining.split_first_mut() {
        if !eligible(first) {
            remaining = rest;
            continue;
        }
        let mut previous = first.date;
        let count = rest
            .iter()
            .take_while(|p| {
                let consecutive = eligible(p) && daily_contiguous(previous, p.date);
                previous = p.date;
                consecutive
            })
            .count();
        let (continuation, tail) = rest.split_at_mut(count);
        let closes: Vec<_> = std::iter::once(first.close)
            .chain(continuation.iter().map(|p| p.close))
            .collect();
        for (point, values) in std::iter::once(first)
            .chain(continuation)
            .zip(daily_indicators(&closes))
        {
            point.indicators = Some(values);
        }
        remaining = tail;
    }
}

// Weekly provider observations are used as reported; missing weeks reset the seed.
fn attach_weekly_indicators(points: &mut [DailyPoint]) {
    let mut remaining = points;
    while let Some((first, rest)) = remaining.split_first_mut() {
        if first.provisional {
            remaining = rest;
            continue;
        }
        let mut previous = first.date;
        let count = rest
            .iter()
            .take_while(|point| {
                let consecutive =
                    !point.provisional && point.date == previous + chrono::Days::new(7);
                previous = point.date;
                consecutive
            })
            .count();
        let (continuation, tail) = rest.split_at_mut(count);
        let closes: Vec<_> = std::iter::once(first.close)
            .chain(continuation.iter().map(|point| point.close))
            .collect();
        for (point, values) in std::iter::once(first)
            .chain(continuation)
            .zip(daily_indicators(&closes))
        {
            point.indicators = Some(values);
        }
        remaining = tail;
    }
}

fn market_open(now: DateTime<Utc>) -> Option<bool> {
    let wib = now.with_timezone(&chrono::FixedOffset::east_opt(7 * 3600).expect("WIB"));
    if !holidays::covers(wib.year()) {
        return None;
    }
    let minute = wib.hour() * 60 + wib.minute();
    let friday = wib.weekday() == Weekday::Fri;
    let morning_end = if friday { 690 } else { 720 };
    let afternoon_start = if friday { 840 } else { 810 };
    Some(
        holidays::is_trading_day(wib.date_naive())
            && ((540..morning_end).contains(&minute) || (afternoon_start..950).contains(&minute)),
    )
}

fn snapshot_validity(
    observed: Option<DateTime<chrono::FixedOffset>>,
    now: DateTime<Utc>,
) -> Option<SnapshotValidity> {
    let observed = observed?.with_timezone(&Utc);
    let absolute_end = observed + chrono::Duration::days(ABSOLUTE_MAX_DAYS);
    if observed > now + chrono::Duration::minutes(1) || now >= absolute_end {
        return None;
    }
    let wib = idx::model::wib();
    let local = now.with_timezone(&wib);
    let today = local.date_naive();
    let observation_day = observed.with_timezone(&wib).date_naive();
    if observation_day > today || !holidays::is_trading_day(observation_day) {
        return None;
    }
    let minute = local.hour() * 60 + local.minute();
    let morning_end = if local.weekday() == Weekday::Fri {
        690
    } else {
        720
    };
    let afternoon_start = if local.weekday() == Weekday::Fri {
        840
    } else {
        810
    };
    let at = |day: NaiveDate, minutes: u32| {
        day.and_hms_opt(minutes / 60, minutes % 60, 0)
            .and_then(|date| date.and_local_timezone(wib).single())
            .map(|date| date.with_timezone(&Utc))
    };
    let at_completed_close =
        |day| observation_day == day && observed >= at(day, 949).unwrap_or(observed);
    let (status, until, fresh_until) = match market_open(now) {
        Some(true) => {
            let afternoon = minute >= afternoon_start;
            let opening = at(today, if afternoon { afternoon_start } else { 540 })?;
            let closes = at(today, if afternoon { 950 } else { morning_end })?;
            if observation_day < today
                && (afternoon || !at_completed_close(holidays::latest_session(now)))
            {
                return None;
            }
            let deadline = (observed + chrono::Duration::minutes(LIVE_MAX_MINUTES))
                .max(opening + chrono::Duration::minutes(LIVE_MAX_MINUTES));
            let fresh = observed + chrono::Duration::minutes(LIVE_FRESH_MINUTES);
            if observation_day == today && observed >= opening && now < fresh {
                (
                    SnapshotStatus::Trading,
                    deadline.min(closes),
                    Some(fresh.min(closes)),
                )
            } else {
                (SnapshotStatus::Delayed, deadline.min(closes), None)
            }
        }
        Some(false) => {
            let completed = holidays::latest_session(now);
            let session_end = holidays::SESSION_END_SECS / 60;
            if holidays::is_trading_day(today) && (morning_end..session_end).contains(&minute) {
                if observation_day != today {
                    return None;
                }
                let next = if minute < afternoon_start {
                    afternoon_start
                } else {
                    session_end
                };
                (SnapshotStatus::SessionBreak, at(today, next)?, None)
            } else {
                if !at_completed_close(completed) {
                    return None;
                }
                let next_day = if holidays::is_trading_day(today) && minute < 540 {
                    today
                } else {
                    holidays::next_trading_day(today.succ_opt()?)
                };
                (SnapshotStatus::LastSession, at(next_day, 540)?, None)
            }
        }
        None => (
            SnapshotStatus::Delayed,
            observed + chrono::Duration::minutes(LIVE_MAX_MINUTES),
            None,
        ),
    };
    let until = until.min(absolute_end);
    (now < until).then_some(SnapshotValidity {
        status,
        until,
        fresh_until: fresh_until.map(|fresh| fresh.min(until)),
    })
}

fn snapshot_expired() -> ApiError {
    error(
        StatusCode::SERVICE_UNAVAILABLE,
        "market_snapshot_expired",
        "Market data is older than the last usable session.",
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ScreenQuery {
    #[serde(default)]
    filter: String,
    sort: Option<String>,
    #[serde(default)]
    ascending: bool,
    limit: Option<usize>,
    #[serde(default)]
    offset: usize,
    snapshot: Option<String>,
}

#[derive(serde::Serialize)]
struct ScreenPage {
    snapshot: String,
    as_of: Option<DateTime<chrono::FixedOffset>>,
    universe: usize,
    quoted: usize,
    total_matches: usize,
    field_coverage: BTreeMap<&'static str, usize>,
    field_freshness: BTreeMap<&'static str, FieldFreshness>,
    snapshot_status: SnapshotStatus,
    valid_until: DateTime<Utc>,
    fresh_until: Option<DateTime<Utc>>,
    quote_times: BTreeMap<Symbol, DateTime<chrono::FixedOffset>>,
    quote_sources: BTreeMap<Symbol, String>,
    unavailable_fields: Vec<&'static str>,
    next_offset: Option<usize>,
    rows: Vec<ScreenRow>,
}

const SCREEN_KEYS: [screening::Key; 6] = {
    use screening::Key::*;
    [Price, Chg, Volume, Mcap, Pe, Div]
};

fn screen_key(key: screening::Key) -> bool {
    SCREEN_KEYS.contains(&key)
}

fn field_coverage(rows: &[ScreenRow]) -> std::collections::BTreeMap<&'static str, usize> {
    SCREEN_KEYS
        .into_iter()
        .map(|key| {
            (
                key.name(),
                rows.iter()
                    .filter(|r| screening::numeric(r, key).is_some())
                    .count(),
            )
        })
        .collect()
}

fn screen_rows(data: &mut service::MarketWithMoverFallback) {
    let Some(session) = data.overview.as_of.map(|at| at.date_naive()) else {
        data.screen_rows.clear();
        return;
    };
    data.screen_rows = data
        .screen_rows
        .drain(..)
        .filter_map(|row| {
            let at = data.quote_times.get(&row.symbol)?;
            if at.date_naive() != session || row.currency.as_deref() != Some("IDR") {
                return None;
            }
            let price =
                screening::numeric(&row, screening::Key::Price).filter(|value| *value > 0.0)?;
            let change = screening::numeric(&row, screening::Key::Chg)?;
            let mut quote = idx::model::Quote::empty(row.symbol, "");
            quote.price = Some(price);
            quote.change_pct = Some(change);
            quote.currency = row.currency;
            Some(screening::row_from_quote(&quote, row.name.as_deref()))
        })
        .collect();
}

fn freshness(
    envelope: &Envelope<service::MarketWithMoverFallback>,
    now: DateTime<Utc>,
) -> BTreeMap<&'static str, FieldFreshness> {
    let mut groups: BTreeMap<_, _> = SCREEN_KEYS
        .iter()
        .map(|key| (key.name(), FieldFreshness::default()))
        .collect();
    for key in [screening::Key::Price, screening::Key::Chg] {
        let group = groups
            .get_mut(key.name())
            .expect("quoted field has metadata");
        for row in &envelope.data.screen_rows {
            if let Some(source) = envelope.data.screen_sources.get(&row.symbol) {
                group.sources.insert(source.clone());
            }
            group.oldest_fetched_at = Some(envelope.fetched_at);
            group.newest_fetched_at = Some(envelope.fetched_at);
            let at = envelope
                .data
                .quote_times
                .get(&row.symbol)
                .map(|value| value.with_timezone(&Utc));
            group.stale += usize::from(
                envelope.stale
                    || (market_open(now) != Some(false)
                        && at.is_none_or(|at| {
                            now >= at + chrono::Duration::minutes(LIVE_FRESH_MINUTES)
                        })),
            );
        }
    }
    groups
}

async fn screen(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    query: Result<Query<ScreenQuery>, QueryRejection>,
) -> Result<Json<Envelope<ScreenPage>>, ApiError> {
    if !state.screen_access.permits(&headers) {
        return Err(error(
            StatusCode::NOT_FOUND,
            "screen_disabled",
            "Stock Screener is not publicly available.",
        ));
    }
    let invalid = || {
        error(
            StatusCode::BAD_REQUEST,
            "invalid_screen_query",
            "Invalid filters, sort or page.",
        )
    };
    let Query(query) = query.map_err(|_| invalid())?;
    let sort = screening::Key::parse(query.sort.as_deref().unwrap_or("price"))
        .filter(|key| screen_key(*key))
        .ok_or_else(invalid)?;
    let limit = query.limit.unwrap_or(25);
    if !(1..=100).contains(&limit)
        || query.offset > state.universe.len()
        || (query.offset > 0 && query.snapshot.is_none())
        || query.filter.split([',', ';']).count() > 8
    {
        return Err(invalid());
    }
    let filters = screening::parse_filters(&query.filter).map_err(|_| invalid())?;
    if filters.iter().any(|f| {
        !screen_key(f.key) || !matches!(f.value, screening::Value::Num(n) if n.is_finite())
    }) {
        return Err(invalid());
    }
    if query.snapshot.is_none() {
        // Market and an unpinned Screener request use the same lock and refresh.
        refresh_market(&state).await?;
    }
    let ScreenSnapshot {
        id: snapshot,
        expires,
        mut envelope,
    } = state.screen_snapshot.read().await.clone().ok_or_else(|| {
        error(
            StatusCode::SERVICE_UNAVAILABLE,
            "screen_snapshot_unavailable",
            "Market data has no usable stock quotes yet. Retry shortly.",
        )
    })?;
    envelope.cached = true;
    envelope.stale |= Instant::now() >= expires;
    if query.snapshot.as_deref().is_some_and(|id| id != snapshot) {
        return Err(error(
            StatusCode::CONFLICT,
            "snapshot_expired",
            "Snapshot changed. Reload the first page.",
        ));
    }
    let now = (state.market_clock)();
    let validity = snapshot_validity(envelope.data.overview.as_of, now).ok_or_else(|| {
        if query.snapshot.is_some() {
            error(
                StatusCode::CONFLICT,
                "snapshot_expired",
                "Snapshot expired. Reload the first page.",
            )
        } else {
            snapshot_expired()
        }
    })?;
    envelope.stale |= validity.status == SnapshotStatus::Delayed;
    screen_rows(&mut envelope.data);
    let field_coverage = field_coverage(&envelope.data.screen_rows);
    let field_freshness = freshness(&envelope, now);
    let mut rows = envelope.data.screen_rows;
    let quoted = rows.len();
    let mut unavailable_fields: Vec<_> = filters
        .iter()
        .map(|f| f.key.name())
        .chain(std::iter::once(sort.name()))
        .filter(|key| field_coverage.get(key) == Some(&0))
        .collect();
    unavailable_fields.sort_unstable();
    unavailable_fields.dedup();
    if unavailable_fields.is_empty() {
        rows.retain(|row| screening::matches(row, &filters));
    } else {
        rows.clear();
    }
    screening::sort_rows(&mut rows, sort, !query.ascending);
    let total_matches = rows.len();
    let end = query.offset + limit;
    let rows: Vec<_> = rows.into_iter().skip(query.offset).take(limit).collect();
    let quote_times = rows
        .iter()
        .filter_map(|row| {
            envelope
                .data
                .quote_times
                .get(&row.symbol)
                .map(|at| (row.symbol.clone(), *at))
        })
        .collect();
    let quote_sources = rows
        .iter()
        .filter_map(|row| {
            envelope
                .data
                .screen_sources
                .get(&row.symbol)
                .map(|source| (row.symbol.clone(), source.clone()))
        })
        .collect();
    let data = ScreenPage {
        snapshot,
        as_of: envelope.data.overview.as_of,
        universe: envelope.data.overview.universe,
        quoted,
        total_matches,
        field_coverage,
        field_freshness,
        snapshot_status: validity.status,
        valid_until: validity.until,
        fresh_until: validity.fresh_until,
        quote_times,
        quote_sources,
        unavailable_fields,
        next_offset: (end < total_matches).then_some(end),
        rows,
    };
    Ok(Json(Envelope {
        schema: "idx.screen-page.v1".into(),
        provider: envelope.provider,
        fetched_at: envelope.fetched_at,
        cached: envelope.cached,
        stale: envelope.stale,
        stale_reason: envelope.stale_reason,
        warnings: envelope.warnings,
        data,
    }))
}

async fn stale_market(state: &AppState, failure: ApiError) -> MarketResult {
    let previous = state.screen_snapshot.read().await;
    let mut data = previous.as_ref().ok_or(failure)?.envelope.clone();
    snapshot_validity(data.data.overview.as_of, (state.market_clock)())
        .ok_or_else(snapshot_expired)?;
    data.cached = true;
    data.stale = true;
    data.stale_reason = Some(StaleReason::FetchFailed);
    Ok(data)
}

async fn refresh_market(state: &AppState) -> MarketResult {
    let mut cache = match tokio::time::timeout(TIMEOUT, state.market.lock()).await {
        Ok(cache) => cache,
        Err(_) => return stale_market(state, timed_out()).await,
    };
    let wall_clock = (state.market_clock)();
    let session = market_open(wall_clock);
    let now = Instant::now();
    if let Some((expires, last_session, result)) = &cache.entry {
        if now < *expires && *last_session == session {
            tracing::debug!(cache_hit = true, "Market snapshot cache");
            let mut envelope = match result {
                Ok(data) => data.clone(),
                Err(err) => return stale_market(state, err.clone()).await,
            };
            envelope.cached = true;
            if snapshot_validity(envelope.data.overview.as_of, wall_clock).is_some() {
                return Ok(envelope);
            }
        }
    }
    let previous = state.screen_snapshot.read().await.clone();
    let closed = session == Some(false);
    let usable_previous = previous.as_ref().filter(|snapshot| {
        snapshot_validity(snapshot.envelope.data.overview.as_of, wall_clock).is_some()
    });
    let chart_interval = match (usable_previous, closed) {
        (None, _) => COLD_CHART_RETRY,
        (Some(_), true) => CLOSED_CHART_INTERVAL,
        (Some(_), false) => CHART_INTERVAL,
    };
    let allow_fallback = cache
        .last_full_attempt
        .is_none_or(|last| now.duration_since(last) >= chart_interval);
    if allow_fallback {
        cache.last_full_attempt = Some(now);
    }
    let (refresh, attempts) = idx::http::track_refresh(
        state.upstream_budget,
        allow_fallback,
        tokio::time::timeout(
            TIMEOUT,
            service::market_overview_with_mover_fallback(
                state.provider.as_ref(),
                &state.universe,
                &state.index,
                10,
                1e12,
            ),
        ),
    )
    .await;
    let validated_at = (state.market_clock)();
    let result = match refresh {
        _ if attempts.budget_exhausted => Err(unavailable()),
        Ok(Ok(data)) if data.data.overview.index.is_none() && data.data.overview.quoted == 0 => {
            Err(unavailable())
        }
        Ok(Ok(data)) if snapshot_validity(data.data.overview.as_of, validated_at).is_none() => {
            Err(snapshot_expired())
        }
        Ok(Ok(data))
            if usable_previous.is_some_and(|previous| {
                let before = &previous.envelope.data.overview;
                let after = &data.data.overview;
                after.quoted < before.quoted
                    || (before.index.is_some() && after.index.is_none())
                    || after.as_of < before.as_of
                    || (data.stale && data.fetched_at < previous.envelope.fetched_at)
            }) =>
        {
            Err(unavailable())
        }
        Ok(Ok(data)) => Ok(public_envelope(SCHEMA_MARKET, data)),
        Ok(Err(err)) => Err(provider_error(err)),
        Err(_) => Err(timed_out()),
    };
    let ttl = match (&result, closed) {
        (Err(_), _) if usable_previous.is_some() && closed => CLOSED_MARKET_TTL,
        (Err(_), _) => FAILURE_TTL,
        (Ok(_), true) => CLOSED_MARKET_TTL,
        (Ok(_), false) => MARKET_TTL,
    };
    let expires = Instant::now() + ttl;
    let mut snapshot = state.screen_snapshot.write().await;
    if let Ok(data) = &result {
        *snapshot = Some(ScreenSnapshot {
            id: Utc::now()
                .timestamp_nanos_opt()
                .expect("current timestamp fits i64")
                .to_string(),
            expires,
            envelope: data.clone(),
        });
    } else if let Some(previous) = snapshot.as_mut() {
        previous.envelope.stale = true;
        previous.envelope.stale_reason = Some(StaleReason::FetchFailed);
    }
    tracing::info!(
        provider_requests = attempts.total,
        authentication_attempts = attempts.cookie,
        crumb_attempts = attempts.crumb,
        rich_quote_attempts = attempts.rich_quote,
        chart_attempts = attempts.chart_quote,
        other_attempts = attempts.total
            - attempts.cookie
            - attempts.crumb
            - attempts.rich_quote
            - attempts.chart_quote,
        cache_hits = attempts.cache_hits,
        budget_exhausted = attempts.budget_exhausted,
        allow_fallback,
        quoted = result.as_ref().ok().map(|data| data.data.overview.quoted),
        elapsed_ms = now.elapsed().as_millis() as u64,
        success = result.is_ok(),
        "Market snapshot refresh"
    );
    cache.entry = Some((expires, session, result.clone()));
    drop(snapshot);
    match result {
        Ok(data) => Ok(data),
        Err(err) => stale_market(state, err).await,
    }
}

async fn market(
    State(state): State<AppState>,
    query: axum::extract::RawQuery,
) -> Result<Json<Envelope<MarketData>>, ApiError> {
    if query.0.is_some_and(|q| !q.is_empty()) {
        return Err(error(
            StatusCode::BAD_REQUEST,
            "invalid_query",
            "No query parameters are supported.",
        ));
    }

    let mut envelope = refresh_market(&state).await?;
    let now = (state.market_clock)();
    let validity =
        snapshot_validity(envelope.data.overview.as_of, now).ok_or_else(snapshot_expired)?;
    let benchmark = snapshot_validity(envelope.data.index_as_of, now);
    if benchmark.is_none() {
        envelope.data.overview.index = None;
    }
    envelope.data.overview.behind_session =
        idx::model::behind_session(envelope.data.overview.as_of, holidays::latest_session(now));
    envelope.stale |= validity.status == SnapshotStatus::Delayed
        || benchmark.is_some_and(|value| value.status == SnapshotStatus::Delayed);
    Ok(Json(Envelope {
        schema: envelope.schema,
        provider: envelope.provider,
        fetched_at: envelope.fetched_at,
        cached: envelope.cached,
        stale: envelope.stale,
        stale_reason: envelope.stale_reason,
        warnings: envelope.warnings,
        data: MarketData {
            overview: envelope.data.overview,
            gainers_fallback: envelope.data.gainers_fallback,
            losers_fallback: envelope.data.losers_fallback,
            market_open: market_open(now),
            snapshot_status: validity.status,
            valid_until: benchmark.map_or(validity.until, |value| validity.until.min(value.until)),
            fresh_until: validity.fresh_until,
            benchmark_as_of: envelope.data.index_as_of.filter(|_| benchmark.is_some()),
        },
    }))
}

#[derive(serde::Serialize)]
struct MarketData {
    #[serde(flatten)]
    overview: MarketOverview,
    market_open: Option<bool>,
    snapshot_status: SnapshotStatus,
    valid_until: DateTime<Utc>,
    fresh_until: Option<DateTime<Utc>>,
    benchmark_as_of: Option<DateTime<chrono::FixedOffset>>,
    gainers_fallback: bool,
    losers_fallback: bool,
}

async fn cors(State(origins): State<Arc<[HeaderValue]>>, req: Request, next: Next) -> Response {
    let origin = req
        .headers()
        .get(header::ORIGIN)
        .filter(|origin| origins.contains(origin))
        .cloned();
    let is_screen = req.uri().path() == "/api/screen";
    let mut response = next.run(req).await;
    if is_screen {
        response.headers_mut().insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, no-store"),
        );
        response
            .headers_mut()
            .append(header::VARY, HeaderValue::from_static("Authorization"));
    }
    response
        .headers_mut()
        .append(header::VARY, HeaderValue::from_static("Origin"));
    if let Some(origin) = origin {
        response
            .headers_mut()
            .insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin);
    }
    response
}

/// Shared per-process budget. Forwarded client addresses are deliberately not trusted.
struct ApiBudget {
    window: Mutex<(Instant, u32)>,
    active: Semaphore,
}

const REQUESTS_PER_MINUTE: u32 = 120;
async fn limit_api(State(budget): State<Arc<ApiBudget>>, req: Request, next: Next) -> Response {
    if req.uri().query().is_some_and(|q| q.len() > 2048) {
        return error(
            StatusCode::URI_TOO_LONG,
            "query_too_long",
            "Query exceeds 2048 bytes.",
        )
        .into_response();
    }
    {
        let mut window = budget.window.lock().await;
        let elapsed = window.0.elapsed().as_secs();
        if elapsed >= 60 {
            *window = (Instant::now(), 0);
        }
        if window.1 >= REQUESTS_PER_MINUTE {
            let mut response = error(
                StatusCode::TOO_MANY_REQUESTS,
                "rate_limited",
                "Retry after the current request window.",
            )
            .into_response();
            response
                .headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from(60 - elapsed));
            return response;
        }
        window.1 += 1;
    }
    let Ok(_slot) = budget.active.try_acquire() else {
        return unavailable().into_response();
    };
    next.run(req).await
}

fn default_upstream_budget(issuers: usize) -> usize {
    let batches = issuers.div_ceil(service::QUOTE_BATCH_SIZE) + 1;
    // One chart per issuer and the index, two rich attempts per batch, and
    // two cookie/crumb exchanges if the first session is rejected.
    issuers + 1 + 2 * batches + 4
}

fn router_with_budget(
    provider: Arc<dyn Provider>,
    universe: Vec<Issuer>,
    origins: Vec<HeaderValue>,
    upstream_budget: usize,
    screen_access: ScreenAccess,
    market_clock: fn() -> DateTime<Utc>,
) -> Router {
    Router::new()
        .route("/api/quote", get(quote))
        .route("/api/market", get(market))
        .route("/api/screen", get(screen))
        .route("/api/history", get(history))
        .route_layer(middleware::from_fn_with_state(
            Arc::new(ApiBudget {
                window: Mutex::new((Instant::now(), 0)),
                active: Semaphore::new(12),
            }),
            limit_api,
        ))
        .route("/healthz", get(health))
        .with_state(AppState {
            provider,
            universe: universe.into(),
            index: Symbol::parse("^JKSE").expect("valid composite index"),
            quote_slots: Arc::new(Semaphore::new(4)),
            history_slots: Arc::new(Semaphore::new(2)),
            market: Arc::new(Mutex::new(MarketCache::default())),
            screen_snapshot: Arc::new(RwLock::new(None)),
            upstream_budget,
            screen_access,
            market_clock,
        })
        .layer(middleware::from_fn_with_state(
            Arc::<[HeaderValue]>::from(origins),
            cors,
        ))
}

fn bind_address() -> anyhow::Result<SocketAddr> {
    if let Some(bind) = std::env::var_os("IDX_API_BIND") {
        return bind
            .into_string()
            .map_err(|_| anyhow::anyhow!("Invalid IDX_API_BIND"))?
            .parse()
            .map_err(|_| anyhow::anyhow!("IDX_API_BIND must be an IP address and port"));
    }
    let port = if let Some(port) = std::env::var_os("PORT") {
        port.to_str()
            .and_then(|p| p.parse::<u16>().ok())
            .filter(|p| *p != 0)
            .ok_or_else(|| anyhow::anyhow!("PORT must be between 1 and 65535"))?
    } else {
        8000
    };
    Ok(([127, 0, 0, 1], port).into())
}

fn allowed_origins(raw: &str) -> anyhow::Result<Vec<HeaderValue>> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|origin| {
            let url = reqwest::Url::parse(origin)?;
            anyhow::ensure!(
                matches!(url.scheme(), "http" | "https")
                    && url.origin().ascii_serialization() == origin,
                "IDX_API_CORS_ORIGINS requires canonical HTTP(S) origins without paths"
            );
            Ok(HeaderValue::from_str(origin)?)
        })
        .collect()
}

async fn shutdown() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        if let Ok(mut terminate) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {},
                _ = terminate.recv() => {},
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt, Layer};

    let log = tracing_subscriber::EnvFilter::builder()
        .with_default_directive(tracing::Level::INFO.into())
        .from_env()?;
    // Keep API telemetry and the provider events intended for operational logs.
    tracing_subscriber::registry()
        .with(log)
        .with(
            tracing_subscriber::fmt::layer().with_filter(tracing_subscriber::filter::filter_fn(
                |meta| matches!(meta.target(), "idx_api" | "idx_provider_status"),
            )),
        )
        .init();
    let addr = bind_address()?;
    let origins = match std::env::var("IDX_API_CORS_ORIGINS") {
        Ok(raw) => allowed_origins(&raw)?,
        Err(std::env::VarError::NotPresent) => vec![],
        Err(err) => return Err(err.into()),
    };
    let context = build_context(&GlobalOpts {
        output: None,
        provider: None,
        history_provider: None,
        offline: false,
        no_cache: false,
        no_color: true,
        timeout: None,
        cache_dir: None,
        config: None,
        verbose: 0,
        quiet: true,
    })?;
    let mut universe = universe::load(None)?;
    universe::extend_from_ownership(&mut universe, &context.settings.ownership_db);
    anyhow::ensure!(!universe.is_empty(), "IDX universe is empty");
    let listener = tokio::net::TcpListener::bind(addr).await?;
    tracing::info!(address = %listener.local_addr()?, "idx-api listening");
    let budget = match std::env::var("IDX_API_MARKET_REQUEST_BUDGET") {
        Ok(raw) => {
            let budget: usize = raw.parse()?;
            anyhow::ensure!(budget > 0, "IDX_API_MARKET_REQUEST_BUDGET must be positive");
            budget
        }
        Err(std::env::VarError::NotPresent) => default_upstream_budget(universe.len()),
        Err(error) => return Err(error.into()),
    };
    let access = match std::env::var("IDX_API_SCREEN_PREVIEW_SHA256") {
        Ok(value) => {
            let digest = hex::decode(value)
                .ok()
                .and_then(|bytes| bytes.try_into().ok())
                .ok_or_else(|| {
                    anyhow::anyhow!("IDX_API_SCREEN_PREVIEW_SHA256 must be a 64-digit hex digest")
                })?;
            ScreenAccess::Preview(digest)
        }
        Err(std::env::VarError::NotPresent) => ScreenAccess::Disabled,
        Err(error) => return Err(error.into()),
    };
    let app = router_with_budget(
        context.provider,
        universe,
        origins,
        budget,
        access,
        Utc::now,
    );
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown())
        .await?;
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, http::Request};
    use http_body_util::BodyExt;
    use idx::{
        error::IdxError,
        model::{History, Interval, Period, Quote},
        providers::Sourced,
    };
    use tower::ServiceExt;

    const PREVIEW_TOKEN: &str = "1111111111111111111111111111111111111111111111111111111111111111";

    fn fixture_clock() -> DateTime<Utc> {
        "2026-11-18T03:03:00Z".parse().unwrap()
    }

    fn test_preview_access() -> ScreenAccess {
        ScreenAccess::Preview(Sha256::digest(PREVIEW_TOKEN.as_bytes()).into())
    }

    fn preview_headers() -> axum::http::HeaderMap {
        let mut headers = axum::http::HeaderMap::new();
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_str(&format!("Bearer {PREVIEW_TOKEN}")).unwrap(),
        );
        headers
    }

    fn router(
        provider: Arc<dyn Provider>,
        universe: Vec<Issuer>,
        origins: Vec<HeaderValue>,
    ) -> Router {
        let budget = default_upstream_budget(universe.len());
        router_with_budget(
            provider,
            universe,
            origins,
            budget,
            test_preview_access(),
            fixture_clock,
        )
    }

    struct OfflineProvider;
    struct Fixture(std::sync::atomic::AtomicUsize, bool);

    #[async_trait::async_trait]
    impl Provider for OfflineProvider {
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
        async fn fundamentals(&self, _: &Symbol) -> idx::Result<Sourced<idx::model::Fundamentals>> {
            Err(IdxError::NotFound("fixture has no fundamentals".into()))
        }
    }

    #[async_trait::async_trait]
    impl Provider for Fixture {
        fn name(&self) -> &'static str {
            "fixture"
        }

        async fn quotes(&self, symbols: &[Symbol]) -> idx::Result<Sourced<Vec<Quote>>> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let rows = symbols
                .iter()
                .filter(|s| self.1 || **s != Symbol::parse("^JKSE").unwrap())
                .map(|s| {
                    serde_json::from_value(json!({
                        "symbol": s, "source": "fixture", "price": 123,
                        "change_pct": 1, "currency": "IDR", "market_time": "2026-11-18T10:00:00+07:00", "volume": self.1.then_some(100)
                    }))
                    .unwrap()
                })
                .collect();
            let mut sourced = Sourced::fresh(rows, self.name());
            sourced.fetched_at = "2026-11-18T03:02:00Z".parse().unwrap();
            sourced.stale = true;
            sourced.warnings.push("fixture private details".into());
            Ok(sourced)
        }

        async fn history(
            &self,
            symbol: &Symbol,
            period: Period,
            interval: Interval,
        ) -> idx::Result<Sourced<History>> {
            if interval == Interval::Week1 {
                assert_eq!(period, Period::Max);
            } else {
                assert_eq!(period, if self.1 { Period::Max } else { Period::M1 });
                assert_eq!(interval, Interval::Day1);
            }
            let wib = idx::model::wib();
            let time = Utc::now()
                .with_timezone(&wib)
                .date_naive()
                .and_hms_opt(0, 0, 0)
                .unwrap()
                .and_local_timezone(wib)
                .unwrap();
            let candle = idx::model::Candle {
                time,
                open: 100.0,
                high: 125.0,
                low: 95.0,
                close: 123.0,
                adj_close: Some(110.0),
                volume: 0,
            };
            let mut old = candle.clone();
            old.time = time.checked_sub_days(chrono::Days::new(25)).unwrap();
            let mut result = Sourced::fresh(
                History {
                    close_only: Vec::new(),
                    symbol: symbol.clone(),
                    name: None,
                    currency: Some("IDR".into()),
                    period,
                    interval,
                    candles: if interval == Interval::Week1 {
                        (0..600)
                            .rev()
                            .map(|week| {
                                let mut row = candle.clone();
                                row.time = time - chrono::Days::new(week * 7);
                                row
                            })
                            .collect()
                    } else if period == Period::Max {
                        (0..3000)
                            .rev()
                            .filter_map(|day| {
                                let mut row = candle.clone();
                                row.time = time - chrono::Days::new(day);
                                holidays::is_trading_day(row.time.date_naive()).then_some(row)
                            })
                            .collect()
                    } else {
                        vec![old, candle.clone(), candle]
                    },
                    summary: None,
                },
                self.name(),
            );
            result.cached = true;
            Ok(result)
        }

        async fn fundamentals(&self, _: &Symbol) -> idx::Result<Sourced<idx::model::Fundamentals>> {
            unreachable!("API never fetches fundamentals")
        }
    }

    fn one_issuer() -> Vec<Issuer> {
        let mut issuers = universe::load(None).unwrap();
        issuers.truncate(1);
        issuers
    }

    #[test]
    fn history_ranges_use_wib_calendar_windows() {
        let today = NaiveDate::from_ymd_opt(2024, 3, 31).unwrap();
        for (range, period, start) in [
            ("3w", Period::M1, "2024-03-11"),
            ("1mo", Period::M1, "2024-02-29"),
            ("3mo", Period::M3, "2023-12-31"),
            ("ytd", Period::Ytd, "2024-01-01"),
            ("1y", Period::Y1, "2023-03-31"),
            ("3y", Period::Y5, "2021-03-31"),
        ] {
            assert_eq!(
                history_window(range, today),
                Some((period, start.parse().unwrap()))
            );
        }
        assert_eq!(history_window("max", today), None);
    }

    #[tokio::test]
    async fn history_trims_daily_points_and_preserves_provider_metadata() {
        let app = router(Arc::new(Fixture(0.into(), false)), one_issuer(), vec![]);
        let (status, body) = request(app, "/api/history?symbol=bbca.jk&range=3w").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["schema"], SCHEMA_DAILY_HISTORY);
        assert_eq!(body["cached"], true);
        assert_eq!(body["data"]["symbol"], "BBCA");
        assert_eq!(body["data"]["range"], "3w");
        assert_eq!(body["data"]["currency"], "IDR");
        let points = body["data"]["points"].as_array().unwrap();
        assert_eq!(points.len(), 1);
        assert_eq!(points[0]["open"], 100.0);
        assert_eq!(points[0]["high"], 125.0);
        assert_eq!(points[0]["low"], 95.0);
        assert_eq!(points[0]["close"], 123.0);
        assert_eq!(points[0]["adjusted_close"], 110.0);
        assert!(points[0]["bar_time"].as_str().unwrap().ends_with("+07:00"));
        assert!(points[0]["volume"].is_null());
    }

    #[tokio::test]
    async fn indicator_ranges_request_same_source_and_crop_after_calculation() {
        let app = router(Arc::new(Fixture(0.into(), true)), one_issuer(), vec![]);
        let (status, short) = request(
            app.clone(),
            "/api/history?symbol=BBCA&range=3w&indicators=true",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (status, long) =
            request(app, "/api/history?symbol=BBCA&range=3y&indicators=true").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(short["data"]["calculation"], long["data"]["calculation"]);
        assert_eq!(short["data"]["calculation"]["basis"], "close");
        let short_points = short["data"]["points"].as_array().unwrap();
        let long_points = long["data"]["points"].as_array().unwrap();
        assert!(short_points[0]["indicators"]["sma200"].is_number());
        assert_eq!(
            short_points,
            &long_points[long_points.len() - short_points.len()..]
        );
        // The first 3-year candle has enough provider history even before 2026.
        assert!(long_points[0]["indicators"]["ema20"].is_number());
    }

    #[tokio::test]
    async fn daily_history_pages_keep_initial_range_and_indicator_values() {
        let app = router(Arc::new(Fixture(0.into(), true)), one_issuer(), vec![]);
        let (status, first) = request(
            app.clone(),
            "/api/history?symbol=BBCA&range=3w&indicators=true",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let first = &first["data"];
        let recent = first["points"].as_array().unwrap();
        assert!(recent.len() <= 21);
        let cursor = first["next_before"].as_str().unwrap();
        assert_eq!(cursor, recent[0]["date"].as_str().unwrap());
        let path = format!("/api/history?symbol=BBCA&range=3w&indicators=true&before={cursor}");
        let (status, older) = request(app.clone(), &path).await;
        assert_eq!(status, StatusCode::OK);
        let older = &older["data"];
        let rows = older["points"].as_array().unwrap();
        assert_eq!(rows.len(), 500);
        assert!(rows.last().unwrap()["date"].as_str().unwrap() < cursor);
        assert!(rows[0]["indicators"]["sma200"].is_number());
        let (_, long) = request(
            app.clone(),
            "/api/history?symbol=BBCA&range=3y&indicators=true",
        )
        .await;
        let long = long["data"]["points"].as_array().unwrap();
        for row in rows {
            let same = long
                .iter()
                .find(|point| point["date"] == row["date"])
                .unwrap();
            assert_eq!(row, same);
        }
        let mut cursor = older["next_before"].as_str().map(str::to_owned);
        let mut count = recent.len() + rows.len();
        let mut oldest = rows[0].clone();
        while let Some(before) = cursor {
            let path = format!("/api/history?symbol=BBCA&range=3w&indicators=true&before={before}");
            let (status, page) = request(app.clone(), &path).await;
            assert_eq!(status, StatusCode::OK);
            let data = &page["data"];
            let points = data["points"].as_array().unwrap();
            assert!(!points.is_empty() && points.len() <= 500);
            assert!(points.last().unwrap()["date"].as_str().unwrap() < before.as_str());
            oldest = points[0].clone();
            count += points.len();
            assert!(count <= 3000);
            cursor = data["next_before"].as_str().map(str::to_owned);
        }
        assert!(count > 1500);
        assert!(oldest["indicators"]["sma200"].is_null());
        assert_eq!(oldest["indicators"]["observations"], 1);
    }

    #[tokio::test]
    async fn weekly_pages_are_disjoint_and_keep_warmed_up_indicators() {
        let app = router(Arc::new(Fixture(0.into(), true)), one_issuer(), vec![]);
        let (status, first) = request(
            app.clone(),
            "/api/history?symbol=BBCA&range=all&indicators=true",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let data = &first["data"];
        assert_eq!(data["interval"], "1wk");
        let rows = data["points"].as_array().unwrap();
        assert!((259..=262).contains(&rows.len()));
        assert!(rows[0]["indicators"]["sma200"].is_number());
        assert_eq!(rows.last().unwrap()["provisional"], true);
        assert!(rows.last().unwrap()["indicators"].is_null());
        let before = data["next_before"].as_str().unwrap();
        let path = format!("/api/history?symbol=BBCA&range=all&indicators=true&before={before}");
        let (status, older) = request(app, &path).await;
        assert_eq!(status, StatusCode::OK);
        let earlier = older["data"]["points"].as_array().unwrap();
        assert!(
            earlier.last().unwrap()["date"].as_str().unwrap() < rows[0]["date"].as_str().unwrap()
        );
        assert_eq!(earlier.last().unwrap()["indicators"]["sma20"], 123.0);
    }

    #[test]
    fn visual_window_does_not_change_warmed_up_values() {
        let as_of: NaiveDate = "2026-11-27".parse().unwrap();
        let rows = || {
            let mut date: NaiveDate = "2026-01-02".parse().unwrap();
            let mut rows = Vec::new();
            while date <= as_of {
                if holidays::is_trading_day(date) {
                    rows.push(DailyPoint {
                        date,
                        bar_time: date
                            .and_hms_opt(9, 0, 0)
                            .unwrap()
                            .and_local_timezone(idx::model::wib())
                            .unwrap(),
                        open: None,
                        high: None,
                        low: None,
                        close: 100.0 + (rows.len() % 17) as f64,
                        adjusted_close: Some(75.0),
                        volume: None,
                        indicators: None,
                        provisional: false,
                    });
                }
                date = date.succ_opt().unwrap();
            }
            rows
        };
        let mut short = rows();
        let mut long = rows();
        indicator_window(&mut short, history_window("3w", as_of).unwrap().1);
        indicator_window(&mut long, history_window("3y", as_of).unwrap().1);
        assert!(short.len() < 20 && short[0].indicators.as_ref().unwrap().sma200.is_some());
        assert_eq!(
            serde_json::to_value(&short).unwrap(),
            serde_json::to_value(&long[long.len() - short.len()..]).unwrap()
        );
    }

    #[test]
    fn studies_restart_after_a_verified_missing_session_and_exclude_provisional_dates() {
        let make = |day: &str, provisional| DailyPoint {
            date: day.parse().unwrap(),
            bar_time: format!("{day}T09:00:00+07:00").parse().unwrap(),
            open: None,
            high: None,
            low: None,
            close: 100.0,
            adjusted_close: Some(60.0),
            volume: None,
            indicators: None,
            provisional,
        };
        let mut points = [
            make("2025-12-24", false),
            make("2025-12-30", false),
            make("2026-11-06", false),
            make("2026-11-09", false),
            make("2026-11-11", false),
            make("2026-11-12", true),
            make("2026-11-13", false),
        ];
        attach_indicators(&mut points);
        assert_eq!(
            points.map(|p| p.indicators.map(|v| v.observations)),
            [Some(1), Some(2), Some(1), Some(2), Some(1), None, Some(1)]
        );
    }

    #[test]
    fn history_normalizes_days_and_marks_intraday_captures() {
        let candle = |time: &str, close, adj_close, volume| idx::model::Candle {
            time: time.parse().unwrap(),
            open: close,
            high: close,
            low: close,
            close,
            adj_close,
            volume,
        };
        let candles = vec![
            candle("2026-11-09T02:00:00Z", 100.0, Some(97.0), 100),
            candle("2026-11-08T18:00:00Z", 95.0, None, 50),
            candle("2026-11-06T02:00:00Z", 92.0, Some(f64::NAN), 0),
            candle("2026-11-10T02:00:00Z", 900.0, None, 100),
        ];
        let start = NaiveDate::from_ymd_opt(2026, 11, 1).unwrap();
        let today = NaiveDate::from_ymd_opt(2026, 11, 10).unwrap();
        let intraday = daily_points(
            candles.clone(),
            Vec::new(),
            start,
            today,
            "2026-11-09T06:00:00Z".parse().unwrap(),
        );
        assert_eq!(intraday.len(), 2);
        assert_eq!(intraday[0].adjusted_close, None);
        assert_eq!(intraday[0].volume, None);
        assert!(!intraday[0].provisional);
        assert_eq!(intraday[1].date.to_string(), "2026-11-09");
        assert_eq!(intraday[1].close, 100.0);
        assert_eq!(intraday[1].adjusted_close, Some(97.0));
        assert!(intraday[1].provisional);
        let after_close = daily_points(
            candles,
            Vec::new(),
            start,
            today,
            "2026-11-09T09:15:00Z".parse().unwrap(),
        );
        assert!(!after_close[1].provisional);
    }

    #[test]
    fn partial_and_inconsistent_bars_preserve_close_without_candlesticks() {
        let fetched: DateTime<Utc> = "2026-11-09T10:00:00Z".parse().unwrap();
        let invalid = idx::model::Candle {
            time: "2026-11-06T09:00:00+07:00".parse().unwrap(),
            open: 111.0,
            high: 105.0,
            low: 90.0,
            close: 100.0,
            adj_close: None,
            volume: 100,
        };
        let partial = idx::model::CloseObservation {
            time: "2026-11-09T09:00:00+07:00".parse().unwrap(),
            close: 103.0,
            adj_close: Some(102.0),
            volume: 0,
        };
        let points = daily_points(
            vec![invalid],
            vec![partial],
            "2026-11-01".parse().unwrap(),
            fetched.date_naive(),
            fetched,
        );
        assert_eq!(points.len(), 2);
        assert!(points
            .iter()
            .all(|p| p.open.is_none() && p.high.is_none() && p.low.is_none()));
        assert_eq!(points[1].close, 103.0);
        assert_eq!(points[1].adjusted_close, Some(102.0));
        assert_eq!(points[1].volume, None);
    }

    #[tokio::test]
    async fn history_rejects_invalid_ranges_and_non_stock_symbols() {
        let app = router(Arc::new(OfflineProvider), one_issuer(), vec![]);
        for path in [
            "/api/history?symbol=BBCA",
            "/api/history?symbol=BBCA&range=max",
            "/api/history?symbol=%5EJKSE&range=1mo",
            "/api/history?symbol=BBCA,BBRI&range=1mo",
            "/api/history?symbol=BBCA&range=1mo&interval=1m",
        ] {
            let (status, body) = request(app.clone(), path).await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
            assert_eq!(body["error"]["code"], "invalid_history_query");
        }
    }

    #[tokio::test]
    async fn quote_success_preserves_metadata_and_nullable_fields() {
        let app = router(Arc::new(Fixture(0.into(), false)), one_issuer(), vec![]);
        let (status, body) =
            request(app.clone(), "/api/quote?symbols=%20bbca.jk%20,BBRI,BBCA").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["schema"], SCHEMA_QUOTES);
        assert_eq!(body["stale"], true);
        assert_eq!(body["data"].as_array().unwrap().len(), 2);
        assert_eq!(body["data"][0]["symbol"], "BBCA");
        assert_eq!(body["data"][1]["symbol"], "BBRI");
        assert!(body["data"][0]["volume"].is_null());
        assert_eq!(body["warnings"].as_array().unwrap().len(), 1);
        assert!(!body.to_string().contains("fixture private details"));
        assert_eq!(
            request(app, "/api/quote?symbols=BBCA").await.0,
            StatusCode::OK
        );
        assert!(parse_symbols(&["BBCA"; 21].join(",")).is_err());
        assert!(parse_symbols("BBCA BBRI").is_err());
    }

    #[test]
    fn market_freshness_follows_active_sessions_breaks_and_weekends() {
        let scenarios = [
            // Friday first session, valid delayed opening and current trade.
            (
                "2026-12-18T09:10:00+07:00",
                "2026-12-17T16:14:59+07:00",
                Some(SnapshotStatus::Delayed),
            ),
            (
                "2026-12-18T09:16:00+07:00",
                "2026-12-17T16:14:59+07:00",
                None,
            ),
            (
                "2026-12-18T10:03:00+07:00",
                "2026-12-18T10:00:00+07:00",
                Some(SnapshotStatus::Trading),
            ),
            (
                "2026-12-18T10:06:00+07:00",
                "2026-12-18T10:00:00+07:00",
                Some(SnapshotStatus::Delayed),
            ),
            (
                "2026-12-18T10:16:00+07:00",
                "2026-12-18T10:00:00+07:00",
                None,
            ),
            // Friday break differs from Monday–Thursday; opening grace is only for the same day after lunch.
            (
                "2026-12-18T13:40:00+07:00",
                "2026-12-18T11:29:59+07:00",
                Some(SnapshotStatus::SessionBreak),
            ),
            (
                "2026-12-18T14:10:00+07:00",
                "2026-12-18T11:29:59+07:00",
                Some(SnapshotStatus::Delayed),
            ),
            (
                "2026-12-18T14:15:00+07:00",
                "2026-12-18T11:29:59+07:00",
                None,
            ),
            (
                "2026-12-18T16:00:00+07:00",
                "2026-12-18T15:50:00+07:00",
                Some(SnapshotStatus::SessionBreak),
            ),
            (
                "2026-12-20T10:00:00+07:00",
                "2026-12-18T16:14:59+07:00",
                Some(SnapshotStatus::LastSession),
            ),
            (
                "2026-12-20T10:00:00+07:00",
                "2026-12-18T14:00:00+07:00",
                None,
            ),
            (
                "2026-12-20T10:00:00+07:00",
                "2026-12-17T16:14:59+07:00",
                None,
            ),
            (
                "2026-12-18T10:00:00+07:00",
                "2026-12-18T10:05:00+07:00",
                None,
            ),
        ];
        for (wall, last, expected) in scenarios {
            let wall = DateTime::parse_from_rfc3339(wall)
                .unwrap()
                .with_timezone(&Utc);
            let last = DateTime::parse_from_rfc3339(last).ok();
            assert_eq!(
                snapshot_validity(last, wall).map(|validity| validity.status),
                expected,
                "wall {wall}, last {last:?}"
            );
        }
    }

    #[tokio::test]
    async fn preview_requires_auth_before_fetching_and_disables_public_screen() {
        let provider = Arc::new(Fixture(0.into(), true));
        let protected = router(provider.clone(), one_issuer(), vec![]);
        let disabled = router_with_budget(
            provider.clone(),
            one_issuer(),
            vec![],
            20,
            ScreenAccess::Disabled,
            fixture_clock,
        );
        let correct = format!("Bearer {PREVIEW_TOKEN}");
        for (app, auth) in [
            (protected.clone(), None),
            (protected, Some("Bearer wrong")),
            (disabled, Some(correct.as_str())),
        ] {
            let mut request = Request::builder().uri("/api/screen");
            if let Some(auth) = auth {
                request = request.header(header::AUTHORIZATION, auth);
            }
            let response = app
                .oneshot(request.body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::NOT_FOUND);
            assert_eq!(
                response.headers()[header::CACHE_CONTROL],
                "private, no-store"
            );
        }
        assert_eq!(provider.0.load(std::sync::atomic::Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn market_preserves_timestamp_and_shares_refresh_with_concurrent_calls() {
        let provider = Arc::new(Fixture(0.into(), false));
        let app = router(provider.clone(), one_issuer(), vec![]);
        let ((status, first), (_, second)) = tokio::join!(
            request(app.clone(), "/api/market"),
            request(app.clone(), "/api/market")
        );
        assert_eq!(status, StatusCode::OK);
        assert_eq!(first["schema"], SCHEMA_MARKET);
        assert!(first["data"]["index"].is_null());
        assert!(first["data"].get("market_open").is_some());
        assert_eq!(first["data"]["as_of"], "2026-11-18T10:00:00+07:00");
        assert_eq!(first["fetched_at"], "2026-11-18T03:02:00Z");
        assert_eq!(second["cached"], true);
        assert_eq!(provider.0.load(std::sync::atomic::Ordering::Relaxed), 2);
    }

    #[tokio::test]
    async fn failed_refresh_preserves_previous_snapshot() {
        let state = AppState {
            provider: Arc::new(OfflineProvider),
            universe: one_issuer().into(),
            index: Symbol::parse("^JKSE").unwrap(),
            quote_slots: Arc::new(Semaphore::new(1)),
            history_slots: Arc::new(Semaphore::new(1)),
            market: Arc::new(Mutex::new(MarketCache::default())),
            screen_snapshot: Arc::new(RwLock::new(None)),
            upstream_budget: 20,
            screen_access: test_preview_access(),
            market_clock: fixture_clock,
        };
        let fixture = AppState {
            provider: Arc::new(Fixture(0.into(), true)),
            ..state.clone()
        };
        assert!(
            market(State(fixture.clone()), axum::extract::RawQuery(None))
                .await
                .is_ok()
        );
        let original = state.screen_snapshot.read().await.clone().unwrap();
        state.market.lock().await.entry = None;
        assert!(
            market(State(state.clone()), axum::extract::RawQuery(None))
                .await
                .unwrap()
                .0
                .stale
        );
        let fallback = state.screen_snapshot.read().await.clone().unwrap();
        assert_eq!(original.id, fallback.id);
        assert_eq!(original.envelope.fetched_at, fallback.envelope.fetched_at);
        assert!(fallback.envelope.stale);
        assert_eq!(
            fallback.envelope.stale_reason,
            Some(StaleReason::FetchFailed)
        );
        let refresh_guard = state.market.lock().await;
        let response = tokio::time::timeout(
            Duration::from_secs(1),
            screen(
                State(state.clone()),
                preview_headers(),
                Ok(Query(ScreenQuery {
                    filter: String::new(),
                    sort: None,
                    ascending: false,
                    limit: None,
                    offset: 0,
                    snapshot: Some(original.id.clone()),
                })),
            ),
        )
        .await
        .expect("Screener must not wait on the Market lock")
        .unwrap()
        .0;
        assert_eq!(response.data.snapshot, original.id);
        assert!(response.stale);
        drop(refresh_guard);
        state.market.lock().await.entry = None;
        let recovered_market = market(State(fixture), axum::extract::RawQuery(None))
            .await
            .unwrap();
        assert_ne!(
            recovered_market.0.stale_reason,
            Some(StaleReason::FetchFailed)
        );
        let recovered = state.screen_snapshot.read().await;
        assert_ne!(recovered.as_ref().unwrap().id, original.id);
        let recovered_id = recovered.as_ref().unwrap().id.clone();
        drop(recovered);
        let expired = AppState {
            market_clock: || "2026-11-19T03:20:00Z".parse().unwrap(),
            ..state
        };
        let market_failure = market(State(expired.clone()), axum::extract::RawQuery(None))
            .await
            .err()
            .expect("Market hard expiry");
        assert_eq!(market_failure.0, StatusCode::SERVICE_UNAVAILABLE);
        let page_failure = screen(
            State(expired),
            preview_headers(),
            Ok(Query(ScreenQuery {
                filter: String::new(),
                sort: None,
                ascending: false,
                limit: None,
                offset: 1,
                snapshot: Some(recovered_id),
            })),
        )
        .await
        .err()
        .expect("Pinned page hard expiry");
        assert_eq!(page_failure.0, StatusCode::CONFLICT);
    }

    #[tokio::test]
    async fn screen_shares_quotes_and_pins_pages() {
        let provider = Arc::new(Fixture(0.into(), true));
        let app = router(
            provider.clone(),
            universe::load(None).unwrap().into_iter().take(2).collect(),
            vec![],
        );
        let ((_, market), (status, screen)) = tokio::join!(
            request(app.clone(), "/api/market"),
            request(
                app.clone(),
                "/api/screen?filter=price%3E100,chg%3E0&limit=1"
            ),
        );
        assert_eq!(market["schema"], SCHEMA_MARKET);
        assert_eq!(status, StatusCode::OK);
        assert_eq!(screen["schema"], "idx.screen-page.v1");
        assert_eq!(screen["data"]["total_matches"], 2);
        assert_eq!(screen["data"]["next_offset"], 1);
        let snapshot = screen["data"]["snapshot"].as_str().unwrap();
        let (status, second) = request(
            app.clone(),
            &format!("/api/screen?limit=1&offset=1&snapshot={snapshot}"),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_ne!(
            screen["data"]["rows"][0]["symbol"],
            second["data"]["rows"][0]["symbol"]
        );
        assert_eq!(
            request(app.clone(), "/api/screen?offset=1&snapshot=old")
                .await
                .0,
            StatusCode::CONFLICT
        );
        let (_, empty) = request(app.clone(), "/api/screen?filter=pe%3E0").await;
        assert_eq!(empty["data"]["total_matches"], 0);
        assert_eq!(empty["data"]["unavailable_fields"], json!(["pe"]));
        assert_eq!(empty["data"]["field_coverage"]["price"], 2);
        assert_eq!(empty["data"]["field_coverage"]["pe"], 0);
        assert_eq!(screen["data"]["field_coverage"]["mcap"], 0);
        assert!(screen["data"]["rows"][0]["market_cap"].is_null());
        assert_eq!(screen["data"]["quote_times"].as_object().unwrap().len(), 1);
        for q in [
            "filter=roe%3E0",
            "filter=price%3ENaN",
            "limit=101",
            "offset=1",
        ] {
            assert_eq!(
                request(app.clone(), &format!("/api/screen?{q}")).await.0,
                StatusCode::BAD_REQUEST
            );
        }
        assert_eq!(provider.0.load(std::sync::atomic::Ordering::Relaxed), 2);
        assert_eq!(call("/api/screen").await.0, StatusCode::SERVICE_UNAVAILABLE);
    }

    #[tokio::test]
    async fn market_index_has_dashboard_fields() {
        let app = router(Arc::new(Fixture(0.into(), true)), one_issuer(), vec![]);
        let (status, body) = request(app, "/api/market").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["data"]["index"]["price"].as_f64(), Some(123.0));
        assert!(body["data"]["index"]["change"].is_null());
        assert_eq!(body["data"]["index"]["change_pct"].as_f64(), Some(1.0));
        assert_eq!(body["data"]["gainers_fallback"], true);
        assert_eq!(body["data"]["losers_fallback"], false);
        assert_eq!(body["data"]["gainers"][0]["volume"], 100);
        assert!(body["data"]["gainers"][0]["market_cap"].is_null());
    }

    async fn call(uri: &str) -> (StatusCode, Value) {
        request(router(Arc::new(OfflineProvider), one_issuer(), vec![]), uri).await
    }

    async fn request(app: Router, uri: &str) -> (StatusCode, Value) {
        let response = app
            .oneshot(
                Request::builder()
                    .uri(uri)
                    .header(header::AUTHORIZATION, format!("Bearer {PREVIEW_TOKEN}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    #[tokio::test]
    async fn public_budget_limits_api_requests_and_keeps_liveness_available() {
        let app = router(Arc::new(OfflineProvider), one_issuer(), vec![]);
        let oversized = "/api/history?".to_string() + &"a".repeat(2049);
        assert_eq!(
            request(app.clone(), &oversized).await.0,
            StatusCode::URI_TOO_LONG
        );
        for _ in 0..REQUESTS_PER_MINUTE {
            assert_eq!(
                request(app.clone(), "/api/quote").await.0,
                StatusCode::BAD_REQUEST
            );
        }
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/market")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
        assert!(response.headers().contains_key(header::RETRY_AFTER));
        assert_eq!(request(app, "/healthz").await.0, StatusCode::OK);
    }

    #[tokio::test]
    async fn health_is_available_without_network() {
        let (status, body) = call("/healthz").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, json!({"ok": true, "service": "idx-api"}));
    }

    #[tokio::test]
    async fn invalid_queries_do_not_hit_provider() {
        for uri in [
            "/api/quote",
            "/api/quote?symbols=",
            "/api/quote?symbols=BBCA,",
        ] {
            let (status, body) = call(uri).await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
            assert_eq!(body["error"]["code"], "invalid_symbols");
        }
    }

    #[tokio::test]
    async fn provider_errors_do_not_leak_details() {
        let (status, body) = call("/api/quote?symbols=BBCA").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body["error"]["code"], "not_found");
        assert_eq!(body["error"]["message"], "No data found.");
        assert_eq!(call("/api/market").await.0, StatusCode::SERVICE_UNAVAILABLE);
    }
}
