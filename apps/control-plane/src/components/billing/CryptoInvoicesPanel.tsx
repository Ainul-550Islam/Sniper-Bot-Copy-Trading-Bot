"use client";

/**
 * On-chain (crypto) SaaS settlement invoices — tenant billing surface.
 *
 * - `POST /api/saas/crypto/checkout` creates an AWAITING-PAYMENT invoice from
 *   the caller's frozen quote (integer cents / rate micros); the server
 *   re-validates everything and stamps the rate provenance.
 * - `GET /api/saas/crypto/invoices` lists the tenant's invoices (bounded).
 * - `GET /api/saas/crypto/invoices/{id}` reads one.
 * - `POST /api/saas/crypto/invoices/{id}/cancel` cancels one; terminal-state
 *   refusals come back from the server verbatim.
 *
 * Deliberately NOT present: the live settlement intake. That endpoint is the
 * owner-only, `live_env`-gated chain-observation path; it is not wired into
 * this console and the UI_EXEMPT entry in scripts/check-routes-vs-ui.sh
 * documents why. Nothing here fabricates a chain read or a payment — until an
 * observation is applied through the live gate, an invoice stays
 * `awaiting_payment` with `amount_received_raw: "0"`.
 */

import { useCallback, useEffect, useRef, useState } from "react";
import { toDisplayError } from "@/lib/api";
import {
  cancelCryptoInvoice,
  createCryptoCheckout,
  getCryptoInvoice,
  listCryptoInvoices,
  type CryptoInvoice,
} from "@/lib/api/crypto-billing-api";

function isPositiveInt(value: string): boolean {
  if (!/^\d+$/.test(value.trim())) return false;
  const n = Number(value.trim());
  return Number.isSafeInteger(n) && n > 0;
}

function shortRef(reference: string): string {
  return reference.length > 16 ? `${reference.slice(0, 8)}…${reference.slice(-6)}` : reference;
}

export function CryptoInvoicesPanel({ canManage }: { canManage: boolean }) {
  const [invoices, setInvoices] = useState<CryptoInvoice[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [detail, setDetail] = useState<CryptoInvoice | null>(null);
  const [created, setCreated] = useState<CryptoInvoice | null>(null);

  const [amountCents, setAmountCents] = useState("");
  const [rateMicros, setRateMicros] = useState("");
  const [invoiceId, setInvoiceId] = useState("");
  const [creating, setCreating] = useState(false);
  const [busyId, setBusyId] = useState<string | null>(null);
  const requestVersion = useRef(0);

  const load = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      setInvoices(await listCryptoInvoices());
    } catch (e) {
      setInvoices([]);
      setError(toDisplayError(e));
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    const v = ++requestVersion.current;
    void Promise.resolve().then(() => {
      if (v === requestVersion.current) void load();
    });
    return () => {
      requestVersion.current += 1;
    };
  }, [load]);

  const create = async () => {
    setCreating(true);
    setError(null);
    setNotice(null);
    setCreated(null);
    try {
      const invoice = await createCryptoCheckout({
        amount_cents: Number(amountCents.trim()),
        rate_micros: Number(rateMicros.trim()),
        ...(invoiceId.trim() ? { invoice_id: invoiceId.trim() } : {}),
      });
      setCreated(invoice);
      setAmountCents("");
      setRateMicros("");
      setInvoiceId("");
      await load();
    } catch (e) {
      setError(toDisplayError(e));
    } finally {
      setCreating(false);
    }
  };

  const cancel = async (invoice: CryptoInvoice) => {
    if (!window.confirm(`Cancel crypto invoice ${invoice.id}? This spends nothing and cannot settle anything.`)) return;
    setBusyId(invoice.id);
    setError(null);
    setNotice(null);
    try {
      await cancelCryptoInvoice(invoice.id);
      setNotice(`Invoice ${invoice.id} canceled.`);
      if (detail?.id === invoice.id) setDetail(null);
      await load();
    } catch (e) {
      setError(toDisplayError(e));
    } finally {
      setBusyId(null);
    }
  };

  const showDetail = async (id: string) => {
    setError(null);
    setBusyId(id);
    try {
      setDetail(await getCryptoInvoice(id));
    } catch (e) {
      setError(toDisplayError(e));
    } finally {
      setBusyId(null);
    }
  };

  const cancellable = (i: CryptoInvoice) =>
    !["confirmed", "canceled", "expired", "settled"].includes(i.status);

  return (
    <section className="card" aria-label="Crypto settlement invoices">
      <h2>Crypto Settlement Invoices</h2>
      <p className="muted small">
        On-chain settlement for this organization. Quotes are frozen by the server; amounts are integer raw
        units shown as strings. An invoice stays <code>awaiting_payment</code> until an observation is
        applied through the owner-only live gate — no payment is ever assumed here.
      </p>

      {canManage ? (
        <div style={{ marginTop: "0.75rem" }}>
          <h3 style={{ marginTop: 0 }}>Create frozen quote</h3>
          <div className="row" style={{ gap: "0.5rem", flexWrap: "wrap" }}>
            <label className="small">
              amount_cents (integer){" "}
              <input aria-label="Amount in cents" inputMode="numeric" value={amountCents} onChange={(e) => setAmountCents(e.target.value)} style={{ width: "9rem" }} />
            </label>
            <label className="small">
              rate_micros (cents per asset ×1e6){" "}
              <input aria-label="Rate micros" inputMode="numeric" value={rateMicros} onChange={(e) => setRateMicros(e.target.value)} style={{ width: "11rem" }} />
            </label>
            <label className="small">
              invoice_id (optional UUID){" "}
              <input aria-label="Invoice UUID" value={invoiceId} onChange={(e) => setInvoiceId(e.target.value)} placeholder="link a fiat invoice" style={{ width: "16rem" }} />
            </label>
            <button
              type="button"
              className="btn btn-primary"
              disabled={creating || !isPositiveInt(amountCents) || !isPositiveInt(rateMicros)}
              onClick={() => void create()}
            >
              {creating ? "Creating…" : "Create awaiting-payment invoice"}
            </button>
          </div>
          <p className="muted small">The server re-validates the quote and stamps the configured rate provenance; a missing adapter refuses the quote rather than inventing one.</p>
        </div>
      ) : (
        <p className="muted">Your current role can view invoices but cannot create or cancel them.</p>
      )}

      {created && (
        <div className="notice" role="status" style={{ marginTop: "0.5rem" }}>
          <strong>Invoice created — awaiting_payment.</strong>
          <div className="small" style={{ marginTop: "0.25rem" }}>
            pay_to: <code>{created.pay_to}</code> · amount_raw: <code>{created.amount_raw}</code> {created.asset} · reference: <code>{created.reference}</code> · expires: {new Date(created.expires_at).toLocaleString()}
          </div>
          <div className="muted small">Share the pay_to address, exact raw amount and reference with the customer. Do not mark anything paid until the live intake confirms it on-chain.</div>
        </div>
      )}

      {error && <div className="notice" role="alert" style={{ marginTop: "0.5rem" }}>{error}</div>}
      {notice && <p className="small" style={{ marginTop: "0.5rem", color: "var(--ok)" }}>{notice}</p>}

      <div style={{ marginTop: "0.75rem" }}>
        <div className="row-between">
          <h3 style={{ marginTop: 0 }}>Invoices</h3>
          <button type="button" className="small" onClick={() => void load()} disabled={loading}>Refresh</button>
        </div>
        {loading ? (
          <p>Loading invoices…</p>
        ) : invoices.length === 0 ? (
          <p className="muted">No crypto invoices for this organization yet.</p>
        ) : (
          <table className="table" style={{ width: "100%" }}>
            <thead>
              <tr><th>Created</th><th>Asset</th><th>Amount (raw)</th><th>Status</th><th>Conf</th><th>Reference</th><th>Actions</th></tr>
            </thead>
            <tbody>
              {invoices.map((i) => (
                <tr key={i.id}>
                  <td>{new Date(i.created_at).toLocaleString()}</td>
                  <td>{i.asset} <span className="muted small">({i.chain})</span></td>
                  <td><code>{i.amount_raw}</code></td>
                  <td><code>{i.status}</code></td>
                  <td>{i.observed_confirmations}/{i.required_confirmations}</td>
                  <td><code title={i.reference}>{shortRef(i.reference)}</code></td>
                  <td>
                    <div className="row" style={{ gap: "0.25rem" }}>
                      <button type="button" className="link" disabled={busyId === i.id} onClick={() => void showDetail(i.id)}>Details</button>
                      {canManage && cancellable(i) && (
                        <button type="button" className="link" disabled={busyId === i.id} onClick={() => void cancel(i)}>Cancel</button>
                      )}
                    </div>
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        )}
      </div>

      {detail && (
        <div style={{ marginTop: "0.75rem" }}>
          <h3>Invoice {detail.id}</h3>
          <table className="table" style={{ width: "100%" }}>
            <tbody>
              {[
                ["Status", detail.status],
                ["Amount (raw)", `${detail.amount_raw} ${detail.asset}`],
                ["Received (raw)", `${detail.amount_received_raw} ${detail.asset}`],
                ["Chain / asset", `${detail.chain} / ${detail.asset}`],
                ["asset_mint", detail.asset_mint],
                ["pay_to", detail.pay_to],
                ["reference", detail.reference],
                ["rate_micros", detail.rate_micros ?? "—"],
                ["rate_source", detail.rate_source ?? "—"],
                ["confirmations", `${detail.observed_confirmations} / ${detail.required_confirmations} required`],
                ["tx_signature", detail.tx_signature ?? "not observed"],
                ["expires_at", new Date(detail.expires_at).toLocaleString()],
                ["created_at", new Date(detail.created_at).toLocaleString()],
              ].map(([label, value]) => (
                <tr key={label} style={{ borderTop: "1px solid var(--line)" }}>
                  <td style={{ padding: "0.4rem 0.75rem" }}><strong>{label}</strong></td>
                  <td style={{ padding: "0.4rem 0.75rem", fontFamily: "monospace", wordBreak: "break-all" }}>{value}</td>
                </tr>
              ))}
            </tbody>
          </table>
          <button type="button" className="small" style={{ marginTop: "0.5rem" }} onClick={() => setDetail(null)}>Close</button>
        </div>
      )}
    </section>
  );
}
