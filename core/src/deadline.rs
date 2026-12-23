//! One time budget for a whole operation, shared by every request it makes.
//!
//! The host may pass `timeout_ms` on a request. Each HTTP request then gets the time that
//! remains, and optional retries or page fetches stop once the budget is gone.

use std::cell::Cell;
use std::marker::PhantomData;
use std::thread::{self, ThreadId};
use std::time::{Duration, Instant};

use crate::error::{Error, Result};

thread_local! {
    static DEADLINE: Cell<Option<Instant>> = const { Cell::new(None) };
}

/// Sets an operation deadline for the current thread until the guard is dropped. A `None`
/// timeout clears the deadline. The deadline lives in thread-local storage, so the guard
/// belongs to the thread that created it and is not `Send`: dropping it on another thread
/// would restore that thread's deadline instead.
pub struct Scope {
    previous: Option<Option<Instant>>,
    thread: ThreadId,
    _thread_bound: PhantomData<*const ()>,
}

impl Drop for Scope {
    fn drop(&mut self) {
        if self.thread != thread::current().id() {
            // A guard dropped on another thread cannot restore this thread's deadline; leave
            // that thread's own deadline untouched rather than overwrite it.
            return;
        }
        let previous = self.previous.take().flatten();
        DEADLINE.with(|cell| cell.set(previous));
    }
}

pub fn scope(timeout_ms: Option<u64>) -> Scope {
    let deadline = timeout_ms.map(|ms| {
        let now = Instant::now();
        now.checked_add(Duration::from_millis(ms))
            .unwrap_or_else(|| now + Duration::from_secs(86_400 * 365))
    });
    let previous = DEADLINE.with(|cell| cell.replace(deadline));
    Scope {
        previous: Some(previous),
        thread: thread::current().id(),
        _thread_bound: PhantomData,
    }
}

/// The time left for the current operation, or `None` when it has no deadline.
pub fn remaining() -> Option<Duration> {
    DEADLINE.with(|cell| {
        cell.get()
            .map(|deadline| deadline.saturating_duration_since(Instant::now()))
    })
}

/// Whether the current operation still has time for another step.
pub fn expired() -> bool {
    remaining().is_some_and(|left| left.is_zero())
}

/// Fails with a transport timeout when the operation's budget is used up.
pub fn check() -> Result<()> {
    if expired() {
        return Err(Error::Transport("the operation timed out".into()));
    }
    Ok(())
}

/// The whole-request timeout for one HTTP call: the time left in the operation, capped by
/// `base`, or `base` when the operation has no deadline.
pub fn limit(base: Duration) -> Result<Duration> {
    match remaining() {
        Some(left) if left.is_zero() => Err(Error::Transport("the operation timed out".into())),
        Some(left) => Ok(left.min(base)),
        None => Ok(base),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // The standard compile-time "not Send" check: the blanket impls are ambiguous only when
    // the type is `Send`, so calling `check()` compiles only for a type that is not `Send`.
    trait AmbiguousIfSend<A> {
        fn check() {}
    }
    impl<T: ?Sized> AmbiguousIfSend<()> for T {}
    impl<T: ?Sized + Send> AmbiguousIfSend<u8> for T {}

    #[test]
    fn a_scope_stays_on_its_thread() {
        <Scope as AmbiguousIfSend<_>>::check();
    }

    #[test]
    fn dropping_a_scope_restores_the_previous_deadline() {
        let outer = scope(Some(10_000));
        {
            let _inner = scope(Some(1));
            assert!(remaining().is_some_and(|left| left <= Duration::from_secs(1)));
        }
        assert!(remaining().is_some_and(|left| left > Duration::from_secs(5)));
        drop(outer);
        assert_eq!(remaining(), None);
    }
}
