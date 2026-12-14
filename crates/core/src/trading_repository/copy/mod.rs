//! Tenant-scoped copy trading repositories (PROMPT 3/10 §F36–F40).

pub mod events;
pub mod model;
pub mod policy;
pub mod read;
pub mod write;

pub use events::TenantCopyEventRepo;
pub use model::{TenantCopyEvent, TenantCopyLink, TenantLeader, TenantLeaderEvent};
pub use policy::{
    canonical_policy_json, policy_id_for, PolicyFreeze, TenantCopyPolicy, TenantCopyPolicyStore,
};
pub use read::TenantCopyRead;
pub use write::TenantCopyWrite;
