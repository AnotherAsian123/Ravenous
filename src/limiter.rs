//! Polite upstream access: bounded concurrency, spacing and back-off.
//!
//! Each kind of work has its own limiter, so a new link never waits behind a
//! running batch and a sleeping yt-dlp never holds up photos. Only lookups are
//! spaced out: FxTwitter throttles eager clients, X's media hosts are built for
//! many small requests.

use std::{future::Future, time::Duration};

use anyhow::anyhow;
use reqwest::{Response, StatusCode, header::RETRY_AFTER};
use tokio::{
    sync::{Mutex, Semaphore, SemaphorePermit},
    time::{Instant, sleep, sleep_until},
};

/// The longest a server's Retry-After is honoured for.
const LONGEST_WAIT: Duration = Duration::from_secs(300);

/// Why one attempt failed.
#[derive(Debug)]
pub enum Attempt<E = anyhow::Error> {
    /// 429, 5xx or a lost connection: worth asking again, after the given wait
    /// if the server named one.
    Retry(E, Option<Duration>),
    Fail(E),
}

impl<E> Attempt<E> {
    pub fn into_error(self) -> E {
        match self {
            Attempt::Retry(e, _) | Attempt::Fail(e) => e,
        }
    }
}

impl From<reqwest::Error> for Attempt {
    fn from(e: reqwest::Error) -> Self {
        Attempt::Retry(e.into(), None)
    }
}

impl From<std::io::Error> for Attempt {
    fn from(e: std::io::Error) -> Self {
        Attempt::Fail(e.into())
    }
}

impl From<anyhow::Error> for Attempt {
    fn from(e: anyhow::Error) -> Self {
        Attempt::Fail(e)
    }
}

pub fn is_busy(status: StatusCode) -> bool {
    status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error()
}

/// The wait a server asked for, when it gave one in seconds.
pub fn retry_after(resp: &Response) -> Option<Duration> {
    let seconds: f64 = resp.headers().get(RETRY_AFTER)?.to_str().ok()?.trim().parse().ok()?;
    Duration::try_from_secs_f64(seconds).ok().map(|d| d.min(LONGEST_WAIT))
}

/// Turns an error status into a failed attempt.
pub fn check(resp: Response) -> Result<Response, Attempt> {
    let status = resp.status();
    if status.is_success() {
        return Ok(resp);
    }
    let error =
        anyhow!("HTTP {} from {}", status.as_u16(), resp.url().host_str().unwrap_or("the server"));
    Err(if is_busy(status) {
        Attempt::Retry(error, retry_after(&resp))
    } else {
        Attempt::Fail(error)
    })
}

pub struct Limiter {
    slots: Semaphore,
    spacing: Duration,
    retry_base: Duration,
    next: Mutex<Instant>,
}

impl Limiter {
    pub fn new(slots: usize, spacing: Duration, retry_base: Duration) -> Self {
        Self { slots: Semaphore::new(slots), spacing, retry_base, next: Mutex::new(Instant::now()) }
    }

    /// A bare slot, for tools that pace themselves (yt-dlp, gallery-dl).
    pub async fn slot(&self) -> SemaphorePermit<'_> {
        self.slots.acquire().await.expect("limiters are never closed")
    }

    async fn pace(&self) {
        if self.spacing.is_zero() {
            return;
        }
        let mut next = self.next.lock().await;
        sleep_until(*next).await;
        *next = Instant::now() + self.spacing.mul_f64(1.0 + fastrand::f64() * 0.5);
    }

    /// Runs `call` in a slot, up to `attempts` times. Waits 1, 4, then 16 times
    /// the base delay in between, or as long as the server asked for.
    pub async fn run<T, E, F, Fut>(&self, attempts: u32, mut call: F) -> Result<T, E>
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = Result<T, Attempt<E>>>,
    {
        let _slot = self.slot().await;
        let mut tried = 0;
        loop {
            self.pace().await;
            tried += 1;
            match call().await {
                Ok(value) => return Ok(value),
                Err(Attempt::Retry(_, after)) if tried < attempts => {
                    let wait = after.unwrap_or(self.retry_base * 4u32.pow(tried - 1));
                    sleep(wait.mul_f64(1.0 + fastrand::f64() * 0.25)).await;
                }
                Err(e) => return Err(e.into_error()),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn limiter(spacing_ms: u64) -> Limiter {
        Limiter::new(2, Duration::from_millis(spacing_ms), Duration::from_millis(1))
    }

    #[tokio::test]
    async fn retries_busy_answers_and_gives_up_in_the_end() {
        let calls = Cell::new(0);
        let result = limiter(0)
            .run(4, || {
                calls.set(calls.get() + 1);
                let n = calls.get();
                async move { if n < 3 { Err(Attempt::Retry("busy", None)) } else { Ok(n) } }
            })
            .await;
        assert_eq!(result, Ok(3));

        calls.set(0);
        let result: Result<(), _> = limiter(0)
            .run(4, || {
                calls.set(calls.get() + 1);
                async { Err(Attempt::Retry("busy", None)) }
            })
            .await;
        assert_eq!((result, calls.get()), (Err("busy"), 4));
    }

    #[tokio::test]
    async fn final_errors_are_not_retried() {
        let calls = Cell::new(0);
        let result: Result<(), _> = limiter(0)
            .run(4, || {
                calls.set(calls.get() + 1);
                async { Err(Attempt::Fail("gone")) }
            })
            .await;
        assert_eq!((result, calls.get()), (Err("gone"), 1));
    }

    #[tokio::test]
    async fn calls_are_spaced_out() {
        let limiter = limiter(40);
        let started = Instant::now();
        for _ in 0..3 {
            limiter.run(1, || async { Ok::<_, Attempt>(()) }).await.unwrap();
        }
        assert!(started.elapsed() >= Duration::from_millis(80));
    }
}
