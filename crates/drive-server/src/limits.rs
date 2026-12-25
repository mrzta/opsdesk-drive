//! Slows down guessing passwords and recovery keys. It counts by client address and never by
//! account, so that nobody can lock the owner out by failing on purpose.

use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::{
    extract::{ConnectInfo, Request, State},
    http::StatusCode,
    middleware::Next,
    response::Response,
};

use crate::error::AppError;

/// Failures that cost nothing, for typing mistakes.
const FREE_FAILURES: u32 = 10;
const MAX_DELAY: Duration = Duration::from_secs(60);
const FORGET_AFTER: Duration = Duration::from_secs(15 * 60);
const MAX_ADDRESSES: usize = 10_000;

struct Failures {
    count: u32,
    last: Instant,
}

impl Failures {
    fn wait(&self, now: Instant) -> Option<Duration> {
        let over = self.count.checked_sub(FREE_FAILURES)?;
        let delay = Duration::from_secs(1 << over.min(6)).min(MAX_DELAY);
        delay.checked_sub(now - self.last).filter(|wait| !wait.is_zero())
    }
}

#[derive(Clone, Default)]
pub struct SignInLimiter {
    /// The server is reached only through a reverse proxy, which reports the client's address.
    trust_proxy: bool,
    failures: Arc<Mutex<HashMap<Option<IpAddr>, Failures>>>,
}

impl SignInLimiter {
    pub fn new(trust_proxy: bool) -> Self {
        Self {
            trust_proxy,
            ..Self::default()
        }
    }

    fn client(&self, req: &Request) -> Option<IpAddr> {
        let address = if self.trust_proxy {
            // The proxy appends the address it saw. Anything before that came from the client.
            let forwarded = req.headers().get_all("x-forwarded-for").iter().next_back()?;
            forwarded.to_str().ok()?.rsplit(',').next()?.trim().parse().ok()?
        } else {
            req.extensions().get::<ConnectInfo<SocketAddr>>()?.ip()
        };
        // One IPv6 customer has at least a /64 to pick addresses from.
        Some(match address {
            IpAddr::V6(v6) if v6.to_ipv4_mapped().is_none() => {
                IpAddr::V6((u128::from(v6) & !u128::from(u64::MAX)).into())
            }
            other => other.to_canonical(),
        })
    }

    /// Count an attempt as failed until it turns out otherwise, so that many at once cannot slip by.
    fn begin(&self, client: Option<IpAddr>, now: Instant) -> Result<(), Duration> {
        let mut failures = self.failures.lock().unwrap();
        if failures.len() >= MAX_ADDRESSES {
            failures.retain(|_, f| now - f.last < FORGET_AFTER);
            if failures.len() >= MAX_ADDRESSES {
                failures.clear();
            }
        }
        let entry = failures.entry(client).or_insert(Failures { count: 0, last: now });
        if now - entry.last >= FORGET_AFTER {
            entry.count = 0;
        }
        if let Some(wait) = entry.wait(now) {
            return Err(wait);
        }
        entry.count = entry.count.saturating_add(1);
        entry.last = now;
        Ok(())
    }

    fn did_not_fail(&self, client: Option<IpAddr>) {
        if let Some(entry) = self.failures.lock().unwrap().get_mut(&client) {
            entry.count = entry.count.saturating_sub(1);
        }
    }
}

/// Middleware for the routes that check a secret without a session.
pub(crate) async fn limit_sign_in(
    State(limiter): State<SignInLimiter>,
    req: Request,
    next: Next,
) -> Result<Response, AppError> {
    let client = limiter.client(&req);
    limiter
        .begin(client, Instant::now())
        .map_err(|wait| AppError::TooManyRequests(wait.as_secs() + 1))?;
    let response = next.run(req).await;
    if !matches!(response.status(), StatusCode::UNAUTHORIZED | StatusCode::NOT_FOUND) {
        limiter.did_not_fail(client);
    }
    Ok(response)
}

#[cfg(test)]
mod tests {
    use axum::body::Body;

    use super::*;

    #[test]
    fn repeated_failures_wait_longer_and_are_forgotten() {
        let limiter = SignInLimiter::default();
        let (guesser, owner) = (Some([10, 0, 0, 1].into()), Some([10, 0, 0, 2].into()));
        let mut now = Instant::now();
        for _ in 0..FREE_FAILURES {
            limiter.begin(guesser, now).unwrap();
        }
        let mut waits = Vec::new();
        for _ in 0..8 {
            let wait = limiter.begin(guesser, now).unwrap_err();
            waits.push(wait.as_secs());
            now += wait;
            limiter.begin(guesser, now).unwrap();
        }
        assert_eq!(waits, [1, 2, 4, 8, 16, 32, 60, 60]);
        limiter.begin(owner, now).unwrap();
        limiter.begin(guesser, now + FORGET_AFTER).unwrap();
        limiter.begin(guesser, now + FORGET_AFTER).unwrap();
    }

    #[test]
    fn successes_are_not_counted() {
        let limiter = SignInLimiter::default();
        for _ in 0..100 {
            limiter.begin(None, Instant::now()).unwrap();
            limiter.did_not_fail(None);
        }
    }

    #[test]
    fn only_the_address_added_by_a_trusted_proxy_counts() {
        let request = |forwarded: &str| {
            let mut req = Request::builder()
                .header("x-forwarded-for", forwarded)
                .body(Body::empty())
                .unwrap();
            req.extensions_mut().insert(ConnectInfo(SocketAddr::from(([172, 18, 0, 2], 5000))));
            req
        };
        let proxied = SignInLimiter::new(true);
        let made_up = proxied.client(&request("1.2.3.4, 203.0.113.9"));
        assert_eq!(made_up, Some([203, 0, 113, 9].into()));
        assert_eq!(
            proxied.client(&request("2001:db8:1:2:3::4")),
            proxied.client(&request("2001:db8:1:2:ffff::9"))
        );
        let direct = SignInLimiter::new(false);
        assert_eq!(direct.client(&request("1.2.3.4")), Some([172, 18, 0, 2].into()));
    }
}
