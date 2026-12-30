"use client";

/**
 * Tracked-wallet watch list (tenant copy-trading surface).
 *
 * - `GET /api/tenant/copy/wallets` lists the tenant's watch list;
 * - `POST /api/tenant/copy/wallets` adds/refreshes an entry (provenance:
 *   manual — the response reports the inserted/updated outcome and the row's
 *   REAL provenance and cursor);
 * - `GET /api/tenant/copy/wallets/{wallet}` reads one entry;
 * - `PATCH /api/tenant/copy/wallets/{wallet}` edits label/notes/enabled —
 *   never creates a row, never rewrites provenance or the cursor;
 * - `DELETE /api/tenant/copy/wallets/{wallet}` STOPS watching; the row is
 *   RETAINED (`retained: true`), not erased;
 * - `GET /api/tenant/copy/wallets/{wallet}/activity` reads the tenant's own
 *   observation history (empty means nothing observed, never invented).
 *
 * A watch-list entry is NOT a follow: it records provenance and a replay
 * cursor. Mirroring is configured through the copy module.
 */

import { useCallback, useEffect, useState } from "react";
import { toDisplayError } from "@/lib/api";
import {
  addWallet,
  disableWallet,
  updateWallet,
  walletActivity,
  listWallets,
  getWallet,
  type TrackedWallet,
  type WalletActivityResponse,
} from "@/lib/api/copy-data-api";

export function TrackedWalletsPanel() {
  const [wallets, setWallets] = useState<TrackedWallet[]>([]);
  const [enabledOnly, setEnabledOnly] = useState(false);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [busy, setBusy] = useState<string | null>(null);

  const [newWallet, setNewWallet] = useState("");
  const [newLabel, setNewLabel] = useState("");
  const [newNotes, setNewNotes] = useState("");

  const [selected, setSelected] = useState<TrackedWallet | null>(null);
  const [editLabel, setEditLabel] = useState("");
  const [editNotes, setEditNotes] = useState("");
  const [activity, setActivity] = useState<WalletActivityResponse | null>(null);
  const [activityError, setActivityError] = useState<string | null>(null);

  const load = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      const response = await listWallets({ enabledOnly });
      setWallets(response.items ?? []);
    } catch (e) {
      setWallets([]);
      setError(toDisplayError(e));
    } finally {
      setLoading(false);
    }
  }, [enabledOnly]);

  useEffect(() => {
    void Promise.resolve().then(() => load());
  }, [load]);

  const create = async () => {
    setBusy("create");
    setError(null);
    setNotice(null);
    try {
      const response = await addWallet({
        wallet: newWallet.trim(),
        ...(newLabel.trim() ? { label: newLabel.trim() } : {}),
        ...(newNotes.trim() ? { notes: newNotes.trim() } : {}),
      });
      setNotice(
        response.outcome === "inserted"
          ? "Watching that wallet (provenance: manual)."
          : "Existing entry refreshed — its provenance and cursor were kept.",
      );
      setNewWallet("");
      setNewLabel("");
      setNewNotes("");
      await load();
    } catch (e) {
      setError(toDisplayError(e));
    } finally {
      setBusy(null);
    }
  };

  const openDetail = async (wallet: string) => {
    setBusy(wallet);
    setError(null);
    setActivity(null);
    setActivityError(null);
    try {
      const response = await getWallet(wallet);
      setSelected(response.wallet);
      setEditLabel(response.wallet.label ?? "");
      setEditNotes(response.wallet.notes ?? "");
    } catch (e) {
      setError(toDisplayError(e));
    } finally {
      setBusy(null);
    }
  };

  const saveEdit = async () => {
    if (!selected) return;
    setBusy(selected.wallet);
    setError(null);
    setNotice(null);
    try {
      const response = await updateWallet(selected.wallet, {
        label: editLabel,
        notes: editNotes,
      });
      setSelected(response.wallet);
      setNotice("Entry updated (provenance and cursor unchanged).");
      await load();
    } catch (e) {
      setError(toDisplayError(e));
    } finally {
      setBusy(null);
    }
  };

  const toggleEnabled = async (wallet: TrackedWallet) => {
    setBusy(wallet.wallet);
    setError(null);
    setNotice(null);
    try {
      const response = await updateWallet(wallet.wallet, { enabled: !wallet.enabled });
      setSelected(response.wallet);
      setNotice(response.wallet.enabled ? "Watching resumed." : "Watching paused.");
      await load();
    } catch (e) {
      setError(toDisplayError(e));
    } finally {
      setBusy(null);
    }
  };

  const stopWatching = async (wallet: TrackedWallet) => {
    if (!window.confirm("Stop watching this wallet? The row, its provenance and its replay cursor are RETAINED — nothing is erased.")) return;
    setBusy(wallet.wallet);
    setError(null);
    setNotice(null);
    try {
      const response = await disableWallet(wallet.wallet);
      setNotice(response.retained ? "Stopped watching; the row is retained (not erased)." : "Stopped watching.");
      if (selected?.wallet === wallet.wallet) setSelected(null);
      await load();
    } catch (e) {
      setError(toDisplayError(e));
    } finally {
      setBusy(null);
    }
  };

  const loadActivity = async (wallet: string) => {
    setBusy(wallet);
    setActivityError(null);
    setActivity(null);
    try {
      setActivity(await walletActivity(wallet, { limit: 50 }));
    } catch (e) {
      setActivityError(toDisplayError(e));
    } finally {
      setBusy(null);
    }
  };

  return (
    <section className="card" aria-label="Tracked wallets watch list">
      <h2>Tracked Wallets (watch list)</h2>
      <p className="muted small">
        The tenant&apos;s own watch list with import provenance and a replay cursor. A watch-list
        entry is not a follow and spends nothing — mirroring is configured through the copy module.
        Disabling an entry retains its history; the feed resumes where it left off on re-enable.
      </p>

      <div className="row" style={{ gap: "0.5rem", alignItems: "end", flexWrap: "wrap" }}>
        <label className="small" style={{ flex: "1 1 18rem" }}>
          wallet (base58 Solana address){" "}
          <input aria-label="Wallet to watch" value={newWallet} onChange={(e) => setNewWallet(e.target.value)} placeholder="wallet address" style={{ width: "100%", fontFamily: "monospace" }} />
        </label>
        <label className="small">
          label{" "}
          <input aria-label="Label" value={newLabel} onChange={(e) => setNewLabel(e.target.value)} maxLength={128} style={{ width: "10rem" }} />
        </label>
        <label className="small">
          notes{" "}
          <input aria-label="Notes" value={newNotes} onChange={(e) => setNewNotes(e.target.value)} maxLength={1024} style={{ width: "14rem" }} />
        </label>
        <button type="button" className="btn btn-primary" disabled={busy === "create" || !newWallet.trim()} onClick={() => void create()}>
          {busy === "create" ? "Adding…" : "Watch wallet"}
        </button>
      </div>

      {error && <div className="notice" role="alert" style={{ marginTop: "0.5rem" }}>{error}</div>}
      {notice && <p className="small" style={{ marginTop: "0.5rem", color: "var(--ok)" }}>{notice}</p>}

      <div className="row-between" style={{ marginTop: "0.75rem" }}>
        <h3 style={{ marginTop: 0, marginBottom: 0 }}>Entries {wallets.length > 0 ? `(${wallets.length})` : ""}</h3>
        <div className="row" style={{ gap: "0.75rem" }}>
          <label className="small"><input type="checkbox" checked={enabledOnly} onChange={(e) => setEnabledOnly(e.target.checked)} /> enabled only</label>
          <button type="button" className="small" onClick={() => void load()} disabled={loading}>Refresh</button>
        </div>
      </div>

      {loading ? (
        <p>Loading watch list…</p>
      ) : wallets.length === 0 ? (
        <p className="muted">No watched wallets yet.</p>
      ) : (
        <table className="table" style={{ width: "100%", marginTop: "0.5rem" }}>
          <thead><tr><th>Wallet</th><th>Label</th><th>Enabled</th><th>Source</th><th>Cursor</th><th>Actions</th></tr></thead>
          <tbody>
            {wallets.map((w) => (
              <tr key={w.wallet}>
                <td><code title={w.wallet}>{w.wallet.length > 16 ? `${w.wallet.slice(0, 6)}…${w.wallet.slice(-6)}` : w.wallet}</code></td>
                <td>{w.label ?? "—"}</td>
                <td>{w.enabled ? "yes" : "no"}</td>
                <td><code>{w.source}</code></td>
                <td className="muted small">{w.cursor ? `slot ${w.cursor.slot}` : "not started"}</td>
                <td>
                  <div className="row" style={{ gap: "0.25rem" }}>
                    <button type="button" className="link" disabled={busy === w.wallet} onClick={() => void openDetail(w.wallet)}>Details</button>
                    <button type="button" className="link" disabled={busy === w.wallet} onClick={() => void toggleEnabled(w)}>{w.enabled ? "Pause" : "Resume"}</button>
                    <button type="button" className="link" disabled={busy === w.wallet} onClick={() => void stopWatching(w)}>Stop</button>
                  </div>
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      )}

      {selected && (
        <div style={{ marginTop: "0.75rem" }}>
          <h3>Wallet {selected.wallet}</h3>
          <div className="row" style={{ gap: "0.5rem", flexWrap: "wrap" }}>
            <label className="small">
              label{" "}
              <input aria-label="Edit label" value={editLabel} onChange={(e) => setEditLabel(e.target.value)} maxLength={128} style={{ width: "12rem" }} />
            </label>
            <label className="small" style={{ flex: "1 1 16rem" }}>
              notes{" "}
              <input aria-label="Edit notes" value={editNotes} onChange={(e) => setEditNotes(e.target.value)} maxLength={1024} style={{ width: "100%" }} />
            </label>
            <button type="button" className="btn" disabled={busy === selected.wallet} onClick={() => void saveEdit()}>Save</button>
            <button type="button" className="btn" disabled={busy === selected.wallet} onClick={() => void loadActivity(selected.wallet)}>Load activity</button>
            <button type="button" className="small" onClick={() => setSelected(null)}>Close</button>
          </div>
          <p className="muted small" style={{ marginTop: "0.25rem" }}>
            source: <code>{selected.source}</code> · cursor: {selected.cursor ? <code>slot {selected.cursor.slot} · {selected.cursor.signature.slice(0, 12)}…</code> : "not started"} · updated {new Date(selected.updated_at).toLocaleString()}
          </p>
          {activityError && <div className="notice" role="alert">{activityError}</div>}
          {activity && (
            <div style={{ marginTop: "0.5rem" }}>
              <p className="small">Observed events (this tenant only): count <code>{activity.count}</code> · lifecycle <code>{activity.lifecycle.length}</code> · limit <code>{activity.limit}</code></p>
              {activity.count === 0 ? (
                <p className="muted">Nothing observed yet — an empty feed is honest, never an invented trade.</p>
              ) : (
                <pre style={{ maxHeight: "16rem", overflow: "auto", fontSize: "0.75rem", background: "var(--panel, #111)", padding: "0.5rem", borderRadius: "4px" }}>{JSON.stringify({ events: activity.events, lifecycle: activity.lifecycle }, null, 2)}</pre>
              )}
              <p className="muted small">{activity.note}</p>
            </div>
          )}
        </div>
      )}
    </section>
  );
}
