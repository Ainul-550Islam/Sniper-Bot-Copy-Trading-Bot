/**
 * New API clients (2026-12-29): crypto settlement, copy discovery/wallets,
 * platform revenue & fee review.
 *
 * These clients are money- and honesty-critical:
 * - amounts are integer micros serialized as strings and never become JS numbers;
 * - client-side guards must REFUSE before any network call (fail closed);
 * - URLs must be built with encoded segments and never leak secrets;
 * - the owner-only `observe` route is deliberately NOT reachable from here.
 */

import { beforeEach, describe, expect, it, vi } from "vitest";

const mocks = vi.hoisted(() => ({
  request: vi.fn(),
  requestText: vi.fn(),
}));

vi.mock("@/lib/api", () => ({
  request: (...args: unknown[]) => mocks.request(...args),
  requestText: (...args: unknown[]) => mocks.requestText(...args),
}));

import {
  createCryptoCheckout,
  listCryptoInvoices,
  getCryptoInvoice,
  cancelCryptoInvoice,
} from "@/lib/api/crypto-billing-api";
import {
  listDiscovery,
  getDiscovery,
  listWallets,
  addWallet,
  updateWallet,
  disableWallet,
  walletActivity,
} from "@/lib/api/copy-data-api";
import {
  platformRevenueTotals,
  platformRevenueCsv,
  strictFeeProjections,
  builderFeeReview,
} from "@/lib/api/platform-revenue-api";

const TWO_POW_53 = Number.MAX_SAFE_INTEGER + 1;

beforeEach(() => {
  mocks.request.mockReset();
  mocks.requestText.mockReset();
});

describe("crypto-billing-api guard rails (fail closed, no network call)", () => {
  it.each([0, -1, 1.5, TWO_POW_53, NaN])("rejects amount_cents=%s", async (v) => {
    await expect(createCryptoCheckout({ amount_cents: v, rate_micros: 100 }))
      .rejects.toThrow("amount_cents");
    expect(mocks.request).not.toHaveBeenCalled();
  });
  it.each([0, -5, 2.5, TWO_POW_53, NaN])("rejects rate_micros=%s", async (v) => {
    await expect(createCryptoCheckout({ amount_cents: 100, rate_micros: v }))
      .rejects.toThrow("rate_micros");
    expect(mocks.request).not.toHaveBeenCalled();
  });
  it("sends the frozen quote as a POST body and returns the invoice", async () => {
    const invoice = { id: "inv-1", status: "awaiting_payment" };
    mocks.request.mockResolvedValue(invoice);
    const out = await createCryptoCheckout({ amount_cents: 100, rate_micros: 1_000_000, invoice_id: "fiat-1" });
    expect(out).toBe(invoice);
    expect(mocks.request).toHaveBeenCalledWith("/api/saas/crypto/checkout", {
      method: "POST",
      body: { amount_cents: 100, rate_micros: 1_000_000, invoice_id: "fiat-1" },
    });
  });
  it("never touches the owner-only observe route", async () => {
    mocks.request.mockResolvedValue({ invoices: [] });
    await listCryptoInvoices();
    for (const call of mocks.request.mock.calls) {
      expect(String(call[0])).not.toContain("observe");
    }
  });
  it("list returns the server invoices array, or [] when absent", async () => {
    mocks.request.mockResolvedValueOnce({ invoices: [{ id: "a" }] });
    await expect(listCryptoInvoices()).resolves.toEqual([{ id: "a" }]);
    mocks.request.mockResolvedValueOnce({});
    await expect(listCryptoInvoices()).resolves.toEqual([]);
  });
  it("URL-encodes invoice ids in get/cancel", async () => {
    mocks.request.mockResolvedValue({});
    await getCryptoInvoice("id/with?chars");
    expect(mocks.request).toHaveBeenLastCalledWith("/api/saas/crypto/invoices/id%2Fwith%3Fchars");
    await cancelCryptoInvoice("id/with?chars");
    expect(mocks.request).toHaveBeenLastCalledWith("/api/saas/crypto/invoices/id%2Fwith%3Fchars/cancel", { method: "POST" });
  });
});

describe("copy-data-api (proposals only, retained rows)", () => {
  it("builds the discovery query; zero/invalid limit is refused client-side", async () => {
    mocks.request.mockResolvedValue({ items: [] });
    await listDiscovery({ window: "30d", methodVersion: "v2", limit: 25 });
    expect(mocks.request).toHaveBeenLastCalledWith(
      "/api/tenant/copy/discovery?window=30d&method_version=v2&limit=25",
    );
    await expect(listDiscovery({ limit: 0 })).rejects.toThrow("limit");
    await expect(listDiscovery({ limit: 1.5 })).rejects.toThrow("limit");
    expect(mocks.request).toHaveBeenCalledTimes(1);
  });
  it("no options → bare discovery URL", async () => {
    mocks.request.mockResolvedValue({ items: [] });
    await listDiscovery();
    expect(mocks.request).toHaveBeenLastCalledWith("/api/tenant/copy/discovery");
  });
  it("encodes the leader in discovery detail", async () => {
    mocks.request.mockResolvedValue({ scorecard: {} });
    await getDiscovery("L2ABC/def?ghi", { window: "7d" });
    expect(mocks.request).toHaveBeenLastCalledWith(
      "/api/tenant/copy/discovery/L2ABC%2Fdef%3Fghi?window=7d",
    );
  });
  it("enabled_only is the only list filter and is opt-in", async () => {
    mocks.request.mockResolvedValue({ items: [] });
    await listWallets();
    expect(mocks.request).toHaveBeenLastCalledWith("/api/tenant/copy/wallets");
    await listWallets({ enabledOnly: true });
    expect(mocks.request).toHaveBeenLastCalledWith("/api/tenant/copy/wallets?enabled_only=true");
  });
  it("addWallet requires a non-blank wallet and POSTs the body", async () => {
    await expect(addWallet({ wallet: "   " })).rejects.toThrow("wallet is required");
    expect(mocks.request).not.toHaveBeenCalled();
    mocks.request.mockResolvedValue({ outcome: "inserted", wallet: {} });
    await addWallet({ wallet: "WALLET", label: "mine" });
    expect(mocks.request).toHaveBeenLastCalledWith("/api/tenant/copy/wallets", {
      method: "POST",
      body: { wallet: "WALLET", label: "mine" },
    });
  });
  it("updateWallet PATCHes; disableWallet DELETEs (row retained server-side)", async () => {
    mocks.request.mockResolvedValue({ wallet: {} });
    await updateWallet("W/1", { enabled: false });
    expect(mocks.request).toHaveBeenLastCalledWith("/api/tenant/copy/wallets/W%2F1", {
      method: "PATCH",
      body: { enabled: false },
    });
    await disableWallet("W/1");
    expect(mocks.request).toHaveBeenLastCalledWith("/api/tenant/copy/wallets/W%2F1", {
      method: "DELETE",
    });
  });
  it("activity passes the limit through encoded and never fabricates fills", async () => {
    mocks.request.mockResolvedValue({ events: [] });
    await walletActivity("W/1", { limit: 50 });
    expect(mocks.request).toHaveBeenLastCalledWith(
      "/api/tenant/copy/wallets/W%2F1/activity?limit=50",
    );
  });
});

describe("platform-revenue-api (evidence-class integrity)", () => {
  it("totals/strict serialize organization_id via URLSearchParams", async () => {
    mocks.request.mockResolvedValue({});
    await platformRevenueTotals("org/slash id", "paper", "SOL");
    const url = String(mocks.request.mock.calls.at(-1)?.[0]);
    expect(url.startsWith("/api/saas/platform-revenue?")).toBe(true);
    expect(url).toContain("organization_id=org%2Fslash+id");
    expect(url).toContain("mode=paper");
    expect(url).toContain("asset=SOL");
    await strictFeeProjections("org/slash id", "live", "USDC");
    expect(String(mocks.request.mock.calls.at(-1)?.[0])).toContain("/api/saas/fee-projections/strict?");
  });
  it("CSV export parses x-revenue-row-limit honestly; absent header → null", async () => {
    mocks.requestText.mockResolvedValueOnce({
      body: "surface,fee_micros\na,1\n",
      contentType: "text/csv",
      headers: { "x-revenue-row-limit": "1000", "x-revenue-limit-clamped": "true" },
    });
    const clamped = await platformRevenueCsv("org-1", "paper", 5000);
    expect(clamped.rowLimit).toBe(1000);
    expect(clamped.limitClamped).toBe(true);
    expect(clamped.body).toContain("fee_micros");
    mocks.requestText.mockResolvedValueOnce({ body: "", contentType: "", headers: {} });
    const bare = await platformRevenueCsv("org-1", "paper");
    expect(bare.rowLimit).toBeNull();
    expect(bare.limitClamped).toBe(false);
  });
  it("builderFeeReview refuses negative / unsafe integers before any network call", async () => {
    const bad = [
      { fill_id: "f", notional_micros: -1, role: "taker" as const, maker_bps: 0, taker_bps: 1 },
      { fill_id: "f", notional_micros: 1, role: "maker" as const, maker_bps: TWO_POW_53, taker_bps: 1 },
      { fill_id: "f", notional_micros: 1, role: "taker" as const, maker_bps: 0, taker_bps: -1 },
    ];
    for (const fill of bad) {
      await expect(builderFeeReview("org-1", [fill])).rejects.toThrow();
    }
    await expect(builderFeeReview("org-1", [
      { fill_id: "f", notional_micros: 1, role: "taker" as const, maker_bps: 0, taker_bps: 0, observed_fee_micros: -5 },
    ])).rejects.toThrow("observed_fee_micros");
    expect(mocks.request).not.toHaveBeenCalled();
  });
  it("builderFeeReview posts encoded org and {fills} body verbatim", async () => {
    mocks.request.mockResolvedValue({ settled: false, fills: 1, evidence: "review_only_not_settled_payout" });
    const fill = { fill_id: "f-1", notional_micros: 123, role: "taker" as const, maker_bps: 4, taker_bps: 9 };
    await builderFeeReview("org/with slash", [fill]);
    const [url, options] = mocks.request.mock.calls.at(-1) ?? [];
    expect(String(url)).toBe("/api/saas/builder-fee-review?organization_id=org%2Fwith%20slash");
    expect(options).toEqual({ method: "POST", body: { fills: [fill] } });
  });
});
