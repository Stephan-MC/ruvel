//! Lazy per-connection keep-alive idle timeout tracker.

use std::future::{Future, poll_fn};
use std::pin::Pin;
use std::task::Poll;
use std::time::Duration;

use tokio::io::AsyncRead;

use crate::http::parser::h1;

use super::date::cached_secs;

pub(super) enum ReadOutcome {
    Read(usize),
    TimedOut,
    Err,
}

/// Low-overhead per-connection idle timeout tracker.
///
/// - Defers `Sleep` initialization until the first `Poll::Pending` read (zero overhead on
///   short-lived or immediately readable connections).
/// - Leaves the single stack-pinned `Sleep` untouched in Tokio's timer wheel across active
///   requests, re-arming at most once per `timeout` window regardless of RPS.
/// - Reuses the server's 1-second cached `Date` clock (single relaxed atomic load, zero
///   syscalls) for whole-second timeouts `>= 2s`, falling back to `Instant` for sub-2s
///   timeouts or standalone unit tests.
pub(super) struct IdleTracker {
    timeout: Duration,
    use_coarse_clock: bool,
    activity_seen: bool,
    last_activity_sec: u64,
    last_activity_instant: Option<tokio::time::Instant>,
}

impl IdleTracker {
    #[inline]
    pub(super) fn new(timeout: Duration) -> Self {
        let cached = cached_secs();
        let use_coarse_clock =
            timeout >= Duration::from_secs(2) && timeout.subsec_nanos() == 0 && cached.is_some();
        Self {
            timeout,
            use_coarse_clock,
            activity_seen: false,
            last_activity_sec: cached.unwrap_or(0),
            last_activity_instant: None,
        }
    }

    #[inline]
    pub(super) fn note_activity(&mut self) {
        if self.timeout.is_zero() {
            return;
        }
        self.activity_seen = true;
        if self.use_coarse_clock {
            if let Some(sec) = cached_secs() {
                self.last_activity_sec = sec;
            }
        } else {
            self.last_activity_instant = Some(tokio::time::Instant::now());
        }
    }

    #[inline]
    fn remaining_after_fire(&self) -> Duration {
        if !self.activity_seen {
            return Duration::ZERO;
        }
        if self.use_coarse_clock {
            let now_sec = cached_secs().unwrap_or(self.last_activity_sec);
            // Subtract 1s floor so coarse 1-second ticks never close a connection early.
            let elapsed_floor = now_sec
                .saturating_sub(self.last_activity_sec)
                .saturating_sub(1);
            self.timeout
                .saturating_sub(Duration::from_secs(elapsed_floor))
        } else {
            let now = tokio::time::Instant::now();
            let elapsed = self
                .last_activity_instant
                .map_or(Duration::ZERO, |t| now.saturating_duration_since(t));
            self.timeout.saturating_sub(elapsed)
        }
    }
}

#[inline]
pub(super) async fn read_with_idle_timeout<S: AsyncRead + Unpin>(
    conn: &mut h1::Conn,
    socket: &mut S,
    idle: &mut IdleTracker,
    mut idle_sleep: Pin<&mut Option<tokio::time::Sleep>>,
) -> ReadOutcome {
    if idle.timeout.is_zero() {
        return match conn.fill_async(socket).await {
            Ok(n) => ReadOutcome::Read(n),
            Err(_) => ReadOutcome::Err,
        };
    }

    poll_fn(|cx| {
        // 1. Hot path: poll the socket first; immediately readable sockets never touch timers.
        match conn.poll_fill(socket, cx) {
            Poll::Ready(Ok(n)) => {
                if n > 0 {
                    idle.note_activity();
                }
                return Poll::Ready(ReadOutcome::Read(n));
            }
            Poll::Ready(Err(_)) => return Poll::Ready(ReadOutcome::Err),
            Poll::Pending => {}
        }

        // 2. Lazily initialize the single stack-pinned Sleep on the first Pending read.
        if idle_sleep.as_ref().is_none() {
            idle_sleep
                .as_mut()
                .set(Some(tokio::time::sleep(idle.timeout)));
            idle.activity_seen = false;
        }

        // 3. Poll the reusable timer; when active traffic keeps arriving, the deadline is
        //    left untouched in Tokio's timer wheel until it naturally fires once per window.
        while let Some(mut sleep) = idle_sleep.as_mut().as_pin_mut() {
            match Future::poll(sleep.as_mut(), cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(()) => {
                    let remaining = idle.remaining_after_fire();
                    if remaining.is_zero() {
                        return Poll::Ready(ReadOutcome::TimedOut);
                    }
                    sleep.reset(tokio::time::Instant::now() + remaining);
                    idle.activity_seen = false;
                }
            }
        }
        Poll::Pending
    })
    .await
}
