//! GAP 108 — "copy exits assume six decimals".
//!
//! A pump.fun curve mint is 6-decimal by protocol, so 6 is correct THERE. Once
//! the token graduates, the copy module trades an arbitrary SPL mint through
//! the aggregator, and that mint's decimals are whatever the chain says. Three
//! places used to hardcode 6:
//!
//!   * the mark's reference size (`1_000_000` raw treated as "one whole token"),
//!   * the sell sizing (`to_raw_amount(qty, 6)`),
//!   * the quantity booked from a Jupiter buy (`from_raw_amount(raw, 6)`).
//!
//! For a 9-decimal mint the mark is 1000x too small, so the sweeper reads a
//! healthy position as a 99.9% loss and stops it out. These tests drive the
//! real functions against a scripted node and a scripted aggregator — no
//! network, no hand-edited results.

mod common;

use std::sync::Arc;

use solana_sdk::pubkey::Pubkey;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use bot_core::maths;
use solana_kit::consts::{PUMP_PROGRAM_ID, TOKEN_PROGRAM, WSOL_MINT};
use solana_kit::jupiter::Jupiter;

use common::harness::{bonding_curve_bytes, mint_bytes, pump_global_bytes, CurveSpec};
use common::*;

/// Lamports returned per RAW base unit by the scripted aggregator. A linear
/// price keeps the arithmetic exact: one whole token of a `d`-decimal mint is
/// worth `PRICE_PER_RAW * 10^d` lamports.
const PRICE_PER_RAW: u64 = 2;

/// A scripted `GET /quote` that answers `outAmount = amount * PRICE_PER_RAW`.
/// Returns the base URL and a counter of the `amount` values it was asked for,
/// so a test can assert WHICH reference size the caller used.
async fn spawn_mock_jupiter() -> (String, Arc<std::sync::Mutex<Vec<u64>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/quote", listener.local_addr().unwrap());
    let seen: Arc<std::sync::Mutex<Vec<u64>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = seen.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let sink = sink.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                let Ok(n) = sock.read(&mut buf).await else {
                    return;
                };
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let amount = req
                    .split_whitespace()
                    .nth(1)
                    .and_then(|path| path.split('?').nth(1))
                    .and_then(|query| {
                        query.split('&').find_map(|kv| {
                            let (k, v) = kv.split_once('=')?;
                            (k == "amount").then(|| v.parse::<u64>().ok())?
                        })
                    })
                    .unwrap_or(0);
                sink.lock().unwrap().push(amount);
                let out = amount.saturating_mul(PRICE_PER_RAW);
                let body = serde_json::json!({
                    "inputMint": Pubkey::new_unique().to_string(),
                    "inAmount": amount.to_string(),
                    "outputMint": WSOL_MINT.to_string(),
                    "outAmount": out.to_string(),
                    "otherAmountThreshold": out.to_string(),
                    "swapMode": "ExactIn",
                    "slippageBps": 50,
                    "priceImpactPct": "0",
                    "routePlan": [],
                })
                .to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.shutdown().await;
            });
        }
    });
    (url, seen)
}

/// Install a GRADUATED pump token whose SPL mint reports `decimals`.
fn install_graduated(node: &MockNode, mint: Pubkey, decimals: u8) {
    let creator = Pubkey::new_unique();
    node.set_account(
        *solana_kit::consts::PUMP_GLOBAL,
        *PUMP_PROGRAM_ID,
        pump_global_bytes(creator),
    );
    let spec = CurveSpec {
        complete: true,
        ..CurveSpec::fresh()
    };
    node.set_account(
        solana_kit::pump::bonding_curve_pda(&mint),
        *PUMP_PROGRAM_ID,
        bonding_curve_bytes(creator, spec),
    );
    node.set_account(
        mint,
        *TOKEN_PROGRAM,
        mint_bytes(None, None, 1_000_000_000_000_000, decimals),
    );
}

/// The mark of a graduated 9-decimal mint must be the price of ONE WHOLE
/// token, not of 0.001 of one. With the old hardcoded reference the sweeper
/// saw 0.001 SOL where the truth is 1 SOL — a 99.9% "loss" on a flat position.
#[tokio::test]
async fn a_graduated_nine_decimal_mint_is_marked_per_whole_token() {
    let node = Arc::new(MockNode::default());
    let mint = Pubkey::new_unique();
    install_graduated(&node, mint, 9);
    let url = spawn_mock_node(node).await;
    let rpc = mock_rpc(&url);
    let (jup_url, seen) = spawn_mock_jupiter().await;
    let jupiter = Jupiter::with_urls(jup_url.clone(), jup_url);

    let mark = module_copy::exit::mark_price_sol(&rpc, &jupiter, &mint.to_string())
        .await
        .expect("graduated mint marks through the aggregator");

    // One whole 9-decimal token = 1e9 raw, at 2 lamports per raw unit.
    let expected = maths::lamports_to_sol(PRICE_PER_RAW * 1_000_000_000);
    assert_eq!(expected, 2.0, "the fixture is 2 SOL per whole token");
    assert!(
        (mark - expected).abs() < 1e-9,
        "mark must be {expected} SOL per whole token, got {mark} \
         (a 1000x-low mark is the six-decimal assumption)"
    );
    assert_eq!(
        seen.lock().unwrap().as_slice(),
        &[1_000_000_000],
        "the quote must be sized to ONE WHOLE token of this mint"
    );
}

/// Control: a 6-decimal mint keeps exactly the old behaviour, so the fix is
/// not a blanket rescale. Without this, multiplying every mark by 1000 would
/// also pass the test above.
#[tokio::test]
async fn a_six_decimal_mint_mark_is_unchanged() {
    let node = Arc::new(MockNode::default());
    let mint = Pubkey::new_unique();
    install_graduated(&node, mint, 6);
    let url = spawn_mock_node(node).await;
    let rpc = mock_rpc(&url);
    let (jup_url, seen) = spawn_mock_jupiter().await;
    let jupiter = Jupiter::with_urls(jup_url.clone(), jup_url);

    let mark = module_copy::exit::mark_price_sol(&rpc, &jupiter, &mint.to_string())
        .await
        .expect("marks");
    let expected = maths::lamports_to_sol(PRICE_PER_RAW * 1_000_000);
    assert!((mark - expected).abs() < 1e-12, "{mark} vs {expected}");
    assert_eq!(seen.lock().unwrap().as_slice(), &[1_000_000]);
}

/// A mint with FEWER decimals than 6 must not be marked too HIGH either: the
/// old reference quoted 10^6 raw = 10^(6-d) whole tokens, inflating the mark
/// and firing take-profit on a flat position.
#[tokio::test]
async fn a_two_decimal_mint_is_not_marked_ten_thousand_times_too_high() {
    let node = Arc::new(MockNode::default());
    let mint = Pubkey::new_unique();
    install_graduated(&node, mint, 2);
    let url = spawn_mock_node(node).await;
    let rpc = mock_rpc(&url);
    let (jup_url, seen) = spawn_mock_jupiter().await;
    let jupiter = Jupiter::with_urls(jup_url.clone(), jup_url);

    let mark = module_copy::exit::mark_price_sol(&rpc, &jupiter, &mint.to_string())
        .await
        .expect("marks");
    let expected = maths::lamports_to_sol(PRICE_PER_RAW * 100);
    assert!((mark - expected).abs() < 1e-12, "{mark} vs {expected}");
    assert_eq!(seen.lock().unwrap().as_slice(), &[100]);
}

/// While the token is still on the bonding curve the mark is a pure curve
/// read: no aggregator quote at all, and no decimals round trip. The protocol
/// invariant stays untouched.
#[tokio::test]
async fn a_curve_position_is_marked_from_the_curve_without_any_quote() {
    let node = Arc::new(MockNode::default());
    let mint = Pubkey::new_unique();
    let creator = Pubkey::new_unique();
    install_pump_token(&node, mint, creator, CurveSpec::fresh());
    let url = spawn_mock_node(node).await;
    let rpc = mock_rpc(&url);
    let (jup_url, seen) = spawn_mock_jupiter().await;
    let jupiter = Jupiter::with_urls(jup_url.clone(), jup_url);

    let mark = module_copy::exit::mark_price_sol(&rpc, &jupiter, &mint.to_string())
        .await
        .expect("curve spot price");
    assert!(mark.is_finite() && mark > 0.0, "{mark}");
    assert!(
        seen.lock().unwrap().is_empty(),
        "a curve mark must not consult the aggregator"
    );
}

/// The SELL must be sized in the mint's own raw units, not in 6-decimal units.
/// A 2-whole-token position in a 9-decimal mint is 2_000_000_000 raw; the old
/// `to_raw_amount(qty, 6)` asked the aggregator to sell 2_000_000 — 0.1% of the
/// holding — and then booked the position as fully closed.
#[tokio::test]
async fn a_graduated_exit_is_sized_in_the_mints_own_raw_units() {
    use bot_core::models::{ExecutionMode, Position, PositionStatus, TradeSource, Venue};
    use module_copy::recovery::{link_for, CopyStore, MemoryCopyStore};

    let mut cfg = copy_config();
    cfg.copy.mirror_exits = false;
    let mut w = CopyWorld::new(cfg).await;
    // Graduate the world's mint and give it 9 decimals.
    install_graduated(&w.node, w.mint, 9);
    let (jup_url, seen) = spawn_mock_jupiter().await;
    let jupiter = Jupiter::with_urls(jup_url.clone(), jup_url);
    let store = Arc::new(MemoryCopyStore::new());
    let (bot, wallet) = copy_bot(w.state.clone(), mock_rpc(&w.url)).await;
    w.bot = bot.with_jupiter(jupiter).with_copy_store(store.clone());
    w.wallet = wallet;

    // A 2-whole-token holding, opened by us, linked to the leader.
    let mut p = Position::new(
        "p-grad-9dp".into(),
        TradeSource::Copy,
        Venue::Jupiter,
        ExecutionMode::Paper,
        w.mint.to_string(),
        "GRAD".into(),
        "SOL".into(),
    );
    p.apply_buy(2.0, 1.0, 2.0);
    p.status = PositionStatus::Open;
    p.copied_wallet = Some(LEADER.into());
    p.entry_signature = Some(signature(77));
    w.state.upsert_position(p.clone()).await;
    store
        .upsert_link(link_for(
            &p.id,
            LEADER,
            &w.mint.to_string(),
            "ev-entry",
            &signature(77),
            None,
            2.0,
            2.0,
        ))
        .await;

    // The leader sells; we observe it without mirroring, then let the
    // reconciler mirror the exit through the REAL exit path.
    let sell = w.sell(78);
    let _ = w.process(&sell).await;
    let mut cfg = w.state.config_snapshot().await;
    cfg.copy.mirror_exits = true;
    cfg.copy.reconcile_auto_exit = true;
    cfg.sniper.use_jupiter_fallback = true;
    w.reload(cfg.clone()).await;
    seen.lock().unwrap().clear();

    let report = w.bot.reconcile_once(&cfg).await;
    assert!(
        report.findings.iter().any(|f| matches!(
            f.action,
            module_copy::reconcile::ReconAction::MirrorExit { .. }
        )),
        "the reconciler must mirror the leader exit: {:?}",
        report.findings
    );
    let asked = seen.lock().unwrap().clone();
    assert!(
        asked.contains(&2_000_000_000),
        "the sell must be sized as 2 whole 9-decimal tokens (2e9 raw), \
         got {asked:?} — 2_000_000 is the six-decimal assumption"
    );
    assert!(
        !asked.contains(&2_000_000),
        "no 6-decimal sizing may reach the aggregator: {asked:?}"
    );
}
