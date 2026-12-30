/**
 * Copy-trading discovery & wallet-tracker API client.
 *
 * Covers the `/api/tenant/copy/discovery*` scorecards and the
 * `/api/tenant/copy/wallets*` watch list (Part A batches 19/20).
 *
 * Honesty rules this client preserves:
 * - discovery returns PUBLIC realized-PnL scorecards; they are proposals
 *   only — following still goes through the copy configuration, and this
 *   client never enables mirroring;
 * - a watch-list entry records provenance and a replay cursor; it is not a
 *   follow and it spends nothing;
 * - DELETE disables the entry, it does not erase it (the server answers
 *   `retained: true`);
 * - the activity feed is the tenant's own observation history; an empty
 *   list means nothing was observed, never an invented trade;
 * - i64 micros may exceed 2^53; the UI renders them verbatim via String().
 */

import { request } from "../api";

export type StatWindow = "7d" | "30d" | "90d" | "all";

export interface LeaderScorecard {
  leader: string;
  window: string;
  quote_asset: string;
  sample_size: number;
  min_samples: number;
  win_count: number;
  loss_count: number;
  wash_excluded: number;
  /** i64 — may exceed 2^53; treat as opaque and render via String(). */
  realized_pnl_micros: number | string;
  /** i64 — may exceed 2^53; treat as opaque and render via String(). */
  gross_profit_micros: number | string;
  /** i64 — may exceed 2^53; treat as opaque and render via String(). */
  gross_loss_micros: number | string;
  median_hold_secs: number | null;
  eligible: boolean;
  score_bps: number | null;
  method_version: string;
  computed_at: string;
}

export interface DiscoveryResponse {
  organization_id: string;
  window: string;
  method_version: string;
  count: number;
  items: LeaderScorecard[];
  source: string;
  note: string;
}

export interface DiscoveryDetailResponse {
  scorecard: LeaderScorecard;
}

export interface WalletCursor {
  signature: string;
  slot: number;
  at: string;
}

export interface TrackedWallet {
  wallet: string;
  label: string | null;
  enabled: boolean;
  source: string;
  notes: string | null;
  cursor: WalletCursor | null;
  created_at: string;
  updated_at: string;
}

export interface WalletListResponse {
  organization_id: string;
  count: number;
  items: TrackedWallet[];
  source: string;
  note: string;
}

export interface WalletDetailResponse {
  organization_id: string;
  wallet: TrackedWallet;
}

export interface WalletUpsertResponse {
  organization_id: string;
  /** "inserted" for a new watch, "updated" for a refresh of an existing entry. */
  outcome: "inserted" | "updated";
  /** The row's REAL provenance/cursor after the upsert. */
  wallet: TrackedWallet | null;
}

export interface WalletDisableResponse {
  organization_id: string;
  wallet: string;
  enabled: boolean;
  retained: boolean;
  note: string;
}

export interface WalletActivityEvent {
  [key: string]: unknown;
}

export interface WalletActivityResponse {
  organization_id: string;
  wallet: string;
  limit: number;
  count: number;
  events: WalletActivityEvent[];
  lifecycle: WalletActivityEvent[];
  source: string;
  note: string;
}

/** `GET /api/tenant/copy/discovery` — ranked public scorecards (proposals). */
export async function listDiscovery(options: {
  window?: StatWindow;
  methodVersion?: string;
  limit?: number;
} = {}): Promise<DiscoveryResponse> {
  const params = new URLSearchParams();
  if (options.window) params.set("window", options.window);
  if (options.methodVersion) params.set("method_version", options.methodVersion);
  if (options.limit !== undefined) {
    if (!Number.isSafeInteger(options.limit) || options.limit < 1) {
      throw new Error("listDiscovery: limit must be a positive integer");
    }
    params.set("limit", String(options.limit));
  }
  const qs = params.toString();
  const suffix = qs ? "?" + qs : "";
  return request<DiscoveryResponse>("/api/tenant/copy/discovery" + suffix);
}

/** `GET /api/tenant/copy/discovery/{leader}` — one scorecard. */
export async function getDiscovery(leader: string, options: {
  window?: StatWindow;
  methodVersion?: string;
} = {}): Promise<DiscoveryDetailResponse> {
  const params = new URLSearchParams();
  if (options.window) params.set("window", options.window);
  if (options.methodVersion) params.set("method_version", options.methodVersion);
  const qs = params.toString();
  const suffix = qs ? "?" + qs : "";
  return request<DiscoveryDetailResponse>(
    "/api/tenant/copy/discovery/" + encodeURIComponent(leader) + suffix,
  );
}

/** `GET /api/tenant/copy/wallets` — the tenant's watch list. */
export async function listWallets(options: { enabledOnly?: boolean } = {}): Promise<WalletListResponse> {
  const qs = options.enabledOnly ? "?enabled_only=true" : "";
  return request<WalletListResponse>(`/api/tenant/copy/wallets${qs}`);
}

/** `POST /api/tenant/copy/wallets` — add/refresh an entry (provenance: manual). */
export async function addWallet(body: {
  wallet: string;
  label?: string;
  notes?: string;
}): Promise<WalletUpsertResponse> {
  if (!body.wallet.trim()) throw new Error("addWallet: wallet is required");
  return request<WalletUpsertResponse>("/api/tenant/copy/wallets", { method: "POST", body });
}

/** `GET /api/tenant/copy/wallets/{wallet}` — one entry + cursor. */
export async function getWallet(wallet: string): Promise<WalletDetailResponse> {
  return request<WalletDetailResponse>(`/api/tenant/copy/wallets/${encodeURIComponent(wallet)}`);
}

/** `PATCH /api/tenant/copy/wallets/{wallet}` — label / notes / enabled. Never creates a row. */
export async function updateWallet(wallet: string, patch: {
  label?: string | null;
  notes?: string | null;
  enabled?: boolean;
}): Promise<WalletDetailResponse> {
  return request<WalletDetailResponse>(`/api/tenant/copy/wallets/${encodeURIComponent(wallet)}`, {
    method: "PATCH",
    body: patch,
  });
}

/** `DELETE /api/tenant/copy/wallets/{wallet}` — STOP watching (row retained). */
export async function disableWallet(wallet: string): Promise<WalletDisableResponse> {
  return request<WalletDisableResponse>(`/api/tenant/copy/wallets/${encodeURIComponent(wallet)}`, {
    method: "DELETE",
  });
}

/** `GET /api/tenant/copy/wallets/{wallet}/activity` — observed trades (tenant-scoped). */
export async function walletActivity(wallet: string, options: { limit?: number } = {}): Promise<WalletActivityResponse> {
  const suffix = options.limit !== undefined
    ? "?limit=" + encodeURIComponent(String(options.limit))
    : "";
  return request<WalletActivityResponse>(
    "/api/tenant/copy/wallets/" + encodeURIComponent(wallet) + "/activity" + suffix,
  );
}

export const copyDataApi = {
  discovery: { list: listDiscovery, get: getDiscovery },
  wallets: { list: listWallets, add: addWallet, get: getWallet, update: updateWallet, disable: disableWallet, activity: walletActivity },
};
