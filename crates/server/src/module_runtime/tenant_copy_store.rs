//! Tenant-scoped durable copy journal (batch 30).
//!
//! [`TenantCopyStore`] is the [`module_copy::recovery::CopyStore`] the tenant
//! module factory binds to every copy engine it builds. Before this, the
//! factory attached the accounting sink but never a journal, so the engine
//! fell back to the in-process [`module_copy::recovery::MemoryCopyStore`]:
//! leaders, processed events and — critically — the leader↔follower position
//! links lived only for the lifetime of the process. A real restart therefore
//! lost the link journal entirely, and the batch-29 entry-fill re-seeding had
//! nothing durable to read.
//!
//! This adapter persists the journal through the TENANT-SCOPED copy
//! repositories (`copy_leaders`, `copy_leader_events`, `copy_events`,
//! `copy_links`, all keyed `(organization_id, …)` by migration 0029), under
//! the acting tenant's [`TenantWriteScope`]. It is the tenant-local counterpart
//! of the deployment-scoped `crate::recon::DbCopyStore`; the two never share a
//! row, because every write binds the acting organization and every read is
//! scoped to it.
//!
//! Contract (same as `DbCopyStore`): writes are BEST EFFORT — a failed journal
//! write is logged and metered (`copy_journal_errors_total`) and returns
//! `false`, never failing the trade; reads answer `None` when the backend is
//! unavailable so recovery degrades explicitly instead of acting on an empty
//! answer.

use std::sync::Arc;

use async_trait::async_trait;
use bot_core::db::copy::{CopyEventRecord, CopyLinkRecord, LeaderEventRecord, LeaderRecord};
use bot_core::obs::metrics;
use bot_core::trading_repository::copy::{
    TenantCopyEvent, TenantCopyEventRepo, TenantCopyLink, TenantCopyRead, TenantCopyWrite,
    TenantLeader, TenantLeaderEvent,
};
use bot_core::trading_repository::query_scope::TradingQueryScope;
use bot_core::trading_repository::write_scope::TenantWriteScope;
use chrono::{DateTime, Utc};
use tracing::warn;

/// The acting tenant's durable copy journal.
pub struct TenantCopyStore {
    writes: TenantCopyWrite,
    reads: TenantCopyRead,
    events: TenantCopyEventRepo,
    write: TenantWriteScope,
}

impl TenantCopyStore {
    /// Bind the journal to ONE tenant's write scope. The same organization
    /// drives every read, so a link/event/leader row is never read across
    /// tenants.
    pub fn new(db: Arc<bot_core::db::Database>, write: TenantWriteScope) -> Self {
        TenantCopyStore {
            writes: TenantCopyWrite::new(Arc::clone(&db)),
            reads: TenantCopyRead::new(Arc::clone(&db)),
            events: TenantCopyEventRepo::new(db),
            write,
        }
    }

    fn query_scope(&self) -> TradingQueryScope {
        TradingQueryScope::new(self.write.organization_id())
    }

    fn meter_error(op: &str) {
        metrics::global()
            .counter(
                "copy_journal_errors_total",
                "Copy journal (leaders/events/links) writes that failed.",
                &[("op", op)],
            )
            .inc();
    }
}

// ── model conversions (deployment record ↔ tenant row) ────────────────────
//
// The engine speaks the deployment-shaped records (`CopyLinkRecord`, …); the
// repositories speak tenant rows that additionally carry `organization_id`.
// The adapter is the ONLY place the acting organization is attached, and it
// attaches the SAME organization to every row, so a record can never be
// written under another tenant.

fn leader_to_tenant(org: bot_core::tenant::OrganizationId, rec: LeaderRecord) -> TenantLeader {
    TenantLeader {
        organization_id: org,
        address: rec.address,
        label: rec.label,
        status: rec.status,
        source: rec.source,
        followed_at: rec.followed_at,
        status_since: rec.status_since,
        events_seen: rec.events_seen,
        mirrored: rec.mirrored,
        rejected: rec.rejected,
        last_event_at: rec.last_event_at,
        last_slot: rec.last_slot,
        updated_at: rec.updated_at,
    }
}

fn leader_from_tenant(rec: TenantLeader) -> LeaderRecord {
    LeaderRecord {
        address: rec.address,
        label: rec.label,
        status: rec.status,
        source: rec.source,
        followed_at: rec.followed_at,
        status_since: rec.status_since,
        events_seen: rec.events_seen,
        mirrored: rec.mirrored,
        rejected: rec.rejected,
        last_event_at: rec.last_event_at,
        last_slot: rec.last_slot,
        updated_at: rec.updated_at,
    }
}

fn leader_event_to_tenant(
    org: bot_core::tenant::OrganizationId,
    rec: LeaderEventRecord,
) -> TenantLeaderEvent {
    TenantLeaderEvent {
        organization_id: org,
        id: rec.id,
        address: rec.address,
        event: rec.event,
        reason: rec.reason,
        replica_id: rec.replica_id,
        ts: rec.ts,
    }
}

fn link_to_tenant(org: bot_core::tenant::OrganizationId, rec: CopyLinkRecord) -> TenantCopyLink {
    TenantCopyLink {
        organization_id: org,
        position_id: rec.position_id,
        leader: rec.leader,
        mint: rec.mint,
        entry_event_id: rec.entry_event_id,
        entry_signature: rec.entry_signature,
        intent_id: rec.intent_id,
        leader_token_amount: rec.leader_token_amount,
        follower_qty: rec.follower_qty,
        status: rec.status,
        opened_at: rec.opened_at,
        closed_at: rec.closed_at,
        exit_event_id: rec.exit_event_id,
        last_reconciled_at: rec.last_reconciled_at,
        note: rec.note,
        updated_at: rec.updated_at,
    }
}

fn link_from_tenant(rec: TenantCopyLink) -> CopyLinkRecord {
    CopyLinkRecord {
        position_id: rec.position_id,
        leader: rec.leader,
        mint: rec.mint,
        entry_event_id: rec.entry_event_id,
        entry_signature: rec.entry_signature,
        intent_id: rec.intent_id,
        leader_token_amount: rec.leader_token_amount,
        follower_qty: rec.follower_qty,
        status: rec.status,
        opened_at: rec.opened_at,
        closed_at: rec.closed_at,
        exit_event_id: rec.exit_event_id,
        last_reconciled_at: rec.last_reconciled_at,
        note: rec.note,
        updated_at: rec.updated_at,
    }
}

/// `u64` slot/sequence → the repository's `i64`. A value that does not fit is
/// refused fail-closed (the journal write returns `false`) rather than
/// silently truncated into a wrong ordering cursor.
fn fit_i64(value: u64) -> Option<i64> {
    i64::try_from(value).ok()
}

fn event_to_tenant(
    org: bot_core::tenant::OrganizationId,
    rec: CopyEventRecord,
) -> Option<TenantCopyEvent> {
    Some(TenantCopyEvent {
        organization_id: org,
        event_id: rec.event_id,
        leader: rec.leader,
        signature: rec.signature,
        slot: fit_i64(rec.slot)?,
        mint: rec.mint,
        side: rec.side,
        venue: rec.venue,
        token_amount: rec.token_amount,
        sol_amount: rec.sol_amount,
        source: rec.source,
        source_sequence: fit_i64(rec.source_sequence)?,
        event_at: rec.event_at,
        observed_at: rec.observed_at,
        stage: rec.stage,
        reject_reason: rec.reject_reason,
        detail: rec.detail,
        intent_id: rec.intent_id,
        position_id: rec.position_id,
        created_at: rec.created_at,
        updated_at: rec.updated_at,
    })
}

fn event_from_tenant(rec: TenantCopyEvent) -> CopyEventRecord {
    CopyEventRecord {
        event_id: rec.event_id,
        leader: rec.leader,
        signature: rec.signature,
        slot: rec.slot.max(0) as u64,
        mint: rec.mint,
        side: rec.side,
        venue: rec.venue,
        token_amount: rec.token_amount,
        sol_amount: rec.sol_amount,
        source: rec.source,
        source_sequence: rec.source_sequence.max(0) as u64,
        event_at: rec.event_at,
        observed_at: rec.observed_at,
        stage: rec.stage,
        reject_reason: rec.reject_reason,
        detail: rec.detail,
        intent_id: rec.intent_id,
        position_id: rec.position_id,
        created_at: rec.created_at,
        updated_at: rec.updated_at,
    }
}

#[async_trait]
impl module_copy::recovery::CopyStore for TenantCopyStore {
    async fn upsert_leader(&self, rec: LeaderRecord) -> bool {
        let org = self.write.organization_id();
        let row = leader_to_tenant(org, rec);
        match self.writes.upsert_leader(&self.write, &row).await {
            Ok(()) => true,
            Err(e) => {
                warn!(leader = %row.address, error = %e, "tenant copy leader upsert failed");
                Self::meter_error("tenant_upsert_leader");
                false
            }
        }
    }

    async fn append_leader_event(&self, rec: LeaderEventRecord) -> bool {
        let org = self.write.organization_id();
        let row = leader_event_to_tenant(org, rec);
        match self.writes.append_leader_event(&self.write, &row).await {
            Ok(()) => true,
            Err(e) => {
                warn!(leader = %row.address, event = %row.event, error = %e, "tenant copy leader event append failed");
                Self::meter_error("tenant_append_leader_event");
                false
            }
        }
    }

    async fn load_leaders(&self) -> Option<Vec<LeaderRecord>> {
        match self.reads.leaders(&self.query_scope()).await {
            Ok(rows) => Some(rows.into_iter().map(leader_from_tenant).collect()),
            Err(e) => {
                warn!(error = %e, "tenant copy leader load failed");
                Self::meter_error("tenant_load_leaders");
                None
            }
        }
    }

    async fn record_event(&self, rec: CopyEventRecord) -> bool {
        let org = self.write.organization_id();
        let Some(row) = event_to_tenant(org, rec) else {
            warn!("tenant copy event slot/sequence exceeds i64; journal write refused");
            Self::meter_error("tenant_record_event_range");
            return false;
        };
        match self.events.record(&self.write, &row).await {
            Ok(_) => true,
            Err(e) => {
                warn!(event = %row.event_id, error = %e, "tenant copy event journal failed");
                Self::meter_error("tenant_record_event");
                false
            }
        }
    }

    async fn events_since(
        &self,
        since: DateTime<Utc>,
        limit: usize,
    ) -> Option<Vec<CopyEventRecord>> {
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        match self
            .reads
            .events_since(&self.query_scope(), since, limit)
            .await
        {
            Ok(rows) => Some(rows.into_iter().map(event_from_tenant).collect()),
            Err(e) => {
                warn!(error = %e, "tenant copy event journal read failed");
                Self::meter_error("tenant_events_since");
                None
            }
        }
    }

    async fn upsert_link(&self, rec: CopyLinkRecord) -> bool {
        let org = self.write.organization_id();
        let row = link_to_tenant(org, rec);
        match self.writes.upsert_link(&self.write, &row).await {
            Ok(()) => true,
            Err(e) => {
                warn!(position = %row.position_id, error = %e, "tenant copy link upsert failed");
                Self::meter_error("tenant_upsert_link");
                false
            }
        }
    }

    async fn open_links(&self) -> Option<Vec<CopyLinkRecord>> {
        match self.reads.open_links(&self.query_scope()).await {
            Ok(rows) => Some(rows.into_iter().map(link_from_tenant).collect()),
            Err(e) => {
                warn!(error = %e, "tenant copy link read failed");
                Self::meter_error("tenant_open_links");
                None
            }
        }
    }

    async fn close_link(
        &self,
        position_id: &str,
        status: &str,
        exit_event_id: Option<&str>,
        note: Option<&str>,
    ) -> bool {
        match self
            .writes
            .close_link(&self.write, position_id, status, exit_event_id, note)
            .await
        {
            Ok(changed) => changed,
            Err(e) => {
                warn!(position = %position_id, error = %e, "tenant copy link close failed");
                Self::meter_error("tenant_close_link");
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bot_core::tenant::OrganizationId;

    fn org() -> OrganizationId {
        OrganizationId::from(uuid::Uuid::new_v4())
    }

    fn sample_link() -> CopyLinkRecord {
        let now = Utc::now();
        CopyLinkRecord {
            position_id: "pos-1".into(),
            leader: "leader-wallet".into(),
            mint: "mint-xyz".into(),
            entry_event_id: "evt-1".into(),
            entry_signature: "leader-entry-sig".into(),
            intent_id: Some("intent-1".into()),
            leader_token_amount: 100.0,
            follower_qty: 10.0,
            status: "open".into(),
            opened_at: now,
            closed_at: None,
            exit_event_id: None,
            last_reconciled_at: None,
            note: None,
            updated_at: now,
        }
    }

    fn sample_event() -> CopyEventRecord {
        let now = Utc::now();
        CopyEventRecord {
            event_id: "evt-1".into(),
            leader: "leader-wallet".into(),
            signature: "leader-sig".into(),
            slot: 42,
            mint: "mint-xyz".into(),
            side: "buy".into(),
            venue: "pumpfun".into(),
            token_amount: 100.0,
            sol_amount: 0.5,
            source: "config".into(),
            source_sequence: 7,
            event_at: Some(now),
            observed_at: now,
            stage: "CONFIRMED".into(),
            reject_reason: None,
            detail: None,
            intent_id: Some("intent-1".into()),
            position_id: Some("pos-1".into()),
            created_at: now,
            updated_at: now,
        }
    }

    #[test]
    fn a_link_round_trips_and_is_stamped_with_the_acting_organization() {
        let organization = org();
        let original = sample_link();
        let tenant = link_to_tenant(organization, original.clone());
        assert_eq!(tenant.organization_id, organization);
        assert_eq!(link_from_tenant(tenant), original);
    }

    #[test]
    fn an_event_round_trips_and_is_stamped_with_the_acting_organization() {
        let organization = org();
        let original = sample_event();
        let tenant = event_to_tenant(organization, original.clone()).expect("fits i64");
        assert_eq!(tenant.organization_id, organization);
        assert_eq!(event_from_tenant(tenant), original);
    }

    #[test]
    fn a_slot_or_sequence_beyond_i64_is_refused_not_truncated() {
        assert_eq!(fit_i64(i64::MAX as u64), Some(i64::MAX));
        assert_eq!(fit_i64(u64::MAX), None);

        let mut event = sample_event();
        event.slot = u64::MAX;
        assert!(
            event_to_tenant(org(), event).is_none(),
            "an unrepresentable slot must refuse the journal write, not wrap it"
        );

        let mut event = sample_event();
        event.source_sequence = u64::MAX;
        assert!(
            event_to_tenant(org(), event).is_none(),
            "an unrepresentable source sequence must refuse the journal write"
        );
    }

    #[test]
    fn two_organizations_never_share_a_stamped_row() {
        let a = org();
        let b = org();
        let link = sample_link();
        assert_ne!(
            link_to_tenant(a, link.clone()).organization_id,
            link_to_tenant(b, link).organization_id
        );
    }
}
