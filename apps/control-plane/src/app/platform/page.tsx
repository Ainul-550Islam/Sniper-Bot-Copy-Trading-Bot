"use client";

/**
 * Platform Revenue & Fee Review (platform-scope).
 *
 * This page is the honest home for the platform-operator billing surfaces.
 * The server enforces platform scope (platform-admin role AND platform_admin
 * user flag); every panel below degrades to the server's verbatim refusal
 * for any other session. Realized revenue, strict projections and observed
 * fee review are distinct evidence classes and are never presented as
 * settled payouts.
 */

import { AppShell } from "@/components/AppShell";
import { PlatformRevenuePanel } from "@/components/platform/PlatformRevenuePanel";

export default function PlatformRevenuePage() {
  return (
    <AppShell>
      <div className="stack">
        <div>
          <h1>Platform Revenue &amp; Fee Review</h1>
          <p className="muted">
            Platform-scope operator surface for one explicit tenant at a time — realized revenue,
            strict fee projections and observed builder-fee review. Tenant sessions are refused
            with <code>operator_only</code>. Nothing here moves money, posts accounting entries,
            or proves collection.
          </p>
        </div>
        <PlatformRevenuePanel />
      </div>
    </AppShell>
  );
}
