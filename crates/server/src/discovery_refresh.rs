//! Leader-discovery refresh job — the WRITER half of `leader_stats`
//! (Part A batch 12).
//!
//! Batch 11 added the authenticated read API over the public scorecard table
//! (0085). This is the job that fills it:
//!
//! ```text
//! round-trip observer --RoundTrip--> score_all (pure) --> leader_stats --> read API
//! ```
//!
//! Honesty rules enforced here:
//!
//! * **No chain observer ships in this build.** `RoundTripSource` is the seam a
//!   verified observer plugs into. With no source attached the job reports
//!   `NoSource` and writes nothing — it never invents a trip, a score, or a
//!   ranking, and it never claims a refresh happened.
//! * **An empty or failed observation never wipes history.** Zero trips ⇒ zero
//!   writes and zero deletes; a source error ⇒ zero writes. Existing scorecards
//!   keep their own `computed_at`, so a reader can always see their age.
//! * **Only real, closed round trips are scored**, by the pure
//!   `module_copy::discovery` scorer (realized PnL, integer micros, wash filter,
//!   `min_samples`, versioned recipe). This job does not re-implement scoring.
//! * **Not money.** It writes a public analytics table. Following a leader still
//!   goes through the tenant's own copy config, risk engine and executor.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use bot_core::config::CopyDiscoveryConfig;
use bot_core::db::leader_stats::{LeaderStatsRepo, LeaderStatsRow};
use bot_core::lifecycle::Shutdown;
use chrono::{DateTime, Utc};
use module_copy::discovery::{score_all, RoundTrip};
use tracing::{info, warn};

/// A backend failure, carrying the backend's own text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefreshError(pub String);

impl std::fmt::Display for RefreshError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for RefreshError {}

/// Where CLOSED round trips come from. An implementation must return only
/// trips it actually observed on chain (or from a durable ledger of them) —
/// never projected, unrealized, or synthetic results.
#[async_trait]
pub trait RoundTripSource: Send + Sync {
    /// Trips that closed at or after `since`.
    async fn closed_round_trips(
        &self,
        since: DateTime<Utc>,
    ) -> Result<Vec<RoundTrip>, RefreshError>;
    /// Provenance, for logs and reports.
    fn name(&self) -> &str;
}

/// Where derived scorecards go.
#[async_trait]
pub trait LeaderStatsSink: Send + Sync {
    async fn upsert(&self, rows: &[LeaderStatsRow]) -> Result<usize, RefreshError>;
}

#[async_trait]
impl LeaderStatsSink for LeaderStatsRepo {
    async fn upsert(&self, rows: &[LeaderStatsRow]) -> Result<usize, RefreshError> {
        self.upsert_batch(rows)
            .await
            .map_err(|e| RefreshError(e.to_string()))
    }
}

/// What one refresh pass did. `rows_written` is only non-zero when the sink
/// confirmed the write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefreshReport {
    pub outcome: RefreshOutcome,
    pub trips_observed: usize,
    pub quote_assets: Vec<String>,
    pub cards_computed: usize,
    pub eligible_cards: usize,
    pub rows_written: usize,
    pub detail: Option<String>,
}

impl RefreshReport {
    fn bare(outcome: RefreshOutcome) -> Self {
        RefreshReport {
            outcome,
            trips_observed: 0,
            quote_assets: Vec::new(),
            cards_computed: 0,
            eligible_cards: 0,
            rows_written: 0,
            detail: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefreshOutcome {
    /// No observer attached. Nothing was read and nothing was written.
    NoSource,
    /// The observer failed. Nothing was written; history is untouched.
    SourceFailed,
    /// The observer returned no trips. Nothing was written or deleted.
    EmptyObservation,
    /// Scorecards were computed and confirmed written.
    Written,
    /// Scoring produced no storable row (e.g. every window invalid).
    NothingToStore,
    /// The store refused the write. `rows_written` stays 0 for that batch.
    SinkFailed,
}

impl RefreshOutcome {
    pub fn as_str(&self) -> &'static str {
        match self {
            RefreshOutcome::NoSource => "no_source",
            RefreshOutcome::SourceFailed => "source_failed",
            RefreshOutcome::EmptyObservation => "empty_observation",
            RefreshOutcome::Written => "written",
            RefreshOutcome::NothingToStore => "nothing_to_store",
            RefreshOutcome::SinkFailed => "sink_failed",
        }
    }
}

/// Periodic scorer over observed round trips.
pub struct DiscoveryRefresh {
    source: Option<Arc<dyn RoundTripSource>>,
    sink: Arc<dyn LeaderStatsSink>,
    cfg: CopyDiscoveryConfig,
    /// How far back an observer is asked to look. Derived from the configured
    /// windows so a `90d` window is not scored from a 7-day read.
    lookback: chrono::Duration,
}

impl DiscoveryRefresh {
    pub fn new(
        source: Option<Arc<dyn RoundTripSource>>,
        sink: Arc<dyn LeaderStatsSink>,
        cfg: CopyDiscoveryConfig,
    ) -> Self {
        let lookback_days = cfg
            .windows
            .iter()
            .map(|w| match w.trim().to_ascii_lowercase().as_str() {
                "7d" => 7i64,
                "30d" => 30,
                "90d" => 90,
                // `all` (or anything unknown) ⇒ ask for the widest bounded
                // read the scorer understands; the scorer still decides
                // membership per window.
                _ => 365,
            })
            .max()
            .unwrap_or(30);
        DiscoveryRefresh {
            source,
            sink,
            cfg,
            lookback: chrono::Duration::days(lookback_days),
        }
    }

    /// Spawn the periodic job. Returns `None` when it is configured off, so a
    /// disabled job is never silently "running".
    pub fn spawn(
        source: Option<Arc<dyn RoundTripSource>>,
        sink: Arc<dyn LeaderStatsSink>,
        cfg: CopyDiscoveryConfig,
        shutdown: Arc<Shutdown>,
    ) -> Option<tokio::task::JoinHandle<()>> {
        if !cfg.enabled || cfg.refresh_interval_secs == 0 {
            return None;
        }
        let job = Self::new(source, sink, cfg);
        Some(tokio::spawn(async move { job.run(shutdown).await }))
    }

    /// One pass. Public so a harness can drive it deterministically.
    pub async fn refresh_once(&self, now: DateTime<Utc>) -> RefreshReport {
        let Some(source) = self.source.clone() else {
            return RefreshReport::bare(RefreshOutcome::NoSource);
        };

        let since = now - self.lookback;
        let trips = match source.closed_round_trips(since).await {
            Ok(trips) => trips,
            Err(e) => {
                let mut report = RefreshReport::bare(RefreshOutcome::SourceFailed);
                report.detail = Some(e.to_string());
                warn!(source = source.name(), error = %e, "round-trip observation failed");
                return report;
            }
        };

        if trips.is_empty() {
            // Deliberately no prune: an empty read is not evidence that the
            // previously observed history disappeared.
            return RefreshReport::bare(RefreshOutcome::EmptyObservation);
        }

        // Quote assets are taken from the observations themselves — never
        // assumed. The scorer handles one asset per call.
        let mut assets: Vec<String> = trips.iter().map(|t| t.quote_asset.clone()).collect();
        assets.sort();
        assets.dedup();

        let mut report = RefreshReport {
            outcome: RefreshOutcome::NothingToStore,
            trips_observed: trips.len(),
            quote_assets: assets.clone(),
            cards_computed: 0,
            eligible_cards: 0,
            rows_written: 0,
            detail: None,
        };

        let mut rows: Vec<LeaderStatsRow> = Vec::new();
        for asset in &assets {
            let cards = score_all(&trips, asset, &self.cfg, now);
            report.cards_computed += cards.len();
            report.eligible_cards += cards.iter().filter(|c| c.eligible).count();
            rows.extend(cards.iter().map(LeaderStatsRow::from));
        }

        if rows.is_empty() {
            return report;
        }

        match self.sink.upsert(&rows).await {
            Ok(n) if n == rows.len() => {
                report.rows_written = n;
                report.outcome = RefreshOutcome::Written;
            }
            Ok(n) => {
                report.outcome = RefreshOutcome::SinkFailed;
                report.detail = Some(format!("store confirmed {n} of {} rows", rows.len()));
                warn!(
                    expected = rows.len(),
                    confirmed = n,
                    "leader_stats write unconfirmed"
                );
            }
            Err(e) => {
                report.outcome = RefreshOutcome::SinkFailed;
                report.detail = Some(e.to_string());
                warn!(error = %e, "leader_stats write failed");
            }
        }
        report
    }

    /// Run until shutdown. With no source attached it logs once and exits —
    /// an idle timer pretending to refresh would be a false claim.
    pub async fn run(self, shutdown: Arc<Shutdown>) {
        if self.source.is_none() {
            warn!(
                "copy discovery refresh enabled but no round-trip observer is attached \
                 in this build; leader_stats will NOT be refreshed (chain observer open)"
            );
            return;
        }
        let mut ticker =
            tokio::time::interval(Duration::from_secs(self.cfg.refresh_interval_secs.max(1)));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        info!(
            interval_secs = self.cfg.refresh_interval_secs,
            method_version = %self.cfg.method_version,
            windows = ?self.cfg.windows,
            "leader discovery refresh started"
        );
        loop {
            tokio::select! {
                _ = shutdown.wait() => break,
                _ = ticker.tick() => {
                    let report = self.refresh_once(Utc::now()).await;
                    info!(
                        outcome = report.outcome.as_str(),
                        trips = report.trips_observed,
                        cards = report.cards_computed,
                        eligible = report.eligible_cards,
                        written = report.rows_written,
                        "discovery refresh pass"
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn cfg() -> CopyDiscoveryConfig {
        CopyDiscoveryConfig {
            enabled: true,
            refresh_interval_secs: 60,
            min_samples: 2,
            windows: vec!["7d".into()],
            max_candidates: 10,
            ..CopyDiscoveryConfig::default()
        }
    }

    fn trip(leader: &str, pnl: i64, now: DateTime<Utc>) -> RoundTrip {
        RoundTrip {
            leader: leader.into(),
            quote_asset: "SOL".into(),
            realized_pnl_micros: pnl,
            hold_secs: 3_600,
            closed_at: now - chrono::Duration::hours(2),
            counterparty: Some("Counterparty1111111111111111111111111111111".into()),
        }
    }

    struct FixedSource {
        trips: Vec<RoundTrip>,
        fail: bool,
        since: Mutex<Vec<DateTime<Utc>>>,
    }

    #[async_trait]
    impl RoundTripSource for FixedSource {
        async fn closed_round_trips(
            &self,
            since: DateTime<Utc>,
        ) -> Result<Vec<RoundTrip>, RefreshError> {
            self.since.lock().unwrap().push(since);
            if self.fail {
                return Err(RefreshError("rpc unavailable".into()));
            }
            Ok(self.trips.clone())
        }
        fn name(&self) -> &str {
            "test-observer"
        }
    }

    #[derive(Default)]
    struct RecordingSink {
        batches: Mutex<Vec<Vec<LeaderStatsRow>>>,
        fail: bool,
    }

    #[async_trait]
    impl LeaderStatsSink for RecordingSink {
        async fn upsert(&self, rows: &[LeaderStatsRow]) -> Result<usize, RefreshError> {
            if self.fail {
                return Err(RefreshError("pool closed".into()));
            }
            self.batches.lock().unwrap().push(rows.to_vec());
            Ok(rows.len())
        }
    }

    fn source(trips: Vec<RoundTrip>, fail: bool) -> Arc<dyn RoundTripSource> {
        Arc::new(FixedSource {
            trips,
            fail,
            since: Mutex::new(Vec::new()),
        })
    }

    #[tokio::test]
    async fn refresh_scores_observed_trips_and_writes_versioned_rows() {
        let now = Utc::now();
        let trips = vec![
            trip(
                "LeaderA1111111111111111111111111111111111111",
                5_000_000,
                now,
            ),
            trip(
                "LeaderA1111111111111111111111111111111111111",
                -1_000_000,
                now,
            ),
        ];
        let sink = Arc::new(RecordingSink::default());
        let job = DiscoveryRefresh::new(
            Some(source(trips, false)),
            sink.clone() as Arc<dyn LeaderStatsSink>,
            cfg(),
        );
        let report = job.refresh_once(now).await;

        assert_eq!(report.outcome, RefreshOutcome::Written);
        assert_eq!(report.trips_observed, 2);
        assert_eq!(report.quote_assets, vec!["SOL".to_string()]);
        assert_eq!(report.rows_written, 1);
        assert_eq!(report.eligible_cards, 1, "min_samples = 2 is met");
        let batches = sink.batches.lock().unwrap();
        let row = &batches[0][0];
        assert_eq!(row.window, "7d");
        assert_eq!(row.method_version, cfg().method_version);
        assert_eq!(row.sample_size, 2);
        assert_eq!(row.realized_pnl_micros, 4_000_000);
    }

    #[tokio::test]
    async fn no_source_writes_nothing_and_says_so() {
        let sink = Arc::new(RecordingSink::default());
        let job = DiscoveryRefresh::new(None, sink.clone() as Arc<dyn LeaderStatsSink>, cfg());
        let report = job.refresh_once(Utc::now()).await;
        assert_eq!(report.outcome, RefreshOutcome::NoSource);
        assert_eq!(report.rows_written, 0);
        assert!(sink.batches.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn source_failure_writes_nothing() {
        let sink = Arc::new(RecordingSink::default());
        let job = DiscoveryRefresh::new(
            Some(source(Vec::new(), true)),
            sink.clone() as Arc<dyn LeaderStatsSink>,
            cfg(),
        );
        let report = job.refresh_once(Utc::now()).await;
        assert_eq!(report.outcome, RefreshOutcome::SourceFailed);
        assert_eq!(report.rows_written, 0);
        assert!(report.detail.is_some());
        assert!(sink.batches.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn empty_observation_never_restates_or_wipes_history() {
        let sink = Arc::new(RecordingSink::default());
        let job = DiscoveryRefresh::new(
            Some(source(Vec::new(), false)),
            sink.clone() as Arc<dyn LeaderStatsSink>,
            cfg(),
        );
        let report = job.refresh_once(Utc::now()).await;
        assert_eq!(report.outcome, RefreshOutcome::EmptyObservation);
        assert_eq!(report.rows_written, 0);
        assert!(
            sink.batches.lock().unwrap().is_empty(),
            "an empty read must not write or delete anything"
        );
    }

    #[tokio::test]
    async fn sink_failure_is_reported_not_counted_as_written() {
        let now = Utc::now();
        let trips = vec![
            trip(
                "LeaderA1111111111111111111111111111111111111",
                5_000_000,
                now,
            ),
            trip(
                "LeaderA1111111111111111111111111111111111111",
                1_000_000,
                now,
            ),
        ];
        let sink = Arc::new(RecordingSink {
            fail: true,
            ..RecordingSink::default()
        });
        let job = DiscoveryRefresh::new(
            Some(source(trips, false)),
            sink.clone() as Arc<dyn LeaderStatsSink>,
            cfg(),
        );
        let report = job.refresh_once(now).await;
        assert_eq!(report.outcome, RefreshOutcome::SinkFailed);
        assert_eq!(report.rows_written, 0);
        assert!(report.cards_computed > 0, "scoring still happened");
    }

    #[tokio::test]
    async fn ineligible_leader_is_stored_with_its_honesty_columns() {
        let now = Utc::now();
        let trips = vec![trip(
            "LeaderB1111111111111111111111111111111111111",
            9_000_000,
            now,
        )];
        let sink = Arc::new(RecordingSink::default());
        let job = DiscoveryRefresh::new(
            Some(source(trips, false)),
            sink.clone() as Arc<dyn LeaderStatsSink>,
            cfg(),
        );
        let report = job.refresh_once(now).await;
        assert_eq!(report.outcome, RefreshOutcome::Written);
        assert_eq!(report.eligible_cards, 0, "one trip < min_samples");
        let batches = sink.batches.lock().unwrap();
        let row = &batches[0][0];
        assert!(!row.eligible);
        assert!(row.score_bps.is_none());
        assert_eq!(row.min_samples, 2);
    }

    #[tokio::test]
    async fn lookback_covers_the_widest_configured_window() {
        let now = Utc::now();
        let mut wide = cfg();
        wide.windows = vec!["7d".into(), "90d".into()];
        let trips = vec![trip(
            "LeaderA1111111111111111111111111111111111111",
            1_000_000,
            now,
        )];
        let job = DiscoveryRefresh::new(
            Some(source(trips, false)),
            Arc::new(RecordingSink::default()) as Arc<dyn LeaderStatsSink>,
            wide,
        );
        let report = job.refresh_once(now).await;
        assert_eq!(report.cards_computed, 2, "one card per window");
    }

    #[tokio::test]
    async fn disabled_config_spawns_no_job() {
        let mut off = cfg();
        off.enabled = false;
        let handle = DiscoveryRefresh::spawn(
            None,
            Arc::new(RecordingSink::default()) as Arc<dyn LeaderStatsSink>,
            off,
            Shutdown::new(),
        );
        assert!(handle.is_none());

        let mut never = cfg();
        never.refresh_interval_secs = 0;
        let handle = DiscoveryRefresh::spawn(
            None,
            Arc::new(RecordingSink::default()) as Arc<dyn LeaderStatsSink>,
            never,
            Shutdown::new(),
        );
        assert!(handle.is_none());
    }
}
