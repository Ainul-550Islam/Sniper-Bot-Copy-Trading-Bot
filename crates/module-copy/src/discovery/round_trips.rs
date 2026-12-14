//! Observed legs → CLOSED round trips (Part A batch 13). Pure and integer-exact.
//!
//! `scoring` consumes [`RoundTrip`]s but nothing produced them: the discovery
//! refresh job (batch 12) has a `RoundTripSource` seam and no implementation.
//! This module is the missing pure step between "legs we actually observed" and
//! "trips the scorer can score", so a future observer only has to supply legs.
//!
//! It deliberately does NOT read a database or a chain. In particular it does
//! **not** read `copy_events`: that ledger stores `token_amount`/`sol_amount` as
//! `double precision` and is tenant-scoped, so it can neither support exact
//! integer PnL nor be republished into the PUBLIC `leader_stats` table without
//! an explicit decision. See `docs/ROUND-TRIP-PAIRING.md`.
//!
//! Rules, all enforced here rather than left to the caller:
//!
//! * **Integer only.** Quantities are raw base units, money is quote MICROS.
//!   There is no `f64` anywhere in this path.
//! * **No invented entry.** A sell that cannot be covered by observed open
//!   inventory is refused WHOLE — never partially applied, never priced from a
//!   guess. Refusals are returned with their reason, not silently dropped.
//! * **FIFO cost basis, exact conservation.** A partial sell allocates cost
//!   `lot_cost × taken / lot_base` (i128, floored) and leaves the residual cost
//!   on the lot, so value is never created or destroyed by rounding. Only the
//!   cost basis of the units actually sold is charged, which gives the exact
//!   identity `Σ realized − remaining_cost == Σ proceeds − Σ buy_cost`
//!   (and `Σ realized == Σ proceeds − Σ buy_cost` once inventory closes).
//! * **One trip per closing leg**, with `hold_secs` measured from the OLDEST
//!   lot it consumed and `counterparty` carried from the sell so the scorer can
//!   still see a self-transfer.
//! * **A re-delivered leg is not a second leg.** `leg_id` duplicates are
//!   refused as `DuplicateLeg`.
//! * **Open inventory is not a result.** Unsold lots are counted and reported,
//!   never emitted as a trip with an unrealized number.

use chrono::{DateTime, Utc};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

use super::scoring::RoundTrip;

/// Which way the observed leg went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LegSide {
    /// The wallet spent quote to acquire base.
    Buy,
    /// The wallet released base for quote.
    Sell,
}

/// One observed trade leg. Every field is something a source must actually
/// know; nothing here is defaulted into a number.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Leg {
    /// Wallet that traded (base58).
    pub leader: String,
    /// Token mint traded.
    pub mint: String,
    /// Quote asset the micros are denominated in (e.g. `SOL`, `USDC`).
    pub quote_asset: String,
    /// Whether this leg acquired or released base.
    pub side: LegSide,
    /// Base quantity in raw integer units. Must be > 0.
    pub base_raw: i64,
    /// Quote moved, in MICROS: cost for a buy, proceeds for a sell. Fees must
    /// already be included by the source. Must be >= 0.
    pub quote_micros: i64,
    /// When the leg happened, as observed (never arrival time).
    pub ts: DateTime<Utc>,
    /// Counterparty of the leg when known; equal to `leader` means a
    /// self-transfer, which the scorer treats as wash-like.
    pub counterparty: Option<String>,
    /// Venue identity (signature, fill id). Required: it is what makes a
    /// re-delivered leg a duplicate instead of more inventory.
    pub leg_id: String,
}

/// Why a leg could not be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LegRefusal {
    /// No wallet identity — the leg cannot be attributed.
    EmptyLeader,
    /// No mint — inventory would be meaningless.
    EmptyMint,
    /// No quote asset — the micros would have no unit.
    EmptyQuoteAsset,
    /// No venue identity — re-delivery could not be detected.
    EmptyLegId,
    /// Base quantity was zero or negative.
    NonPositiveBase,
    /// Quote amount was negative; cost/proceeds must be non-negative.
    NegativeQuote,
    /// This `leg_id` was already used in the same pass.
    DuplicateLeg,
    /// Not enough observed open inventory to cover this sell.
    SellWithoutInventory,
}

impl LegRefusal {
    /// Stable vocabulary for logs, reports and evidence.
    pub fn as_str(&self) -> &'static str {
        match self {
            LegRefusal::EmptyLeader => "empty_leader",
            LegRefusal::EmptyMint => "empty_mint",
            LegRefusal::EmptyQuoteAsset => "empty_quote_asset",
            LegRefusal::EmptyLegId => "empty_leg_id",
            LegRefusal::NonPositiveBase => "non_positive_base",
            LegRefusal::NegativeQuote => "negative_quote",
            LegRefusal::DuplicateLeg => "duplicate_leg",
            LegRefusal::SellWithoutInventory => "sell_without_inventory",
        }
    }
}

/// A leg that was not used, with its identity and reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefusedLeg {
    /// Venue identity of the leg that was not used.
    pub leg_id: String,
    /// Wallet the leg claimed to belong to.
    pub leader: String,
    /// Why it was refused.
    pub reason: LegRefusal,
}

/// Outcome of one pairing pass.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PairReport {
    /// Closed trips, ordered by close time then leader then leg id.
    pub trips: Vec<RoundTrip>,
    /// Legs that were not used, each with its reason.
    pub refused: Vec<RefusedLeg>,
    /// Lots still holding base after the pass (NOT results).
    pub open_lots: usize,
    /// Base quantity still open, summed over lots.
    pub open_base_raw: i64,
    /// Cost still attached to open lots, in quote micros.
    pub open_cost_micros: i64,
}

impl PairReport {
    /// How many legs were refused for one specific reason.
    pub fn refused_count(&self, reason: LegRefusal) -> usize {
        self.refused.iter().filter(|r| r.reason == reason).count()
    }
}

#[derive(Debug, Clone)]
struct Lot {
    base_remaining: i64,
    cost_remaining: i64,
    opened_at: DateTime<Utc>,
}

type BookKey = (String, String, String);

fn validate(leg: &Leg) -> Result<(), LegRefusal> {
    if leg.leader.trim().is_empty() {
        return Err(LegRefusal::EmptyLeader);
    }
    if leg.mint.trim().is_empty() {
        return Err(LegRefusal::EmptyMint);
    }
    if leg.quote_asset.trim().is_empty() {
        return Err(LegRefusal::EmptyQuoteAsset);
    }
    if leg.leg_id.trim().is_empty() {
        return Err(LegRefusal::EmptyLegId);
    }
    if leg.base_raw <= 0 {
        return Err(LegRefusal::NonPositiveBase);
    }
    if leg.quote_micros < 0 {
        return Err(LegRefusal::NegativeQuote);
    }
    Ok(())
}

/// Cost of `taken` base units out of a lot, floored in i128. Taking the whole
/// lot takes its whole remaining cost, so no rounding residue is stranded.
fn allocate_cost(lot: &Lot, taken: i64) -> i64 {
    if taken >= lot.base_remaining {
        return lot.cost_remaining;
    }
    let num = i128::from(lot.cost_remaining) * i128::from(taken);
    let den = i128::from(lot.base_remaining);
    let cost = num / den;
    // The inputs are validated non-negative and taken < base_remaining, so the
    // quotient is bounded by cost_remaining and fits i64.
    i64::try_from(cost).unwrap_or(lot.cost_remaining)
}

/// Pair observed legs into closed round trips. Deterministic: legs are ordered
/// by `(ts, leg_id)` within each `(leader, mint, quote_asset)` book, so the same
/// input set always produces the same trips regardless of delivery order.
pub fn pair(legs: &[Leg]) -> PairReport {
    let mut report = PairReport::default();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut books: BTreeMap<BookKey, Vec<&Leg>> = BTreeMap::new();

    for leg in legs {
        if let Err(reason) = validate(leg) {
            report.refused.push(RefusedLeg {
                leg_id: leg.leg_id.clone(),
                leader: leg.leader.clone(),
                reason,
            });
            continue;
        }
        if !seen.insert(leg.leg_id.clone()) {
            report.refused.push(RefusedLeg {
                leg_id: leg.leg_id.clone(),
                leader: leg.leader.clone(),
                reason: LegRefusal::DuplicateLeg,
            });
            continue;
        }
        books
            .entry((
                leg.leader.clone(),
                leg.mint.clone(),
                leg.quote_asset.clone(),
            ))
            .or_default()
            .push(leg);
    }

    for ((leader, _mint, quote_asset), mut book) in books {
        book.sort_by(|a, b| a.ts.cmp(&b.ts).then(a.leg_id.cmp(&b.leg_id)));
        let mut lots: VecDeque<Lot> = VecDeque::new();

        for leg in book {
            match leg.side {
                LegSide::Buy => lots.push_back(Lot {
                    base_remaining: leg.base_raw,
                    cost_remaining: leg.quote_micros,
                    opened_at: leg.ts,
                }),
                LegSide::Sell => {
                    let available: i64 = lots.iter().map(|l| l.base_remaining).sum();
                    if available < leg.base_raw {
                        // Refuse the WHOLE sell: no partial application, no
                        // invented entry price, inventory untouched.
                        report.refused.push(RefusedLeg {
                            leg_id: leg.leg_id.clone(),
                            leader: leader.clone(),
                            reason: LegRefusal::SellWithoutInventory,
                        });
                        continue;
                    }

                    let mut remaining = leg.base_raw;
                    let mut cost = 0i64;
                    let mut oldest: Option<DateTime<Utc>> = None;
                    while remaining > 0 {
                        let Some(front) = lots.front_mut() else { break };
                        let taken = remaining.min(front.base_remaining);
                        if oldest.is_none() {
                            oldest = Some(front.opened_at);
                        }
                        let allocated = allocate_cost(front, taken);
                        cost = cost.saturating_add(allocated);
                        front.base_remaining -= taken;
                        front.cost_remaining -= allocated;
                        remaining -= taken;
                        if front.base_remaining == 0 {
                            lots.pop_front();
                        }
                    }

                    let opened = oldest.unwrap_or(leg.ts);
                    let hold = (leg.ts - opened).num_seconds().max(0) as u64;
                    report.trips.push(RoundTrip {
                        leader: leader.clone(),
                        quote_asset: quote_asset.clone(),
                        realized_pnl_micros: leg.quote_micros.saturating_sub(cost),
                        hold_secs: hold,
                        closed_at: leg.ts,
                        counterparty: leg.counterparty.clone(),
                    });
                }
            }
        }

        report.open_lots += lots.len();
        for lot in lots {
            report.open_base_raw = report.open_base_raw.saturating_add(lot.base_remaining);
            report.open_cost_micros = report.open_cost_micros.saturating_add(lot.cost_remaining);
        }
    }

    report.trips.sort_by(|a, b| {
        a.closed_at
            .cmp(&b.closed_at)
            .then(a.leader.cmp(&b.leader))
            .then(a.quote_asset.cmp(&b.quote_asset))
    });
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;

    fn ts(mins: i64) -> DateTime<Utc> {
        Utc::now() - Duration::minutes(mins)
    }

    fn leg(id: &str, side: LegSide, base: i64, quote: i64, mins_ago: i64) -> Leg {
        Leg {
            leader: "LeaderA".into(),
            mint: "MintA".into(),
            quote_asset: "SOL".into(),
            side,
            base_raw: base,
            quote_micros: quote,
            ts: ts(mins_ago),
            counterparty: Some("CounterpartyA".into()),
            leg_id: id.into(),
        }
    }

    #[test]
    fn one_buy_one_sell_is_one_exact_trip() {
        let report = pair(&[
            leg("b1", LegSide::Buy, 1_000, 2_000_000, 120),
            leg("s1", LegSide::Sell, 1_000, 3_000_000, 60),
        ]);
        assert_eq!(report.trips.len(), 1);
        let t = &report.trips[0];
        assert_eq!(t.realized_pnl_micros, 1_000_000);
        assert_eq!(t.hold_secs, 3_600);
        assert_eq!(t.quote_asset, "SOL");
        assert_eq!(t.counterparty.as_deref(), Some("CounterpartyA"));
        assert_eq!(report.open_lots, 0);
        assert!(report.refused.is_empty());
    }

    #[test]
    fn a_loss_is_negative_not_clamped() {
        let report = pair(&[
            leg("b1", LegSide::Buy, 1_000, 5_000_000, 120),
            leg("s1", LegSide::Sell, 1_000, 1_000_000, 60),
        ]);
        assert_eq!(report.trips[0].realized_pnl_micros, -4_000_000);
    }

    #[test]
    fn fifo_spans_lots_and_holds_from_the_oldest() {
        let report = pair(&[
            leg("b1", LegSide::Buy, 1_000, 2_000_000, 180),
            leg("b2", LegSide::Buy, 1_000, 4_000_000, 120),
            leg("s1", LegSide::Sell, 2_000, 9_000_000, 60),
        ]);
        assert_eq!(report.trips.len(), 1);
        // cost = 2_000_000 + 4_000_000; proceeds 9_000_000
        assert_eq!(report.trips[0].realized_pnl_micros, 3_000_000);
        assert_eq!(report.trips[0].hold_secs, 7_200, "oldest lot decides");
        assert_eq!(report.open_lots, 0);
    }

    #[test]
    fn partial_sells_conserve_value_exactly() {
        // One lot: 3 units for 1_000_001 micros — deliberately indivisible.
        let report = pair(&[
            leg("b1", LegSide::Buy, 3, 1_000_001, 180),
            leg("s1", LegSide::Sell, 1, 500_000, 120),
            leg("s2", LegSide::Sell, 1, 500_000, 90),
            leg("s3", LegSide::Sell, 1, 500_000, 60),
        ]);
        assert_eq!(report.trips.len(), 3);
        let realized: i64 = report.trips.iter().map(|t| t.realized_pnl_micros).sum();
        assert_eq!(
            realized,
            1_500_000 - 1_000_001,
            "rounding must neither create nor destroy value"
        );
        assert_eq!(report.open_lots, 0);
        assert_eq!(report.open_cost_micros, 0);
    }

    #[test]
    fn open_inventory_keeps_its_residual_cost_and_is_not_a_trip() {
        let report = pair(&[
            leg("b1", LegSide::Buy, 3, 1_000_001, 180),
            leg("s1", LegSide::Sell, 1, 500_000, 120),
        ]);
        assert_eq!(report.trips.len(), 1);
        assert_eq!(report.open_lots, 1);
        assert_eq!(report.open_base_raw, 2);
        let realized = report.trips[0].realized_pnl_micros;
        assert_eq!(
            realized - report.open_cost_micros,
            500_000 - 1_000_001,
            "realized - remaining cost == proceeds - buy cost"
        );
        assert_eq!(
            realized,
            500_000 - 333_333,
            "only the sold unit's cost basis is charged"
        );
        assert_eq!(report.open_cost_micros, 666_668);
    }

    #[test]
    fn a_sell_without_inventory_is_refused_whole() {
        let report = pair(&[leg("s1", LegSide::Sell, 1_000, 3_000_000, 60)]);
        assert!(report.trips.is_empty());
        assert_eq!(report.refused_count(LegRefusal::SellWithoutInventory), 1);
        assert_eq!(report.open_lots, 0);
    }

    #[test]
    fn an_oversized_sell_is_refused_without_consuming_inventory() {
        let report = pair(&[
            leg("b1", LegSide::Buy, 1_000, 2_000_000, 180),
            leg("s1", LegSide::Sell, 1_500, 9_000_000, 120),
            leg("s2", LegSide::Sell, 1_000, 3_000_000, 60),
        ]);
        assert_eq!(report.refused_count(LegRefusal::SellWithoutInventory), 1);
        assert_eq!(report.trips.len(), 1, "the later valid sell still closes");
        assert_eq!(
            report.trips[0].realized_pnl_micros, 1_000_000,
            "the refused sell must not have eaten the lot"
        );
    }

    #[test]
    fn invalid_legs_are_refused_with_their_reason() {
        let mut zero_base = leg("x1", LegSide::Buy, 0, 1_000, 10);
        zero_base.base_raw = 0;
        let mut negative_quote = leg("x2", LegSide::Buy, 10, -1, 10);
        negative_quote.quote_micros = -1;
        let mut no_leader = leg("x3", LegSide::Buy, 10, 10, 10);
        no_leader.leader = "  ".into();
        let mut no_mint = leg("x4", LegSide::Buy, 10, 10, 10);
        no_mint.mint.clear();
        let mut no_quote = leg("x5", LegSide::Buy, 10, 10, 10);
        no_quote.quote_asset.clear();
        let mut no_id = leg("x6", LegSide::Buy, 10, 10, 10);
        no_id.leg_id.clear();

        let report = pair(&[
            zero_base,
            negative_quote,
            no_leader,
            no_mint,
            no_quote,
            no_id,
        ]);
        assert!(report.trips.is_empty());
        assert_eq!(report.refused.len(), 6);
        for reason in [
            LegRefusal::NonPositiveBase,
            LegRefusal::NegativeQuote,
            LegRefusal::EmptyLeader,
            LegRefusal::EmptyMint,
            LegRefusal::EmptyQuoteAsset,
            LegRefusal::EmptyLegId,
        ] {
            assert_eq!(report.refused_count(reason), 1, "{}", reason.as_str());
        }
    }

    #[test]
    fn a_redelivered_leg_is_not_more_inventory() {
        let buy = leg("b1", LegSide::Buy, 1_000, 2_000_000, 180);
        let report = pair(&[
            buy.clone(),
            buy,
            leg("s1", LegSide::Sell, 1_000, 3_000_000, 60),
        ]);
        assert_eq!(report.refused_count(LegRefusal::DuplicateLeg), 1);
        assert_eq!(report.trips.len(), 1);
        assert_eq!(report.trips[0].realized_pnl_micros, 1_000_000);
        assert_eq!(report.open_lots, 0);
    }

    #[test]
    fn books_never_mix_leader_mint_or_quote_asset() {
        let mut other_mint = leg("b2", LegSide::Buy, 1_000, 2_000_000, 180);
        other_mint.mint = "MintB".into();
        let mut other_leader = leg("b3", LegSide::Buy, 1_000, 2_000_000, 180);
        other_leader.leader = "LeaderB".into();
        let mut other_quote = leg("b4", LegSide::Buy, 1_000, 2_000_000, 180);
        other_quote.quote_asset = "USDC".into();

        let report = pair(&[
            leg("b1", LegSide::Buy, 1_000, 2_000_000, 180),
            other_mint,
            other_leader,
            other_quote,
            leg("s1", LegSide::Sell, 4_000, 9_000_000, 60),
        ]);
        assert!(
            report.trips.is_empty(),
            "a sell may not borrow another book's inventory"
        );
        assert_eq!(report.refused_count(LegRefusal::SellWithoutInventory), 1);
        assert_eq!(report.open_lots, 4);
    }

    #[test]
    fn delivery_order_does_not_change_the_result() {
        let legs = vec![
            leg("s1", LegSide::Sell, 1_000, 3_000_000, 60),
            leg("b1", LegSide::Buy, 1_000, 2_000_000, 180),
        ];
        let forward = pair(&legs);
        let mut reversed = legs.clone();
        reversed.reverse();
        let backward = pair(&reversed);
        assert_eq!(forward.trips, backward.trips);
        assert_eq!(forward.trips.len(), 1);
    }

    #[test]
    fn self_transfer_counterparty_survives_for_the_wash_filter() {
        let mut sell = leg("s1", LegSide::Sell, 1_000, 3_000_000, 60);
        sell.counterparty = Some("LeaderA".into());
        let report = pair(&[leg("b1", LegSide::Buy, 1_000, 2_000_000, 180), sell]);
        assert_eq!(report.trips[0].counterparty.as_deref(), Some("LeaderA"));
    }

    #[test]
    fn trips_are_ordered_by_close_time() {
        let report = pair(&[
            leg("b1", LegSide::Buy, 2_000, 4_000_000, 180),
            leg("s1", LegSide::Sell, 1_000, 3_000_000, 120),
            leg("s2", LegSide::Sell, 1_000, 3_000_000, 60),
        ]);
        assert_eq!(report.trips.len(), 2);
        assert!(report.trips[0].closed_at <= report.trips[1].closed_at);
    }

    #[test]
    fn empty_input_is_an_empty_honest_report() {
        let report = pair(&[]);
        assert_eq!(report, PairReport::default());
    }
}
