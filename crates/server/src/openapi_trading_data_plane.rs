//! OpenAPI v3 component schemas and paths for Trading Data Plane (SECOND.md §90).
//!
//! Exposes typed specifications for Strategies, Backtests, and Markets discovery endpoints.

use serde_json::{json, Value};

/// Generates OpenAPI v3 specification components for trading data plane.
pub fn trading_data_plane_schemas() -> Value {
    json!({
        "StrategyRecord": {
            "type": "object",
            "required": ["id", "organization_id", "module_family", "name", "status", "version", "parameters", "created_at", "updated_at"],
            "properties": {
                "id": { "type": "string", "format": "uuid" },
                "organization_id": { "type": "string", "format": "uuid" },
                "module_family": { "type": "string", "enum": ["sniper", "copy", "polymarket"] },
                "name": { "type": "string" },
                "description": { "type": "string" },
                "status": { "type": "string", "enum": ["draft", "active", "paused", "archived"] },
                "version": { "type": "integer" },
                "parameters": { "type": "object" },
                "created_at": { "type": "string", "format": "date-time" },
                "updated_at": { "type": "string", "format": "date-time" }
            }
        },
        "BacktestRecord": {
            "type": "object",
            "required": ["id", "organization_id", "strategy_id", "strategy_name", "module", "venue", "period_start", "period_end", "initial_balance_usd", "status", "data_source", "authoritative", "created_at"],
            "properties": {
                "id": { "type": "string", "format": "uuid" },
                "organization_id": { "type": "string", "format": "uuid" },
                "strategy_id": { "type": "string", "format": "uuid" },
                "strategy_name": { "type": "string" },
                "module": { "type": "string" },
                "venue": { "type": "string" },
                "period_start": { "type": "string", "format": "date-time" },
                "period_end": { "type": "string", "format": "date-time" },
                "initial_balance_usd": { "type": "number" },
                "final_balance_usd": { "type": "number" },
                "net_pnl_usd": { "type": "number" },
                "net_roi_pct": { "type": "number" },
                "max_drawdown_pct": { "type": "number" },
                "total_trades": { "type": "integer" },
                "win_rate_pct": { "type": "number" },
                "sharpe_ratio": { "type": "number" },
                "status": { "type": "string", "enum": ["queued", "pending", "running", "completed", "failed", "cancelled"] },
                "data_source": { "type": ["string", "null"], "description": "Data provenance label, such as synthetic or recorded; null until assigned." },
                "authoritative": { "type": "boolean", "description": "True only when the run is based on authoritative recorded data." },
                "created_at": { "type": "string", "format": "date-time" },
                "completed_at": { "type": ["string", "null"], "format": "date-time" }
            }
        },
        "MarketTicker": {
            "type": "object",
            "required": ["id", "symbol", "name", "venue", "base_asset", "quote_asset", "price_usd", "change_24h_pct", "volume_24h_usd", "liquidity_usd", "is_active", "compatible_modules"],
            "properties": {
                "id": { "type": "string" },
                "symbol": { "type": "string" },
                "name": { "type": "string" },
                "venue": { "type": "string" },
                "base_asset": { "type": "string" },
                "quote_asset": { "type": "string" },
                "price_usd": { "type": "number" },
                "change_24h_pct": { "type": "number" },
                "volume_24h_usd": { "type": "number" },
                "liquidity_usd": { "type": "number" },
                "is_active": { "type": "boolean" },
                "compatible_modules": {
                    "type": "array",
                    "items": { "type": "string" }
                }
            }
        },
        "WalletReplayCursor": {
            "type": "object",
            "description": "Durable feed replay position. PUBLIC chain data only.",
            "required": ["signature", "slot", "at"],
            "properties": {
                "signature": { "type": "string" },
                "slot": { "type": "integer", "minimum": 0 },
                "at": { "type": "string", "format": "date-time" }
            }
        },
        "TrackedWallet": {
            "type": "object",
            "description": "One 0084 watch-list row. There is no field that could carry key material.",
            "required": ["wallet", "enabled", "source", "created_at", "updated_at"],
            "properties": {
                "wallet": { "type": "string", "description": "Public base58 address." },
                "label": { "type": ["string", "null"] },
                "enabled": { "type": "boolean" },
                "source": { "type": "string", "enum": ["manual", "import", "discovery"] },
                "notes": { "type": ["string", "null"] },
                "cursor": { "oneOf": [ { "$ref": "#/components/schemas/WalletReplayCursor" }, { "type": "null" } ], "description": "null = never observed, NOT slot 0." },
                "created_at": { "type": "string", "format": "date-time" },
                "updated_at": { "type": "string", "format": "date-time" }
            }
        },
        "TrackedWalletList": {
            "type": "object",
            "required": ["organization_id", "count", "items", "source"],
            "properties": {
                "organization_id": { "type": "string", "format": "uuid" },
                "count": { "type": "integer" },
                "items": { "type": "array", "items": { "$ref": "#/components/schemas/TrackedWallet" } },
                "source": { "type": "string", "enum": ["wallet_tracker"] },
                "note": { "type": "string" }
            }
        },
        "TrackedWalletWrite": {
            "type": "object",
            "required": ["organization_id", "wallet"],
            "properties": {
                "organization_id": { "type": "string", "format": "uuid" },
                "outcome": { "type": "string", "enum": ["inserted", "updated"] },
                "wallet": { "oneOf": [ { "$ref": "#/components/schemas/TrackedWallet" }, { "type": "null" } ] }
            }
        },
        "TrackWalletRequest": {
            "type": "object",
            "required": ["wallet"],
            "properties": {
                "wallet": { "type": "string", "description": "Public base58 Solana address." },
                "label": { "type": "string", "maxLength": 128 },
                "notes": { "type": "string", "maxLength": 1024 }
            }
        },
        "UpdateTrackedWalletRequest": {
            "type": "object",
            "description": "Absent fields keep their stored value. At least one field is required.",
            "properties": {
                "label": { "type": "string", "maxLength": 128 },
                "notes": { "type": "string", "maxLength": 1024 },
                "enabled": { "type": "boolean" }
            }
        },
        "StopTrackingResult": {
            "type": "object",
            "required": ["organization_id", "wallet", "enabled", "retained"],
            "properties": {
                "organization_id": { "type": "string", "format": "uuid" },
                "wallet": { "type": "string" },
                "enabled": { "type": "boolean", "enum": [false] },
                "retained": { "type": "boolean", "enum": [true], "description": "The row, provenance and cursor are kept." },
                "note": { "type": "string" }
            }
        },
        "TrackedWalletActivity": {
            "type": "object",
            "required": ["organization_id", "wallet", "limit", "count", "events", "lifecycle", "source"],
            "properties": {
                "organization_id": { "type": "string", "format": "uuid" },
                "wallet": { "type": "string" },
                "limit": { "type": "integer" },
                "count": { "type": "integer" },
                "events": { "type": "array", "items": { "type": "object" }, "description": "This tenant's own copy_events rows." },
                "lifecycle": { "type": "array", "items": { "type": "object" } },
                "source": { "type": "string", "enum": ["copy_events"] },
                "note": { "type": "string" }
            }
        },
        "TokenMarketBlock": {
            "type": "object",
            "description": "Either exact integer figures with provenance, or an explicit refusal. Never a zero price.",
            "required": ["status"],
            "properties": {
                "status": { "type": "string", "enum": ["ok", "unavailable"] },
                "reason": { "type": "string", "enum": ["no_persisted_candle", "gap_or_zero_trade_bucket", "stale_observation", "cached_figures_disabled"] },
                "price_micros": { "type": "integer", "description": "Quote MICROS per whole base token." },
                "bucket_start_ms": { "type": "integer" },
                "timeframe": { "type": "string" },
                "trade_count": { "type": "integer" },
                "source": { "type": "string" },
                "as_of_ms": { "type": "integer" },
                "age_ms": { "type": "integer" },
                "max_age_ms": { "type": "integer" }
            }
        },
        "TokenObservationBlock": {
            "type": "object",
            "description": "Holder concentration or an external risk verdict. `unavailable` is neither zero nor a pass.",
            "required": ["status"],
            "properties": {
                "status": { "type": "string", "enum": ["ok", "unavailable"] },
                "reason": { "type": "string", "enum": ["no_observation_source_attached"] },
                "detail": { "type": "string" },
                "total_supply_raw": { "type": "integer" },
                "top_holder_bps": { "type": "integer" },
                "top_ten_bps": { "type": "integer" },
                "sampled_accounts": { "type": "integer" },
                "excluded_accounts": { "type": "integer" },
                "provider": { "type": "string" },
                "verdict": { "type": "string" },
                "labels": { "type": "array", "items": { "type": "string" } },
                "source": { "type": "string" },
                "as_of_ms": { "type": "integer" }
            }
        },
        "TokenPositionBlock": {
            "type": "object",
            "required": ["status"],
            "properties": {
                "status": { "type": "string", "enum": ["ok", "absent"] },
                "position": { "type": ["object", "null"], "description": "The tenant's own positions row, unmodified." },
                "source": { "type": "string", "enum": ["positions"] },
                "note": { "type": "string" }
            }
        },
        "TokenDetail": {
            "type": "object",
            "required": ["organization_id", "mint", "as_of_ms", "max_age_secs", "market", "position", "holders", "risk"],
            "properties": {
                "organization_id": { "type": "string", "format": "uuid" },
                "mint": { "type": "string" },
                "as_of_ms": { "type": "integer" },
                "max_age_secs": { "type": "integer" },
                "market": { "$ref": "#/components/schemas/TokenMarketBlock" },
                "position": { "$ref": "#/components/schemas/TokenPositionBlock" },
                "holders": { "$ref": "#/components/schemas/TokenObservationBlock" },
                "risk": { "$ref": "#/components/schemas/TokenObservationBlock" },
                "note": { "type": "string" }
            }
        },
        "MarketCandle": {
            "type": "object",
            "description": "One persisted 0083 bucket. Integer money only.",
            "required": ["mint", "timeframe", "bucket_start_ms", "open_micros", "high_micros", "low_micros", "close_micros", "volume_base_raw", "volume_quote_micros", "trade_count", "is_gap_fill", "source", "correction_count", "updated_at_ms"],
            "properties": {
                "mint": { "type": "string" },
                "timeframe": { "type": "string", "enum": ["1s", "1m", "5m", "1h"] },
                "bucket_start_ms": { "type": "integer" },
                "open_micros": { "type": "integer" },
                "high_micros": { "type": "integer" },
                "low_micros": { "type": "integer" },
                "close_micros": { "type": "integer" },
                "volume_base_raw": { "type": "integer" },
                "volume_quote_micros": { "type": "integer" },
                "trade_count": { "type": "integer" },
                "is_gap_fill": { "type": "boolean" },
                "source": { "type": "string" },
                "first_trade_ts_ms": { "type": ["integer", "null"] },
                "last_trade_ts_ms": { "type": ["integer", "null"] },
                "correction_count": { "type": "integer" },
                "updated_at_ms": { "type": "integer" }
            }
        },
        "CandlePage": {
            "type": "object",
            "required": ["organization_id", "mint", "timeframe", "count", "items", "source"],
            "properties": {
                "organization_id": { "type": "string", "format": "uuid" },
                "mint": { "type": "string" },
                "timeframe": { "type": "string" },
                "count": { "type": "integer" },
                "items": { "type": "array", "items": { "$ref": "#/components/schemas/MarketCandle" } },
                "next_before": { "type": ["integer", "null"], "description": "Exclusive next-page bound; null when the page was not full." },
                "source": { "type": "string", "enum": ["market_candles"] },
                "note": { "type": "string" }
            }
        }
    })
}

/// Generates OpenAPI v3 paths documentation for trading data plane endpoints.
pub fn trading_data_plane_paths() -> Value {
    json!({
        "/api/tenant/strategies": {
            "get": {
                "operationId": "tenant.listStrategies",
                "summary": "List tenant strategies",
                "tags": ["Strategies"],
                "parameters": [
                    { "name": "module", "in": "query", "schema": { "type": "string" } }
                ],
                "responses": {
                    "200": { "description": "Strategy list returned", "content": { "application/json": { "schema": { "type": "array", "items": { "$ref": "#/components/schemas/StrategyRecord" } } } } },
                    "401": { "description": "Unauthorized" },
                    "403": { "description": "Forbidden" }
                }
            },
            "post": {
                "operationId": "tenant.createStrategy",
                "summary": "Create strategy",
                "tags": ["Strategies"],
                "responses": {
                    "201": { "description": "Strategy created", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/StrategyRecord" } } } },
                    "400": { "description": "Validation error" },
                    "401": { "description": "Unauthorized" },
                    "403": { "description": "Forbidden" }
                }
            }
        },
        "/api/tenant/backtests": {
            "get": {
                "operationId": "tenant.listBacktests",
                "summary": "List backtests",
                "tags": ["Backtesting"],
                "responses": {
                    "200": { "description": "Backtest list returned", "content": { "application/json": { "schema": { "type": "array", "items": { "$ref": "#/components/schemas/BacktestRecord" } } } } }
                }
            },
            "post": {
                "operationId": "tenant.createBacktest",
                "summary": "Queue backtest execution",
                "tags": ["Backtesting"],
                "responses": {
                    "201": { "description": "Backtest queued", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/BacktestRecord" } } } }
                }
            }
        },
        "/api/tenant/markets": {
            "get": {
                "operationId": "tenant.listMarkets",
                "summary": "List discovered markets",
                "tags": ["Market Data"],
                "responses": {
                    "200": { "description": "Markets list returned", "content": { "application/json": { "schema": { "type": "array", "items": { "$ref": "#/components/schemas/MarketTicker" } } } } }
                }
            }
        },
        "/api/tenant/copy/wallets": {
            "get": {
                "operationId": "tenant.listTrackedWallets",
                "summary": "List the tenant's tracked-wallet watch list",
                "description": "Migration 0084 watch list. An entry records provenance and a durable replay cursor; it does NOT enable mirroring and spends nothing. Public addresses only — no key material is representable.",
                "tags": ["Copy Trading"],
                "parameters": [
                    { "name": "enabled_only", "in": "query", "required": false, "schema": { "type": "boolean" } }
                ],
                "responses": {
                    "200": { "description": "Watch list returned.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/TrackedWalletList" } } } },
                    "401": { "$ref": "#/components/responses/Unauthorized" },
                    "403": { "$ref": "#/components/responses/Forbidden" },
                    "503": { "description": "Trading data plane unavailable." }
                }
            },
            "post": {
                "operationId": "tenant.trackWallet",
                "summary": "Add or refresh a tracked wallet",
                "description": "Provenance is always `manual` for an HTTP caller. On conflict only label/notes are refreshed: the stored source, enabled flag and replay cursor survive.",
                "tags": ["Copy Trading"],
                "requestBody": { "required": true, "content": { "application/json": { "schema": { "$ref": "#/components/schemas/TrackWalletRequest" } } } },
                "responses": {
                    "200": { "description": "Existing entry refreshed.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/TrackedWalletWrite" } } } },
                    "201": { "description": "Entry created.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/TrackedWalletWrite" } } } },
                    "401": { "$ref": "#/components/responses/Unauthorized" },
                    "403": { "$ref": "#/components/responses/Forbidden" },
                    "422": { "description": "Invalid address, label or notes." },
                    "503": { "description": "Trading data plane unavailable." }
                }
            }
        },
        "/api/tenant/copy/wallets/{wallet}": {
            "get": {
                "operationId": "tenant.getTrackedWallet",
                "summary": "One tracked wallet and its replay cursor",
                "tags": ["Copy Trading"],
                "parameters": [ { "name": "wallet", "in": "path", "required": true, "schema": { "type": "string" } } ],
                "responses": {
                    "200": { "description": "The entry.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/TrackedWalletWrite" } } } },
                    "401": { "$ref": "#/components/responses/Unauthorized" },
                    "404": { "description": "Not on this tenant's watch list." },
                    "422": { "description": "Invalid address." },
                    "503": { "description": "Trading data plane unavailable." }
                }
            },
            "patch": {
                "operationId": "tenant.updateTrackedWallet",
                "summary": "Change label, notes or enabled flag",
                "description": "An edit never creates a row. Absent fields keep their stored value; provenance and cursor are never rewritten.",
                "tags": ["Copy Trading"],
                "parameters": [ { "name": "wallet", "in": "path", "required": true, "schema": { "type": "string" } } ],
                "requestBody": { "required": true, "content": { "application/json": { "schema": { "$ref": "#/components/schemas/UpdateTrackedWalletRequest" } } } },
                "responses": {
                    "200": { "description": "The updated entry.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/TrackedWalletWrite" } } } },
                    "401": { "$ref": "#/components/responses/Unauthorized" },
                    "404": { "description": "Not on this tenant's watch list." },
                    "422": { "description": "Invalid patch." },
                    "503": { "description": "Trading data plane unavailable." }
                }
            },
            "delete": {
                "operationId": "tenant.stopTrackingWallet",
                "summary": "Stop watching a wallet (the row is retained)",
                "description": "Disables the entry. 0084 keeps the row, its provenance and its replay cursor so re-enabling resumes where the feed left off; the response states `retained: true` rather than claiming a deletion.",
                "tags": ["Copy Trading"],
                "parameters": [ { "name": "wallet", "in": "path", "required": true, "schema": { "type": "string" } } ],
                "responses": {
                    "200": { "description": "Watching stopped; row retained.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/StopTrackingResult" } } } },
                    "401": { "$ref": "#/components/responses/Unauthorized" },
                    "404": { "description": "Not on this tenant's watch list." },
                    "422": { "description": "Invalid address." },
                    "503": { "description": "Trading data plane unavailable." }
                }
            }
        },
        "/api/tenant/copy/wallets/{wallet}/activity": {
            "get": {
                "operationId": "tenant.trackedWalletActivity",
                "summary": "This tenant's observed copy events for a tracked wallet",
                "description": "Reads the tenant's OWN copy_events plus the watch-list lifecycle history. An untracked wallet is 404, not an empty feed. An empty list means nothing was observed — never an invented trade.",
                "tags": ["Copy Trading"],
                "parameters": [
                    { "name": "wallet", "in": "path", "required": true, "schema": { "type": "string" } },
                    { "name": "limit", "in": "query", "required": false, "schema": { "type": "integer", "minimum": 1, "maximum": 200, "default": 50 } }
                ],
                "responses": {
                    "200": { "description": "Activity feed.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/TrackedWalletActivity" } } } },
                    "401": { "$ref": "#/components/responses/Unauthorized" },
                    "404": { "description": "Not on this tenant's watch list." },
                    "422": { "description": "Invalid address or limit." },
                    "503": { "description": "Trading data plane unavailable." }
                }
            }
        },
        "/api/tenant/tokens/{mint}": {
            "get": {
                "operationId": "tenant.getTokenDetail",
                "summary": "Composed read-only token detail card",
                "description": "Market figures come from the newest REAL persisted 1m bucket (0083) within the freshness bound; a gap-fill or stale bucket is refused with a reason, never served as a price. The position block is the tenant's own row. `holders` and `risk` answer `unavailable` until an observation source is attached — unavailable is neither zero nor a pass. Nothing here places an order.",
                "tags": ["Market Data"],
                "parameters": [
                    { "name": "mint", "in": "path", "required": true, "schema": { "type": "string" } },
                    { "name": "max_age_secs", "in": "query", "required": false, "schema": { "type": "integer", "minimum": 0, "maximum": 86400, "default": 300 } }
                ],
                "responses": {
                    "200": { "description": "The detail card.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/TokenDetail" } } } },
                    "401": { "$ref": "#/components/responses/Unauthorized" },
                    "403": { "$ref": "#/components/responses/Forbidden" },
                    "422": { "description": "Invalid mint or freshness bound." },
                    "503": { "description": "Plane or candle store unavailable." }
                }
            }
        },
        "/api/tenant/tokens/{mint}/candles": {
            "get": {
                "operationId": "tenant.getTokenCandles",
                "summary": "Persisted OHLC buckets for a mint",
                "description": "Public 0083 buckets, oldest to newest, keyset-paged by `before` (exclusive bucket_start_ms). Integer quote micros; a gap bucket is marked `is_gap_fill` and is never evidence of activity.",
                "tags": ["Market Data"],
                "parameters": [
                    { "name": "mint", "in": "path", "required": true, "schema": { "type": "string" } },
                    { "name": "timeframe", "in": "query", "required": false, "schema": { "type": "string", "enum": ["1s", "1m", "5m", "1h"], "default": "1m" } },
                    { "name": "before", "in": "query", "required": false, "schema": { "type": "integer", "minimum": 0 } },
                    { "name": "limit", "in": "query", "required": false, "schema": { "type": "integer", "minimum": 1, "maximum": 1000, "default": 200 } }
                ],
                "responses": {
                    "200": { "description": "Candle page.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/CandlePage" } } } },
                    "401": { "$ref": "#/components/responses/Unauthorized" },
                    "403": { "$ref": "#/components/responses/Forbidden" },
                    "422": { "description": "Invalid mint, timeframe, cursor or limit." },
                    "503": { "description": "Plane or candle store unavailable." }
                }
            }
        }
    })
}
