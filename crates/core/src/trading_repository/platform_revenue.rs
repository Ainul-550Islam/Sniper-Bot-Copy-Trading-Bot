//! Tenant-scoped REALIZED platform revenue (Part A, migration 0081).
//!
//! The distinction this store exists to enforce:
//!
//! * [`super::fee_policy_snapshot`] freezes the policy BEFORE submission;
//! * [`super::platform_fee`] journals what was ASSESSED;
//! * THIS store posts what was EARNED, against a proven fact.
//!
//! A row is written only when the caller can name the fact —
//! a confirmed fill, a realized settlement, or (in paper mode) a modelled
//! fill. An accepted-but-unconfirmed broadcast is NOT evidence and is
//! rejected here as [`RepositoryError::Validation`], not silently downgraded.
//!
//! Identity is `(organization, intent, surface)`: one realized fee per intent
//! per surface. A replay with identical facts is idempotent; a replay that
//! changes any immutable fact is a conflict, never an overwrite (the table
//! revokes UPDATE/DELETE from `bot_app`).
//!
//! Amounts are INTEGER MICROS. `f64` never enters this module.

use std::sync::Arc;

use chrono::{DateTime, SubsecRound, Utc};
use sqlx::Row;

use crate::billing::platform_fee::{FeeSurface, MAX_PLATFORM_FEE_BPS};
use crate::db::Database;
use crate::models::ExecutionMode;
use crate::tenant::OrganizationId;

use super::{RepositoryError, TenantWriteScope, TradingQueryScope};

/// What proves the revenue. Closed vocabulary, mirrored by the SQL CHECK.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RevenueEvidence {
    /// The venue/chain confirmed the fill that carried the fee.
    ConfirmedFill,
    /// A position/market settled and the fee became realized.
    RealizedSettlement,
    /// Paper mode: nothing moved. Never presentable as live money.
    PaperModel,
}

impl RevenueEvidence {
    pub fn as_str(&self) -> &'static str {
        match self {
            RevenueEvidence::ConfirmedFill => "confirmed_fill",
            RevenueEvidence::RealizedSettlement => "realized_settlement",
            RevenueEvidence::PaperModel => "paper_model",
        }
    }

    /// Parse the SQL label. Unknown labels fail closed: a row we cannot
    /// classify must never be summed into a revenue report.
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim() {
            "confirmed_fill" => Some(RevenueEvidence::ConfirmedFill),
            "realized_settlement" => Some(RevenueEvidence::RealizedSettlement),
            "paper_model" => Some(RevenueEvidence::PaperModel),
            _ => None,
        }
    }
}

/// One realized fee, ready to post. Every field is an immutable fact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RealizedRevenue {
    pub organization_id: OrganizationId,
    pub intent_id: String,
    pub surface: FeeSurface,
    pub mode: ExecutionMode,
    pub evidence: RevenueEvidence,
    /// Signature / venue trade id / settlement id / paper fill id.
    pub reference_id: String,
    /// Quote asset the micros below are denominated in.
    pub asset: String,
    pub fee_micros: i64,
    pub notional_micros: i64,
    /// Frozen intent-time rate, copied so a later config change cannot
    /// restate history.
    pub fee_bps: u16,
    pub wallet: Option<String>,
    pub trade_id: Option<String>,
    pub position_id: Option<String>,
    /// When the proven fact happened (chain/venue time when known).
    pub occurred_at: DateTime<Utc>,
}

/// Result of a post attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RevenuePostOutcome {
    Inserted,
    IdenticalReplay,
}

/// Per-surface realized totals for one tenant/mode/asset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SurfaceRevenue {
    pub surface: FeeSurface,
    pub fee_micros: i128,
    pub rows: i64,
}

pub struct TenantRevenueLedger {
    db: Arc<Database>,
}

fn surface_label(surface: FeeSurface) -> &'static str {
    match surface {
        FeeSurface::Sniper => "sniper",
        FeeSurface::Copy => "copy",
        FeeSurface::TelegramSwap => "telegram_swap",
        FeeSurface::Polymarket => "polymarket",
    }
}

fn surface_from_label(label: &str) -> Result<FeeSurface, RepositoryError> {
    match label {
        "sniper" => Ok(FeeSurface::Sniper),
        "copy" => Ok(FeeSurface::Copy),
        "telegram_swap" => Ok(FeeSurface::TelegramSwap),
        "polymarket" => Ok(FeeSurface::Polymarket),
        _ => Err(RepositoryError::Storage(
            "unknown fee surface in revenue ledger".into(),
        )),
    }
}

fn mode_label(mode: ExecutionMode) -> &'static str {
    match mode {
        ExecutionMode::Paper => "paper",
        ExecutionMode::Simulate => "simulate",
        ExecutionMode::Live => "live",
    }
}

/// Normalize an instant to the resolution the ledger can actually store.
///
/// Postgres `timestamptz` keeps MICROSECONDS and rounds a finer fraction. A
/// caller that supplies a nanosecond-precision fact (a local clock, a
/// high-resolution venue timestamp) would otherwise insert one value and
/// read back a different one — and the replay comparison below would call
/// the SAME proven fact a `Conflict`, making a retry after a timeout look
/// like a disputed revenue row.
///
/// The normalization is applied to BOTH the INSERT and the comparison, so
/// what is stored is exactly what a replay compares against. It never
/// changes which fact is named: two instants that differ by a whole
/// microsecond or more still conflict.
fn db_micros(at: DateTime<Utc>) -> DateTime<Utc> {
    at.round_subsecs(6)
}

impl TenantRevenueLedger {
    pub fn new(db: Arc<Database>) -> Self {
        Self { db }
    }

    /// Validate the immutable facts before any SQL runs.
    fn validate(row: &RealizedRevenue) -> Result<(), RepositoryError> {
        if row.intent_id.trim().is_empty() {
            return Err(RepositoryError::Validation("intent_id"));
        }
        if row.reference_id.trim().is_empty() {
            return Err(RepositoryError::Validation("reference_id"));
        }
        if row.asset.trim().is_empty() {
            return Err(RepositoryError::Validation("asset"));
        }
        if row.fee_micros < 0 || row.notional_micros < 0 {
            return Err(RepositoryError::Validation("revenue_amount"));
        }
        if row.fee_bps > MAX_PLATFORM_FEE_BPS {
            return Err(RepositoryError::Validation("fee_bps"));
        }
        // A zero rate cannot produce a fee, and a fee cannot exceed the
        // notional it was taken from.
        if row.fee_bps == 0 && row.fee_micros != 0 {
            return Err(RepositoryError::Validation("fee_bps"));
        }
        if row.fee_micros > row.notional_micros {
            return Err(RepositoryError::Validation("fee_exceeds_notional"));
        }
        // The core honesty rule: live money needs live proof.
        match (row.mode, row.evidence) {
            (ExecutionMode::Live, RevenueEvidence::PaperModel) => {
                return Err(RepositoryError::Validation("live_revenue_needs_proof"));
            }
            (ExecutionMode::Paper, RevenueEvidence::ConfirmedFill)
            | (ExecutionMode::Paper, RevenueEvidence::RealizedSettlement) => {
                return Err(RepositoryError::Validation("paper_revenue_evidence"));
            }
            _ => {}
        }
        Ok(())
    }

    /// Post one realized fee. Idempotent on `(organization, intent, surface)`;
    /// a changed fact for the same key is [`RepositoryError::Conflict`].
    pub async fn post(
        &self,
        scope: &TenantWriteScope,
        row: &RealizedRevenue,
    ) -> Result<RevenuePostOutcome, RepositoryError> {
        let org = scope.organization_id();
        if org != row.organization_id {
            return Err(RepositoryError::TenantMismatch);
        }
        Self::validate(row)?;
        let org_uuid = org.as_uuid();
        let surface = surface_label(row.surface);
        let mode = mode_label(row.mode);
        // One resolution for the stored fact and for the replay comparison.
        let occurred_at = db_micros(row.occurred_at);

        let mut tx = self
            .db
            .pool()
            .begin()
            .await
            .map_err(RepositoryError::from)?;
        sqlx::query("SELECT set_config('app.org_id', $1, true)")
            .bind(org_uuid.to_string())
            .execute(&mut *tx)
            .await
            .map_err(RepositoryError::from)?;

        let inserted = sqlx::query(
            "INSERT INTO public.platform_revenue_ledger \
             (organization_id, intent_id, surface, mode, evidence_kind, reference_id, asset, \
              fee_micros, notional_micros, fee_bps, wallet, trade_id, position_id, occurred_at) \
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14) \
             ON CONFLICT (organization_id, intent_id, surface) DO NOTHING \
             RETURNING intent_id",
        )
        .bind(org_uuid)
        .bind(&row.intent_id)
        .bind(surface)
        .bind(mode)
        .bind(row.evidence.as_str())
        .bind(&row.reference_id)
        .bind(&row.asset)
        .bind(row.fee_micros)
        .bind(row.notional_micros)
        .bind(i32::from(row.fee_bps))
        .bind(&row.wallet)
        .bind(&row.trade_id)
        .bind(&row.position_id)
        .bind(occurred_at)
        .fetch_optional(&mut *tx)
        .await
        .map_err(RepositoryError::from)?;

        let outcome = if inserted.is_some() {
            RevenuePostOutcome::Inserted
        } else {
            let existing = sqlx::query(
                "SELECT mode, evidence_kind, reference_id, asset, fee_micros, notional_micros, \
                        fee_bps, wallet, trade_id, position_id, occurred_at \
                   FROM public.platform_revenue_ledger \
                  WHERE organization_id = $1 AND intent_id = $2 AND surface = $3",
            )
            .bind(org_uuid)
            .bind(&row.intent_id)
            .bind(surface)
            .fetch_optional(&mut *tx)
            .await
            .map_err(RepositoryError::from)?
            .ok_or(RepositoryError::Conflict("platform_revenue"))?;
            let same = existing
                .try_get::<String, _>("mode")
                .map_err(RepositoryError::from)?
                == mode
                && existing
                    .try_get::<String, _>("evidence_kind")
                    .map_err(RepositoryError::from)?
                    == row.evidence.as_str()
                && existing
                    .try_get::<String, _>("reference_id")
                    .map_err(RepositoryError::from)?
                    == row.reference_id
                && existing
                    .try_get::<String, _>("asset")
                    .map_err(RepositoryError::from)?
                    == row.asset
                && existing
                    .try_get::<i64, _>("fee_micros")
                    .map_err(RepositoryError::from)?
                    == row.fee_micros
                && existing
                    .try_get::<i64, _>("notional_micros")
                    .map_err(RepositoryError::from)?
                    == row.notional_micros
                && existing
                    .try_get::<i32, _>("fee_bps")
                    .map_err(RepositoryError::from)?
                    == i32::from(row.fee_bps)
                && existing
                    .try_get::<Option<String>, _>("wallet")
                    .map_err(RepositoryError::from)?
                    == row.wallet
                && existing
                    .try_get::<Option<String>, _>("trade_id")
                    .map_err(RepositoryError::from)?
                    == row.trade_id
                && existing
                    .try_get::<Option<String>, _>("position_id")
                    .map_err(RepositoryError::from)?
                    == row.position_id
                && existing
                    .try_get::<DateTime<Utc>, _>("occurred_at")
                    .map_err(RepositoryError::from)?
                    == occurred_at;
            if !same {
                return Err(RepositoryError::Conflict("platform_revenue"));
            }
            RevenuePostOutcome::IdenticalReplay
        };
        tx.commit().await.map_err(RepositoryError::from)?;
        Ok(outcome)
    }

    /// Realized totals per surface for one tenant/mode/asset. Sums are
    /// computed in SQL as `numeric` text and parsed into `i128`, so a large
    /// ledger can never overflow an `i64` accumulator.
    pub async fn totals_by_surface(
        &self,
        scope: &TradingQueryScope,
        mode: ExecutionMode,
        asset: &str,
    ) -> Result<Vec<SurfaceRevenue>, RepositoryError> {
        if asset.trim().is_empty() {
            return Err(RepositoryError::Validation("asset"));
        }
        let org_uuid = scope.organization_id().as_uuid();
        let mut tx = self
            .db
            .pool()
            .begin()
            .await
            .map_err(RepositoryError::from)?;
        sqlx::query("SELECT set_config('app.org_id', $1, true)")
            .bind(org_uuid.to_string())
            .execute(&mut *tx)
            .await
            .map_err(RepositoryError::from)?;
        let rows = sqlx::query(
            "SELECT surface, SUM(fee_micros)::text AS total, COUNT(*)::bigint AS rows \
               FROM public.platform_revenue_ledger \
              WHERE organization_id = $1 AND mode = $2 AND asset = $3 \
              GROUP BY surface ORDER BY surface",
        )
        .bind(org_uuid)
        .bind(mode_label(mode))
        .bind(asset)
        .fetch_all(&mut *tx)
        .await
        .map_err(RepositoryError::from)?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let label: String = row.try_get("surface").map_err(RepositoryError::from)?;
            let total: String = row.try_get("total").map_err(RepositoryError::from)?;
            let total = total.parse::<i128>().map_err(|_| {
                RepositoryError::Storage("revenue total exceeds supported range".into())
            })?;
            out.push(SurfaceRevenue {
                surface: surface_from_label(&label)?,
                fee_micros: total,
                rows: row.try_get("rows").map_err(RepositoryError::from)?,
            });
        }
        tx.commit().await.map_err(RepositoryError::from)?;
        Ok(out)
    }

    /// One page of realized rows, newest first, for the operator CSV export.
    /// `limit` is caller-bounded (the config ceiling is applied by the API
    /// layer); a zero limit is a validation error, never "no rows".
    pub async fn list(
        &self,
        scope: &TradingQueryScope,
        mode: Option<ExecutionMode>,
        limit: i64,
    ) -> Result<Vec<RealizedRevenue>, RepositoryError> {
        if limit <= 0 {
            return Err(RepositoryError::Validation("limit"));
        }
        let org = scope.organization_id();
        let org_uuid = org.as_uuid();
        let mut tx = self
            .db
            .pool()
            .begin()
            .await
            .map_err(RepositoryError::from)?;
        sqlx::query("SELECT set_config('app.org_id', $1, true)")
            .bind(org_uuid.to_string())
            .execute(&mut *tx)
            .await
            .map_err(RepositoryError::from)?;
        let rows = sqlx::query(
            "SELECT intent_id, surface, mode, evidence_kind, reference_id, asset, fee_micros, \
                    notional_micros, fee_bps, wallet, trade_id, position_id, occurred_at \
               FROM public.platform_revenue_ledger \
              WHERE organization_id = $1 AND ($2::text IS NULL OR mode = $2) \
              ORDER BY occurred_at DESC, intent_id, surface LIMIT $3",
        )
        .bind(org_uuid)
        .bind(mode.map(mode_label))
        .bind(limit)
        .fetch_all(&mut *tx)
        .await
        .map_err(RepositoryError::from)?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let surface_label: String = row.try_get("surface").map_err(RepositoryError::from)?;
            let mode_str: String = row.try_get("mode").map_err(RepositoryError::from)?;
            let evidence: String = row
                .try_get("evidence_kind")
                .map_err(RepositoryError::from)?;
            let fee_bps: i32 = row.try_get("fee_bps").map_err(RepositoryError::from)?;
            out.push(RealizedRevenue {
                organization_id: org,
                intent_id: row.try_get("intent_id").map_err(RepositoryError::from)?,
                surface: surface_from_label(&surface_label)?,
                mode: match mode_str.as_str() {
                    "paper" => ExecutionMode::Paper,
                    "simulate" => ExecutionMode::Simulate,
                    "live" => ExecutionMode::Live,
                    _ => {
                        return Err(RepositoryError::Storage(
                            "unknown execution mode in revenue ledger".into(),
                        ))
                    }
                },
                evidence: RevenueEvidence::parse(&evidence).ok_or_else(|| {
                    RepositoryError::Storage("unknown revenue evidence in ledger".into())
                })?,
                reference_id: row.try_get("reference_id").map_err(RepositoryError::from)?,
                asset: row.try_get("asset").map_err(RepositoryError::from)?,
                fee_micros: row.try_get("fee_micros").map_err(RepositoryError::from)?,
                notional_micros: row
                    .try_get("notional_micros")
                    .map_err(RepositoryError::from)?,
                fee_bps: u16::try_from(fee_bps)
                    .map_err(|_| RepositoryError::Storage("fee_bps out of range".into()))?,
                wallet: row.try_get("wallet").map_err(RepositoryError::from)?,
                trade_id: row.try_get("trade_id").map_err(RepositoryError::from)?,
                position_id: row.try_get("position_id").map_err(RepositoryError::from)?,
                occurred_at: row.try_get("occurred_at").map_err(RepositoryError::from)?,
            });
        }
        tx.commit().await.map_err(RepositoryError::from)?;
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `RepositoryError` is deliberately not `PartialEq` (its `Storage`
    /// variant carries a cause string). Tests compare the CLOSED label.
    fn validation_label(r: Result<(), RepositoryError>) -> Option<&'static str> {
        match r {
            Ok(()) => None,
            Err(RepositoryError::Validation(label)) => Some(label),
            Err(other) => panic!("expected a validation error, got {other:?}"),
        }
    }

    fn row() -> RealizedRevenue {
        RealizedRevenue {
            organization_id: OrganizationId::new(),
            intent_id: "int_abc".into(),
            surface: FeeSurface::Sniper,
            mode: ExecutionMode::Live,
            evidence: RevenueEvidence::ConfirmedFill,
            reference_id: "5sig".into(),
            asset: "SOL".into(),
            fee_micros: 1_000,
            notional_micros: 1_000_000,
            fee_bps: 10,
            wallet: Some("Wallet".into()),
            trade_id: None,
            position_id: None,
            occurred_at: Utc::now(),
        }
    }

    #[test]
    fn evidence_labels_round_trip_and_unknown_fails_closed() {
        for e in [
            RevenueEvidence::ConfirmedFill,
            RevenueEvidence::RealizedSettlement,
            RevenueEvidence::PaperModel,
        ] {
            assert_eq!(RevenueEvidence::parse(e.as_str()), Some(e));
        }
        assert_eq!(RevenueEvidence::parse("probably_landed"), None);
        assert_eq!(RevenueEvidence::parse(""), None);
    }

    #[test]
    fn live_revenue_cannot_be_a_paper_model() {
        let mut r = row();
        r.evidence = RevenueEvidence::PaperModel;
        assert_eq!(
            validation_label(TenantRevenueLedger::validate(&r)),
            Some("live_revenue_needs_proof")
        );
    }

    #[test]
    fn paper_revenue_cannot_claim_a_confirmed_fill() {
        let mut r = row();
        r.mode = ExecutionMode::Paper;
        r.evidence = RevenueEvidence::ConfirmedFill;
        assert_eq!(
            validation_label(TenantRevenueLedger::validate(&r)),
            Some("paper_revenue_evidence")
        );
        r.evidence = RevenueEvidence::PaperModel;
        assert_eq!(validation_label(TenantRevenueLedger::validate(&r)), None);
    }

    #[test]
    fn blank_identity_is_rejected_before_sql() {
        let mut r = row();
        r.intent_id = "  ".into();
        assert_eq!(
            validation_label(TenantRevenueLedger::validate(&r)),
            Some("intent_id")
        );
        let mut r = row();
        r.reference_id = String::new();
        assert_eq!(
            validation_label(TenantRevenueLedger::validate(&r)),
            Some("reference_id")
        );
        let mut r = row();
        r.asset = String::new();
        assert_eq!(
            validation_label(TenantRevenueLedger::validate(&r)),
            Some("asset")
        );
    }

    #[test]
    fn amounts_are_checked_without_floats() {
        let mut r = row();
        r.fee_micros = -1;
        assert_eq!(
            validation_label(TenantRevenueLedger::validate(&r)),
            Some("revenue_amount")
        );
        let mut r = row();
        r.fee_bps = MAX_PLATFORM_FEE_BPS + 1;
        assert_eq!(
            validation_label(TenantRevenueLedger::validate(&r)),
            Some("fee_bps")
        );
        let mut r = row();
        r.fee_bps = 0;
        assert_eq!(
            validation_label(TenantRevenueLedger::validate(&r)),
            Some("fee_bps")
        );
        let mut r = row();
        r.fee_micros = r.notional_micros + 1;
        assert_eq!(
            validation_label(TenantRevenueLedger::validate(&r)),
            Some("fee_exceeds_notional")
        );
    }

    #[test]
    fn the_stored_resolution_rounds_the_way_postgres_does() {
        use chrono::TimeZone;
        // Exactly representable: unchanged.
        let exact = Utc.timestamp_opt(1_764_000_000, 123_456_000).unwrap();
        assert_eq!(db_micros(exact), exact);
        // Sub-microsecond digits round half-up to the next microsecond.
        let up = Utc.timestamp_opt(1_764_000_000, 123_456_789).unwrap();
        assert_eq!(
            db_micros(up),
            Utc.timestamp_opt(1_764_000_000, 123_457_000).unwrap()
        );
        let down = Utc.timestamp_opt(1_764_000_000, 123_456_499).unwrap();
        assert_eq!(
            db_micros(down),
            Utc.timestamp_opt(1_764_000_000, 123_456_000).unwrap()
        );
        // A carry into the next second is still one instant, not a panic.
        let carry = Utc.timestamp_opt(1_764_000_000, 999_999_999).unwrap();
        assert_eq!(
            db_micros(carry),
            Utc.timestamp_opt(1_764_000_001, 0).unwrap()
        );
        // Normalization is idempotent: a replay of the stored value is exact.
        assert_eq!(db_micros(db_micros(up)), db_micros(up));
        // A whole microsecond still distinguishes two different facts.
        let a = Utc.timestamp_opt(1_764_000_000, 123_456_000).unwrap();
        let b = Utc.timestamp_opt(1_764_000_000, 123_457_000).unwrap();
        assert_ne!(db_micros(a), db_micros(b));
    }

    #[test]
    fn a_valid_live_row_passes_validation() {
        assert_eq!(
            validation_label(TenantRevenueLedger::validate(&row())),
            None
        );
    }
}
