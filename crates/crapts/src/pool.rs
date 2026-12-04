//! A bounded pool that runs one job per item and replays the results in
//! item order, as a serial loop that stops at its first failure would.

use std::num::NonZeroUsize;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::thread::Builder;

/// Each job in flight holds one source buffer, one parser arena and one
/// analysis thread, so at most this many of each are alive. Their stacks
/// reserve at most 1 GiB of address space each, and 2 GiB together once a
/// thread has failed to start.
const MAX_WORKERS: usize = 8;

/// How many items per worker may start past the oldest unfinished one, so
/// a stalled early item cannot make the pool read and hold the whole tree
/// ahead of a failure that would have stopped a serial loop. A source of
/// several megabytes takes as long as hundreds of small ones, and a smaller
/// window leaves the other workers idle behind it.
const AHEAD_PER_WORKER: usize = 32;

#[cfg(test)]
thread_local! {
    static WORKERS: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

/// Runs `body` with [`workers`] returning `count` on this thread.
#[cfg(test)]
pub(crate) fn with_workers<R>(
    count: usize,
    body: impl FnOnce() -> R,
) -> R {
    WORKERS.set(Some(count));
    let result = catch_unwind(AssertUnwindSafe(body));
    WORKERS.set(None);
    result.unwrap_or_else(|panic| resume_unwind(panic))
}

/// The host's parallelism, at most `MAX_WORKERS`.
pub(crate) fn workers() -> usize {
    #[cfg(test)]
    if let Some(count) = WORKERS.get() {
        return count;
    }
    std::thread::available_parallelism()
        .map_or(1, NonZeroUsize::get)
        .min(MAX_WORKERS)
}

type Outcome<T, E> = std::thread::Result<Result<T, E>>;

/// The results in item order, ending at the first failure. Reaching a job
/// that panicked resumes its panic on the caller, after every earlier result
/// has been handed out.
pub(crate) struct Replay<T, E>(std::vec::IntoIter<Outcome<T, E>>);

impl<T, E> Iterator for Replay<T, E> {
    type Item = Result<T, E>;

    fn next(&mut self) -> Option<Self::Item> {
        self.0
            .next()
            .map(|outcome| outcome.unwrap_or_else(|panic| resume_unwind(panic)))
    }
}

struct Queue<I, T, E> {
    items: std::vec::IntoIter<I>,
    claimed: usize,
    /// Every item below this index has finished.
    finished: usize,
    slots: Vec<Option<Outcome<T, E>>>,
    stopped: bool,
}

struct Shared<I, T, E> {
    queue: Mutex<Queue<I, T, E>>,
    progress: Condvar,
    ahead: usize,
}

impl<I, T, E> Shared<I, T, E> {
    /// The next item, claimed in item order, or `None` once the items run
    /// out or a job has failed.
    fn claim(&self) -> Option<(usize, I)> {
        let mut queue = self.queue.lock().unwrap();
        loop {
            if queue.stopped {
                return None;
            }
            if queue.claimed < queue.finished + self.ahead {
                let item = queue.items.next()?;
                queue.claimed += 1;
                return Some((queue.claimed - 1, item));
            }
            queue = self.wait(queue);
        }
    }

    fn wait<'q>(
        &self,
        queue: MutexGuard<'q, Queue<I, T, E>>,
    ) -> MutexGuard<'q, Queue<I, T, E>> {
        // A queue that never moves fails a test instead of hanging the run.
        #[cfg(test)]
        {
            let (queue, waited) = self
                .progress
                .wait_timeout(queue, std::time::Duration::from_secs(10))
                .unwrap();
            assert!(!waited.timed_out(), "the pool stopped moving");
            queue
        }
        #[cfg(not(test))]
        self.progress.wait(queue).unwrap()
    }

    fn finish(
        &self,
        index: usize,
        outcome: Outcome<T, E>,
    ) {
        let mut queue = self.queue.lock().unwrap();
        queue.stopped |= !matches!(outcome, Ok(Ok(_)));
        queue.slots[index] = Some(outcome);
        let done = queue.slots[queue.finished..]
            .iter()
            .take_while(|slot| slot.is_some())
            .count();
        queue.finished += done;
        self.progress.notify_all();
    }
}

/// Runs `job` on each of `items`, on the calling thread and up to
/// `workers - 1` more, and replays the results in item order.
///
/// Items are claimed in order, and no item is claimed once a job has
/// returned an error or panicked. Cancellation is best effort: items that
/// other workers claimed before that still run, and their results are
/// dropped. Every item before the first failure has run, so the replay is
/// what a serial loop stopping at its first failure would see.
pub(crate) fn ordered<I, T, E>(
    workers: usize,
    items: Vec<I>,
    job: impl Fn(I) -> Result<T, E> + Sync,
) -> Replay<T, E>
where
    I: Send,
    T: Send,
    E: Send,
{
    ordered_with(workers, items, job, || {
        Builder::new().name("crapts-worker".to_owned())
    })
}

fn ordered_with<I, T, E>(
    workers: usize,
    items: Vec<I>,
    job: impl Fn(I) -> Result<T, E> + Sync,
    builder: impl Fn() -> Builder,
) -> Replay<T, E>
where
    I: Send,
    T: Send,
    E: Send,
{
    let len = items.len();
    if len == 0 {
        return Replay(Vec::new().into_iter());
    }
    let workers = workers.clamp(1, len);
    let shared = Shared {
        queue: Mutex::new(Queue {
            items: items.into_iter(),
            claimed: 0,
            finished: 0,
            slots: (0..len).map(|_| None).collect(),
            stopped: false,
        }),
        progress: Condvar::new(),
        ahead: AHEAD_PER_WORKER * workers,
    };
    let work = || {
        while let Some((index, item)) = shared.claim() {
            shared.finish(index, catch_unwind(AssertUnwindSafe(|| job(item))));
        }
    };
    std::thread::scope(|scope| {
        // A worker that cannot start leaves its share to those that did and
        // to the calling thread, which always takes part.
        for _ in 1..workers {
            if builder().spawn_scoped(scope, work).is_err() {
                break;
            }
        }
        work();
    });
    let slots = shared.queue.into_inner().unwrap().slots;
    let mut outcomes = Vec::with_capacity(len);
    for outcome in slots.into_iter().map_while(|slot| slot) {
        let failed = !matches!(outcome, Ok(Ok(_)));
        outcomes.push(outcome);
        if failed {
            break;
        }
    }
    Replay(outcomes.into_iter())
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    const PATIENCE: Duration = Duration::from_secs(5);

    fn spawned() -> Builder {
        Builder::new()
    }

    fn unstartable() -> Builder {
        Builder::new().stack_size(usize::MAX >> 2)
    }

    fn collect<T, E>(replay: Replay<T, E>) -> Vec<Result<T, E>> {
        replay.collect()
    }

    /// Counts the jobs in flight and records the most seen at once.
    #[derive(Default)]
    struct Flight {
        state: Mutex<(usize, usize)>,
        changed: Condvar,
    }

    impl Flight {
        fn enter(&self) {
            let mut state = self.state.lock().unwrap();
            state.0 += 1;
            state.1 = state.1.max(state.0);
            self.changed.notify_all();
        }

        fn leave(&self) {
            self.state.lock().unwrap().0 -= 1;
        }

        /// Waits for `count` jobs to have been in flight at once, giving up
        /// after `PATIENCE` so a pool running fewer fails the test rather
        /// than hanging it.
        fn wait_for(
            &self,
            count: usize,
        ) {
            let deadline = Instant::now() + PATIENCE;
            let mut state = self.state.lock().unwrap();
            while state.1 < count {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return;
                }
                state = self.changed.wait_timeout(state, left).unwrap().0;
            }
        }

        fn most(&self) -> usize {
            self.state.lock().unwrap().1
        }
    }

    fn peak(
        workers: usize,
        items: usize,
        expected: usize,
        builder: impl Fn() -> Builder,
    ) -> usize {
        let flight = Flight::default();
        let results = collect(ordered_with(
            workers,
            (0..items).collect(),
            |item: usize| {
                flight.enter();
                flight.wait_for(expected);
                flight.leave();
                Ok::<_, ()>(item)
            },
            builder,
        ));
        assert_eq!(results, (0..items).map(Ok).collect::<Vec<_>>());
        flight.most()
    }

    #[test]
    fn no_more_jobs_than_workers_run_at_once_and_all_workers_are_used() {
        for workers in [1, 2, 4, 8] {
            assert_eq!(peak(workers, 3 * workers, workers, spawned), workers);
        }
        assert_eq!(peak(8, 2, 2, spawned), 2);
    }

    #[test]
    fn one_worker_and_failed_spawns_run_every_item_on_the_calling_thread() {
        let caller = std::thread::current().id();
        for (workers, builder) in [(1, spawned as fn() -> Builder), (4, unstartable)] {
            let threads = collect(ordered_with(
                workers,
                (0..6).collect(),
                |_: u8| Ok::<_, ()>(std::thread::current().id()),
                builder,
            ));
            assert!(threads.iter().all(|thread| *thread == Ok(caller)));
        }
    }

    #[test]
    fn spawning_stops_at_the_first_worker_that_cannot_start() {
        let calls = Mutex::new(0);
        let second_fails = || {
            let mut calls = calls.lock().unwrap();
            *calls += 1;
            if *calls == 2 {
                unstartable()
            } else {
                spawned()
            }
        };
        assert_eq!(peak(4, 12, 2, second_fails), 2);
        assert_eq!(*calls.lock().unwrap(), 2);
    }

    #[test]
    fn no_items_give_no_results_and_zero_workers_still_run_the_items() {
        assert_eq!(collect(ordered(4, Vec::<u8>::new(), Ok::<_, ()>)), []);
        assert_eq!(collect(ordered(0, vec![1, 2], Ok::<_, ()>)), [Ok(1), Ok(2)]);
    }

    #[test]
    fn results_come_back_in_item_order_when_jobs_finish_in_reverse() {
        // Item i waits for item i + 1 to finish, so they finish 3, 2, 1, 0.
        let (senders, receivers): (Vec<_>, Vec<_>) = (0..4).map(|_| mpsc::channel()).unzip();
        let receivers: Vec<_> = receivers.into_iter().map(Mutex::new).collect();
        let order = Mutex::new(Vec::new());
        let results = collect(ordered(4, (0..4).collect(), |item: usize| {
            if item < 3 {
                receivers[item]
                    .lock()
                    .unwrap()
                    .recv_timeout(PATIENCE)
                    .unwrap();
            }
            order.lock().unwrap().push(item);
            if item > 0 {
                senders[item - 1].send(()).unwrap();
            }
            Ok::<_, ()>(item)
        }));
        assert_eq!(order.into_inner().unwrap(), [3, 2, 1, 0]);
        assert_eq!(results, [Ok(0), Ok(1), Ok(2), Ok(3)]);
    }

    #[test]
    fn the_first_error_in_item_order_wins_even_when_a_later_one_fails_sooner() {
        let (failed, later_failure) = mpsc::channel();
        let later_failure = Mutex::new(later_failure);
        let results = collect(ordered(4, (0..8).collect(), |item: u64| match item {
            2 => {
                later_failure
                    .lock()
                    .unwrap()
                    .recv_timeout(PATIENCE)
                    .unwrap();
                Err(item)
            },
            5 => {
                failed.send(()).unwrap();
                Err(item)
            },
            _ => Ok(item),
        }));
        assert_eq!(results, [Ok(0), Ok(1), Err(2)]);
    }

    #[test]
    fn an_earlier_error_wins_over_a_later_panic() {
        let (panicking, later_panic) = mpsc::channel();
        let later_panic = Mutex::new(later_panic);
        let results = collect(ordered(4, (0..8).collect(), |item: u64| match item {
            2 => {
                later_panic.lock().unwrap().recv_timeout(PATIENCE).unwrap();
                Err(item)
            },
            5 => {
                panicking.send(()).unwrap();
                panic!("a later job");
            },
            _ => Ok(item),
        }));
        assert_eq!(results, [Ok(0), Ok(1), Err(2)]);
    }

    #[test]
    fn a_panic_resumes_only_after_the_earlier_results_are_replayed() {
        let mut replay = ordered(4, (0..8).collect(), |item: u8| {
            assert!(item != 5, "from a job");
            Ok::<_, ()>(item)
        });
        let before: Vec<_> = replay.by_ref().take(5).collect();
        assert_eq!(before, [Ok(0), Ok(1), Ok(2), Ok(3), Ok(4)]);
        let panic = catch_unwind(AssertUnwindSafe(|| replay.next())).unwrap_err();
        let message = panic.downcast_ref::<&str>().copied();
        let message = message.or_else(|| panic.downcast_ref::<String>().map(String::as_str));
        assert_eq!(message, Some("from a job"));
    }

    #[test]
    fn no_item_is_claimed_after_a_failure_is_known() {
        let started = Mutex::new(Vec::new());
        let results = collect(ordered(1, (0..6).collect(), |item: u8| {
            started.lock().unwrap().push(item);
            if item == 3 { Err(item) } else { Ok(item) }
        }));
        assert_eq!(results, [Ok(0), Ok(1), Ok(2), Err(3)]);
        assert_eq!(started.into_inner().unwrap(), [0, 1, 2, 3]);
    }

    #[test]
    fn a_stalled_item_holds_back_claims_past_the_lookahead() {
        // Item 0 waits for the last item the lookahead admits to start,
        // then checks that the next one has not.
        let last = 2 * AHEAD_PER_WORKER - 1;
        let (reached, reached_last) = mpsc::channel();
        let reached_last = Mutex::new(reached_last);
        let started = Mutex::new(Vec::new());
        let results = collect(ordered(2, (0..last + 20).collect(), |item: usize| {
            started.lock().unwrap().push(item);
            if item == 0 {
                reached_last.lock().unwrap().recv_timeout(PATIENCE).unwrap();
                std::thread::sleep(Duration::from_millis(50));
                let most = started.lock().unwrap().iter().copied().max();
                assert_eq!(most, Some(last));
            } else if item == last {
                reached.send(()).unwrap();
            }
            Ok::<_, ()>(item)
        }));
        assert_eq!(results, (0..last + 20).map(Ok).collect::<Vec<_>>());
    }

    #[test]
    fn a_failure_behind_a_stalled_item_stops_claims_within_the_lookahead() {
        let (failing, third_failed) = mpsc::channel();
        let third_failed = Mutex::new(third_failed);
        let started = Mutex::new(Vec::new());
        let results = collect(ordered(4, (0..400).collect(), |item: usize| {
            started.lock().unwrap().push(item);
            match item {
                0 => {
                    third_failed.lock().unwrap().recv_timeout(PATIENCE).unwrap();
                    Ok(item)
                },
                3 => {
                    failing.send(()).unwrap();
                    Err(item)
                },
                _ => Ok(item),
            }
        }));
        assert_eq!(results, [Ok(0), Ok(1), Ok(2), Err(3)]);
        // Items 0 to 2 can finish before item 3 records its error, so claims
        // may reach the lookahead past item 3 but no further.
        let most = started.into_inner().unwrap().into_iter().max();
        assert!(most < Some(3 + AHEAD_PER_WORKER * 4), "{most:?}");
    }

    #[test]
    fn the_host_parallelism_is_capped() {
        let host = std::thread::available_parallelism().map_or(1, NonZeroUsize::get);
        assert_eq!(workers(), host.min(MAX_WORKERS));
        assert_eq!(with_workers(3, workers), 3);
        assert_eq!(workers(), host.min(MAX_WORKERS));
    }

    proptest! {
        #[test]
        fn results_match_a_serial_loop_that_stops_at_its_first_error(
            items in prop::collection::vec((any::<u8>(), 0u8..4), 0..40),
            workers in 1usize..9,
        ) {
            let job = |(value, delay): (u8, u8)| {
                std::thread::sleep(Duration::from_micros(u64::from(delay) * 50));
                if value % 7 == 0 { Err(value) } else { Ok(value) }
            };
            let mut serial = Vec::new();
            for item in items.clone() {
                let result = job(item);
                let failed = result.is_err();
                serial.push(result);
                if failed {
                    break;
                }
            }
            prop_assert_eq!(collect(ordered(workers, items, job)), serial);
        }
    }
}
