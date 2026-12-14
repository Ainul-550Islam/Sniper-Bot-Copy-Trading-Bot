# Grafana monitoring — sniper-suite

A ready-to-import Grafana dashboard for the trading control plane, plus
provisioning files for a Prometheus-backed stack. **Every panel references a
metric the server actually emits** — there are no fabricated series. The metric
names and labels were taken from `crates/server/src/obs.rs`, which serves them at
`GET /metrics` in Prometheus text format when observability metrics are enabled.

## Files

| File | Purpose |
|---|---|
| `sniper-suite-overview.json` | The dashboard (19 panels): health/kill-switch/mode stats, HTTP rate + latency percentiles, execution latency, per-module orders/signals/risk, DB pool, RPC failures, event-bus drops, surface activity. |
| `provisioning/datasources/prometheus.yaml` | Prometheus datasource (set `PROMETHEUS_URL`). |
| `provisioning/dashboards/sniper-suite.yaml` | Dashboard provider that loads the JSON. |

## Enable the metrics endpoint

`GET /metrics` returns `404 metrics disabled` unless metrics are enabled in the
observability config. Enable it, then point a Prometheus scrape job at the
control-plane host/port. Histograms export the standard `_bucket{le=…}`, `_sum`,
and `_count` series, so `histogram_quantile(...)` works out of the box.

## Import manually (no provisioning)

1. Grafana → Dashboards → New → Import.
2. Upload `sniper-suite-overview.json`.
3. Select your Prometheus datasource when prompted (the dashboard uses a
   `datasource` template variable).

## Run with provisioning (Docker Compose sketch)

```yaml
services:
  prometheus:
    image: prom/prometheus
    volumes:
      - ./prometheus.yml:/etc/prometheus/prometheus.yml
  grafana:
    image: grafana/grafana
    environment:
      - PROMETHEUS_URL=http://prometheus:9090
    volumes:
      - ./provisioning:/etc/grafana/provisioning
      - ./:/var/lib/grafana/dashboards/sniper-suite
    ports:
      - "3000:3000"
```

`prometheus.yml` scrape config:

```yaml
scrape_configs:
  - job_name: sniper-suite
    static_configs:
      - targets: ["<control-plane-host>:<port>"]
```

## Metric reference (all from `crates/server/src/obs.rs`)

* **Health/state:** `bot_health_ready`, `bot_kill_switch`, `bot_execution_mode`
  (0=off, 1=paper, 2=live), `bot_open_positions`, `bot_uptime_seconds`,
  `bot_build_info`, `bot_rpc_consecutive_failures`.
* **HTTP:** `bot_http_requests_total{route,method,status}`,
  `bot_http_request_duration_ms{route}` (histogram).
* **Execution:** `bot_execution_latency_ms{module,mode}` (histogram).
* **Per-module `{module}`:** `bot_module_enabled`, `bot_module_running`,
  `bot_module_connected`, `bot_module_healthy`, `bot_module_consecutive_errors`,
  `bot_module_events_seen_total`, `bot_module_signals_total`,
  `bot_module_orders_sent_total`, `bot_module_orders_filled_total`,
  `bot_module_orders_failed_total`, `bot_module_risk_rejections_total`.
* **Infrastructure:** `bot_db_pool_active`, `bot_db_pool_idle`,
  `bot_events_dropped_total`, `bot_event_subscribers`,
  `bot_app_errors_total{module,fatal}`.
* **Surface activity:** `bot_whale_trades_total`, `bot_polymarket_events_total`,
  `bot_telegram_commands_total{accepted}`, `bot_launches_total`.

## Honesty note

This dashboard is a visualization of live process metrics. It is **not** evidence
of profitable trading, latency claims, or live revenue. A latency or revenue
claim still requires a PASSED live-validation run with a captured attestation
(see `scripts/run-live-validation.sh`); a dashboard panel is not a substitute.
