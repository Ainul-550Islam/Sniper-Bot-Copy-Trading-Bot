//! A051 — builder revenue from mock-CLOB fills is attributed to each confirmed
//! fill EXACTLY ONCE, and is never presented as money that was posted or paid.
//!
//! # What the subject actually does (and does not do)
//!
//! `module_polymarket::builder_revenue` estimates a builder fee from a matched
//! notional, a liquidity role and the profile's maker/taker rates, and compares
//! that exact rational estimate to an independently reported per-fill fee.
//! `reconcile::compare_builder_fill_fees` does the same for a batch and FAILS
//! CLOSED on a duplicate fill id. Neither posts a ledger entry, queries the
//! venue, verifies settlement, nor proves the operator was paid — the module
//! says so in its own header, and this harness holds it to that.
//!
//! So "revenue posted once" is proved here in the two parts that exist:
//!
//! 1. **Attributed once.** The fills come from the REAL pipeline against the
//!    mock CLOB (signed POST, status polling, durable fill journal), and the
//!    per-fill ids those fills produce are the ids the fee comparison consumes.
//!    A re-polled order, a redelivered venue trade, and a restart replay each
//!    contribute nothing a second time; a duplicated id in the input is an
//!    error rather than an inflated total.
//! 2. **Posted never.** No fill, estimate or comparison is represented as
//!    posted or collected cash: an unobserved fee stays `MissingObservation`,
//!    an out-of-bounds observation is a `Mismatch`, and the only per-fill
//!    artifact the pipeline writes is the fill journal row.
//!
//! Hermetic: mock CLOB/Gamma, test key, memory store. No network, no
//! credentials, no venue account.

mod common;

use std::sync::Arc;

use bot_core::models::ExecutionMode;
use common::*;
use module_polymarket::builder_revenue::{
    BuilderFeeComparison, BuilderFeeRates, BuilderLiquidityRole,
};
use module_polymarket::orders::PolyStage;
use module_polymarket::store::MemoryPolyStore;
use module_polymarket::{compare_builder_fill_fees, BuilderFeeFill};

/// pUSD has six decimals; the journal keeps USD as a float, so the conversion
/// to micros is done once, here, and rounded to the nearest micro-unit.
fn micros(usd: f64) -> u64 {
    (usd * 1_000_000.0).round() as u64
}

/// Lift the DURABLE fill rows into explicitly attributed builder fills.
///
/// The role and the rates are venue facts the caller must establish; the
/// harness supplies them per test rather than letting the subject guess them
/// from buy/sell. `observed` stands in for an independent per-fill report.
fn builder_fills(
    fills: &[bot_core::db::polymarket::PolyFillRecord],
    role: BuilderLiquidityRole,
    rates: BuilderFeeRates,
    observed: Option<u64>,
) -> Vec<BuilderFeeFill> {
    fills
        .iter()
        .map(|f| BuilderFeeFill {
            fill_id: f.fill_id.clone(),
            notional_micros: micros(f.quote_usd),
            role,
            rates,
            observed_fee_micros: observed,
        })
        .collect()
}

/// The estimate total, in micro-units. This is an ESTIMATE of fees attributable
/// to the fills — deliberately not named "revenue" or "collected".
fn estimated_micros(fills: &[BuilderFeeFill]) -> u64 {
    compare_builder_fill_fees(fills)
        .expect("unique fill ids")
        .iter()
        .map(|c| c.estimate.lower_micros)
        .sum()
}

/// A live order resting on the mock CLOB; returns (venue id, order id).
async fn resting_order(
    bot: &module_polymarket::PolyBot,
    cfg: &bot_core::config::PolymarketConfig,
) -> String {
    let sig = signal(decision(), ExecutionMode::Live);
    let out = bot.process_signal(&sig, &market(), &quotes(), cfg).await;
    assert_eq!(out.stage, PolyStage::Resting, "{out:?}");
    out.venue_order_id.expect("derived venue order id")
}

// ---------------------------------------------------------------------------
// Attributed once
// ---------------------------------------------------------------------------

#[tokio::test]
async fn each_confirmed_fill_is_estimated_once_and_repolls_do_not_inflate_it() {
    let venue = mock_venue().await;
    let (state, _oms) = state_with_oms(live_config(&venue));
    let store = Arc::new(MemoryPolyStore::new());
    let bot = live_bot(&state, store.clone()).await;
    let cfg = poly_cfg(&state).await;
    let venue_id = resting_order(&bot, &cfg).await;

    let rates = BuilderFeeRates::new(50, 100).expect("documented rates");

    // Partial: 10 of 25 at 0.40 → 4.00 USD matched.
    venue.set_order(&venue_id, "live", 10.0, 25.0);
    bot.poll_orders_once(&cfg).await.expect("poll");
    let fills = store.fills().await;
    assert_eq!(fills.len(), 1, "one confirmed fill, one row: {fills:?}");
    assert_eq!(micros(fills[0].quote_usd), 4_000_000);
    let partial = builder_fills(&fills, BuilderLiquidityRole::Maker, rates, None);
    assert_eq!(estimated_micros(&partial), 20_000); // 4 USD × 50 bps

    // The same venue answer, twice more. Nothing new was matched, so nothing
    // new may be attributed.
    bot.poll_orders_once(&cfg).await.expect("poll");
    bot.poll_orders_once(&cfg).await.expect("poll");
    let fills = store.fills().await;
    assert_eq!(fills.len(), 1, "a re-poll must not book a second fill");
    let again = builder_fills(&fills, BuilderLiquidityRole::Maker, rates, None);
    assert_eq!(estimated_micros(&again), 20_000);

    // Full fill: the remaining 15 → 6.00 USD. Two fills, two estimates.
    venue.set_order(&venue_id, "matched", 25.0, 25.0);
    bot.poll_orders_once(&cfg).await.expect("poll");
    let fills = store.fills().await;
    assert_eq!(fills.len(), 2);
    let all = builder_fills(&fills, BuilderLiquidityRole::Maker, rates, None);
    assert_eq!(
        estimated_micros(&all),
        50_000,
        "10 USD matched × 50 bps, counted once per fill"
    );
    // Distinct ids: the batch comparison would refuse duplicates outright.
    assert_ne!(all[0].fill_id, all[1].fill_id);

    bot.poll_orders_once(&cfg).await.expect("poll");
    assert_eq!(
        store.fills().await.len(),
        2,
        "terminal order stays terminal"
    );
    assert_eq!(
        estimated_micros(&builder_fills(
            &store.fills().await,
            BuilderLiquidityRole::Maker,
            rates,
            None
        )),
        50_000
    );
}

#[tokio::test]
async fn a_redelivered_match_books_one_fill_and_one_estimate() {
    let venue = mock_venue().await;
    let (state, _oms) = state_with_oms(live_config(&venue));
    let store = Arc::new(MemoryPolyStore::new());
    let bot = live_bot(&state, store.clone()).await;
    let cfg = poly_cfg(&state).await;
    let venue_id = resting_order(&bot, &cfg).await;

    // The venue names the trade. Its id is the fill identity, so the same
    // trade reported by a later poll (or another channel) is the SAME fill.
    venue.set_order_with_trades(&venue_id, "live", 10.0, 25.0, &["venue-trade-1"]);
    bot.poll_orders_once(&cfg).await.expect("poll");
    let fills = store.fills().await;
    assert_eq!(fills.len(), 1);
    // Status polling reports a CUMULATIVE matched size, not a trade id, so the
    // fill identity is the deterministic digest of (venue order, cumulative
    // matched, source): the same delta offered twice collides on purpose.
    let poll_identity = fills[0].fill_id.clone();
    assert!(
        poll_identity.starts_with("pfill_"),
        "a poll delta has no venue trade id: {poll_identity}"
    );
    // When the venue DOES name the trade, that id is the identity instead —
    // the production function, not a harness approximation.
    let tracked = bot.tracked_orders().await;
    assert_eq!(
        tracked[0].fill_id(
            Some("venue-trade-1"),
            module_polymarket::orders::FillSource::Poll
        ),
        "trade:venue-trade-1"
    );

    let rates = BuilderFeeRates::new(50, 100).expect("rates");
    let first = estimated_micros(&builder_fills(
        &fills,
        BuilderLiquidityRole::Taker,
        rates,
        None,
    ));
    assert_eq!(first, 40_000); // 4 USD × 100 bps

    // Redelivery: same trade id, same cumulative matched.
    for _ in 0..3 {
        venue.set_order_with_trades(&venue_id, "live", 10.0, 25.0, &["venue-trade-1"]);
        bot.poll_orders_once(&cfg).await.expect("poll");
    }
    let fills = store.fills().await;
    assert_eq!(fills.len(), 1, "a redelivered trade is not a new fill");
    assert_eq!(
        fills[0].fill_id, poll_identity,
        "the same match must keep the same identity across redeliveries"
    );
    assert_eq!(
        estimated_micros(&builder_fills(
            &fills,
            BuilderLiquidityRole::Taker,
            rates,
            None
        )),
        first,
        "the estimate must not grow with redelivery"
    );
}

#[tokio::test]
async fn a_duplicate_fill_id_fails_closed_rather_than_inflating_the_total() {
    let venue = mock_venue().await;
    let (state, _oms) = state_with_oms(live_config(&venue));
    let store = Arc::new(MemoryPolyStore::new());
    let bot = live_bot(&state, store.clone()).await;
    let cfg = poly_cfg(&state).await;
    let venue_id = resting_order(&bot, &cfg).await;
    venue.set_order(&venue_id, "matched", 25.0, 25.0);
    bot.poll_orders_once(&cfg).await.expect("poll");

    let rates = BuilderFeeRates::new(50, 100).expect("rates");
    let mut batch = builder_fills(
        &store.fills().await,
        BuilderLiquidityRole::Maker,
        rates,
        None,
    );
    assert_eq!(batch.len(), 1);
    let honest = estimated_micros(&batch);
    assert_eq!(honest, 50_000); // 10 USD × 50 bps

    // The same fill offered twice (a replayed feed, a doubled projection).
    batch.push(batch[0].clone());
    let err = compare_builder_fill_fees(&batch).expect_err("duplicate ids must fail closed");
    assert!(
        err.to_string().contains("duplicate"),
        "the refusal must name the duplicate: {err}"
    );

    // An empty id is refused too: an unattributable fill cannot earn revenue.
    let mut anonymous = batch[..1].to_vec();
    anonymous[0].fill_id = "   ".into();
    assert!(compare_builder_fill_fees(&anonymous).is_err());
}

#[tokio::test]
async fn a_restart_replay_does_not_attribute_the_same_fill_again() {
    let venue = mock_venue().await;
    let (state, _oms) = state_with_oms(live_config(&venue));
    let store = Arc::new(MemoryPolyStore::new());
    let bot = live_bot(&state, store.clone()).await;
    let cfg = poly_cfg(&state).await;
    let venue_id = resting_order(&bot, &cfg).await;

    venue.set_order_with_trades(&venue_id, "live", 10.0, 25.0, &["venue-trade-restart"]);
    bot.poll_orders_once(&cfg).await.expect("poll");
    let rates = BuilderFeeRates::new(50, 100).expect("rates");
    let before = store.fills().await;
    assert_eq!(before.len(), 1);
    let counted_before = estimated_micros(&builder_fills(
        &before,
        BuilderLiquidityRole::Maker,
        rates,
        None,
    ));

    // A new process: fresh state, fresh bot, SAME durable journal, and the
    // venue still reports the very same match.
    let (state2, _oms2) = state_with_oms(live_config(&venue));
    let bot2 = live_bot(&state2, store.clone()).await;
    bot2.recover_after_restart().await.expect("recovery");
    let cfg2 = poly_cfg(&state2).await;
    bot2.poll_orders_once(&cfg2)
        .await
        .expect("poll after restart");
    bot2.poll_orders_once(&cfg2)
        .await
        .expect("poll after restart");

    let after = store.fills().await;
    assert_eq!(
        after.len(),
        1,
        "the durable fill journal must stop a second booking: {after:?}"
    );
    assert_eq!(after[0].fill_id, before[0].fill_id);
    assert_eq!(
        estimated_micros(&builder_fills(
            &after,
            BuilderLiquidityRole::Maker,
            rates,
            None
        )),
        counted_before,
        "a restart must not double the attributed estimate"
    );
}

// ---------------------------------------------------------------------------
// Posted never
// ---------------------------------------------------------------------------

#[tokio::test]
async fn an_unobserved_fee_stays_unresolved_and_is_never_called_collected() {
    let venue = mock_venue().await;
    let (state, _oms) = state_with_oms(live_config(&venue));
    let store = Arc::new(MemoryPolyStore::new());
    let bot = live_bot(&state, store.clone()).await;
    let cfg = poly_cfg(&state).await;
    let venue_id = resting_order(&bot, &cfg).await;
    venue.set_order(&venue_id, "matched", 25.0, 25.0);
    bot.poll_orders_once(&cfg).await.expect("poll");

    let rates = BuilderFeeRates::new(50, 100).expect("rates");
    let batch = builder_fills(
        &store.fills().await,
        BuilderLiquidityRole::Maker,
        rates,
        None,
    );
    let comparisons = compare_builder_fill_fees(&batch).expect("unique ids");
    assert_eq!(comparisons.len(), 1);
    assert_eq!(
        comparisons[0].comparison,
        BuilderFeeComparison::MissingObservation,
        "an estimate with no independent report is UNRESOLVED, not revenue"
    );
    // The estimate still carries the exact rational value and both bounds, so
    // nothing is silently rounded into a claim about the venue.
    let est = comparisons[0].estimate;
    assert_eq!(est.numerator, 10_000_000u128 * 50);
    assert_eq!((est.lower_micros, est.upper_micros), (50_000, 50_000));
}

#[tokio::test]
async fn an_observed_fee_outside_the_exact_bounds_is_a_mismatch_not_revenue() {
    let venue = mock_venue().await;
    let (state, _oms) = state_with_oms(live_config(&venue));
    let store = Arc::new(MemoryPolyStore::new());
    let bot = live_bot(&state, store.clone()).await;
    let cfg = poly_cfg(&state).await;
    let venue_id = resting_order(&bot, &cfg).await;
    venue.set_order(&venue_id, "matched", 25.0, 25.0);
    bot.poll_orders_once(&cfg).await.expect("poll");
    let rates = BuilderFeeRates::new(50, 100).expect("rates");
    let fills = store.fills().await;

    // Exactly the estimate: resolved.
    let exact = compare_builder_fill_fees(&builder_fills(
        &fills,
        BuilderLiquidityRole::Maker,
        rates,
        Some(50_000),
    ))
    .expect("unique ids");
    assert_eq!(exact[0].comparison, BuilderFeeComparison::Exact);

    // One micro-unit more than the exact rational value, with no rounding
    // slack available (the estimate is integral): a MISMATCH, not a fee.
    let off = compare_builder_fill_fees(&builder_fills(
        &fills,
        BuilderLiquidityRole::Maker,
        rates,
        Some(50_001),
    ))
    .expect("unique ids");
    assert_eq!(off[0].comparison, BuilderFeeComparison::Mismatch);

    // A sub-micro fill: the bounds are honest about the unknown rounding rule,
    // and neither bound is presented as the venue's answer.
    let tiny = module_polymarket::builder_revenue::estimate_builder_fee(
        5_001,
        BuilderLiquidityRole::Taker,
        BuilderFeeRates::new(1, 1).expect("rates"),
    )
    .expect("estimate");
    assert_eq!((tiny.lower_micros, tiny.upper_micros), (0, 1));
    assert_eq!(
        tiny.compare(Some(1)),
        BuilderFeeComparison::WithinUnverifiedRoundingBounds
    );
    assert_eq!(tiny.compare(Some(2)), BuilderFeeComparison::Mismatch);
}

#[tokio::test]
async fn the_liquidity_role_decides_the_rate_not_the_buy_sell_side() {
    let venue = mock_venue().await;
    let (state, _oms) = state_with_oms(live_config(&venue));
    let store = Arc::new(MemoryPolyStore::new());
    let bot = live_bot(&state, store.clone()).await;
    let cfg = poly_cfg(&state).await;
    let venue_id = resting_order(&bot, &cfg).await;
    venue.set_order(&venue_id, "matched", 25.0, 25.0);
    bot.poll_orders_once(&cfg).await.expect("poll");
    let fills = store.fills().await;
    assert_eq!(fills[0].side, "buy", "the fixture is a BUY");

    let rates = BuilderFeeRates::new(50, 100).expect("rates");
    // A BUY that rested and was matched as a MAKER earns the maker rate.
    let maker = estimated_micros(&builder_fills(
        &fills,
        BuilderLiquidityRole::Maker,
        rates,
        None,
    ));
    // The same BUY taking liquidity earns the taker rate. Direction is not
    // the discriminator, and guessing it from `side` would halve the estimate.
    let taker = estimated_micros(&builder_fills(
        &fills,
        BuilderLiquidityRole::Taker,
        rates,
        None,
    ));
    assert_eq!(maker, 50_000);
    assert_eq!(taker, 100_000);
    assert_ne!(maker, taker);

    // Rates beyond the documented builder-program limits are refused, even
    // when supplied through the public fields rather than `new`.
    assert!(BuilderFeeRates::new(51, 0).is_err());
    assert!(BuilderFeeRates::new(0, 101).is_err());
    let inflated = vec![BuilderFeeFill {
        fill_id: fills[0].fill_id.clone(),
        notional_micros: micros(fills[0].quote_usd),
        role: BuilderLiquidityRole::Taker,
        rates: BuilderFeeRates {
            maker_bps: 0,
            taker_bps: 5_000,
        },
        observed_fee_micros: None,
    }];
    assert!(
        compare_builder_fill_fees(&inflated).is_err(),
        "an out-of-program rate must not produce a revenue estimate"
    );
}

#[tokio::test]
async fn the_fill_path_writes_no_posted_or_collected_revenue_artifact() {
    let venue = mock_venue().await;
    let (state, _oms) = state_with_oms(live_config(&venue));
    let store = Arc::new(MemoryPolyStore::new());
    let bot = live_bot(&state, store.clone()).await;
    let cfg = poly_cfg(&state).await;
    let venue_id = resting_order(&bot, &cfg).await;
    venue.set_order(&venue_id, "matched", 25.0, 25.0);
    bot.poll_orders_once(&cfg).await.expect("poll");

    // A confirmed fill produces exactly one durable fill row and nothing that
    // claims a fee was charged, posted, settled or paid.
    assert_eq!(store.fills().await.len(), 1);
    assert!(
        store.findings().await.is_empty(),
        "a clean fill must not raise a reconciliation finding"
    );
    let actions = audit_actions(&state).await;
    for action in &actions {
        let lower = action.to_ascii_lowercase();
        for forbidden in ["revenue", "payout", "builder_fee_posted", "fee_collected"] {
            assert!(
                !lower.contains(forbidden),
                "the fill path must not emit a posted-revenue artifact: {action}"
            );
        }
    }
    // The venue was never asked about builder fees or payouts: the estimate is
    // local arithmetic over an already-confirmed match, not a settlement claim.
    for capture in venue.captures() {
        let path = capture.path.to_ascii_lowercase();
        assert!(
            !path.contains("builder") && !path.contains("payout") && !path.contains("fee"),
            "no builder-fee/payout endpoint may be called by the fill path: {path}"
        );
    }
}
