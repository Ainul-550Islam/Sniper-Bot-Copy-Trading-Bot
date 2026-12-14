//! Process lifecycle coordination (BUILD PLAN §4-xv / §12).
//!
//! One [`Shutdown`] coordinator per process:
//!   * `signal(reason)` — idempotent, records the first reason, wakes every
//!     waiter (module loops, the HTTP server's graceful shutdown, workers).
//!   * `wait()` / `subscribe()` — modules stop their loops and finish the
//!     in-flight unit of work; the server stops accepting and drains.
//!   * `run_phase(name, timeout, fut)` — the shutdown sequence executes
//!     ordered, individually time-bounded phases (stop feeds → cancel/land
//!     pending work → flush journals → persist state → close pools) so one
//!     hung subsystem can never block exit past the operator's deadline.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;
use tracing::{info, warn};

/// Process-wide shutdown coordinator.
pub struct Shutdown {
    signalled: AtomicBool,
    tx: watch::Sender<bool>,
    rx: watch::Receiver<bool>,
    /// `std` mutex on purpose: `signal()` must stay callable from sync
    /// contexts (signal handlers); the critical section never awaits.
    reason: std::sync::Mutex<Option<String>>,
}

impl Shutdown {
    pub fn new() -> Arc<Self> {
        let (tx, rx) = watch::channel(false);
        Arc::new(Shutdown {
            signalled: AtomicBool::new(false),
            tx,
            rx,
            reason: std::sync::Mutex::new(None),
        })
    }

    /// Request shutdown. Idempotent: the FIRST reason wins and later signals
    /// only wake stragglers.
    ///
    /// Ordering is a safety property, not a nicety: the reason is recorded
    /// BEFORE `signalled` flips and BEFORE any waiter is woken. A module that
    /// observes `is_signalled()` and then reads `reason()` (to journal why it
    /// stopped, or to decide whether in-flight work may still be landed) must
    /// never see `true` with an empty reason. The mutex — not the atomic — is
    /// therefore the authority on "who was first".
    pub fn signal(&self, reason: impl Into<String>) {
        let reason = reason.into();
        let first = {
            let mut guard = self.reason.lock().unwrap_or_else(|e| e.into_inner());
            if guard.is_some() {
                false
            } else {
                *guard = Some(reason.clone());
                true
            }
        };
        if first {
            info!(%reason, "shutdown requested");
            // Publish the flag only after the reason is readable.
            self.signalled.store(true, Ordering::SeqCst);
        }
        // Wake stragglers on every signal. `watch` retains the value, so a
        // late subscriber still sees `true` immediately.
        let _ = self.tx.send(true);
    }

    pub fn is_signalled(&self) -> bool {
        self.signalled.load(Ordering::SeqCst)
    }

    /// The first recorded shutdown reason, if any.
    pub fn reason(&self) -> Option<String> {
        self.reason
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Resolve when shutdown has been requested (returns immediately if it
    /// already was).
    pub async fn wait(&self) {
        if self.is_signalled() {
            return;
        }
        let mut rx = self.rx.clone();
        // Ignore send errors: the sender lives as long as this struct.
        let _ = rx.wait_for(|v| *v).await;
    }

    /// A receiver for select!-style loops and axum's graceful shutdown.
    pub fn subscribe(&self) -> watch::Receiver<bool> {
        self.rx.clone()
    }

    /// Future that resolves when shutdown is requested — for
    /// `with_graceful_shutdown`.
    pub async fn notifiers(&self) {
        self.wait().await
    }

    /// Run one shutdown phase with its own deadline. Returns `true` when the
    /// phase finished in time; a `false` is logged loudly but never panics —
    /// shutdown must always progress.
    pub async fn run_phase<F>(&self, name: &str, timeout: Duration, fut: F) -> bool
    where
        F: std::future::Future<Output = ()>,
    {
        match tokio::time::timeout(timeout, fut).await {
            Ok(()) => {
                info!(phase = name, "shutdown phase complete");
                true
            }
            Err(_) => {
                warn!(
                    phase = name,
                    timeout_ms = timeout.as_millis() as u64,
                    "shutdown phase TIMED OUT — continuing"
                );
                false
            }
        }
    }
}

impl Default for Shutdown {
    fn default() -> Self {
        // `Shutdown::new` returns Arc; Default is for struct-literal contexts
        // (tests) that want an owned coordinator.
        let (tx, rx) = watch::channel(false);
        Shutdown {
            signalled: AtomicBool::new(false),
            tx,
            rx,
            reason: std::sync::Mutex::new(None),
        }
    }
}

/// Install OS signal handlers (SIGINT/SIGTERM) that drive the coordinator.
/// Safe to call once from main; on platforms without unix signals the
/// ctrl_c path still works.
pub fn install_signal_handlers(shutdown: Arc<Shutdown>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{signal, SignalKind};
            let mut term = signal(SignalKind::terminate())
                .map_err(|e| warn!(error = %e, "could not install SIGTERM handler"))
                .ok();
            let mut int = signal(SignalKind::interrupt())
                .map_err(|e| warn!(error = %e, "could not install SIGINT handler"))
                .ok();
            tokio::select! {
                _ = async {
                    match term.as_mut() {
                        Some(t) => { t.recv().await; }
                        None => std::future::pending::<()>().await,
                    }
                } => shutdown.signal("SIGTERM"),
                _ = async {
                    match int.as_mut() {
                        Some(i) => { i.recv().await; }
                        None => std::future::pending::<()>().await,
                    }
                } => shutdown.signal("SIGINT"),
                _ = tokio::signal::ctrl_c() => shutdown.signal("ctrl-c"),
            }
        }
        #[cfg(not(unix))]
        {
            if tokio::signal::ctrl_c().await.is_ok() {
                shutdown.signal("ctrl-c");
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn signal_wakes_waiters_once_and_records_first_reason() {
        let s = Shutdown::new();
        assert!(!s.is_signalled());
        let waiter = {
            let s2 = s.clone();
            tokio::spawn(async move {
                s2.wait().await;
                "woke"
            })
        };
        tokio::task::yield_now().await;
        s.signal("first");
        s.signal("second");
        assert!(s.is_signalled());
        assert_eq!(waiter.await.unwrap(), "woke");
        // wait() returns immediately once signalled.
        s.wait().await;
        assert_eq!(s.reason().as_deref(), Some("first"));
    }

    /// The reason must be readable at the INSTANT the flag becomes visible.
    /// Many observers race the signaller from other threads; none may see
    /// `is_signalled() == true` with `reason() == None`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn reason_is_visible_before_the_flag_every_time() {
        for round in 0..64 {
            let s = Shutdown::new();
            let barrier = Arc::new(std::sync::Barrier::new(5));
            let mut observers = Vec::new();
            for _ in 0..4 {
                let s2 = s.clone();
                let b = barrier.clone();
                observers.push(tokio::task::spawn_blocking(move || {
                    b.wait();
                    // Spin until the flag is observed, then IMMEDIATELY read
                    // the reason. A gap between the two is the defect.
                    while !s2.is_signalled() {
                        std::hint::spin_loop();
                    }
                    s2.reason()
                }));
            }
            let signaller = {
                let s2 = s.clone();
                let b = barrier.clone();
                tokio::task::spawn_blocking(move || {
                    b.wait();
                    s2.signal(format!("round-{round}"));
                })
            };
            signaller.await.unwrap();
            for o in observers {
                assert_eq!(
                    o.await.unwrap().as_deref(),
                    Some(format!("round-{round}").as_str()),
                    "a waiter observed the shutdown flag before the reason was recorded"
                );
            }
        }
    }

    /// A woken waiter must also be able to read the reason: `wait()` resolves
    /// only after the reason is stored.
    #[tokio::test]
    async fn waiters_never_wake_without_a_reason() {
        let s = Shutdown::new();
        let mut handles = Vec::new();
        for _ in 0..16 {
            let s2 = s.clone();
            handles.push(tokio::spawn(async move {
                s2.wait().await;
                s2.reason()
            }));
        }
        tokio::task::yield_now().await;
        s.signal("drain");
        for h in handles {
            assert_eq!(h.await.unwrap().as_deref(), Some("drain"));
        }
    }

    /// A poisoned reason mutex must not silently erase the shutdown reason:
    /// the coordinator recovers the guard instead of dropping the value.
    #[test]
    fn poisoned_reason_lock_still_reports_the_reason() {
        let s = Shutdown::new();
        s.signal("operator stop");
        // Poison the mutex from a panicking thread while holding the guard.
        let guard_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _g = s.reason.lock().unwrap();
            panic!("poison the reason lock");
        }));
        assert!(guard_result.is_err());
        assert!(s.reason.lock().is_err(), "lock should now be poisoned");
        assert_eq!(s.reason().as_deref(), Some("operator stop"));
        assert!(s.is_signalled());
        // A later signal is still idempotent and does not lose the first reason.
        s.signal("second");
        assert_eq!(s.reason().as_deref(), Some("operator stop"));
    }

    #[tokio::test]
    async fn subscribe_reflects_signal() {
        let s = Shutdown::new();
        let mut rx = s.subscribe();
        assert!(!*rx.borrow());
        s.signal("test");
        rx.changed().await.unwrap();
        assert!(*rx.borrow());
    }

    #[tokio::test]
    async fn run_phase_reports_completion_and_timeout() {
        let s = Shutdown::new();
        assert!(
            s.run_phase("fast", Duration::from_millis(500), async {})
                .await
        );
        let slow = s
            .run_phase(
                "slow",
                Duration::from_millis(50),
                tokio::time::sleep(Duration::from_secs(30)),
            )
            .await;
        assert!(!slow, "timed-out phase reports false, does not hang");
    }

    #[tokio::test]
    async fn default_coordinator_works_like_new() {
        let s = Shutdown::default();
        s.signal("d");
        s.wait().await;
        assert!(s.is_signalled());
    }
}
