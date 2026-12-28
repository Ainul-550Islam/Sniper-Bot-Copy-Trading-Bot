//! Authoritative precedence between a tenant emergency stop and individual
//! module-control overrides (`docs/KNOWN-LIMITATIONS.md` #41).
//!
//! Migration 0036 stores both in ONE table (`tenant_module_controls`) keyed by
//! `(organization_id, module)`. That makes the state model easy to get wrong:
//!
//! * Engaging the global stop must NOT take ownership of an existing
//!   individual pause, or releasing the stop would erase that pause's reason
//!   and actor and silently re-enable a module an operator had paused.
//! * Releasing the global stop must remove ONLY rows the stop itself wrote.
//! * While the stop is engaged, NO per-module enable or override clear may
//!   bypass or delete its row — otherwise one module can resume trading under
//!   an active tenant emergency stop.
//! * Engaging the stop must win over an explicit per-module enable, even on a
//!   different replica that still holds a stale cache.
//!
//! The provenance marker is [`KILL_SWITCH_REASON_TAG`], which
//! `ModuleControlStore::set_trading_kill_switch` attaches to every row it
//! creates. This model is `std`-only so every transition is exercised by real
//! standalone assertions; the durable store uses the same tag and guards its
//! SQL writes so a concurrent replica cannot bypass the rule.

use std::collections::BTreeMap;

/// Prefix that marks a `tenant_module_controls` row as belonging to the
/// tenant emergency stop, never to an individual operator action.
pub const KILL_SWITCH_REASON_TAG: &str = "[tenant-kill-switch] ";

/// One `(organization_id, module)` override row, reduced to the fields that
/// govern precedence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ControlRow {
    pub module: String,
    /// `false` = disabled; `true` = explicitly enabled.
    pub enabled: bool,
    pub reason: String,
}

/// Is this `tenant_module_controls.reason` written by the tenant emergency
/// stop? The durable store uses this on both raw SQL rows and cached rows.
pub fn is_kill_switch_reason(reason: &str) -> bool {
    reason.starts_with(KILL_SWITCH_REASON_TAG)
}

impl ControlRow {
    pub fn is_kill_switch(&self) -> bool {
        is_kill_switch_reason(&self.reason)
    }

    /// A disabled row written by an operator, not by the emergency stop.
    pub fn is_individual_pause(&self) -> bool {
        !self.enabled && !self.is_kill_switch()
    }
}

/// The only legal control transitions for ONE module of ONE tenant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlCommand {
    /// Tenant-wide emergency stop: disable every trading module.
    EngageKillSwitch { reason: &'static str },
    /// Release ONLY the rows written by the emergency stop.
    ReleaseKillSwitch,
    /// Per-module pause by an operator (`apply_override(false, ...)`).
    IndividualPause { reason: &'static str },
    /// Per-module enable by an operator (`apply_override(true, ...)`).
    IndividualEnable { reason: &'static str },
    /// Per-module override removal (`clear_override`).
    ClearOverride,
}

/// Honest result of one transition. `RefusedKillSwitchActive` means the
/// emergency stop owns this row and the caller must release the stop first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlOutcome {
    Applied,
    /// Already in the requested state; no row was rewritten.
    NoOp,
    RefusedKillSwitchActive,
}

/// Deterministic, tenant-local state model for the override table.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ControlTable {
    rows: BTreeMap<String, ControlRow>,
}

impl ControlTable {
    pub fn from_rows(rows: impl IntoIterator<Item = ControlRow>) -> Self {
        let mut table = Self::default();
        for row in rows {
            table.rows.insert(row.module.clone(), row);
        }
        table
    }

    pub fn row(&self, module: &str) -> Option<&ControlRow> {
        self.rows.get(module)
    }

    pub fn rows(&self) -> Vec<ControlRow> {
        self.rows.values().cloned().collect()
    }

    pub fn is_kill_switch_active(&self, trading_modules: &[&str]) -> bool {
        trading_modules
            .iter()
            .any(|m| self.rows.get(*m).is_some_and(|r| r.is_kill_switch()))
    }

    /// Effective state: a disabled override wins; no row means the
    /// entitlement-governed default (enabled).
    pub fn effective_state(&self, module: &str) -> &'static str {
        match self.rows.get(module) {
            Some(row) if !row.enabled => "disabled",
            _ => "enabled",
        }
    }

    /// Apply one command to ONE module. Commands that would overwrite or
    /// remove an emergency-stop row are refused instead of silently bypassing
    /// the tenant's money safety boundary.
    pub fn apply(&mut self, module: &str, command: ControlCommand) -> ControlOutcome {
        let existing = self.rows.get(module).cloned();
        match command {
            ControlCommand::EngageKillSwitch { reason } => {
                if existing.as_ref().is_some_and(|r| r.is_individual_pause()) {
                    // Keep the operator's provenance so release cannot erase it.
                    return ControlOutcome::NoOp;
                }
                if existing
                    .as_ref()
                    .is_some_and(|r| r.is_kill_switch() && !r.enabled)
                {
                    return ControlOutcome::NoOp;
                }
                self.rows.insert(
                    module.to_string(),
                    ControlRow {
                        module: module.to_string(),
                        enabled: false,
                        reason: format!("{KILL_SWITCH_REASON_TAG}{reason}"),
                    },
                );
                ControlOutcome::Applied
            }
            ControlCommand::ReleaseKillSwitch => {
                if existing.as_ref().is_some_and(|r| r.is_kill_switch()) {
                    self.rows.remove(module);
                    ControlOutcome::Applied
                } else {
                    // An operator's own pause (or no row) is left untouched.
                    ControlOutcome::NoOp
                }
            }
            ControlCommand::IndividualPause { reason } => {
                // Never overwrite the kill-switch row's provenance: releasing
                // the stop would then leave this module disabled forever (or
                // worse, re-enable it if a later clear removed the tag).
                if existing.as_ref().is_some_and(|r| r.is_kill_switch()) {
                    return ControlOutcome::RefusedKillSwitchActive;
                }
                if existing.as_ref().is_some_and(|r| r.is_individual_pause()) {
                    return ControlOutcome::NoOp;
                }
                self.rows.insert(
                    module.to_string(),
                    ControlRow {
                        module: module.to_string(),
                        enabled: false,
                        reason: reason.to_string(),
                    },
                );
                ControlOutcome::Applied
            }
            ControlCommand::IndividualEnable { reason } => {
                if existing.as_ref().is_some_and(|r| r.is_kill_switch()) {
                    return ControlOutcome::RefusedKillSwitchActive;
                }
                self.rows.insert(
                    module.to_string(),
                    ControlRow {
                        module: module.to_string(),
                        enabled: true,
                        reason: reason.to_string(),
                    },
                );
                ControlOutcome::Applied
            }
            ControlCommand::ClearOverride => {
                if existing.as_ref().is_some_and(|r| r.is_kill_switch()) {
                    return ControlOutcome::RefusedKillSwitchActive;
                }
                if existing.is_some() {
                    self.rows.remove(module);
                    ControlOutcome::Applied
                } else {
                    ControlOutcome::NoOp
                }
            }
        }
    }

    /// Fail-closed invariants of a well-formed control table, independent of
    /// how many modules a particular operation has touched so far.
    pub fn check_invariants(&self) -> Result<(), &'static str> {
        for row in self.rows.values() {
            if row.module.trim().is_empty() {
                return Err("empty module in control table");
            }
            if row.reason.trim().is_empty() {
                return Err("empty reason in control table");
            }
            if row.is_kill_switch() && row.enabled {
                return Err("kill-switch row must never be enabled");
            }
            if row.is_kill_switch() && row.reason.len() <= KILL_SWITCH_REASON_TAG.len() {
                return Err("kill-switch row must carry a reason");
            }
        }
        Ok(())
    }

    /// Stronger cluster-level check after engaging a tenant-wide stop: every
    /// trading module must actually be disabled.
    pub fn check_stop_disables_trading(
        &self,
        trading_modules: &[&str],
    ) -> Result<(), &'static str> {
        self.check_invariants()?;
        for module in trading_modules {
            if self.effective_state(module) != "disabled" {
                return Err("active kill switch must disable every trading module");
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TRADING: &[&str] = &["sniper", "copy", "polymarket"];

    #[test]
    fn engaging_stop_disables_every_trading_module() {
        let mut table = ControlTable::default();
        for module in TRADING {
            assert_eq!(
                table.apply(
                    module,
                    ControlCommand::EngageKillSwitch {
                        reason: "emergency"
                    }
                ),
                ControlOutcome::Applied
            );
            assert_eq!(table.effective_state(module), "disabled");
            assert!(table.row(module).expect("row").is_kill_switch());
        }
        assert!(table.is_kill_switch_active(TRADING));
        assert_eq!(table.check_stop_disables_trading(TRADING), Ok(()));
    }

    #[test]
    fn individual_pause_provenance_survives_stop_and_release() {
        let mut table = ControlTable::default();
        assert_eq!(
            table.apply(
                "sniper",
                ControlCommand::IndividualPause {
                    reason: "manual: bad signals"
                }
            ),
            ControlOutcome::Applied
        );
        assert_eq!(
            table.apply(
                "sniper",
                ControlCommand::EngageKillSwitch {
                    reason: "emergency"
                }
            ),
            ControlOutcome::NoOp,
            "stop must not take ownership of an individual pause"
        );
        assert_eq!(table.row("sniper").unwrap().reason, "manual: bad signals");
        assert_eq!(
            table.apply("sniper", ControlCommand::ReleaseKillSwitch),
            ControlOutcome::NoOp
        );
        assert_eq!(table.effective_state("sniper"), "disabled");
        assert_eq!(table.row("sniper").unwrap().reason, "manual: bad signals");
        assert_eq!(table.check_invariants(), Ok(()));
    }

    #[test]
    fn release_removes_only_kill_switch_rows() {
        let mut table = ControlTable::default();
        table.apply(
            "sniper",
            ControlCommand::IndividualPause {
                reason: "manual pause",
            },
        );
        for module in TRADING {
            table.apply(
                module,
                ControlCommand::EngageKillSwitch {
                    reason: "emergency",
                },
            );
        }
        assert_eq!(table.check_stop_disables_trading(TRADING), Ok(()));
        for module in TRADING {
            table.apply(module, ControlCommand::ReleaseKillSwitch);
        }
        assert_eq!(table.effective_state("sniper"), "disabled");
        assert!(!table.row("sniper").unwrap().is_kill_switch());
        assert_eq!(table.effective_state("copy"), "enabled");
        assert!(table.row("copy").is_none());
        assert_eq!(table.effective_state("polymarket"), "enabled");
        assert_eq!(table.check_invariants(), Ok(()));
    }

    #[test]
    fn individual_enable_cannot_bypass_active_stop() {
        let mut table = ControlTable::default();
        table.apply(
            "copy",
            ControlCommand::EngageKillSwitch {
                reason: "emergency",
            },
        );
        assert_eq!(
            table.apply(
                "copy",
                ControlCommand::IndividualEnable {
                    reason: "resume copy"
                }
            ),
            ControlOutcome::RefusedKillSwitchActive
        );
        assert_eq!(table.effective_state("copy"), "disabled");
        assert!(table.row("copy").unwrap().is_kill_switch());
        assert_eq!(table.check_invariants(), Ok(()));
    }

    #[test]
    fn clear_override_cannot_delete_active_stop_row() {
        let mut table = ControlTable::default();
        table.apply(
            "polymarket",
            ControlCommand::EngageKillSwitch {
                reason: "emergency",
            },
        );
        assert_eq!(
            table.apply("polymarket", ControlCommand::ClearOverride),
            ControlOutcome::RefusedKillSwitchActive
        );
        assert_eq!(table.effective_state("polymarket"), "disabled");
        assert_eq!(table.check_invariants(), Ok(()));
    }

    #[test]
    fn individual_pause_cannot_overwrite_stop_provenance() {
        let mut table = ControlTable::default();
        table.apply(
            "sniper",
            ControlCommand::EngageKillSwitch {
                reason: "emergency",
            },
        );
        assert_eq!(
            table.apply(
                "sniper",
                ControlCommand::IndividualPause {
                    reason: "operator pause"
                }
            ),
            ControlOutcome::RefusedKillSwitchActive
        );
        assert!(table.row("sniper").unwrap().is_kill_switch());
    }

    #[test]
    fn individual_enable_and_clear_work_after_release() {
        let mut table = ControlTable::default();
        table.apply(
            "copy",
            ControlCommand::EngageKillSwitch {
                reason: "emergency",
            },
        );
        assert_eq!(
            table.apply("copy", ControlCommand::ReleaseKillSwitch),
            ControlOutcome::Applied
        );
        assert_eq!(
            table.apply(
                "copy",
                ControlCommand::IndividualEnable {
                    reason: "operator enable"
                }
            ),
            ControlOutcome::Applied
        );
        assert_eq!(table.effective_state("copy"), "enabled");
        assert_eq!(
            table.apply("copy", ControlCommand::ClearOverride),
            ControlOutcome::Applied
        );
        assert!(table.row("copy").is_none());
        assert_eq!(table.check_invariants(), Ok(()));
    }

    #[test]
    fn engaging_stop_overrides_an_explicit_enable() {
        let mut table = ControlTable::default();
        table.apply(
            "sniper",
            ControlCommand::IndividualEnable {
                reason: "operator enable",
            },
        );
        assert_eq!(
            table.apply(
                "sniper",
                ControlCommand::EngageKillSwitch {
                    reason: "emergency"
                }
            ),
            ControlOutcome::Applied
        );
        assert_eq!(table.effective_state("sniper"), "disabled");
        assert!(table.row("sniper").unwrap().is_kill_switch());
        assert_eq!(table.check_invariants(), Ok(()));
    }

    #[test]
    fn repeated_commands_are_idempotent() {
        let mut table = ControlTable::default();
        assert_eq!(
            table.apply("copy", ControlCommand::ReleaseKillSwitch),
            ControlOutcome::NoOp
        );
        assert_eq!(
            table.apply("copy", ControlCommand::ClearOverride),
            ControlOutcome::NoOp
        );
        assert_eq!(
            table.apply(
                "copy",
                ControlCommand::EngageKillSwitch {
                    reason: "emergency"
                }
            ),
            ControlOutcome::Applied
        );
        assert_eq!(
            table.apply(
                "copy",
                ControlCommand::EngageKillSwitch {
                    reason: "emergency"
                }
            ),
            ControlOutcome::NoOp
        );
        assert_eq!(
            table.apply("copy", ControlCommand::ReleaseKillSwitch),
            ControlOutcome::Applied
        );
        assert_eq!(
            table.apply("copy", ControlCommand::ReleaseKillSwitch),
            ControlOutcome::NoOp
        );
    }

    #[test]
    fn invariants_reject_an_enabled_kill_switch_row() {
        let table = ControlTable::from_rows([ControlRow {
            module: "sniper".into(),
            enabled: true,
            reason: format!("{KILL_SWITCH_REASON_TAG}emergency"),
        }]);
        assert_eq!(
            table.check_invariants(),
            Err("kill-switch row must never be enabled")
        );
    }

    #[test]
    fn partial_stop_fails_the_cluster_level_check() {
        let table = ControlTable::from_rows([ControlRow {
            module: "sniper".into(),
            enabled: false,
            reason: format!("{KILL_SWITCH_REASON_TAG}emergency"),
        }]);
        assert_eq!(table.check_invariants(), Ok(()));
        assert_eq!(
            table.check_stop_disables_trading(TRADING),
            Err("active kill switch must disable every trading module")
        );
    }

    #[test]
    fn tenancy_is_explicit_in_row_identity() {
        // The model operates on one tenant's table; two tenants never share a
        // ControlTable instance, so a release on one cannot touch the other.
        let mut a = ControlTable::default();
        let mut b = ControlTable::default();
        b.apply(
            "sniper",
            ControlCommand::IndividualPause { reason: "b pause" },
        );
        a.apply(
            "sniper",
            ControlCommand::EngageKillSwitch {
                reason: "a emergency",
            },
        );
        a.apply("sniper", ControlCommand::ReleaseKillSwitch);
        assert_eq!(a.effective_state("sniper"), "enabled");
        assert_eq!(b.effective_state("sniper"), "disabled");
        assert_eq!(b.row("sniper").unwrap().reason, "b pause");
    }
}
