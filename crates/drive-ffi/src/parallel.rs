//! Work on several pieces at once while keeping their order. Each request waits for the server's
//! answer, so one at a time leaves the connection idle most of the time.

use std::{collections::VecDeque, panic::resume_unwind, thread};

/// Pieces of one file on their way at once. Each is held in memory.
pub(crate) const CHUNKS: usize = 4;
/// Small requests at once.
pub(crate) const REQUESTS: usize = 8;

/// Runs `work` on up to `width` items from `next` at once, and gives the results to `take` in the
/// order of the items. Stops at the first error, after what is already running.
pub(crate) fn in_order<T: Send, R: Send, E: Send>(
    width: usize,
    mut next: impl FnMut() -> Result<Option<T>, E>,
    work: impl Fn(T) -> Result<R, E> + Sync,
    mut take: impl FnMut(R) -> Result<(), E>,
) -> Result<(), E> {
    let work = &work;
    thread::scope(|scope| {
        let mut running = VecDeque::with_capacity(width);
        let mut more = true;
        loop {
            while more && running.len() < width {
                match next()? {
                    Some(item) => running.push_back(scope.spawn(move || work(item))),
                    None => more = false,
                }
            }
            let Some(first) = running.pop_front() else {
                return Ok(());
            };
            take(first.join().unwrap_or_else(|panic| resume_unwind(panic))?)?;
        }
    })
}

#[cfg(test)]
mod tests {
    use std::{
        sync::atomic::{AtomicUsize, Ordering},
        time::Duration,
    };

    use super::*;

    #[test]
    fn keeps_the_order_and_the_limit() {
        let (running, most) = (AtomicUsize::new(0), AtomicUsize::new(0));
        let mut items = 0..40u64;
        let mut seen = Vec::new();
        in_order(
            4,
            || Ok::<_, ()>(items.next()),
            |item| {
                most.fetch_max(running.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
                thread::sleep(Duration::from_millis(7 - item % 7));
                running.fetch_sub(1, Ordering::SeqCst);
                Ok(item)
            },
            |item| {
                seen.push(item);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(seen, (0..40).collect::<Vec<_>>());
        assert!((2..=4).contains(&most.load(Ordering::SeqCst)));
    }

    #[test]
    fn stops_at_the_first_error() {
        let started = AtomicUsize::new(0);
        let mut items = 0..1000;
        let mut seen = Vec::new();
        let result = in_order(
            4,
            || Ok(items.next()),
            |item| {
                started.fetch_add(1, Ordering::SeqCst);
                if item == 5 { Err("five") } else { Ok(item) }
            },
            |item| {
                seen.push(item);
                Ok(())
            },
        );
        assert_eq!(result, Err("five"));
        assert_eq!(seen, [0, 1, 2, 3, 4]);
        assert!(started.load(Ordering::SeqCst) < 10);
    }
}
