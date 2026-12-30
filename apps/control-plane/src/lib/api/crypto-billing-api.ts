/**
 * Crypto (on-chain) SaaS settlement API client.
 *
 * Covers `POST /api/saas/crypto/checkout`, `GET /api/saas/crypto/invoices`,
 * `GET /api/saas/crypto/invoices/{id}` and `POST /api/saas/crypto/invoices/{id}/cancel`.
 *
 * NOT covered, deliberately: `POST /api/saas/crypto/invoices/{id}/observe` —
 * that route is the owner-only LIVE settlement intake gated behind the
 * server's `live_env` opt-in. It is intentionally not wired into this UI;
 * the UI_EXEMPT entry in scripts/check-routes-vs-ui.sh documents why.
 *
 * Amounts are INTEGER raw units serialized as STRINGS (a JavaScript client
 * cannot round them past 2^53). Nothing here fabricates a chain observation
 * or a quote; inputs are the caller's frozen quote, re-validated server-side.
 */

import { request } from "../api";

export interface CryptoInvoice {
  id: string;
  organization_id: string;
  invoice_id: string | null;
  checkout_session_id: string | null;
  chain: string;
  asset: string;
  asset_mint: string;
  decimals: number;
  pay_to: string;
  /** Integer raw units as a string. */
  amount_raw: string;
  /** Integer raw units as a string. */
  amount_received_raw: string;
  reference: string;
  status: string;
  required_confirmations: number;
  observed_confirmations: number;
  tx_signature: string | null;
  /** Frozen rate (fiat cents per whole asset ×1e6) as a string, or null. */
  rate_micros: string | null;
  rate_source: string | null;
  expires_at: string;
  detected_at: string | null;
  confirmed_at: string | null;
  created_at: string;
  updated_at: string;
}

export interface CryptoInvoiceListResponse {
  organization_id: string;
  invoices: CryptoInvoice[];
  count: number;
}

export interface CryptoCheckoutRequest {
  /** Fiat amount in integer cents. */
  amount_cents: number;
  /** Frozen rate: fiat cents per whole asset ×1e6. */
  rate_micros: number;
  /** Optional link to an existing fiat invoice. */
  invoice_id?: string;
}

/** `POST /api/saas/crypto/checkout` — frozen quote → awaiting-payment invoice. */
export async function createCryptoCheckout(body: CryptoCheckoutRequest): Promise<CryptoInvoice> {
  for (const [field, value] of [
    ["amount_cents", body.amount_cents],
    ["rate_micros", body.rate_micros],
  ] as const) {
    if (!Number.isSafeInteger(value) || value <= 0) {
      throw new Error(`createCryptoCheckout: ${field} must be a positive safe integer`);
    }
  }
  return request<CryptoInvoice>("/api/saas/crypto/checkout", { method: "POST", body });
}

/** `GET /api/saas/crypto/invoices` — tenant-scoped list (bounded to 200). */
export async function listCryptoInvoices(): Promise<CryptoInvoice[]> {
  const response = await request<CryptoInvoiceListResponse>("/api/saas/crypto/invoices");
  return response.invoices ?? [];
}

/** `GET /api/saas/crypto/invoices/{id}` — one invoice. */
export async function getCryptoInvoice(id: string): Promise<CryptoInvoice> {
  return request<CryptoInvoice>(`/api/saas/crypto/invoices/${encodeURIComponent(id)}`);
}

/** `POST /api/saas/crypto/invoices/{id}/cancel` — operator cancel (BillingManage). */
export async function cancelCryptoInvoice(id: string): Promise<CryptoInvoice> {
  return request<CryptoInvoice>(`/api/saas/crypto/invoices/${encodeURIComponent(id)}/cancel`, {
    method: "POST",
  });
}

export const cryptoBillingApi = {
  createCheckout: createCryptoCheckout,
  list: listCryptoInvoices,
  get: getCryptoInvoice,
  cancel: cancelCryptoInvoice,
};
