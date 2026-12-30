"use client";

/**
 * Copy-trading leader discovery — public realized-PnL scorecards.
 *
 * - `GET /api/tenant/copy/discovery` lists the ranked public scorecards for a
 *   window/method. They are PROPOSALS ONLY: enabling a scorecard here never
 *   follows a wallet and never changes the copy configuration.
 * - `GET /api/tenant/copy/discovery/{leader}` reads one scorecard.
 *
 * Honesty rules: scorecards reflect closed round trips only (realized PnL,
 * wash-trade-excluded), are labelled by `method_version`, and may be absent
 * or ineligible — absence is shown as absence, never backfilled. i64 micros
 * are rendered verbatim via String() and never rounded.
 */

import { useCallback, useState } from "react";
import { toDisplayError } from "@/lib/api";
import {
  getDiscovery,
  listDiscovery,
  type DiscoveryResponse,
  type LeaderScorecard,
  type StatWindow,
} from "@/lib/api/copy-data-api";

const WINDOWS: StatWindow[] = ["7d", "30d", "90d", "all"];

function micros(v: number | string): string {
  return String(v);
}

export function CopyDiscoveryPanel() {
  const [window_, setWindow] = useState<StatWindow>("7d");
  const [limit, setLimit] = useState("10");
  const [data, setData] = useState<DiscoveryResponse | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);

  const [leader, setLeader] = useState("");
  const [detail, setDetail] = useState<LeaderScorecard | null>(null);
  const [detailError, setDetailError] = useState<string | null>(null);
  const [detailLoading, setDetailLoading] = useState(false);

  const load = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      const parsed = Number.parseInt(limit, 10);
      setData(await listDiscovery({
        window: window_,
        limit: Number.isSafeInteger(parsed) && parsed >= 1 ? parsed : undefined,
      }));
      setDetail(null);
    } catch (e) {
      setData(null);
      setError(toDisplayError(e));
    } finally {
      setLoading(false);
    }
  }, [window_, limit]);

  const openLeader = async () => {
    const trimmed = leader.trim();
    if (!trimmed) return;
    setDetailLoading(true);
    setDetailError(null);
    setDetail(null);
    try {
      const response = await getDiscovery(trimmed, { window: window_ });
      setDetail(response.scorecard);
    } catch (e) {
      setDetailError(toDisplayError(e));
    } finally {
      setDetailLoading(false);
    }
  };

  return (
    <section className="card" aria-label="Leader discovery scorecards">
      <h2>Leader Discovery (public scorecards)</h2>
      <p className="muted small">
        Ranked public realized-PnL scorecards computed by the server. These are proposals only —
        following a leader still goes through copy configuration, and nothing here enables mirroring
        or spends anything. Scorecards require the configured minimum sample; ineligible or absent
        rows are shown as-is.
      </p>
      <div className="row" style={{ gap: "0.5rem", alignItems: "end", flexWrap: "wrap" }}>
        <label className="small">
          window{" "}
          <select aria-label="Window" value={window_} onChange={(e) => setWindow(e.target.value as StatWindow)}>
            {WINDOWS.map((w) => <option key={w} value={w}>{w}</option>)}
          </select>
        </label>
        <label className="small">
          limit{" "}
          <input aria-label="Limit" inputMode="numeric" value={limit} onChange={(e) => setLimit(e.target.value)} style={{ width: "5rem" }} />
        </label>
        <button type="button" className="btn btn-primary" disabled={loading} onClick={() => void load()}>
          {loading ? "Loading…" : "Load scorecards"}
        </button>
      </div>
      {error && <div className="notice" role="alert" style={{ marginTop: "0.5rem" }}>{error}</div>}
      {data && (
        <div style={{ marginTop: "0.75rem" }}>
          <p className="small muted">source: <code>{data.source}</code> · window: <code>{data.window}</code> · method: <code>{data.method_version}</code> · count: {data.count}</p>
          {data.items.length === 0 ? (
            <p className="muted">No scorecards in this window yet — typically means not enough closed round trips met the minimum sample.</p>
          ) : (
            <table className="table" style={{ width: "100%" }}>
              <thead><tr><th>Leader</th><th>W/L</th><th>Sample</th><th>Realized PnL (micros)</th><th>Score (bps)</th><th>Eligible</th></tr></thead>
              <tbody>
                {data.items.map((s) => (
                  <tr key={`${s.leader}-${s.method_version}`}>
                    <td><code title={s.leader}>{s.leader.length > 16 ? `${s.leader.slice(0, 6)}…${s.leader.slice(-6)}` : s.leader}</code></td>
                    <td>{s.win_count}/{s.loss_count}</td>
                    <td>{s.sample_size} <span className="muted small">(min {s.min_samples})</span></td>
                    <td><code>{micros(s.realized_pnl_micros)}</code></td>
                    <td>{s.score_bps ?? "—"}</td>
                    <td>{s.eligible ? "yes" : "no"}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          )}
          <p className="muted small" style={{ marginTop: "0.25rem" }}>{data.note}</p>
        </div>
      )}

      <div style={{ marginTop: "0.75rem" }}>
        <h3 style={{ marginTop: 0 }}>One scorecard</h3>
        <div className="row" style={{ gap: "0.5rem" }}>
          <input aria-label="Leader address" value={leader} onChange={(e) => setLeader(e.target.value)} placeholder="leader wallet address" style={{ fontFamily: "monospace", minWidth: "20rem" }} />
          <button type="button" className="btn" disabled={detailLoading || !leader.trim()} onClick={() => void openLeader()}>
            {detailLoading ? "Loading…" : "Fetch scorecard"}
          </button>
        </div>
        {detailError && <div className="notice" role="alert" style={{ marginTop: "0.5rem" }}>{detailError}</div>}
        {detail && (
          <table className="table" style={{ width: "100%", marginTop: "0.5rem" }}>
            <tbody>
              {[
                ["leader", detail.leader],
                ["window", detail.window],
                ["method_version", detail.method_version],
                ["computed_at", new Date(detail.computed_at).toLocaleString()],
                ["sample_size", String(detail.sample_size)],
                ["wash_excluded", String(detail.wash_excluded)],
                ["realized_pnl_micros", micros(detail.realized_pnl_micros)],
                ["gross_profit_micros", micros(detail.gross_profit_micros)],
                ["gross_loss_micros", micros(detail.gross_loss_micros)],
                ["median_hold_secs", detail.median_hold_secs == null ? "—" : String(detail.median_hold_secs)],
                ["eligible", String(detail.eligible)],
                ["score_bps", detail.score_bps == null ? "—" : String(detail.score_bps)],
              ].map(([k, v]) => (
                <tr key={k} style={{ borderTop: "1px solid var(--line)" }}>
                  <td style={{ padding: "0.35rem 0.75rem" }}><strong>{k}</strong></td>
                  <td style={{ padding: "0.35rem 0.75rem", fontFamily: "monospace", wordBreak: "break-all" }}>{v}</td>
                </tr>
              ))}
            </tbody>
          </table>
        )}
      </div>
    </section>
  );
}
