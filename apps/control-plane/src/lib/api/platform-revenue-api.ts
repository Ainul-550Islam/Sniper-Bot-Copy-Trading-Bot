/**
 * Platform-operator revenue & fee-review API client.
 *
 * Covers the three platform-scope surfaces (`/api/saas/platform-revenue`,
 * `/api/saas/platform-revenue/export`, `/api/saas/fee-projections/strict`,
 * `/api/saas/builder-fee-review`). These routes authorize with the normal
 * SaaS session BUT refuse any session that is not platform-scope with
 * `403 operator_only` — a tenant session may call them and will honestly be
 * told no. There is no tenant-side fallback and no all-tenant aggregate.
 *
 * Honesty rules this client preserves:
 * - money is integer micros serialized as STRINGS; nothing is parsed into
 *   a JavaScript number past 2^53;
 * - `evidence` is rendered verbatim: `realized` (settled ledger rows),
 *   `projection_only_not_settlement` (strict projections, never settled),
 *   `review_only_not_settled_payout` (observed-fee review, settled: false);
 * - `builder-fee-review` publishes a total only when EVERY fill carries an
 *   exact independent observation; any refusal (409) refuses the whole set.
 */

import { request, requestText, type RequestOptions } from "../api";

export type RevenueMode = "paper" | "simulate" | "live";

export interface RevenueSurfaceTotal {
  surface: string;
  /** Integer micros as a string — never a JavaScript number. */
  fee_micros: string;
  /** Ledger rows behind the total (realized surface only). */
  rows?: number;
}

export interface RevenueTotalsResponse {
  organization_id: string;
  mode: string;
  asset: string;
  evidence: string;
  surfaces: RevenueSurfaceTotal[];
}

export interface StrictProjectionResponse {
  organization_id: string;
  mode: string;
  asset: string;
  evidence: string;
  strict_intent_link: boolean;
  surfaces: RevenueSurfaceTotal[];
}

export interface CsvExportResult {
  body: string;
  contentType: string;
  /** Server-applied row ceiling (x-revenue-row-limit), or null when absent. */
  rowLimit: number | null;
  /** True when the server clamped the requested limit (x-revenue-limit-clamped). */
  limitClamped: boolean;
}

export interface BuilderFeeFill {
  fill_id: string;
  /** Integer micros; sent as a JSON number only after a safe-integer check. */
  notional_micros: number;
  role: "maker" | "taker";
  maker_bps: number;
  taker_bps: number;
  /** Omit only when truly unobserved — a missing observation refuses the whole review. */
  observed_fee_micros?: number;
}

export interface BuilderFeeReviewResponse {
  organization_id: string;
  evidence: string;
  settled: boolean;
  /** Integer micros as a string. */
  review_eligible_fee_micros: string;
  fills: number;
}

function revenueQuery(organizationId: string, mode: RevenueMode, asset?: string): string {
  const params = new URLSearchParams();
  params.set("organization_id", organizationId);
  params.set("mode", mode);
  if (asset !== undefined) params.set("asset", asset);
  return params.toString();
}

/** `GET /api/saas/platform-revenue` — realized totals per surface. */
export async function platformRevenueTotals(
  organizationId: string,
  mode: RevenueMode,
  asset: string,
): Promise<RevenueTotalsResponse> {
  return request<RevenueTotalsResponse>(
    `/api/saas/platform-revenue?${revenueQuery(organizationId, mode, asset)}`,
  );
}

/** `GET /api/saas/platform-revenue/export` — bounded CSV of realized rows. */
export async function platformRevenueCsv(
  organizationId: string,
  mode: RevenueMode,
  limit?: number,
): Promise<CsvExportResult> {
  const params = new URLSearchParams(revenueQuery(organizationId, mode));
  if (limit !== undefined) params.set("limit", String(limit));
  const { body, contentType, headers } = await requestText(
    `/api/saas/platform-revenue/export?${params.toString()}`,
  );
  const rawLimit = headers["x-revenue-row-limit"];
  const parsed = rawLimit === undefined ? Number.NaN : Number.parseInt(rawLimit, 10);
  return {
    body,
    contentType,
    rowLimit: Number.isFinite(parsed) ? parsed : null,
    limitClamped: headers["x-revenue-limit-clamped"] === "true",
  };
}

/** `GET /api/saas/fee-projections/strict` — strict projections, never settlement. */
export async function strictFeeProjections(
  organizationId: string,
  mode: RevenueMode,
  asset: string,
): Promise<StrictProjectionResponse> {
  return request<StrictProjectionResponse>(
    `/api/saas/fee-projections/strict?${revenueQuery(organizationId, mode, asset)}`,
  );
}

/** `POST /api/saas/builder-fee-review` — observed-fee review for one tenant. */
export async function builderFeeReview(
  organizationId: string,
  fills: BuilderFeeFill[],
): Promise<BuilderFeeReviewResponse> {
  const body: BuilderFeeFill[] = fills.map((fill) => {
    for (const [field, value] of [
      ["notional_micros", fill.notional_micros],
      ["maker_bps", fill.maker_bps],
      ["taker_bps", fill.taker_bps],
    ] as const) {
      if (!Number.isSafeInteger(value) || value < 0) {
        throw new Error(`builderFeeReview: ${field} must be a non-negative safe integer`);
      }
    }
    if (fill.observed_fee_micros !== undefined
        && (!Number.isSafeInteger(fill.observed_fee_micros) || fill.observed_fee_micros < 0)) {
      throw new Error("builderFeeReview: observed_fee_micros must be a non-negative safe integer");
    }
    return fill;
  });
  const options: RequestOptions = { method: "POST", body: { fills: body } };
  return request<BuilderFeeReviewResponse>(
    `/api/saas/builder-fee-review?organization_id=${encodeURIComponent(organizationId)}`,
    options,
  );
}
