//! What keeps strangers from guessing secrets or wearing the server out.
//!
//! Failed sign-ins are counted by client address and never by account, so that nobody can lock the
//! owner out by failing on purpose. Guessing from many addresses at once only leaves each address
//! fewer mistakes.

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

use tokio::sync::Semaphore;

use crate::error::AppError;

/// Failures that cost nothing, for typing mistakes.
const FREE_FAILURES: u32 = 10;
/// The same while there are many failures from everywhere, as when guessing with a botnet.
const FREE_FAILURES_UNDER_ATTACK: u32 = 1;
const ATTACK: u32 = 100;
const MAX_DELAY: Duration = Duration::from_secs(60);
const FORGET_AFTER: Duration = Duration::from_secs(15 * 60);
const MAX_ADDRESSES: usize = 10_000;

struct Failures {
    count: u32,
    last: Instant,
}

impl Failures {
    fn wait(&self, free: u32, now: Instant) -> Option<Duration> {
        let over = self.count.checked_sub(free)?;
        let delay = Duration::from_secs(1 << over.min(6)).min(MAX_DELAY);
        delay.checked_sub(now - self.last).filter(|wait| !wait.is_zero())
    }
}

#[derive(Clone, Default)]
pub struct SignInLimiter {
    /// The server is reached only through a reverse proxy, which reports the client's address.
    trust_proxy: bool,
    failures: Arc<Mutex<HashMap<Option<IpAddr>, Failures>>>,
    /// Failures of everyone together, and since when they are counted.
    recent: Arc<Mutex<Option<(Instant, u32)>>>,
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
                // Make room without letting anyone who keeps guessing start again.
                let mut least: Vec<_> = failures.iter().map(|(c, f)| (f.count, f.last, *c)).collect();
                least.select_nth_unstable(MAX_ADDRESSES / 10);
                for (_, _, client) in &least[..=MAX_ADDRESSES / 10] {
                    failures.remove(client);
                }
            }
        }
        let entry = failures.entry(client).or_insert(Failures { count: 0, last: now });
        if now - entry.last >= FORGET_AFTER {
            entry.count = 0;
        }
        let mut recent = self.recent.lock().unwrap();
        let (since, all) = recent.get_or_insert((now, 0));
        if now - *since >= FORGET_AFTER {
            (*since, *all) = (now, 0);
        }
        let free = if *all >= ATTACK { FREE_FAILURES_UNDER_ATTACK } else { FREE_FAILURES };
        if let Some(wait) = entry.wait(free, now) {
            return Err(wait);
        }
        *all += 1;
        entry.count = entry.count.saturating_add(1);
        entry.last = now;
        Ok(())
    }

    fn did_not_fail(&self, client: Option<IpAddr>) {
        if let Some(entry) = self.failures.lock().unwrap().get_mut(&client) {
            entry.count = entry.count.saturating_sub(1);
        }
        if let Some((_, all)) = self.recent.lock().unwrap().as_mut() {
            *all = all.saturating_sub(1);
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

/// What was left at a time.
type Allowance = (f64, Instant);

/// How many requests one address may make without signing in: `burst` at once, then `per_second`.
#[derive(Clone)]
pub(crate) struct RequestLimiter {
    clients: SignInLimiter,
    burst: f64,
    per_second: f64,
    left: Arc<Mutex<HashMap<Option<IpAddr>, Allowance>>>,
}

impl RequestLimiter {
    pub(crate) fn new(clients: SignInLimiter, burst: u32, per_second: u32) -> Self {
        Self {
            clients,
            burst: burst.into(),
            per_second: per_second.into(),
            left: Arc::default(),
        }
    }

    /// Whether the address that this comes from may ask once more.
    pub(crate) fn allows(&self, req: &Request) -> bool {
        let client = self.clients.client(req);
        // Without an address there is no network either, as in tests.
        let known = client.is_some() || self.clients.trust_proxy;
        !known || self.take(client, Instant::now())
    }

    fn take(&self, client: Option<IpAddr>, now: Instant) -> bool {
        let refilled = |(left, at): Allowance| {
            (left + (now - at).as_secs_f64() * self.per_second).min(self.burst)
        };
        let mut all = self.left.lock().unwrap();
        if all.len() >= MAX_ADDRESSES && !all.contains_key(&client) {
            all.retain(|_, state| refilled(*state) < self.burst);
            // Nobody who has used theirs up gets a new allowance just because there are too many.
            if all.len() >= MAX_ADDRESSES {
                return false;
            }
        }
        let left = all.get(&client).map_or(self.burst, |state| refilled(*state));
        let allowed = left >= 1.0;
        all.insert(client, (if allowed { left - 1.0 } else { left }, now));
        allowed
    }
}

/// Middleware for everything that can be asked without signing in.
pub(crate) async fn limit_requests(
    State(limiter): State<RequestLimiter>,
    req: Request,
    next: Next,
) -> Result<Response, AppError> {
    if !limiter.allows(&req) {
        return Err(AppError::TooManyRequests(1));
    }
    Ok(next.run(req).await)
}

/// Middleware that refuses work beyond a number of requests at once, rather than letting them queue
/// up until nothing gets done.
pub(crate) async fn limit_at_once(
    State(places): State<Arc<Semaphore>>,
    req: Request,
    next: Next,
) -> Result<Response, AppError> {
    let _place = places.try_acquire().map_err(|_| AppError::Busy)?;
    Ok(next.run(req).await)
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
    fn many_addresses_do_not_wipe_out_a_guesser() {
        let limiter = SignInLimiter::default();
        let (guesser, now) = (Some([10, 0, 0, 1].into()), Instant::now());
        for _ in 0..FREE_FAILURES {
            limiter.begin(guesser, now).unwrap();
        }
        for n in 0..3 * MAX_ADDRESSES as u32 {
            let other = IpAddr::from((0x0b00_0000 + n).to_be_bytes());
            limiter.begin(Some(other), now + Duration::from_millis(1)).unwrap();
        }
        assert!(limiter.begin(guesser, now + Duration::from_millis(2)).is_err());
        assert!(limiter.failures.lock().unwrap().len() <= MAX_ADDRESSES);
    }

    #[test]
    fn guessing_from_many_addresses_leaves_each_fewer_mistakes() {
        let (limiter, now) = (SignInLimiter::default(), Instant::now());
        for n in 0..ATTACK {
            limiter.begin(Some(n.to_be_bytes().into()), now).unwrap();
        }
        let owner = Some([10, 0, 0, 2].into());
        limiter.begin(owner, now).unwrap();
        assert!(limiter.begin(owner, now).is_err());
        limiter.begin(owner, now + Duration::from_secs(1)).unwrap();
        limiter.begin(Some([10, 0, 0, 3].into()), now + FORGET_AFTER).unwrap();
        limiter.begin(Some([10, 0, 0, 3].into()), now + FORGET_AFTER).unwrap();
    }

    #[test]
    fn requests_are_limited_for_each_address() {
        let limiter = RequestLimiter::new(SignInLimiter::default(), 3, 2);
        let (a, b, now) = (Some([10, 0, 0, 1].into()), Some([10, 0, 0, 2].into()), Instant::now());
        assert_eq!([(); 4].map(|()| limiter.take(a, now)), [true, true, true, false]);
        assert!(limiter.take(b, now));
        let later = now + Duration::from_millis(500);
        assert_eq!([(); 2].map(|()| limiter.take(a, later)), [true, false]);
        for n in 0..2 * MAX_ADDRESSES as u32 {
            limiter.take(Some((0x0b00_0000 + n).to_be_bytes().into()), later);
        }
        assert!(!limiter.take(a, later));
        assert!(limiter.left.lock().unwrap().len() <= MAX_ADDRESSES);
        assert!(limiter.take(Some([12, 0, 0, 1].into()), later + Duration::from_secs(9)));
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
