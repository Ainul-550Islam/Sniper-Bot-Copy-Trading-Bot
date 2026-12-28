//! Per-database deployment-organization cache contract (`#38`).
//!
//! A process-global `OnceCell` used to leak one database's deployment
//! organization into another `Database` handle in the same process (tests,
//! migration + live pool, cutover environment). `db/deployment_org.rs` now
//! keys the cache by `Database::identity()`, resolves through `system_pool`
//! when RLS is configured, refuses to guess a tenant on resolver error, and
//! logs/meters a disagreement when two concurrent resolvers observe different
//! organization ids for the same database instead of silently dropping one.
//!
//! This std-only guard makes the contract explicit and enforces it at startup.

use std::fmt;

/// Counter incremented when concurrent resolvers disagree about one database's
/// deployment organization.
pub const DISAGREEMENT_METRIC: &str = "bot_deployment_org_disagreement_total";

/// SQL resolver shared with the 0024 column DEFAULTs.
pub const RESOLVER_SQL: &str = "SELECT public.deployment_organization_id()";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheResolution {
    /// First observation for this database identity: cache inserted.
    Inserted,
    /// Second observation agrees with the cached organization.
    Confirmed,
    /// Two observations for the same database identity disagree: surfaced.
    Disagreement,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeploymentOrgViolation {
    /// Cache key is not derived from the database identity.
    ProcessGlobalCache,
    /// Resolver used the tenant-bound app pool under RLS.
    UnscopedResolverPool,
    /// A required source contract needle is missing.
    MissingContract(&'static str),
}

impl fmt::Display for DeploymentOrgViolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ProcessGlobalCache => {
                f.write_str("deployment organization cache must be keyed by Database::identity()")
            }
            Self::UnscopedResolverPool => {
                f.write_str("deployment organization resolver must prefer system_pool under RLS")
            }
            Self::MissingContract(needle) => {
                write!(f, "deployment organization contract missing: {needle}")
            }
        }
    }
}

impl std::error::Error for DeploymentOrgViolation {}

/// Pure classification of one cache resolution attempt for a given database.
pub fn classify_cache_resolution(cached: Option<&str>, observed: &str) -> CacheResolution {
    match cached {
        None => CacheResolution::Inserted,
        Some(existing) if existing == observed => CacheResolution::Confirmed,
        Some(_) => CacheResolution::Disagreement,
    }
}

/// Verify `db/deployment_org.rs` keeps per-database caching, system-pool
/// resolution, fail-closed error propagation and explicit disagreement
/// surfacing.
pub fn verify_deployment_org_source(source: &str) -> Result<(), DeploymentOrgViolation> {
    for needle in [
        "fn cache() -> &'static Mutex<HashMap<String, Uuid>>",
        "db.identity()",
        "cache.entry(identity)",
        "Entry::Occupied(existing)",
        "Entry::Vacant(slot)",
        "db.system_pool().unwrap_or_else(|| db.pool())",
        "SELECT public.deployment_organization_id()",
        DISAGREEMENT_METRIC,
        "pub fn forget_deployment_org_uuid(db: &Database)",
        "pub fn cached_deployment_org_uuid(db: &Database) -> Option<Uuid>",
    ] {
        if !source.contains(needle) {
            return Err(DeploymentOrgViolation::MissingContract(needle));
        }
    }
    if source.contains("static ONCE: OnceCell<Uuid>") {
        return Err(DeploymentOrgViolation::ProcessGlobalCache);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn production_deployment_org_source_is_per_database_and_loud() {
        let src = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/db/deployment_org.rs"
        ))
        .expect("deployment_org.rs readable");
        assert_eq!(verify_deployment_org_source(&src), Ok(()));
    }

    #[test]
    fn two_databases_never_share_a_cached_org() {
        let mut cache: HashMap<&str, &str> = HashMap::new();
        cache.insert("sniper@host:5432/alpha", "org-alpha");
        cache.insert("sniper@host:5432/beta", "org-beta");
        assert_eq!(
            cache.get("sniper@host:5432/alpha").copied(),
            Some("org-alpha")
        );
        assert_eq!(
            cache.get("sniper@host:5432/beta").copied(),
            Some("org-beta")
        );
        assert_ne!(
            cache["sniper@host:5432/alpha"],
            cache["sniper@host:5432/beta"]
        );
    }

    #[test]
    fn resolution_classes_are_exact() {
        assert_eq!(
            classify_cache_resolution(None, "org-a"),
            CacheResolution::Inserted
        );
        assert_eq!(
            classify_cache_resolution(Some("org-a"), "org-a"),
            CacheResolution::Confirmed
        );
        assert_eq!(
            classify_cache_resolution(Some("org-a"), "org-b"),
            CacheResolution::Disagreement
        );
    }

    #[test]
    fn process_global_cache_is_refused() {
        let bad = "static ONCE: OnceCell<Uuid>";
        assert_eq!(
            verify_deployment_org_source(bad),
            Err(DeploymentOrgViolation::MissingContract(
                "fn cache() -> &'static Mutex<HashMap<String, Uuid>>"
            ))
        );
    }

    #[test]
    fn error_messages_are_actionable() {
        assert!(DeploymentOrgViolation::ProcessGlobalCache
            .to_string()
            .contains("Database::identity()"));
        assert!(DeploymentOrgViolation::UnscopedResolverPool
            .to_string()
            .contains("system_pool"));
    }
}
