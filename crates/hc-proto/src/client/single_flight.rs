//! Shared single-flight connection attempt with `watch` fan-out.
//!
//! Used by both [`super::shared_rpc`] and [`super::AttachConn`]:
//! - Concurrent callers share one spawned connect attempt on both success and
//!   failure (an error fans out to every waiting caller instead of triggering
//!   N serial reconnects).
//! - Cancelling one waiter while others remain leaves the in-flight attempt
//!   running for the remaining callers.
//! - Cancelling the last waiter (or dropping the registry) immediately resets
//!   the slot to `Empty` and aborts the spawned connect task; any raced result
//!   completing right at cancellation is discarded cleanly via `on_discard`.
//! - A [`CorePin`] drift check runs before opening, atomically under the slot
//!   lock before publishing `Live`, and before returning to any caller.

use super::lock;
use std::future::Future;
use std::sync::{Arc, Mutex};
use tokio::sync::watch;
use tokio::task::AbortHandle;

struct Slot<T, E> {
    next_id: u64,
    stage: Stage<T, E>,
}

enum Stage<T, E> {
    Empty,
    Connecting {
        id: u64,
        outcome: watch::Receiver<Option<Result<T, E>>>,
        abort: AbortHandle,
        waiters: usize,
    },
    Live(T),
}

pub(crate) struct SingleFlight<T, E, C> {
    connect: Arc<C>,
    slot: Arc<Mutex<Slot<T, E>>>,
}

impl<T, E, C> SingleFlight<T, E, C> {
    pub(crate) fn new(connect: C) -> Self {
        Self {
            connect: Arc::new(connect),
            slot: Arc::new(Mutex::new(Slot {
                next_id: 0,
                stage: Stage::Empty,
            })),
        }
    }

    pub(crate) fn connect(&self) -> &C {
        &self.connect
    }

    pub(crate) fn with_live<R>(&self, f: impl FnOnce(&T) -> R) -> Option<R> {
        match &lock(&self.slot).stage {
            Stage::Live(val) => Some(f(val)),
            _ => None,
        }
    }
}

impl<T, E, C> SingleFlight<T, E, C>
where
    T: Clone + Send + Sync + 'static,
    E: Send + Sync + 'static,
    C: Send + Sync + 'static,
{
    pub(crate) async fn get_or_connect<Open, OpenFut>(
        &self,
        is_live: fn(&T) -> bool,
        check_drift: fn(&C) -> Result<(), E>,
        open: Open,
        clone_err: fn(&E) -> E,
        aborted_err: fn() -> E,
        on_discard: fn(T),
    ) -> Result<T, E>
    where
        Open: FnOnce(Arc<C>) -> OpenFut + Send + 'static,
        OpenFut: Future<Output = Result<T, E>> + Send + 'static,
    {
        let (id, mut rx) = {
            let mut slot = lock(&self.slot);
            if let Err(err) = check_drift(&self.connect) {
                if matches!(slot.stage, Stage::Live(_)) {
                    slot.stage = Stage::Empty;
                }
                return Err(err);
            }
            match &mut slot.stage {
                Stage::Live(val) if is_live(val) => return Ok(val.clone()),
                Stage::Connecting {
                    id,
                    outcome,
                    waiters,
                    ..
                } => {
                    *waiters += 1;
                    (*id, outcome.clone())
                }
                Stage::Live(_) | Stage::Empty => {
                    slot.next_id = slot.next_id.wrapping_add(1);
                    let id = slot.next_id;
                    let (tx, rx) = watch::channel::<Option<Result<T, E>>>(None);
                    let connect = Arc::clone(&self.connect);
                    let slot_weak = Arc::downgrade(&self.slot);
                    let handle = tokio::spawn(async move {
                        let result = open(Arc::clone(&connect)).await;
                        let Some(slot_arc) = slot_weak.upgrade() else {
                            if let Ok(val) = result {
                                on_discard(val);
                            }
                            return;
                        };
                        let discard = {
                            let mut slot = lock(&slot_arc);
                            let still_current = matches!(slot.stage, Stage::Connecting { id: cur, .. } if cur == id);
                            if !still_current {
                                result.ok()
                            } else if let Err(drift_err) = check_drift(&connect) {
                                slot.stage = Stage::Empty;
                                let _ = tx.send(Some(Err(drift_err)));
                                result.ok()
                            } else {
                                match result {
                                    Ok(val) => {
                                        slot.stage = Stage::Live(val.clone());
                                        let _ = tx.send(Some(Ok(val)));
                                        None
                                    }
                                    Err(err) => {
                                        slot.stage = Stage::Empty;
                                        let _ = tx.send(Some(Err(err)));
                                        None
                                    }
                                }
                            }
                        };
                        if let Some(val) = discard {
                            on_discard(val);
                        }
                    });
                    let abort = handle.abort_handle();
                    slot.stage = Stage::Connecting {
                        id,
                        outcome: rx.clone(),
                        abort,
                        waiters: 1,
                    };
                    (id, rx)
                }
            }
        };

        let guard = WaiterGuard {
            slot: Arc::clone(&self.slot),
            id,
        };
        let waited = rx.wait_for(Option::is_some).await;
        drop(guard);

        match waited {
            Ok(entry) => match entry.as_ref().expect("wait_for guarantees Some") {
                Ok(val) => {
                    if let Err(err) = check_drift(&self.connect) {
                        let mut slot = lock(&self.slot);
                        if matches!(slot.stage, Stage::Live(_)) {
                            slot.stage = Stage::Empty;
                        }
                        return Err(err);
                    }
                    Ok(val.clone())
                }
                Err(err) => Err(clone_err(err)),
            },
            Err(_) => {
                let mut slot = lock(&self.slot);
                if matches!(slot.stage, Stage::Connecting { id: cur, .. } if cur == id) {
                    slot.stage = Stage::Empty;
                }
                Err(aborted_err())
            }
        }
    }
}

struct WaiterGuard<T, E> {
    slot: Arc<Mutex<Slot<T, E>>>,
    id: u64,
}

impl<T, E> Drop for WaiterGuard<T, E> {
    fn drop(&mut self) {
        let abort = {
            let mut slot = lock(&self.slot);
            match &mut slot.stage {
                Stage::Connecting { id, waiters, .. } if *id == self.id => {
                    *waiters = waiters.saturating_sub(1);
                    if *waiters == 0 {
                        match std::mem::replace(&mut slot.stage, Stage::Empty) {
                            Stage::Connecting { abort, .. } => Some(abort),
                            _ => unreachable!(),
                        }
                    } else {
                        None
                    }
                }
                _ => None,
            }
        };
        if let Some(abort) = abort {
            abort.abort();
        }
    }
}

impl<T, E, C> Drop for SingleFlight<T, E, C> {
    fn drop(&mut self) {
        let abort = {
            let mut slot = lock(&self.slot);
            match std::mem::replace(&mut slot.stage, Stage::Empty) {
                Stage::Connecting { abort, .. } => Some(abort),
                _ => None,
            }
        };
        if let Some(abort) = abort {
            abort.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::Duration;
    use tokio::sync::Notify;

    const DEADLINE: Duration = Duration::from_secs(5);

    #[tokio::test]
    async fn concurrent_failed_opens_share_one_attempt_and_subsequent_open_retries() {
        let attempts = Arc::new(AtomicUsize::new(0));
        let gate = Arc::new(Notify::new());
        let fail = Arc::new(AtomicBool::new(true));
        let flight = Arc::new(SingleFlight::<usize, String, ()>::new(()));

        let mut tasks = Vec::new();
        for _ in 0..4 {
            let flight = Arc::clone(&flight);
            let attempts = Arc::clone(&attempts);
            let gate = Arc::clone(&gate);
            let fail = Arc::clone(&fail);
            tasks.push(tokio::spawn(async move {
                flight
                    .get_or_connect(
                        |_| true,
                        |_| Ok(()),
                        move |_| async move {
                            let n = attempts.fetch_add(1, Ordering::SeqCst) + 1;
                            gate.notified().await;
                            if fail.load(Ordering::SeqCst) {
                                Err(format!("connect failed #{n}"))
                            } else {
                                Ok(n)
                            }
                        },
                        Clone::clone,
                        || "aborted".into(),
                        |_| {},
                    )
                    .await
            }));
        }

        tokio::time::timeout(DEADLINE, async {
            while attempts.load(Ordering::SeqCst) == 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("attempt never started");
        // Give all 4 tasks a chance to join the in-flight attempt before releasing.
        for _ in 0..8 {
            tokio::task::yield_now().await;
        }
        gate.notify_waiters();

        for task in tasks {
            let err = tokio::time::timeout(DEADLINE, task)
                .await
                .unwrap()
                .unwrap()
                .unwrap_err();
            assert_eq!(err, "connect failed #1");
        }
        assert_eq!(
            attempts.load(Ordering::SeqCst),
            1,
            "four concurrent callers must share one failing attempt"
        );

        // Next caller retries cleanly and succeeds.
        fail.store(false, Ordering::SeqCst);
        let attempts2 = Arc::clone(&attempts);
        let val = flight
            .get_or_connect(
                |_| true,
                |_| Ok(()),
                move |_| async move { Ok(attempts2.fetch_add(1, Ordering::SeqCst) + 1) },
                Clone::clone,
                || "aborted".into(),
                |_| {},
            )
            .await
            .unwrap();
        assert_eq!(val, 2);
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn cancelling_one_waiter_keeps_attempt_running_for_other_waiters() {
        let attempts = Arc::new(AtomicUsize::new(0));
        let started = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let flight = Arc::new(SingleFlight::<usize, String, ()>::new(()));

        let spawn_waiter = || {
            let flight = Arc::clone(&flight);
            let attempts = Arc::clone(&attempts);
            let started = Arc::clone(&started);
            let release = Arc::clone(&release);
            tokio::spawn(async move {
                flight
                    .get_or_connect(
                        |_| true,
                        |_| Ok(()),
                        move |_| async move {
                            let n = attempts.fetch_add(1, Ordering::SeqCst) + 1;
                            started.notify_waiters();
                            release.notified().await;
                            Ok(n)
                        },
                        Clone::clone,
                        || "aborted".into(),
                        |_| {},
                    )
                    .await
            })
        };

        let first = spawn_waiter();
        tokio::time::timeout(DEADLINE, started.notified())
            .await
            .unwrap();
        let second = spawn_waiter();
        for _ in 0..8 {
            tokio::task::yield_now().await;
        }
        // Cancel the initiating waiter; the second waiter must keep the attempt alive.
        first.abort();
        let _ = first.await;
        release.notify_waiters();
        let val = tokio::time::timeout(DEADLINE, second)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(val, 1);
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn cancelling_last_waiter_aborts_attempt_and_clears_slot() {
        let dropped = Arc::new(AtomicBool::new(false));
        let started = Arc::new(Notify::new());
        let flight = Arc::new(SingleFlight::<usize, String, ()>::new(()));

        struct DropFlag(Arc<AtomicBool>);
        impl Drop for DropFlag {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }

        let f = Arc::clone(&flight);
        let d = Arc::clone(&dropped);
        let s = Arc::clone(&started);
        let waiter = tokio::spawn(async move {
            f.get_or_connect(
                |_| true,
                |_| Ok(()),
                move |_| async move {
                    let _flag = DropFlag(d);
                    s.notify_waiters();
                    std::future::pending::<Result<usize, String>>().await
                },
                Clone::clone,
                || "aborted".into(),
                |_| {},
            )
            .await
        });

        tokio::time::timeout(DEADLINE, started.notified())
            .await
            .unwrap();
        waiter.abort();
        let _ = waiter.await;

        tokio::time::timeout(DEADLINE, async {
            while !dropped.load(Ordering::SeqCst) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("cancelling the last waiter must abort the spawned connect task");

        // Slot must be cleared so a subsequent caller starts a fresh attempt.
        let val = flight
            .get_or_connect(
                |_| true,
                |_| Ok(()),
                |_| async { Ok(42) },
                Clone::clone,
                || "aborted".into(),
                |_| {},
            )
            .await
            .unwrap();
        assert_eq!(val, 42);
    }

    #[tokio::test]
    async fn drift_during_open_discards_result_and_fails_all_waiters() {
        let drifted = Arc::new(AtomicBool::new(false));
        let discarded = Arc::new(AtomicUsize::new(0));
        let started = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());

        struct Cfg {
            drifted: Arc<AtomicBool>,
        }
        let flight = Arc::new(SingleFlight::<Arc<AtomicUsize>, String, Cfg>::new(Cfg {
            drifted: Arc::clone(&drifted),
        }));

        let mut waiters = Vec::new();
        for _ in 0..2 {
            let flight = Arc::clone(&flight);
            let started = Arc::clone(&started);
            let release = Arc::clone(&release);
            let discarded = Arc::clone(&discarded);
            waiters.push(tokio::spawn(async move {
                flight
                    .get_or_connect(
                        |_| true,
                        |cfg| {
                            if cfg.drifted.load(Ordering::SeqCst) {
                                Err("core drifted".into())
                            } else {
                                Ok(())
                            }
                        },
                        move |_| async move {
                            started.notify_waiters();
                            release.notified().await;
                            Ok(discarded)
                        },
                        Clone::clone,
                        || "aborted".into(),
                        |counter| {
                            counter.fetch_add(1, Ordering::SeqCst);
                        },
                    )
                    .await
            }));
        }

        tokio::time::timeout(DEADLINE, started.notified())
            .await
            .unwrap();
        for _ in 0..8 {
            tokio::task::yield_now().await;
        }
        drifted.store(true, Ordering::SeqCst);
        release.notify_waiters();

        for waiter in waiters {
            let err = tokio::time::timeout(DEADLINE, waiter)
                .await
                .unwrap()
                .unwrap()
                .unwrap_err();
            assert_eq!(err, "core drifted");
        }
        assert_eq!(
            discarded.load(Ordering::SeqCst),
            1,
            "drifted connection must be discarded exactly once"
        );
    }
}
