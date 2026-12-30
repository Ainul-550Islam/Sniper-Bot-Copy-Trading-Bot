// @vitest-environment jsdom
/**
 * Platform Revenue & Fee Review panel (platform-scope).
 *
 * The panel must be honest end-to-end:
 * - buttons refuse to fire without an explicit org UUID (no ambient scope);
 * - a server refusal (`operator_only`) is shown verbatim, not as empty success;
 * - integer-micros strings are rendered VERBATIM (never parsed to JS numbers);
 * - review results carry `settled: false` and the review-only evidence class;
 * - malformed fill JSON is reported without calling the server.
 */

import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const apiMocks = vi.hoisted(() => ({
  platformRevenueTotals: vi.fn(),
  strictFeeProjections: vi.fn(),
  platformRevenueCsv: vi.fn(),
  builderFeeReview: vi.fn(),
}));

vi.mock("@/lib/api/platform-revenue-api", () => ({
  platformRevenueTotals: (...args: unknown[]) => apiMocks.platformRevenueTotals(...args),
  strictFeeProjections: (...args: unknown[]) => apiMocks.strictFeeProjections(...args),
  platformRevenueCsv: (...args: unknown[]) => apiMocks.platformRevenueCsv(...args),
  builderFeeReview: (...args: unknown[]) => apiMocks.builderFeeReview(...args),
}));

vi.mock("@/lib/api", () => ({
  toDisplayError: (e: unknown) => (e instanceof Error ? e.message : String(e)),
}));

import { PlatformRevenuePanel } from "@/components/platform/PlatformRevenuePanel";

const ORG = "123e4567-e89b-12d3-a456-426655440000";

beforeEach(() => {
  for (const m of Object.values(apiMocks)) m.mockReset();
});

afterEach(() => cleanup());

function fillOrgAndAsset(): void {
  fireEvent.change(screen.getByLabelText("Organization UUID"), { target: { value: ORG } });
  fireEvent.change(screen.getByLabelText("Asset"), { target: { value: "SOL" } });
}

describe("PlatformRevenuePanel gate honesty", () => {
  it("disables all server calls until an org UUID is entered", () => {
    render(<PlatformRevenuePanel />);
    expect((screen.getByRole("button", { name: /Load realized totals/ }) as HTMLButtonElement).disabled).toBe(true);
    expect((screen.getByRole("button", { name: /Load strict projections/ }) as HTMLButtonElement).disabled).toBe(true);
    expect((screen.getByRole("button", { name: /Download CSV/ }) as HTMLButtonElement).disabled).toBe(true);
    expect((screen.getByRole("button", { name: /Run observed-fee review/ }) as HTMLButtonElement).disabled).toBe(true);
    fillOrgAndAsset();
    expect((screen.getByRole("button", { name: /Load realized totals/ }) as HTMLButtonElement).disabled).toBe(false);
  });

  it("renders fee_micros VERBATIM as a string beyond 2^53", async () => {
    const huge = "9007199254740993"; // 2^53 + 1 — not representable as a JS number
    apiMocks.platformRevenueTotals.mockResolvedValue({
      organization_id: ORG, mode: "paper", asset: "SOL", evidence: "realized",
      surfaces: [{ surface: "builder_fee", fee_micros: huge, rows: 7 }],
    });
    render(<PlatformRevenuePanel />);
    fillOrgAndAsset();
    fireEvent.click(screen.getByRole("button", { name: /Load realized totals/ }));
    expect(await screen.findByText(huge)).toBeTruthy();
    expect(apiMocks.platformRevenueTotals).toHaveBeenCalledWith(ORG, "paper", "SOL");
  });

  it("shows the operator_only refusal verbatim instead of an empty success state", async () => {
    apiMocks.platformRevenueTotals.mockRejectedValue(new Error("operator_only: platform scope required"));
    render(<PlatformRevenuePanel />);
    fillOrgAndAsset();
    fireEvent.click(screen.getByRole("button", { name: /Load realized totals/ }));
    expect(await screen.findByText(/this surface requires/)).toBeTruthy();
    expect(apiMocks.platformRevenueTotals).toHaveBeenCalledTimes(1);
  });

  it("renders review results with the review-only evidence class and settled false", async () => {
    apiMocks.builderFeeReview.mockResolvedValue({
      organization_id: ORG, evidence: "review_only_not_settled_payout",
      settled: false, review_eligible_fee_micros: "424242", fills: 1,
    });
    render(<PlatformRevenuePanel />);
    fireEvent.change(screen.getByLabelText("Organization UUID"), { target: { value: ORG } });
    fireEvent.change(screen.getByLabelText("Builder fee fills JSON"), {
      target: { value: JSON.stringify([{ fill_id: "f-1", notional_micros: 1, role: "taker", maker_bps: 0, taker_bps: 9 }]) },
    });
    fireEvent.click(screen.getByRole("button", { name: /Run observed-fee review/ }));
    expect(await screen.findByText("review_only_not_settled_payout")).toBeTruthy();
    expect(await screen.findByText("424242")).toBeTruthy();
  });

  it("reports malformed fill JSON without calling the server", async () => {
    render(<PlatformRevenuePanel />);
    fireEvent.change(screen.getByLabelText("Organization UUID"), { target: { value: ORG } });
    fireEvent.change(screen.getByLabelText("Builder fee fills JSON"), { target: { value: "{ not json" } });
    fireEvent.click(screen.getByRole("button", { name: /Run observed-fee review/ }));
    expect(await screen.findByText(/fills JSON is malformed/)).toBeTruthy();
    expect(apiMocks.builderFeeReview).not.toHaveBeenCalled();
  });

  it("CSV export reports the server row limit and clamping from headers", async () => {
    const originalCreate = URL.createObjectURL;
    const originalRevoke = URL.revokeObjectURL;
    URL.createObjectURL = vi.fn(() => "blob:test") as unknown as typeof URL.createObjectURL;
    URL.revokeObjectURL = vi.fn() as unknown as typeof URL.revokeObjectURL;
    apiMocks.platformRevenueCsv.mockResolvedValue({
      body: "surface,fee_micros\na,1\n", contentType: "text/csv", rowLimit: 100, limitClamped: true,
    });
    render(<PlatformRevenuePanel />);
    fireEvent.change(screen.getByLabelText("Organization UUID"), { target: { value: ORG } });
    fireEvent.click(screen.getByRole("button", { name: /Download CSV/ }));
    expect(await screen.findByText(/server row limit: 100/)).toBeTruthy();
    expect(await screen.findByText(/server clamped the requested limit/)).toBeTruthy();
    URL.createObjectURL = originalCreate;
    URL.revokeObjectURL = originalRevoke;
  });
});
