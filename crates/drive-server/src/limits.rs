//! What keeps strangers from guessing secrets or wearing the server out.
//!
//! Failed sign-ins are counted by client address and never by account, so that nobody can lock the
//! owner out by failing on purpose. Guessing from many addresses at once only leaves each address
//! fewer mistakes. All copies of the server count together, in the database, so that asking another one
//! does not help. The limits on work are for each copy, as each has its own machine to protect.

use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::{
    extract::{ConnectInfo, Request, State},
    http::{request::Parts, Extensions, HeaderMap, StatusCode},
    middleware::Next,
    response::Response,
};

use tokio::sync::Semaphore;

use crate::{error::AppError, routes::AppState, tables::Tables};

/// Failures that cost nothing, for typing mistakes.
const FREE_FAILURES: u32 = 10;
/// The same while there are many failures from everywhere, as when guessing with a botnet.
const FREE_FAILURES_UNDER_ATTACK: u32 = 1;
const ATTACK: u32 = 100;
const MAX_DELAY: Duration = Duration::from_secs(60);
const FORGET_AFTER: Duration = Duration::from_secs(15 * 60);
const MAX_ADDRESSES: usize = 10_000;
/// The database has the addresses only as hashes that nobody can turn back without the server's token.
const ADDRESS_CONTEXT: &str = "opsdesk-drive 2026-12-31 addresses of failed sign-ins v1";
/// The row that counts the failures of everyone together.
const EVERYONE: &[u8] = b"";

/// How long somebody still has to wait who failed `failures` times, the last time `ago`.
fn wait(failures: u32, free: u32, ago: Duration) -> Option<Duration> {
    let over = failures.checked_sub(free)?;
    let delay = Duration::from_secs(1 << over.min(6)).min(MAX_DELAY);
    delay.checked_sub(ago).filter(|wait| !wait.is_zero())
}

/// Forgets what is long ago.
pub(crate) async fn forget_old_failures(pool: &Tables) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM failed_sign_ins WHERE at < NOW() - make_interval(secs => $1)")
        .bind(FORGET_AFTER.as_secs_f64())
        .execute(pool)
        .await
        .map(drop)
}

/// How many addresses have to wait right now before they may try again.
pub(crate) async fn waiting(pool: &Tables) -> Result<i64, sqlx::Error> {
    let recent: Vec<(i32, f64)> = sqlx::query_as(
        r#"
        SELECT failures, GREATEST(EXTRACT(EPOCH FROM NOW() - at), 0)::FLOAT8 FROM failed_sign_ins
        WHERE client <> $1 AND failures >= $2 AND at > NOW() - make_interval(secs => $3)
        LIMIT 10000
        "#,
    )
    .bind(EVERYONE)
    .bind(FREE_FAILURES as i32)
    .bind(MAX_DELAY.as_secs_f64())
    .fetch_all(pool)
    .await?;
    let must_wait = |(failures, ago): &&(i32, f64)| {
        wait(failures.unsigned_abs(), FREE_FAILURES, Duration::from_secs_f64(*ago)).is_some()
    };
    Ok(recent.iter().filter(must_wait).count() as i64)
}

/// Where the failures are counted.
struct Counted {
    pool: Tables,
    key: [u8; 32],
}

#[derive(Clone, Default)]
pub struct SignInLimiter {
    /// How many reverse proxies every request comes through. Each of them reports the address it saw.
    proxies: usize,
    counted: Option<Arc<Counted>>,
}

impl SignInLimiter {
    pub fn new(proxies: usize) -> Self {
        Self { proxies, counted: None }
    }

    /// Counts in the database of this drive, if nobody has said where yet. That is the admin's, for all.
    pub(crate) fn counted_by(mut self, main: &AppState) -> Self {
        self.counted.get_or_insert_with(|| {
            let key = blake3::derive_key(ADDRESS_CONTEXT, main.api_token.as_bytes());
            Arc::new(Counted { pool: main.pool.clone(), key })
        });
        self
    }

    fn client(&self, req: &Request) -> Option<IpAddr> {
        self.client_of(req.headers(), req.extensions())
    }

    /// Where something comes from, as it may be kept: nobody can work the address out again. With IPv6 it is the
    /// /48, as one customer can have all the networks in that.
    pub(crate) fn name_of(&self, parts: &Parts) -> Option<[u8; 32]> {
        let client = match self.client_of(&parts.headers, &parts.extensions)? {
            IpAddr::V6(v6) => IpAddr::V6((u128::from(v6) & !(u128::MAX >> 48)).into()),
            v4 => v4,
        };
        Some(self.counted.as_ref()?.name(Some(client)))
    }

    fn client_of(&self, headers: &HeaderMap, extensions: &Extensions) -> Option<IpAddr> {
        let address = if let Some(before) = self.proxies.checked_sub(1) {
            // Each proxy appends the address it saw. Anything before those came from the client.
            let lines = headers.get_all("x-forwarded-for").iter();
            let addresses = lines.rev().flat_map(|line| line.to_str().unwrap_or_default().rsplit(','));
            addresses.into_iter().nth(before)?.trim().parse().ok()?
        } else {
            extensions.get::<ConnectInfo<SocketAddr>>()?.ip()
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
    async fn begin(&self, client: Option<IpAddr>) -> Result<(), AppError> {
        let Some(counted) = &self.counted else { return Ok(()) };
        let mut tx = counted.pool.begin().await?;
        let name = counted.name(client);
        // Always in this order, so that two at once never wait for each other.
        for client in [&name[..], EVERYONE] {
            sqlx::query("INSERT INTO failed_sign_ins (client) VALUES ($1) ON CONFLICT DO NOTHING")
                .bind(client)
                .execute(&mut *tx)
                .await?;
        }
        let forget = FORGET_AFTER.as_secs_f64();
        let (failures, ago): (i32, f64) = sqlx::query_as(
            r#"
            SELECT failures, GREATEST(EXTRACT(EPOCH FROM clock_timestamp() - at), 0)::FLOAT8
            FROM failed_sign_ins WHERE client = $1 FOR UPDATE
            "#,
        )
        .bind(&name[..])
        .fetch_one(&mut *tx)
        .await?;
        let failures = if ago < forget { failures.unsigned_abs() } else { 0 };
        let attack: bool = sqlx::query_scalar(
            r#"
            SELECT failures >= $2 AND at > NOW() - make_interval(secs => $3)
            FROM failed_sign_ins WHERE client = $1
            "#,
        )
        .bind(EVERYONE)
        .bind(ATTACK as i32)
        .bind(forget)
        .fetch_one(&mut *tx)
        .await?;
        let free = if attack { FREE_FAILURES_UNDER_ATTACK } else { FREE_FAILURES };
        if let Some(wait) = wait(failures, free, Duration::from_secs_f64(ago)) {
            return Err(AppError::TooManyRequests(wait.as_secs() + 1));
        }
        sqlx::query("UPDATE failed_sign_ins SET failures = $2, at = clock_timestamp() WHERE client = $1")
            .bind(&name[..])
            .bind(i32::try_from(failures).unwrap_or(i32::MAX).saturating_add(1))
            .execute(&mut *tx)
            .await?;
        // Those of everyone are counted from the first one, and all forgotten at once.
        sqlx::query(
            r#"
            UPDATE failed_sign_ins SET
                failures = CASE WHEN at > NOW() - make_interval(secs => $2) THEN failures + 1 ELSE 1 END,
                at = CASE WHEN at > NOW() - make_interval(secs => $2) THEN at ELSE NOW() END
            WHERE client = $1
            "#,
        )
        .bind(EVERYONE)
        .bind(forget)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn did_not_fail(&self, client: Option<IpAddr>) {
        let Some(counted) = &self.counted else { return };
        let name = counted.name(client);
        // One after the other, so that this never holds one while it waits for the other.
        for client in [&name[..], EVERYONE] {
            let done = sqlx::query("UPDATE failed_sign_ins SET failures = GREATEST(failures - 1, 0) WHERE client = $1")
                .bind(client)
                .execute(&counted.pool)
                .await;
            if let Err(err) = done {
                tracing::warn!(error = %err, "a sign-in that worked still counts as one that did not");
            }
        }
    }
}

impl Counted {
    fn name(&self, client: Option<IpAddr>) -> [u8; 32] {
        let address = client.map(|address| address.to_string()).unwrap_or_default();
        blake3::keyed_hash(&self.key, address.as_bytes()).into()
    }
}

/// Middleware for the routes that check a secret without a session.
pub(crate) async fn limit_sign_in(
    State(limiter): State<SignInLimiter>,
    req: Request,
    next: Next,
) -> Result<Response, AppError> {
    let client = limiter.client(&req);
    limiter.begin(client).await?;
    let response = next.run(req).await;
    if !matches!(response.status(), StatusCode::UNAUTHORIZED | StatusCode::NOT_FOUND) {
        limiter.did_not_fail(client).await;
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
        let known = client.is_some() || self.clients.proxies > 0;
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

    use sqlx::PgPool;

    use super::*;

    /// Two copies of the server that count together. The tests with them need PostgreSQL.
    fn copies(pool: &Tables) -> [SignInLimiter; 2] {
        let state = AppState {
            pool: pool.clone(),
            blobs: crate::BlobStore::new(std::env::temp_dir(), 1),
            api_token: "token".to_string(),
        };
        [(); 2].map(|()| SignInLimiter::default().counted_by(&state))
    }

    async fn wait_of(limiter: &SignInLimiter, client: Option<IpAddr>) -> Option<u64> {
        match limiter.begin(client).await {
            Ok(()) => None,
            Err(AppError::TooManyRequests(seconds)) => Some(seconds),
            Err(err) => panic!("{err}"),
        }
    }

    async fn later(pool: &Tables, seconds: u64) {
        sqlx::query("UPDATE failed_sign_ins SET at = at - make_interval(secs => $1)")
            .bind(seconds as f64)
            .execute(pool)
            .await
            .unwrap();
    }

    #[test]
    fn each_failure_makes_the_wait_longer() {
        let waits = [9, 10, 11, 12, 13, 14, 15, 16, 17, 1000]
            .map(|failures| wait(failures, FREE_FAILURES, Duration::ZERO).map_or(0, |wait| wait.as_secs()));
        assert_eq!(waits, [0, 1, 2, 4, 8, 16, 32, 60, 60, 60]);
        assert_eq!(wait(12, 10, Duration::from_secs(3)), Some(Duration::from_secs(1)));
        assert_eq!(wait(12, 10, Duration::from_secs(4)), None);
    }

    #[sqlx::test]
    #[ignore = "needs PostgreSQL (set DATABASE_URL)"]
    async fn copies_count_failures_together_and_forget_them(pool: PgPool) {
        let pool = Tables::from(pool);
        let copies = copies(&pool);
        let (guesser, owner) = (Some([10, 0, 0, 1].into()), Some([10, 0, 0, 2].into()));
        for n in 0..FREE_FAILURES as usize {
            assert_eq!(wait_of(&copies[n % 2], guesser).await, None);
        }
        for copy in &copies {
            assert_eq!(wait_of(copy, guesser).await, Some(1));
            assert_eq!(wait_of(copy, owner).await, None);
        }
        assert_eq!(waiting(&pool).await.unwrap(), 1);
        later(&pool, 2).await;
        assert_eq!(waiting(&pool).await.unwrap(), 0);
        assert_eq!(wait_of(&copies[0], guesser).await, None);
        assert_eq!(wait_of(&copies[1], guesser).await, Some(2));

        // The addresses themselves are nowhere.
        let names: Vec<Vec<u8>> =
            sqlx::query_scalar("SELECT client FROM failed_sign_ins ORDER BY client").fetch_all(&pool).await.unwrap();
        assert_eq!(names.iter().map(Vec::len).collect::<Vec<_>>(), [0, 32, 32]);

        later(&pool, FORGET_AFTER.as_secs()).await;
        for _ in 0..FREE_FAILURES {
            assert_eq!(wait_of(&copies[1], guesser).await, None);
        }
        later(&pool, FORGET_AFTER.as_secs()).await;
        forget_old_failures(&pool).await.unwrap();
        let left: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM failed_sign_ins").fetch_one(&pool).await.unwrap();
        assert_eq!(left, 0);
    }

    #[sqlx::test]
    #[ignore = "needs PostgreSQL (set DATABASE_URL)"]
    async fn many_guesses_at_once_do_not_slip_by(pool: PgPool) {
        let pool = Tables::from(pool);
        let copies = copies(&pool);
        let guesser = Some([10, 0, 0, 1].into());
        let guesses = (0..60).map(|n| wait_of(&copies[n % 2], guesser));
        let let_in = futures_util::future::join_all(guesses).await.iter().filter(|wait| wait.is_none()).count();
        assert_eq!(let_in, FREE_FAILURES as usize);
    }

    #[sqlx::test]
    #[ignore = "needs PostgreSQL (set DATABASE_URL)"]
    async fn guessing_from_many_addresses_leaves_each_fewer_mistakes(pool: PgPool) {
        let pool = Tables::from(pool);
        let copies = copies(&pool);
        for n in 0..ATTACK {
            assert_eq!(wait_of(&copies[n as usize % 2], Some(n.to_be_bytes().into())).await, None);
        }
        let owner = Some([10, 0, 0, 2].into());
        assert_eq!(wait_of(&copies[0], owner).await, None);
        assert_eq!(wait_of(&copies[1], owner).await, Some(1));
        later(&pool, 1).await;
        assert_eq!(wait_of(&copies[1], owner).await, None);
        later(&pool, FORGET_AFTER.as_secs()).await;
        for copy in &copies {
            assert_eq!(wait_of(copy, Some([10, 0, 0, 3].into())).await, None);
        }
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

    #[sqlx::test]
    #[ignore = "needs PostgreSQL (set DATABASE_URL)"]
    async fn successes_are_not_counted(pool: PgPool) {
        let pool = Tables::from(pool);
        let copies = copies(&pool);
        for n in 0..120 {
            assert_eq!(wait_of(&copies[n % 2], None).await, None);
            copies[(n + 1) % 2].did_not_fail(None).await;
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
        let proxied = SignInLimiter::new(1);
        let made_up = proxied.client(&request("1.2.3.4, 203.0.113.9"));
        assert_eq!(made_up, Some([203, 0, 113, 9].into()));
        assert_eq!(
            proxied.client(&request("2001:db8:1:2:3::4")),
            proxied.client(&request("2001:db8:1:2:ffff::9"))
        );
        let direct = SignInLimiter::new(0);
        assert_eq!(direct.client(&request("1.2.3.4")), Some([172, 18, 0, 2].into()));

        // Behind two, the inner one adds the address of the outer one.
        let behind_two = SignInLimiter::new(2);
        let made_up = behind_two.client(&request("1.2.3.4, 203.0.113.9, 10.0.0.7"));
        assert_eq!(made_up, Some([203, 0, 113, 9].into()));
        assert_eq!(behind_two.client(&request("203.0.113.9")), None);
        let mut lines = request("1.2.3.4, 203.0.113.9");
        lines.headers_mut().append("x-forwarded-for", "10.0.0.7".parse().unwrap());
        assert_eq!(behind_two.client(&lines), Some([203, 0, 113, 9].into()));
        assert_eq!(proxied.client(&lines), Some([10, 0, 0, 7].into()));
    }
}
