//! Associated-token-account pre-warm planner (Part A batch 8).
//!
//! Before a fast buy, the buyer's ATA for the mint should exist so the swap
//! does not fail on a missing token account. This module PLANS the idempotent
//! create-ATA instruction(s); it does not send anything. The instruction is
//! `create_associated_token_account_idempotent`, so pre-warming an ATA that
//! already exists is a no-op on-chain — safe to run speculatively.
//!
//! Pure and offline: it derives addresses and builds instructions only. The
//! executor decides whether/when to include them in a transaction.

use solana_sdk::instruction::Instruction;
use solana_sdk::pubkey::Pubkey;

/// Most ATAs one pre-warm batch will plan (a launch needs one; a basket needs
/// a handful). A larger request is truncated, never unbounded.
pub const MAX_PREWARM_BATCH: usize = 64;

/// Derive the associated token address for `(wallet, mint)` under the default
/// SPL Token program.
pub fn ata_address(wallet: &Pubkey, mint: &Pubkey) -> Pubkey {
    spl_associated_token_account::get_associated_token_address(wallet, mint)
}

/// Derive the associated token address under an explicit token program
/// (e.g. Token-2022).
pub fn ata_address_with_program(wallet: &Pubkey, mint: &Pubkey, token_program: &Pubkey) -> Pubkey {
    spl_associated_token_account::get_associated_token_address_with_program_id(
        wallet,
        mint,
        token_program,
    )
}

/// One pre-warm plan: the derived ATA plus its idempotent create instruction.
#[derive(Debug, Clone)]
pub struct PrewarmPlan {
    /// The wallet that will own the ATA.
    pub wallet: Pubkey,
    /// The token mint.
    pub mint: Pubkey,
    /// The derived associated token address.
    pub ata: Pubkey,
    /// Idempotent create-ATA instruction (no-op if the ATA already exists).
    pub instruction: Instruction,
}

/// Plan one idempotent create-ATA instruction.
///
/// `funder` pays the rent (often the same as `wallet`); `token_program` selects
/// SPL Token vs Token-2022.
pub fn prewarm_plan(
    funder: &Pubkey,
    wallet: &Pubkey,
    mint: &Pubkey,
    token_program: &Pubkey,
) -> PrewarmPlan {
    let ata = ata_address_with_program(wallet, mint, token_program);
    let instruction =
        spl_associated_token_account::instruction::create_associated_token_account_idempotent(
            funder,
            wallet,
            mint,
            token_program,
        );
    PrewarmPlan {
        wallet: *wallet,
        mint: *mint,
        ata,
        instruction,
    }
}

/// Plan a deduplicated batch of pre-warm instructions for `mints`, in first
/// occurrence order, capped at [`MAX_PREWARM_BATCH`]. Duplicate mints collapse
/// to one plan (one ATA per mint).
pub fn prewarm_batch(
    funder: &Pubkey,
    wallet: &Pubkey,
    mints: &[Pubkey],
    token_program: &Pubkey,
) -> Vec<PrewarmPlan> {
    let mut seen: Vec<Pubkey> = Vec::new();
    let mut plans: Vec<PrewarmPlan> = Vec::new();
    for mint in mints {
        if seen.contains(mint) {
            continue;
        }
        seen.push(*mint);
        plans.push(prewarm_plan(funder, wallet, mint, token_program));
        if plans.len() >= MAX_PREWARM_BATCH {
            break;
        }
    }
    plans
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pk(n: u8) -> Pubkey {
        Pubkey::new_from_array([n; 32])
    }

    #[test]
    fn ata_derivation_matches_the_spl_helper() {
        let wallet = pk(3);
        let mint = pk(7);
        assert_eq!(
            ata_address(&wallet, &mint),
            spl_associated_token_account::get_associated_token_address(&wallet, &mint)
        );
        // Derivation is deterministic.
        assert_eq!(ata_address(&wallet, &mint), ata_address(&wallet, &mint));
        // Different mint → different ATA.
        assert_ne!(ata_address(&wallet, &mint), ata_address(&wallet, &pk(8)));
    }

    #[test]
    fn the_plan_targets_the_ata_program_and_derived_address() {
        let funder = pk(1);
        let wallet = pk(3);
        let mint = pk(7);
        let plan = prewarm_plan(&funder, &wallet, &mint, &spl_token::id());
        assert_eq!(plan.ata, ata_address(&wallet, &mint));
        assert_eq!(
            plan.instruction.program_id,
            spl_associated_token_account::id()
        );
        assert_eq!(plan.wallet, wallet);
        assert_eq!(plan.mint, mint);
    }

    #[test]
    fn an_explicit_token_program_changes_the_derivation() {
        let wallet = pk(3);
        let mint = pk(7);
        // A non-default token program (e.g. Token-2022) derives a different
        // ATA; any distinct program id exercises the with-program path.
        let other_program = pk(222);
        let plan = prewarm_plan(&wallet, &wallet, &mint, &other_program);
        assert_eq!(
            plan.ata,
            ata_address_with_program(&wallet, &mint, &other_program)
        );
        assert_ne!(plan.ata, ata_address(&wallet, &mint));
    }

    #[test]
    fn batch_dedups_and_preserves_order() {
        let wallet = pk(3);
        let mints = [pk(7), pk(8), pk(7), pk(9), pk(8)];
        let plans = prewarm_batch(&wallet, &wallet, &mints, &spl_token::id());
        assert_eq!(plans.len(), 3);
        assert_eq!(plans[0].mint, pk(7));
        assert_eq!(plans[1].mint, pk(8));
        assert_eq!(plans[2].mint, pk(9));
    }

    #[test]
    fn batch_is_capped() {
        let wallet = pk(3);
        let mints: Vec<Pubkey> = (0..(MAX_PREWARM_BATCH + 10) as u8).map(pk).collect();
        let plans = prewarm_batch(&wallet, &wallet, &mints, &spl_token::id());
        assert_eq!(plans.len(), MAX_PREWARM_BATCH);
    }
}
