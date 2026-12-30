"use client";

/**
 * Platform-scope Revenue & Fee Review panel (platform operators only).
 *
 * Every section below is backed by a live server call made only when the
 * operator asks for it. Honesty rules:
 * - a non-platform session is refused by the server with `operator_only`;
 *   that refusal is shown verbatim, never as an empty success state;
 * - money is integer micros as strings and is rendered verbatim; nothing is
 *   converted to a JavaScript number;
 * - `realized` (ledger), `projection_only_not_settlement` (strict
 *   projections) and `review_only_not_settled_payout` (observed-fee review)
 *   are different evidence classes and are labelled as such — projections
 *   and reviews are never presented as settled revenue or payouts;
 * - the CSV export is bounded by the server's `csv_max_rows` ceiling and
 *   reports the applied limit / clamping from response headers;
 * - the builder-fee review publishes a total only when every fill carries an
 *   exact independent observation; any 409 refusal is shown as a whole-set
 *   refusal, never as a partial number.
 */

import { useState } from "react";
import { toDisplayError } from "@/lib/api";
import {
  builderFeeReview,
  platformRevenueCsv,
  platformRevenueTotals,
  strictFeeProjections,
  type BuilderFeeFill,
  type BuilderFeeReviewResponse,
  type RevenueMode,
  type RevenueTotalsResponse,
  type StrictProjectionResponse,
} from "@/lib/api/platform-revenue-api";

const MODES: RevenueMode[] = ["paper", "simulate", "live"];

const FILL_TEMPLATE = JSON.stringify(
  [
    {
      fill_id: "fill-…",
      notional_micros: 0,
      role: "taker",
      maker_bps: 0,
      taker_bps: 0,
      observed_fee_micros: 0,
    },
  ],
  null,
  2,
);

function isUuid(value: string): boolean {
  return /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i.test(value);
}

function downloadCsv(body: string, fileName: string): void {
  const blob = new Blob([body], { type: "text/csv; charset=utf-8" });
  const url = URL.createObjectURL(blob);
  const anchor = document.createElement("a");
  anchor.href = url;
  anchor.download = fileName;
  anchor.style.display = "none";
  document.body.appendChild(anchor);
  anchor.click();
  document.body.removeChild(anchor);
  URL.revokeObjectURL(url);
}

export function PlatformRevenuePanel() {
  const [organizationId, setOrganizationId] = useState("");
  const [mode, setMode] = useState<RevenueMode>("paper");
  const [asset, setAsset] = useState("");

  const [realized, setRealized] = useState<RevenueTotalsResponse | null>(null);
  const [strict, setStrict] = useState<StrictProjectionResponse | null>(null);
  const [realizedError, setRealizedError] = useState<string | null>(null);
  const [strictError, setStrictError] = useState<string | null>(null);
  const [exportError, setExportError] = useState<string | null>(null);
  const [exportNote, setExportNote] = useState<string | null>(null);

  const [fillsText, setFillsText] = useState("");
  const [review, setReview] = useState<BuilderFeeReviewResponse | null>(null);
  const [reviewError, setReviewError] = useState<string | null>(null);

  const [loading, setLoading] = useState<string | null>(null);

  const orgValid = isUuid(organizationId.trim());
  const assetValid = asset.trim().length > 0;

  const loadRealized = async () => {
    setLoading("realized");
    setRealizedError(null);
    setRealized(null);
    try {
      setRealized(await platformRevenueTotals(organizationId.trim(), mode, asset.trim()));
    } catch (e) {
      setRealizedError(toDisplayError(e));
    } finally {
      setLoading(null);
    }
  };

  const loadStrict = async () => {
    setLoading("strict");
    setStrictError(null);
    setStrict(null);
    try {
      setStrict(await strictFeeProjections(organizationId.trim(), mode, asset.trim()));
    } catch (e) {
      setStrictError(toDisplayError(e));
    } finally {
      setLoading(null);
    }
  };

  const runExport = async () => {
    setLoading("export");
    setExportError(null);
    setExportNote(null);
    try {
      const csv = await platformRevenueCsv(organizationId.trim(), mode);
      downloadCsv(csv.body, `platform-revenue-${organizationId.trim()}-${mode}.csv`);
      const bits = [`downloaded (${csv.contentType || "text/csv"})`];
      if (csv.rowLimit !== null) bits.push(`server row limit: ${csv.rowLimit}`);
      if (csv.limitClamped) bits.push("server clamped the requested limit");
      setExportNote(bits.join(" · "));
    } catch (e) {
      setExportError(toDisplayError(e));
    } finally {
      setLoading(null);
    }
  };

  const runReview = async () => {
    setLoading("review");
    setReviewError(null);
    setReview(null);
    try {
      const parsed: unknown = JSON.parse(fillsText);
      if (!Array.isArray(parsed) || parsed.length === 0) {
        throw new Error("fills must be a non-empty JSON array");
      }
      const fills = parsed as BuilderFeeFill[];
      setReview(await builderFeeReview(organizationId.trim(), fills));
    } catch (e) {
      setReviewError(e instanceof SyntaxError ? `fills JSON is malformed: ${e.message}` : toDisplayError(e));
    } finally {
      setLoading(null);
    }
  };

  const renderRefusal = (raw: string | null) =>
    raw?.includes("operator_only") ? (
      <p className="muted">
        The server refused this session with <code>operator_only</code>: this surface requires a
        platform-scope operator (platform-admin role and flag), not a tenant session.
      </p>
    ) : null;

  return (
    <div className="stack">
      <section className="card" aria-label="Platform scope notice">
        <h2>Platform scope required</h2>
        <p className="muted small">
          These surfaces are platform-operator only. A tenant session is refused with{" "}
          <code>operator_only</code>; the refusal is shown verbatim rather than hidden.
          Amounts are integer micros rendered as strings. Figures are labelled by evidence class:
          realized ledger, strict projection, or observed-fee review — never interchanged.
        </p>
        <div className="row" style={{ gap: "0.75rem", flexWrap: "wrap", marginTop: "0.75rem" }}>
          <label className="small">
            organization_id (UUID){" "}
            <input
              aria-label="Organization UUID"
              value={organizationId}
              onChange={(e) => setOrganizationId(e.target.value)}
              placeholder="00000000-0000-0000-0000-000000000000"
              style={{ fontFamily: "monospace", minWidth: "22rem" }}
            />
          </label>
          <label className="small">
            mode{" "}
            <select aria-label="Mode" value={mode} onChange={(e) => setMode(e.target.value as RevenueMode)}>
              {MODES.map((m) => (
                <option key={m} value={m}>{m}</option>
              ))}
            </select>
          </label>
          <label className="small">
            asset{" "}
            <input
              aria-label="Asset"
              value={asset}
              onChange={(e) => setAsset(e.target.value)}
              placeholder="e.g. SOL, USDC"
              style={{ width: "8rem" }}
            />
          </label>
        </div>
        {!orgValid && <p className="muted small">Enter an explicit tenant UUID — there is no all-tenant view.</p>}
      </section>

      <section className="card" aria-label="Realized platform revenue">
        <h2>Realized revenue (per surface)</h2>
        <p className="muted small">
          Evidence class <code>realized</code>: ledger rows, labelled by mode. Paper rows are never presented as live money.
        </p>
        <button type="button" className="btn btn-primary" disabled={!orgValid || !assetValid || loading === "realized"} onClick={() => void loadRealized()}>
          {loading === "realized" ? "Loading…" : "Load realized totals"}
        </button>
        {realizedError && <div className="notice" role="alert" style={{ marginTop: "0.5rem" }}>{realizedError}{renderRefusal(realizedError)}</div>}
        {realized && (
          <div style={{ marginTop: "0.75rem" }}>
            <p className="small">evidence: <code>{realized.evidence}</code> · mode: <code>{realized.mode}</code> · asset: <code>{realized.asset}</code></p>
            {realized.surfaces.length === 0 ? (
              <p className="muted">No realized rows for this scope.</p>
            ) : (
              <table className="table" style={{ width: "100%" }}>
                <thead><tr><th>Surface</th><th>fee_micros</th><th>rows</th></tr></thead>
                <tbody>
                  {realized.surfaces.map((s) => (
                    <tr key={s.surface}>
                      <td>{s.surface}</td>
                      <td><code>{s.fee_micros}</code></td>
                      <td>{s.rows ?? "—"}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            )}
          </div>
        )}
      </section>

      <section className="card" aria-label="Strict fee projections">
        <h2>Strict fee projections (per surface)</h2>
        <p className="muted small">
          Evidence class <code>projection_only_not_settlement</code>: projections, never settled revenue or cash receipts.
          One legacy unlinked row in scope refuses the whole scope (409) — there is no partial total.
        </p>
        <button type="button" className="btn" disabled={!orgValid || !assetValid || loading === "strict"} onClick={() => void loadStrict()}>
          {loading === "strict" ? "Loading…" : "Load strict projections"}
        </button>
        {strictError && <div className="notice" role="alert" style={{ marginTop: "0.5rem" }}>{strictError}{renderRefusal(strictError)}</div>}
        {strict && (
          <div style={{ marginTop: "0.75rem" }}>
            <p className="small">evidence: <code>{strict.evidence}</code> · strict_intent_link: <code>{String(strict.strict_intent_link)}</code></p>
            {strict.surfaces.length === 0 ? (
              <p className="muted">Scope passed the strict gate with no rows — zeroed surfaces, never a guessed figure.</p>
            ) : (
              <table className="table" style={{ width: "100%" }}>
                <thead><tr><th>Surface</th><th>fee_micros (projection)</th></tr></thead>
                <tbody>
                  {strict.surfaces.map((s) => (
                    <tr key={s.surface}><td>{s.surface}</td><td><code>{s.fee_micros}</code></td></tr>
                  ))}
                </tbody>
              </table>
            )}
          </div>
        )}
      </section>

      <section className="card" aria-label="Realized revenue CSV export">
        <h2>Realized revenue CSV export</h2>
        <p className="muted small">
          Bounded by the server&apos;s <code>csv_max_rows</code> ceiling (0 refuses the export). The applied limit and
          clamping are reported from the response headers. CSV is formula-defanged server-side.
        </p>
        <button type="button" className="btn" disabled={!orgValid || loading === "export"} onClick={() => void runExport()}>
          {loading === "export" ? "Exporting…" : "Download CSV"}
        </button>
        {exportNote && <p className="small" style={{ marginTop: "0.5rem", color: "var(--ok)" }}>{exportNote}</p>}
        {exportError && <div className="notice" role="alert" style={{ marginTop: "0.5rem" }}>{exportError}{renderRefusal(exportError)}</div>}
      </section>

      <section className="card" aria-label="Observed builder fee review">
        <h2>Observed builder fee review</h2>
        <p className="muted small">
          Evidence class <code>review_only_not_settled_payout</code>, <code>settled: false</code>. Publishes a review-eligible total only when
          EVERY fill carries an exact independent observation; any missing observation, unverified rounding, mismatch,
          duplicate/empty fill id or overflow refuses the whole set with 409. This does not fetch a payout, post an
          accounting entry or prove collection.
        </p>
        <label className="small" htmlFor="builder-fills">fills (JSON array)</label>
        <textarea
          id="builder-fills"
          aria-label="Builder fee fills JSON"
          value={fillsText}
          onChange={(e) => setFillsText(e.target.value)}
          placeholder={FILL_TEMPLATE}
          rows={10}
          style={{ width: "100%", fontFamily: "monospace" }}
        />
        <button type="button" className="btn btn-primary" style={{ marginTop: "0.5rem" }} disabled={!orgValid || !fillsText.trim() || loading === "review"} onClick={() => void runReview()}>
          {loading === "review" ? "Reviewing…" : "Run observed-fee review"}
        </button>
        {reviewError && <div className="notice" role="alert" style={{ marginTop: "0.5rem" }}>{reviewError}{renderRefusal(reviewError)}</div>}
        {review && (
          <div style={{ marginTop: "0.75rem" }}>
            <p className="small">evidence: <code>{review.evidence}</code> · settled: <code>{String(review.settled)}</code> · fills: <code>{review.fills}</code></p>
            <p>review_eligible_fee_micros: <code>{review.review_eligible_fee_micros}</code></p>
            <p className="muted small">Review output only — not a settlement, not a payout, not proof of collection.</p>
          </div>
        )}
      </section>
    </div>
  );
}
