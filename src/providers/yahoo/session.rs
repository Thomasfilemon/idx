//! Serializes authentication within a provider instance and persists successful
//! cookie/crumb pairs in the CLI's existing cache.

use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use crate::error::{IdxError, Result};
use crate::http::{cookie_pairs, in_request_group, Fetcher, RawResponse, RequestGroup};

use super::NAME;

const CACHE_KEY: &str = "yahoo:session";
const TTL: Duration = Duration::from_secs(6 * 3600);
const COOKIE_URL: &str = "https://fc.yahoo.com";
const CRUMB_URL: &str = "https://query2.finance.yahoo.com/v1/test/getcrumb";

#[derive(Clone, Serialize, Deserialize)]
pub struct Session {
    pub cookie: String,
    pub crumb: String,
    pub created_at: DateTime<Utc>,
}

impl Session {
    pub fn headers(&self) -> Vec<(String, String)> {
        vec![("Cookie".to_string(), self.cookie.clone())]
    }
}

#[derive(Default)]
pub struct SessionStore(Mutex<State>);

#[derive(Default)]
struct State {
    loaded: bool,
    session: Option<Session>,
    cooldown: Cooldown,
    // Protect a newer session from late 401/403 replies for an old one.
    generation: u64,
}

#[derive(Default)]
pub(super) struct Cooldown {
    until: Option<Instant>,
    rate_limits: u32,
}

impl Cooldown {
    pub fn active(&self) -> bool {
        self.until.is_some_and(|until| Instant::now() < until)
    }

    pub fn rate_limited(&mut self, headers: &[(String, String)]) {
        let now = Instant::now();
        if self.rate_limits == 0 || !self.active() {
            self.rate_limits = (self.rate_limits + 1).min(6);
        }
        let base_ms = (30_000_u64 << (self.rate_limits - 1)).min(600_000);
        let mut entropy = [0; 2];
        let _ = getrandom::fill(&mut entropy);
        let jitter_ms = u64::from(u16::from_ne_bytes(entropy)) % (base_ms / 4 + 1);
        let delay = Duration::from_millis((base_ms + jitter_ms).min(600_000))
            .max(retry_after(headers, Utc::now()).unwrap_or_default());
        // An unrepresentable upstream duration should stop this process from
        // retrying soon, rather than overflow or ignore the header entirely.
        let until = now
            .checked_add(delay)
            .unwrap_or_else(|| now + Duration::from_secs(365 * 86400));
        self.until = Some(self.until.map_or(until, |previous| previous.max(until)));
    }

    fn retry_in(&mut self, delay: Duration) {
        self.until = Some(Instant::now() + delay);
    }
}

fn retry_after(headers: &[(String, String)], now: DateTime<Utc>) -> Option<Duration> {
    let value = headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("retry-after"))?
        .1
        .trim();
    if let Ok(seconds) = value.parse::<u64>() {
        return Some(Duration::from_secs(seconds));
    }
    DateTime::parse_from_rfc2822(value).ok().map(|date| {
        (date.with_timezone(&Utc) - now)
            .to_std()
            .unwrap_or_default()
    })
}

struct Failure {
    stage: &'static str,
    status: Option<u16>,
    headers: Vec<(String, String)>,
}

impl Failure {
    fn response(stage: &'static str, response: RawResponse) -> Self {
        Self {
            stage,
            status: Some(response.status),
            headers: response.headers,
        }
    }

    fn network(stage: &'static str, _: IdxError) -> Self {
        Self {
            stage,
            status: None,
            headers: vec![],
        }
    }

    fn apply(self, cooldown: &mut Cooldown) -> IdxError {
        let kind = match self.status {
            Some(429) => {
                cooldown.rate_limited(&self.headers);
                "rate_limited"
            }
            Some(401 | 403) => {
                cooldown.retry_in(Duration::from_secs(60));
                "auth_rejected"
            }
            Some(500..=599) => {
                cooldown.retry_in(Duration::from_secs(15));
                "upstream_error"
            }
            None => {
                cooldown.retry_in(Duration::from_secs(15));
                "transport_error"
            }
            Some(_) => {
                cooldown.retry_in(Duration::from_secs(30));
                "invalid_response"
            }
        };
        tracing::info!(target: "idx_provider_status", stage = self.stage, status = self.status, kind, "Yahoo authenticated request failed");
        IdxError::provider(NAME, format!("{}: {kind}", self.stage))
    }
}

impl SessionStore {
    pub async fn get(&self, fetcher: &Fetcher) -> Result<Option<(u64, Session)>> {
        if fetcher.is_offline() {
            return Ok(None);
        }
        let mut state = self.0.lock().await;
        if state.cooldown.active() {
            return Err(IdxError::provider(
                NAME,
                "authenticated endpoint in cooldown",
            ));
        }
        if !state.loaded {
            state.session = fetcher.cache().get_json(CACHE_KEY, TTL);
            state.loaded = true;
        }
        if let Some(session) = &state.session {
            if (Utc::now() - session.created_at)
                .to_std()
                .is_ok_and(|age| age <= TTL)
            {
                return Ok(Some((state.generation, session.clone())));
            }
        }
        match handshake(fetcher).await {
            Ok(session) => {
                state.generation += 1;
                state.session = Some(session.clone());
                state.cooldown = Cooldown::default();
                if let Err(error) = fetcher.cache().put_json(CACHE_KEY, &session) {
                    tracing::warn!(%error, "could not persist Yahoo session");
                }
                Ok(Some((state.generation, session)))
            }
            Err(failure) => Err(failure.apply(&mut state.cooldown)),
        }
    }

    pub async fn reject(&self, generation: u64, terminal: bool, fetched: &crate::http::Fetched) {
        let mut state = self.0.lock().await;
        if fetched.status == 429 {
            state.cooldown.rate_limited(&fetched.headers);
        } else if state.generation == generation && state.session.take().is_some() && terminal {
            state.cooldown.retry_in(Duration::from_secs(60));
        }
    }
}

async fn handshake(fetcher: &Fetcher) -> std::result::Result<Session, Failure> {
    let stage = "yahoo_session_cookie";
    let response = in_request_group(RequestGroup::Cookie, fetcher.get_uncached(COOKIE_URL, &[]))
        .await
        .map_err(|error| Failure::network(stage, error))?;
    let cookie = cookie_pairs(&response.header_values("set-cookie"));
    // The cookie endpoint intentionally returns 404 with Set-Cookie.
    if !matches!(response.status, 200..=299 | 404) || cookie.is_empty() {
        return Err(Failure::response(stage, response));
    }
    let stage = "yahoo_session_crumb";
    let headers = [("Cookie".to_string(), cookie.clone())];
    let response = in_request_group(
        RequestGroup::Crumb,
        fetcher.get_uncached(CRUMB_URL, &headers),
    )
    .await
    .map_err(|error| Failure::network(stage, error))?;
    let crumb = response.body.trim();
    if response.status != 200 || crumb.is_empty() || crumb.len() > 64 || crumb.contains('<') {
        return Err(Failure::response(stage, response));
    }
    Ok(Session {
        cookie,
        crumb: crumb.to_string(),
        created_at: Utc::now(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_after_accepts_seconds_and_http_date() {
        let now = "2026-12-18T12:00:00Z".parse().unwrap();
        for header in ["120", "Fri, 18 Dec 2026 12:02:00 GMT"] {
            assert_eq!(
                retry_after(&[("retry-after".into(), header.into())], now),
                Some(Duration::from_secs(120))
            );
        }
    }

    #[tokio::test]
    async fn one_handshake_through_rate_limit_cooldown_then_recovery() {
        use crate::cache::Cache;
        use crate::http::{CacheMode, FixtureBackend};
        use std::sync::Arc;

        let dir = tempfile::tempdir().unwrap();
        let backend = Arc::new(
            FixtureBackend::new()
                .route_with_headers(COOKIE_URL, 404, "", &[("set-cookie", "A3=test")])
                .route_times(CRUMB_URL, 1, 429, "", &[("retry-after", "120")])
                .route(CRUMB_URL, 200, "test-crumb"),
        );
        let fetcher = Fetcher::new(backend.clone(), Cache::new(dir.path()), CacheMode::Normal);
        let store = SessionStore::default();
        let (a, b) = tokio::join!(store.get(&fetcher), store.get(&fetcher));
        assert!(a.is_err() && b.is_err());
        assert_eq!(backend.call_count(), 2);
        let mut state = store.0.lock().await;
        assert!(state.cooldown.until.unwrap() > Instant::now() + Duration::from_secs(110));
        state.cooldown.until = Some(Instant::now());
        drop(state);
        let (a, b) = tokio::join!(store.get(&fetcher), store.get(&fetcher));
        assert_eq!(a.unwrap().unwrap().0, b.unwrap().unwrap().0);
        assert_eq!(backend.call_count(), 4);
    }
}
