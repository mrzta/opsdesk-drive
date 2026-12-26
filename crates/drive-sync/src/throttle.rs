//! Token bucket limiters for uploads and downloads.

use std::{
    sync::{Mutex, PoisonError},
    thread,
    time::{Duration, Instant},
};

/// A token bucket that fills at `rate` bytes per second and can burst up to `capacity` bytes.
///
/// Reserving more than is available makes the tokens negative: the returned delay makes that
/// caller wait its share, and a later caller sees the same debt, so parallel workers cannot
/// multiply the allowed rate.
#[derive(Debug)]
pub struct TokenBucket {
    rate: u64,
    capacity: f64,
    tokens: f64,
    last: Instant,
}

impl TokenBucket {
    /// A bucket whose burst is one second of traffic. A rate of zero means unlimited.
    pub fn new(rate: u64) -> Self {
        Self::with_burst(rate, rate)
    }

    pub fn with_burst(rate: u64, burst: u64) -> Self {
        Self {
            rate,
            capacity: burst as f64,
            tokens: burst as f64,
            last: Instant::now(),
        }
    }

    pub fn rate(&self) -> u64 {
        self.rate
    }

    /// Changing the limit starts a fresh burst at the new rate.
    pub fn set_rate(&mut self, rate: u64) {
        if self.rate == rate {
            return;
        }
        self.rate = rate;
        self.capacity = rate as f64;
        self.tokens = self.capacity;
        self.last = Instant::now();
    }

    /// Reserve `bytes` at `now`, returning how long to wait before sending them.
    pub fn take(&mut self, bytes: u64, now: Instant) -> Duration {
        if self.rate == 0 {
            self.last = now;
            return Duration::ZERO;
        }
        if now > self.last {
            let elapsed = now.duration_since(self.last).as_secs_f64();
            self.tokens = (self.tokens + elapsed * self.rate as f64).min(self.capacity);
            self.last = now;
        }
        self.tokens -= bytes as f64;
        if self.tokens >= 0.0 {
            Duration::ZERO
        } else {
            Duration::from_secs_f64(-self.tokens / self.rate as f64)
        }
    }
}

/// A [`TokenBucket`] shared safely between transfer workers.
#[derive(Debug)]
pub struct Throttle {
    bucket: Mutex<TokenBucket>,
}

impl Throttle {
    pub fn new(bytes_per_second: u64) -> Self {
        Self {
            bucket: Mutex::new(TokenBucket::new(bytes_per_second)),
        }
    }

    pub fn set_rate(&self, bytes_per_second: u64) {
        self.bucket
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .set_rate(bytes_per_second);
    }

    pub fn rate(&self) -> u64 {
        self.bucket
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .rate()
    }

    /// Wait until `bytes` may be transferred at the configured rate.
    pub fn acquire(&self, bytes: u64) {
        let now = Instant::now();
        let wait = self
            .bucket
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take(bytes, now);
        if !wait.is_zero() {
            thread::sleep(wait);
            // Update the bucket after the waited reservation is eligible to transfer. Without
            // this, later callers keep charging elapsed time against the same stale debt.
            self.bucket
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take(0, Instant::now());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_burst_is_allowed_then_waits_accumulate() {
        let start = Instant::now();
        let mut bucket = TokenBucket::new(1000);
        assert_eq!(bucket.take(1000, start), Duration::ZERO);
        let one = bucket.take(1, start);
        assert!((one.as_secs_f64() - 0.001).abs() < 1e-6, "{one:?}");
        let wait = bucket.take(500, start);
        assert!((wait.as_secs_f64() - 0.501).abs() < 1e-6, "{wait:?}");
        // After a second the debt is paid off and another burst is available.
        let later = start + Duration::from_secs(2);
        assert_eq!(bucket.take(1000, later), Duration::ZERO);
    }

    #[test]
    fn zero_rate_is_unlimited_and_set_rate_restarts_the_bucket() {
        let start = Instant::now();
        let mut bucket = TokenBucket::new(0);
        assert_eq!(bucket.take(u64::MAX / 2, start), Duration::ZERO);

        bucket.set_rate(100);
        assert_eq!(bucket.rate(), 100);
        // `set_rate` starts the bucket at its current time, so use the same clock.
        let now = Instant::now();
        assert_eq!(bucket.take(100, now), Duration::ZERO);
        let wait = bucket.take(100, now);
        assert!((wait.as_secs_f64() - 1.0).abs() < 1e-6, "{wait:?}");

        bucket.set_rate(0);
        assert_eq!(bucket.take(u64::MAX / 2, start), Duration::ZERO);
    }

    #[test]
    fn a_shared_throttle_serialises_parallel_reservations() {
        let throttle = Throttle::new(100);
        // Reserve the whole burst, then fifty bytes twice; the mutex makes them add up.
        {
            let mut bucket = throttle.bucket.lock().unwrap();
            let now = Instant::now();
            assert_eq!(bucket.take(100, now), Duration::ZERO);
            let first = bucket.take(50, now);
            let second = bucket.take(50, now);
            assert!((first.as_secs_f64() - 0.5).abs() < 1e-6);
            assert!((second.as_secs_f64() - 1.0).abs() < 1e-6);
        }
        throttle.set_rate(200);
        assert_eq!(throttle.rate(), 200);
    }

    #[test]
    fn acquire_waits_when_tokens_are_gone() {
        let throttle = Throttle::new(10_000);
        throttle.acquire(10_000);
        let began = Instant::now();
        throttle.acquire(2_000);
        assert!(began.elapsed() >= Duration::from_millis(180));
    }

    #[test]
    fn acquire_refreshes_the_bucket_after_waiting() {
        let throttle = Throttle::new(1_000);
        throttle.acquire(1_000);
        throttle.acquire(1_000);

        let mut bucket = throttle.bucket.lock().unwrap();
        let now = Instant::now();
        let wait = bucket.take(0, now);
        assert_eq!(wait, Duration::ZERO);
    }
}
