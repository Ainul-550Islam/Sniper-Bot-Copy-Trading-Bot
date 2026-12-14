//! The frozen mirror policy (Part A A033, "freeze policy").
//!
//! A mirror decision is made under a policy: the leader's wallet rule, the
//! module's copy config, the risk envelope and the execution mode. The
//! pipeline already receives config as a per-call snapshot, so a decision
//! cannot drift mid-call — but nothing recorded WHICH policy produced it.
//! After a hot reload the decision was unexplainable, and a replay of the same
//! leader event under a changed policy looked identical to the original.
//!
//! [`CopyPolicySnapshot`] is that record: an immutable, content-addressed
//! document captured from the config the pipeline is about to receive, before
//! it runs. The tenant executor hands it to its sink, which persists it
//! (`copy_policy_artifacts` + `copy_event_policy`, migration 0091) and refuses
//! the mirror when the freeze fails.
//!
//! What is inside, and why:
//!
//! * `leader_rule` — the [`CopyWallet`] that sizes and gates this mirror;
//! * `copy` — the whole [`CopyConfig`] **with `wallets` removed**: other
//!   leaders' rules do not affect this decision, and including them would
//!   change the address every time an unrelated leader is followed (and leak
//!   their configuration into this artifact);
//! * `risk` — the whole [`bot_core::config::RiskConfig`], because the risk
//!   engine receives all of it, not a subset;
//! * `execution` — the mode and the flags that decide whether an order can
//!   actually be broadcast, plus the fee/compute knobs that shape the
//!   transaction.
//!
//! The address is `cpol_` + sha256 of the canonical (sorted-key) JSON, so the
//! same policy always derives the same id and any value change derives a
//! different one. Nothing here evaluates the policy or authorizes a trade.

use bot_core::config::{Config, CopyWallet};
use bot_core::models::ExecutionMode;
use bot_core::trading_repository::copy::policy_id_for;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// One immutable policy capture for one leader.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CopyPolicySnapshot {
    /// `cpol_` + 64 hex — the content address of `policy`.
    pub policy_id: String,
    /// The leader whose rule is inside the document.
    pub leader: String,
    /// Configured execution mode at capture time. The effective mode can
    /// still be downgraded to `Simulate` when live trading is not allowed —
    /// `execution.allow_live_trading` is part of the document, so the pair
    /// determines it.
    pub mode: ExecutionMode,
    /// The canonical decision inputs.
    pub policy: Value,
}

impl CopyPolicySnapshot {
    /// Capture the policy in force for `leader` under `cfg`, or `None` when
    /// the leader is not followed (there is no mirror policy to freeze; the
    /// pipeline will refuse the event as `LEADER_UNKNOWN`).
    pub fn capture(cfg: &Config, leader: &str) -> Option<Self> {
        let rule = cfg
            .copy
            .wallets
            .iter()
            .find(|wallet| wallet.address == leader)?;
        Some(Self::from_rule(cfg, rule))
    }

    /// Capture from an explicit rule (the pipeline's resolved wallet).
    pub fn from_rule(cfg: &Config, rule: &CopyWallet) -> Self {
        let mut copy = cfg.copy.clone();
        // Other leaders' rules are not inputs to THIS decision.
        copy.wallets = Vec::new();
        let policy = json!({
            "leader_rule": rule,
            "copy": copy,
            "risk": cfg.risk,
            "execution": {
                "mode": cfg.execution.mode,
                "allow_live_trading": cfg.execution.allow_live_trading,
                "priority_fee_micro_lamports": cfg.execution.priority_fee_micro_lamports,
                "use_jito": cfg.execution.use_jito,
                "jito_tip_lamports": cfg.execution.jito_tip_lamports,
                "compute_unit_limit": cfg.execution.compute_unit_limit,
            },
        });
        CopyPolicySnapshot {
            policy_id: policy_id_for(&policy),
            leader: rule.address.clone(),
            mode: cfg.execution.mode,
            policy,
        }
    }

    /// The effective slippage this policy would apply, in percent — the
    /// per-wallet override or the module default. Exposed so a caller (and the
    /// tests) can read the decision input back out of the frozen document
    /// instead of re-reading live config.
    pub fn slippage_pct(&self) -> Option<f64> {
        self.policy
            .get("leader_rule")?
            .get("slippage_pct")?
            .as_f64()
    }

    /// The module-default slippage inside the frozen document.
    pub fn default_slippage_pct(&self) -> Option<f64> {
        self.policy.get("copy")?.get("slippage_pct")?.as_f64()
    }

    /// Whether the frozen rule is paused.
    pub fn leader_paused(&self) -> bool {
        self.policy
            .get("leader_rule")
            .and_then(|rule| rule.get("paused"))
            .and_then(Value::as_bool)
            .unwrap_or(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bot_core::config::Config;

    fn cfg_with(leader: &str) -> Config {
        let mut cfg = Config::default();
        cfg.copy.wallets = vec![CopyWallet {
            address: leader.to_string(),
            fixed_sol: Some(0.05),
            slippage_pct: Some(15.0),
            ..Default::default()
        }];
        cfg
    }

    #[test]
    fn an_unfollowed_leader_has_no_policy_to_freeze() {
        let cfg = cfg_with("leader-a");
        assert!(CopyPolicySnapshot::capture(&cfg, "leader-b").is_none());
        assert!(CopyPolicySnapshot::capture(&cfg, "leader-a").is_some());
    }

    #[test]
    fn the_same_policy_captures_to_the_same_address() {
        let cfg = cfg_with("leader-a");
        let first = CopyPolicySnapshot::capture(&cfg, "leader-a").expect("capture");
        let second = CopyPolicySnapshot::capture(&cfg.clone(), "leader-a").expect("capture");
        assert_eq!(first.policy_id, second.policy_id);
        assert_eq!(first, second);
    }

    #[test]
    fn a_policy_change_changes_the_address() {
        let mut cfg = cfg_with("leader-a");
        let before = CopyPolicySnapshot::capture(&cfg, "leader-a").expect("capture");
        cfg.copy.wallets[0].fixed_sol = Some(0.5);
        let after = CopyPolicySnapshot::capture(&cfg, "leader-a").expect("capture");
        assert_ne!(before.policy_id, after.policy_id);

        // A risk change is a policy change too: the engine receives all of it.
        let mut risk_changed = cfg_with("leader-a");
        risk_changed.risk.max_open_positions += 1;
        assert_ne!(
            before.policy_id,
            CopyPolicySnapshot::capture(&risk_changed, "leader-a")
                .expect("capture")
                .policy_id
        );
    }

    #[test]
    fn following_another_leader_does_not_change_this_leaders_policy() {
        let mut cfg = cfg_with("leader-a");
        let before = CopyPolicySnapshot::capture(&cfg, "leader-a").expect("capture");
        cfg.copy.wallets.push(CopyWallet {
            address: "leader-b".to_string(),
            ..Default::default()
        });
        let after = CopyPolicySnapshot::capture(&cfg, "leader-a").expect("capture");
        assert_eq!(
            before.policy_id, after.policy_id,
            "an unrelated leader's rule is not an input to this decision"
        );
        assert!(
            !after.policy.to_string().contains("leader-b"),
            "another leader's configuration must not leak into this artifact"
        );
    }

    #[test]
    fn the_document_carries_the_decision_inputs() {
        let cfg = cfg_with("leader-a");
        let snapshot = CopyPolicySnapshot::capture(&cfg, "leader-a").expect("capture");
        assert_eq!(snapshot.slippage_pct(), Some(15.0));
        assert_eq!(snapshot.default_slippage_pct(), Some(cfg.copy.slippage_pct));
        assert!(!snapshot.leader_paused());
        assert_eq!(
            snapshot.policy["leader_rule"]["fixed_sol"],
            serde_json::json!(0.05)
        );
        assert!(snapshot.policy["risk"].is_object());
        assert_eq!(snapshot.mode, cfg.execution.mode);
    }
}
