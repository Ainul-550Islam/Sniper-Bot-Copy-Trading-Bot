// @vitest-environment jsdom
/** Smoke: /platform composes the AppShell + the honest panel with no fake data. */

import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

vi.mock("@/components/AppShell", () => ({
  AppShell: ({ children }: { children: React.ReactNode }) => <>{children}</>,
}));

import PlatformRevenuePage from "@/app/platform/page";

afterEach(() => cleanup());

describe("/platform page", () => {
  it("renders the platform-scope heading and the operator_only honesty note", () => {
    render(<PlatformRevenuePage />);
    expect(screen.getByRole("heading", { name: /Platform Revenue/ })).toBeTruthy();
    expect(screen.getAllByText(/operator_only/).length).toBeGreaterThan(0);
    expect(screen.getByText(/Nothing here moves money/)).toBeTruthy();
  });
});
