// SPDX-License-Identifier: AGPL-3.0-or-later
//! api_level 26: MCP server (Model Context Protocol) at `/mcp`, so AI assistants can answer questions about the owner's
//! own TeslaMate / DriveLens data. Read-only, off by default (`DRIVELENS_MCP=on`).
//!
//! - Transport: Streamable HTTP, stateless, plain JSON responses (no SSE, no sessions). Dual-era: modern clients
//!   (protocol 2026-07-28: per-request `_meta`, `server/discover`, `Mcp-Method` / `Mcp-Name` headers) and legacy
//!   clients (2025-03-26 … 2025-11-25: `initialize` handshake) are both served on the same endpoint.
//! - Auth: only **read-only** devices. A `dlt_` device token with scope `read` in the Authorization header, or a
//!   `dlm_` OAuth access token (oauth.rs) bound to such a device. The owner key and full-access devices are refused.
//!   Unauthenticated calls get `401` + `WWW-Authenticate: Bearer resource_metadata=…` (RFC 9728) to start OAuth.
//! - Tools call the existing handlers (same SQL; TeslaMate tables stay read-only) and post-process their JSON:
//!   coordinates, GPS paths, chart series and VINs are removed, places are returned by name only, list sizes are capped.
//!
//! Hand-written instead of the `rmcp` SDK: the stateless JSON subset is small (five methods), and this keeps the
//! dependency tree and the axum version independent of the SDK's transport layer.
use super::*;
use crate::auth::{client_ip, key_of, trust_proxy_headers, Scope, TOKEN_PREFIX};
use axum::extract::{ConnectInfo, Extension};
use axum::http::HeaderMap;
use serde_json::{json, Value};
use std::net::SocketAddr;

/// Newest first. 2026-07-28 is "modern" (stateless, per-request metadata); the rest are "legacy" (initialize).
pub const MODERN: &str = "2026-07-28";
pub const LEGACY: [&str; 3] = ["2025-11-25", "2025-06-18", "2025-03-26"];
const LIST_DEFAULT: i64 = 20;
const LIST_MAX: i64 = 50;
const TEXT_MAX: usize = 60_000;
/// Keys removed from every tool result: positions (privacy), chart series and noise.
const DROP_KEYS: [&str; 15] = ["latitude", "longitude", "lat", "lng", "lon", "start_lat", "start_lng", "end_lat", "end_lng",
    "vin", "lines", "raw_points", "points", "spark", "half_months"];

const INSTRUCTIONS: &str = "DriveLens: read-only access to one owner's Tesla data recorded by TeslaMate (drives, charging sessions, battery health, \
monthly reports, frequent places, journeys, day timelines). Units: distance km, speed km/h, energy kWh, efficiency Wh/km, temperature °C, \
durations minutes. Timestamps ending in Z are UTC; date ranges, months and days are interpreted in the server time zone unless `tz` is given. \
Costs carry their ISO 4217 currency. Places are names only (no coordinates). Call list_cars first when the owner may have more than one car; \
car_id defaults to the first car. List tools return at most 50 items per call; use `cursor` for more.";

/// On/off switch for /mcp and the OAuth routes. Turned on and off in the web app (Settings › Connect AI assistant,
/// stored as `drivelens.settings` key `mcp`); takes effect at once, no restart. `DRIVELENS_MCP=off` locks it off
/// (the setting is ignored and cannot be changed); `DRIVELENS_MCP=on` only sets the default while nothing is stored.
pub struct Switch { on: std::sync::atomic::AtomicBool, pub locked: bool }
impl Switch {
    pub fn new(on: bool, locked: bool) -> Self { Switch { on: (on && !locked).into(), locked } }
    pub fn is_on(&self) -> bool { self.on.load(std::sync::atomic::Ordering::Relaxed) }
    pub(crate) fn set(&self, on: bool) { self.on.store(on && !self.locked, std::sync::atomic::Ordering::Relaxed) }
}
fn env_mode() -> Option<bool> {
    match std::env::var("DRIVELENS_MCP").unwrap_or_default().trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}
/// The stored choice (`{"enabled": bool}`), if the settings table is readable and has one.
pub(crate) async fn stored(db: &sqlx::PgPool) -> Option<bool> {
    let v: Value = sqlx::query_scalar("SELECT value FROM drivelens.settings WHERE key = 'mcp'").fetch_optional(db).await.ok()??;
    v.get("enabled")?.as_bool()
}
/// Startup: env lock, else the stored choice, else DRIVELENS_MCP=on, else off. Creates the OAuth tables when on.
pub async fn init(db: &sqlx::PgPool) -> Switch {
    let env = env_mode();
    let sw = if env == Some(false) { Switch::new(false, true) } else { Switch::new(stored(db).await.or(env).unwrap_or(false), false) };
    if sw.is_on() { oauth::try_migrate(db).await; }
    sw
}
/// Time zone for dates when a tool gets no `tz`: DRIVELENS_TZ, else TZ, else UTC.
fn default_tz() -> String {
    ["DRIVELENS_TZ", "TZ"].iter().filter_map(|k| std::env::var(k).ok()).map(|v| v.trim().trim_start_matches(':').to_string())
        .find(|v| !v.is_empty()).unwrap_or_else(|| "UTC".into())
}
fn default_currency() -> Option<String> { std::env::var("DRIVELENS_CURRENCY").ok().filter(|v| !v.trim().is_empty()) }

fn off() -> Response {
    (StatusCode::NOT_FOUND, Json(json!({"error": "the MCP server is off on this DriveLens server (turn it on in the DriveLens web app: Settings > Connect AI assistant)", "code": "mcp_off"}))).into_response()
}

// ---------------- HTTP layer ----------------
/// GET / DELETE /mcp: no standalone SSE stream and no sessions.
pub async fn method_not_allowed(State(s): State<AppState>) -> Response {
    if !s.mcp.is_on() { return off(); }
    (StatusCode::METHOD_NOT_ALLOWED, [(header::ALLOW, "POST")], Json(json!({"error": "use POST"}))).into_response()
}

fn challenge(h: &HeaderMap, status: StatusCode, error: Option<(&str, &str)>) -> Response {
    let meta = format!("{}/.well-known/oauth-protected-resource/mcp", oauth::public_base(h));
    let www = match error {
        Some((e, d)) => format!("Bearer error=\"{e}\", error_description=\"{d}\", scope=\"read\", resource_metadata=\"{meta}\""),
        None => format!("Bearer scope=\"read\", resource_metadata=\"{meta}\""),
    };
    let msg = error.map_or("authentication required: use OAuth or a read-only DriveLens device token", |(_, d)| d);
    (status, [(header::WWW_AUTHENTICATE, www)], Json(json!({"error": msg}))).into_response()
}

/// The read-only device behind the bearer token, or the error response.
async fn authenticate(s: &AppState, h: &HeaderMap, ip: Option<std::net::IpAddr>) -> Result<i64, Response> {
    let key = key_of(ip);
    let bearer = h.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer ")).map(str::trim);
    let Some(t) = bearer.filter(|t| !t.is_empty()) else { return Err(challenge(h, StatusCode::UNAUTHORIZED, None)) };
    if s.auth.mcp_blocked(&key) {
        return Err((StatusCode::TOO_MANY_REQUESTS, [(header::RETRY_AFTER, "600")],
            Json(json!({"error": "too many failed authentication attempts; try again in 10 minutes"}))).into_response());
    }
    if !s.auth.available() {
        return Err((StatusCode::SERVICE_UNAVAILABLE, Json(json!({"error": "device auth is not available on this server; see docs/install.md"}))).into_response());
    }
    let scope = if t.starts_with(TOKEN_PREFIX) {
        s.auth.mcp_device(t, ip)
    } else if t.starts_with(oauth::ACCESS_PREFIX) {
        match oauth::access_device(s, t).await {
            Err(()) => return Err((StatusCode::SERVICE_UNAVAILABLE, Json(json!({"error": "MCP OAuth tables are not available; see docs/install.md"}))).into_response()),
            Ok(None) => None,
            Ok(Some(id)) => s.auth.mcp_device_by_id(id, ip).map(|sc| (id, sc)),
        }
    } else if s.auth.owner_matches(t) {
        return Err(challenge(h, StatusCode::UNAUTHORIZED, Some(("invalid_token", "the owner key (API_TOKEN) is not accepted on /mcp; use a read-only device"))));
    } else { None };
    match scope {
        Some((id, Scope::Read)) => Ok(id),
        Some((_, Scope::Full)) => Err(challenge(h, StatusCode::FORBIDDEN, Some(("insufficient_scope", "only read-only devices can use /mcp; create one in Settings > Connect AI assistant")))),
        None => {
            s.auth.mcp_failed(key);
            Err(challenge(h, StatusCode::UNAUTHORIZED, Some(("invalid_token", "the token is unknown, expired or revoked"))))
        }
    }
}

/// Origin check (DNS rebinding): no Origin, our own origin, the CORS origins, claude.ai / claude.com, or loopback.
fn origin_ok(h: &HeaderMap) -> bool {
    let Some(o) = h.get(header::ORIGIN).and_then(|v| v.to_str().ok()) else { return true };
    let o = o.trim().trim_end_matches('/').to_ascii_lowercase();
    if o == oauth::public_base(h).to_ascii_lowercase() || o == "https://claude.ai" || o == "https://claude.com" { return true; }
    if let Ok(u) = reqwest::Url::parse(&o) {
        if matches!(u.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")) { return true; }
    }
    let raw = std::env::var("DRIVELENS_CORS_ORIGINS").ok().filter(|v| !v.trim().is_empty()).or_else(|| std::env::var("CORS_ORIGINS").ok());
    match cors_origins(raw) { None => true, Some(list) => list.contains(&o) }
}

fn rpc_error(id: Value, code: i64, message: &str, data: Option<Value>) -> Value {
    let mut e = json!({"code": code, "message": message});
    if let Some(d) = data { e["data"] = d; }
    json!({"jsonrpc": "2.0", "id": id, "error": e})
}
fn rpc_result(id: Value, result: Value) -> Value { json!({"jsonrpc": "2.0", "id": id, "result": result}) }
fn reply(status: StatusCode, v: Value) -> Response { (status, Json(v)).into_response() }

/// Header value, decoding the `=?base64?…?=` sentinel form.
fn header_value(h: &HeaderMap, name: &str) -> Option<String> {
    let v = h.get(name)?.to_str().ok()?.trim().to_string();
    if let Some(b) = v.strip_prefix("=?base64?").and_then(|r| r.strip_suffix("?=")) {
        use base64ct::{Base64, Encoding as _};
        return Base64::decode_vec(b).ok().and_then(|b| String::from_utf8(b).ok());
    }
    Some(v)
}

/// POST /mcp
pub async fn handle(State(s): State<AppState>, ci: Option<Extension<ConnectInfo<SocketAddr>>>, headers: HeaderMap, body: axum::body::Bytes) -> Response {
    if !s.mcp.is_on() { return off(); }
    if !origin_ok(&headers) { return reply(StatusCode::FORBIDDEN, rpc_error(Value::Null, -32600, "origin not allowed", None)); }
    let ip = client_ip(&headers, ci.map(|Extension(c)| c.0.ip()), trust_proxy_headers());
    let device = match authenticate(&s, &headers, ip).await { Ok(d) => d, Err(r) => return r };
    let Ok(msg) = serde_json::from_slice::<Value>(&body) else { return reply(StatusCode::BAD_REQUEST, rpc_error(Value::Null, -32700, "parse error", None)) };
    // 2025-03-26 allowed batches
    if let Value::Array(items) = msg {
        if items.is_empty() { return reply(StatusCode::BAD_REQUEST, rpc_error(Value::Null, -32600, "empty batch", None)); }
        let mut out = vec![];
        for m in items {
            if let Some((_, v)) = dispatch(&s, &headers, device, m, true).await { out.push(v); }
        }
        return if out.is_empty() { StatusCode::ACCEPTED.into_response() } else { reply(StatusCode::OK, Value::Array(out)) };
    }
    match dispatch(&s, &headers, device, msg, false).await {
        None => StatusCode::ACCEPTED.into_response(),
        Some((st, v)) => reply(st, v),
    }
}

/// One JSON-RPC message. `None` for notifications and responses (202).
async fn dispatch(s: &AppState, h: &HeaderMap, device: i64, msg: Value, in_batch: bool) -> Option<(StatusCode, Value)> {
    let Value::Object(m) = &msg else { return Some((StatusCode::BAD_REQUEST, rpc_error(Value::Null, -32600, "invalid request", None))) };
    let Some(method) = m.get("method").and_then(Value::as_str) else {
        // a JSON-RPC response from the client (we never send requests): accepted and ignored
        return if m.contains_key("result") || m.contains_key("error") { None }
            else { Some((StatusCode::BAD_REQUEST, rpc_error(m.get("id").cloned().unwrap_or(Value::Null), -32600, "invalid request", None))) };
    };
    let id = m.get("id").cloned()?;   // None = notification (notifications/initialized, cancelled …)
    let params = m.get("params").cloned().unwrap_or(json!({}));
    let meta_ver = params.pointer("/_meta/io.modelcontextprotocol~1protocolVersion").and_then(Value::as_str).map(String::from);
    let hdr_ver = header_value(h, "mcp-protocol-version");
    let modern = meta_ver.as_deref() == Some(MODERN) || hdr_ver.as_deref() == Some(MODERN);
    let unsupported = |req: &str| Some((StatusCode::BAD_REQUEST, rpc_error(id.clone(), -32022, "Unsupported protocol version",
        Some(json!({"supported": supported(), "requested": req})))));
    if let Some(v) = hdr_ver.as_deref() { if v != MODERN && !LEGACY.contains(&v) { return unsupported(v); } }
    if let Some(v) = meta_ver.as_deref() { if v != MODERN { return unsupported(v); } }
    if modern && !in_batch {
        let mismatch = |d: String| Some((StatusCode::BAD_REQUEST, rpc_error(id.clone(), -32020, &format!("Header mismatch: {d}"), None)));
        if hdr_ver != meta_ver { return mismatch(format!("MCP-Protocol-Version {:?} vs _meta {:?}", hdr_ver, meta_ver)); }
        if header_value(h, "mcp-method").as_deref() != Some(method) { return mismatch("Mcp-Method does not match the method".into()); }
        if method == "tools/call" {
            let name = params.get("name").and_then(Value::as_str);
            if header_value(h, "mcp-name").as_deref() != name { return mismatch("Mcp-Name does not match params.name".into()); }
        }
    }
    let info = json!({"name": "drivelens", "title": "DriveLens", "version": env!("CARGO_PKG_VERSION")});
    let finish = |mut r: Value| -> Value {
        if modern { r["resultType"] = json!("complete"); r["_meta"] = json!({"io.modelcontextprotocol/serverInfo": info.clone()}); }
        r
    };
    let result = match method {
        "initialize" => {
            let want = params.get("protocolVersion").and_then(Value::as_str).unwrap_or(LEGACY[0]);
            let ver = if LEGACY.contains(&want) { want } else { LEGACY[0] };
            json!({"protocolVersion": ver, "capabilities": {"tools": {"listChanged": false}}, "serverInfo": info, "instructions": INSTRUCTIONS})
        }
        "server/discover" => finish(json!({"supportedVersions": supported(), "capabilities": {"tools": {}}, "instructions": INSTRUCTIONS,
            "ttlMs": 3_600_000, "cacheScope": "private"})),
        "ping" => finish(json!({})),
        "tools/list" => finish(json!({"tools": tool_list(), "ttlMs": 3_600_000, "cacheScope": "private"})),
        "resources/list" => finish(json!({"resources": []})),
        "resources/templates/list" => finish(json!({"resourceTemplates": []})),
        "prompts/list" => finish(json!({"prompts": []})),
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let args = params.get("arguments").cloned().unwrap_or(json!({}));
            if !tool_list().iter().any(|t| t["name"] == name) {
                return Some((StatusCode::OK, rpc_error(id, -32602, &format!("unknown tool: {name}"), None)));
            }
            tracing::debug!("mcp: device {device} calls {name}");
            let r = match call_tool(s, name, &args).await {
                Ok(v) => json!({"content": [{"type": "text", "text": to_text(&v)}], "isError": false}),
                Err(e) => json!({"content": [{"type": "text", "text": e}], "isError": true}),
            };
            finish(r)
        }
        _ => {
            let st = if modern { StatusCode::NOT_FOUND } else { StatusCode::OK };
            return Some((st, rpc_error(id, -32601, &format!("method not found: {method}"), None)));
        }
    };
    Some((StatusCode::OK, rpc_result(id, result)))
}

fn supported() -> Vec<&'static str> { std::iter::once(MODERN).chain(LEGACY).collect() }

fn to_text(v: &Value) -> String {
    let t = serde_json::to_string(v).unwrap_or_default();
    if t.len() <= TEXT_MAX { return t; }
    let mut cut = TEXT_MAX;
    while !t.is_char_boundary(cut) { cut -= 1; }
    format!("{}… [truncated: the result was longer than {TEXT_MAX} characters; ask for a smaller range or limit]", &t[..cut])
}

// ---------------- tools ----------------
fn p_car() -> Value { json!({"type": "integer", "description": "Car id from list_cars. Default: the first car."}) }
fn p_tz() -> Value { json!({"type": "string", "description": "IANA time zone for dates, e.g. Asia/Tokyo. Default: the server's time zone."}) }
fn p_limit() -> Value { json!({"type": "integer", "minimum": 1, "maximum": LIST_MAX, "description": "Maximum items (default 20, max 50)."}) }
fn p_cursor() -> Value { json!({"type": "string", "description": "next_cursor from a previous call, to get older items."}) }
fn p_date(d: &str) -> Value { json!({"type": "string", "pattern": "^\\d{4}-\\d{2}-\\d{2}$", "description": d}) }
fn p_id(d: &str) -> Value { json!({"type": "integer", "description": d}) }

fn tool(name: &str, title: &str, desc: &str, props: Value, required: &[&str]) -> Value {
    json!({"name": name, "title": title, "description": desc,
        "inputSchema": {"type": "object", "properties": props, "required": required, "additionalProperties": false},
        "annotations": {"title": title, "readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false}})
}

/// Fixed order (clients may cache the list).
pub fn tool_list() -> Vec<Value> {
    vec![
        tool("list_cars", "List cars", "All cars in TeslaMate: id, name, model, marketing name, efficiency (kWh/km). Call first to get car ids.", json!({}), &[]),
        tool("car_status", "Car status", "Current state of a car: online/asleep/driving/charging and since when, battery level, range, odometer, \
            temperatures, software version, tire pressures (bar), where it is parked (place name only), the last drive and charge, lifetime totals and this month's totals.",
            json!({"car_id": p_car(), "tz": p_tz()}), &[]),
        tool("list_drives", "List drives", "Drives, newest first: start/end time (UTC), start/end place names, distance, duration, max speed, battery % at start/end, \
            energy used (kWh), efficiency (Wh/km), outside temperature, journey. Filter by local date range and/or place name. Repositionings (re-parking at the same place) have reposition_of set.",
            json!({"car_id": p_car(), "from": p_date("First local day (YYYY-MM-DD), inclusive."), "to": p_date("Last local day (YYYY-MM-DD), inclusive."),
                "place": {"type": "string", "description": "Part of a start or end place name."}, "limit": p_limit(), "cursor": p_cursor(), "tz": p_tz()}), &[]),
        tool("get_drive", "Drive details", "One drive by id (same fields as list_drives).", json!({"drive_id": p_id("Drive id.")}), &["drive_id"]),
        tool("list_charges", "List charging sessions", "Charging sessions, newest first: start/end time (UTC), place name, energy added/used (kWh), cost and currency \
            (manual entry or TeslaMate), battery % at start/end, duration, outside temperature. Filter by local date range.",
            json!({"car_id": p_car(), "from": p_date("First local day (YYYY-MM-DD), inclusive."), "to": p_date("Last local day (YYYY-MM-DD), inclusive."),
                "limit": p_limit(), "cursor": p_cursor(), "tz": p_tz()}), &[]),
        tool("get_charge", "Charging session details", "One charging session by id, with its charge type (home / supercharger / other) and a power curve \
            (at most 48 samples: time, battery %, power kW, energy added kWh).", json!({"charge_id": p_id("Charging session id.")}), &["charge_id"]),
        tool("monthly_report", "Monthly report", "Totals for one local month: distance, drives, driving time, energy used and added, efficiency, charging by type, \
            costs per currency, busiest days, longest drive, comparison with the previous month.",
            json!({"car_id": p_car(), "month": {"type": "string", "pattern": "^\\d{4}-\\d{2}$", "description": "YYYY-MM. Default: the current month."}, "tz": p_tz()}), &[]),
        tool("trends", "12-month trends", "Per-month distance, energy, efficiency, charging and costs for the last 12 local months.",
            json!({"car_id": p_car(), "tz": p_tz()}), &[]),
        tool("year_review", "Year in review", "Totals and highlights of one calendar year (distance, drives, charging, costs, records) with the previous year for comparison.",
            json!({"car_id": p_car(), "year": {"type": "integer", "description": "Default: the current year."}, "tz": p_tz()}), &[]),
        tool("battery_health", "Battery health", "Battery degradation like TeslaMate's Battery Health dashboard: estimated usable capacity now vs new (kWh), \
            health and degradation %, charge cycles, degradation per year / per 10,000 km and projections, plus projected 100 % range now vs initially.",
            json!({"car_id": p_car(), "tz": p_tz()}), &[]),
        tool("vampire_drain", "Vampire drain", "Battery lost while parked (not charging) over the last N days: total and per-day % and km, and the parked periods.",
            json!({"car_id": p_car(), "days": {"type": "integer", "minimum": 1, "maximum": 90, "description": "Look-back window in days (default 30)."}, "tz": p_tz()}), &[]),
        tool("charging_costs", "Charging costs", "Charging cost statistics over the last N local months: cost per kWh and per 100 km per currency, split by home / \
            supercharger / other, with monthly values.",
            json!({"car_id": p_car(), "months": {"type": "integer", "minimum": 1, "maximum": 24, "description": "Months to look back (default 12)."}, "tz": p_tz()}), &[]),
        tool("frequent_places", "Frequent places", "Places the car goes to most: arrivals, total and average stay (minutes), charging sessions and energy, first and last visit. Names only. \
            A place with `home: true` is the owner's home (there can be more than one); leave it out when asked for the most visited places. \
            Places the owner hid from the list are not returned; `hidden` in the response counts them.",
            json!({"car_id": p_car(), "days": {"type": "integer", "minimum": 1, "maximum": 36500, "description": "Only the last N days (default: all history)."},
                "sort": {"type": "string", "enum": ["visits", "stay", "charges"], "description": "Sort order (default visits)."}, "limit": p_limit()}), &[]),
        tool("energy_by_temperature", "Energy by temperature", "How outside temperature changes energy use: drives grouped into 5 °C bands of average \
            outside temperature with drive count, distance, energy (kWh), Wh/km, average cabin temperature and the % difference to the 15–25 °C \
            reference band. Drives under 2 km are skipped; bands with little data are flagged low_data.",
            json!({"car_id": p_car(), "months": {"type": "integer", "minimum": 0, "maximum": 120, "description": "Months to look back (default 12, 0 = all history)."}}), &[]),
        tool("list_journeys", "List journeys", "Journeys (trips the owner grouped from several drives), newest first, with totals. Optional search by journey or place name.",
            json!({"car_id": p_car(), "query": {"type": "string", "description": "Part of a journey name or a place on it."}, "limit": p_limit()}), &[]),
        tool("get_journey", "Journey details", "One journey: summary (distance, driving and stop time, energy, efficiency, charging, costs), its drives, stops and charging sessions.",
            json!({"journey_id": p_id("Journey id.")}), &["journey_id"]),
        tool("day_timeline", "Day timeline", "What the car did during one local day: driving, charging, awake, asleep and offline segments with minutes per state.",
            json!({"car_id": p_car(), "date": p_date("Local day YYYY-MM-DD. Default: today."), "tz": p_tz()}), &[]),
    ]
}

type ToolResult = Result<Value, String>;

fn arg_i64(a: &Value, k: &str) -> Result<Option<i64>, String> {
    match a.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_i64().or_else(|| v.as_f64().filter(|f| f.fract() == 0.0).map(|f| f as i64))
            .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok())).map(Some).ok_or_else(|| format!("{k} must be an integer")),
    }
}
fn arg_str(a: &Value, k: &str) -> Option<String> { a.get(k).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(String::from) }
fn need_i64(a: &Value, k: &str) -> Result<i64, String> { arg_i64(a, k)?.ok_or_else(|| format!("{k} is required")) }

/// A handler's response as JSON; non-2xx becomes a tool error with the server's message.
async fn body(r: Result<Response, ApiError>) -> ToolResult {
    let r = r.unwrap_or_else(|e| e.into_response());
    let st = r.status();
    let b = axum::body::to_bytes(r.into_body(), 16 << 20).await.map_err(|e| e.to_string())?;
    let v: Value = serde_json::from_slice(&b).unwrap_or(Value::Null);
    if st.is_success() { return Ok(v); }
    let msg = v.get("error").and_then(Value::as_str).unwrap_or("request failed").to_string();
    Err(if st == StatusCode::INTERNAL_SERVER_ERROR { "internal error on the DriveLens server".into() } else { msg })
}

/// Removes positions, chart series and VINs at any depth.
pub fn sanitize(v: &mut Value) {
    match v {
        Value::Object(m) => { m.retain(|k, _| !DROP_KEYS.contains(&k.as_str())); m.values_mut().for_each(sanitize); }
        Value::Array(a) => a.iter_mut().for_each(sanitize),
        _ => {}
    }
}

async fn car_or_default(s: &AppState, a: &Value) -> Result<i64, String> {
    if let Some(id) = arg_i64(a, "car_id")? { return Ok(id); }
    sqlx::query_scalar::<_, i64>("SELECT id::int8 FROM cars ORDER BY display_priority, id LIMIT 1").fetch_optional(&s.db).await
        .map_err(|_| "cannot read the cars table".to_string())?.ok_or_else(|| "no car in TeslaMate".into())
}
fn tz_of(a: &Value) -> String { arg_str(a, "tz").unwrap_or_else(default_tz) }
fn limit_of(a: &Value) -> Result<i64, String> { Ok(arg_i64(a, "limit")?.unwrap_or(LIST_DEFAULT).clamp(1, LIST_MAX)) }

/// Local midnight of `day` (+ `plus` days) in `tz`, as an ISO UTC timestamp.
async fn local_midnight(s: &AppState, day: &str, plus: i32, tz: &str) -> Result<String, String> {
    if !(day.len() == 10 && day.as_bytes()[4] == b'-' && day.as_bytes()[7] == b'-') { return Err(format!("{day}: dates must be YYYY-MM-DD")); }
    sqlx::query_scalar::<_, String>(&format!("SELECT to_char(((to_date($1, 'YYYY-MM-DD') + $2)::timestamp AT TIME ZONE $3) AT TIME ZONE 'UTC', '{TS}')"))
        .bind(day).bind(plus).bind(tz).fetch_one(&s.db).await
        .map_err(|e| if matches!(&e, sqlx::Error::Database(d) if d.code().as_deref() == Some("22023")) { format!("unknown time zone {tz}") } else { format!("{day}: invalid date") })
}

/// Shared by list_drives / list_charges: newest first from `to` (or `cursor`), stopping at `from`.
async fn ranged(s: &AppState, a: &Value, drives: bool) -> ToolResult {
    let car = car_or_default(s, a).await?;
    let tz = tz_of(a);
    let limit = limit_of(a)?;
    let from = match arg_str(a, "from") { Some(d) => Some(local_midnight(s, &d, 0, &tz).await?), None => None };
    let before = match (arg_str(a, "cursor"), arg_str(a, "to")) {
        (Some(c), _) => Some(c),
        (None, Some(d)) => Some(local_midnight(s, &d, 1, &tz).await?),
        _ => None,
    };
    let q = ListParams { car_id: Some(car), limit: Some(limit), offset: None, id: None, before, paged: None,
        q: if drives { arg_str(a, "place") } else { None }, address_id: None, address_ids: None };
    let v = body(if drives { drives_route(State(s.clone()), Query(q)).await } else { charges_route(State(s.clone()), Query(q)).await }).await?;
    let rows = v.as_array().cloned().unwrap_or_default();
    let full = rows.len() as i64 == limit;
    let mut items: Vec<Value> = rows.into_iter()
        .filter(|r| from.as_deref().is_none_or(|f| r.get("start_date").and_then(Value::as_str).is_some_and(|d| d >= f))).collect();
    let reached_from = from.is_some() && (items.len() as i64) < limit;
    let next = (full && !reached_from).then(|| items.last().map(|r| format!("{}~{}", r["start_date"].as_str().unwrap_or(""), r["id"]))).flatten();
    items.iter_mut().for_each(sanitize);
    Ok(json!({"car_id": car, "timezone": tz, "count": items.len(), "items": items, "next_cursor": next}))
}

fn params<T: serde::de::DeserializeOwned>(v: Value) -> Result<T, String> { serde_json::from_value(v).map_err(|e| e.to_string()) }

pub async fn call_tool(s: &AppState, name: &str, a: &Value) -> ToolResult {
    let st = || State(s.clone());
    let mut v = match name {
        "list_cars" => body(list_cars(st()).await.map(IntoResponse::into_response)).await?,
        "car_status" => {
            let car = car_or_default(s, a).await?;
            body(summary::car_summary(st(), Path(car), Query(params(json!({"tz": tz_of(a), "currency": default_currency()}))?)).await).await?
        }
        "list_drives" => return ranged(s, a, true).await,
        "list_charges" => return ranged(s, a, false).await,
        "get_drive" => body(get_drive(st(), Path(need_i64(a, "drive_id")?)).await).await?,
        "get_charge" => {
            let mut v = body(get_charge(st(), Path(need_i64(a, "charge_id")?)).await).await?;
            if let Some(Value::Array(pts)) = v.get("points").cloned() {
                let step = pts.len().div_ceil(48).max(1);
                let curve: Vec<Value> = pts.iter().enumerate().filter(|(i, _)| i % step == 0 || *i == pts.len() - 1).map(|(_, p)| json!({
                    "date": p["date"], "battery_level": p["battery_level"], "power_kw": p["power_kw"], "energy_added_kwh": p["charge_energy_added"]})).collect();
                v["curve"] = Value::Array(curve);
            }
            v
        }
        "monthly_report" => {
            let car = car_or_default(s, a).await?;
            body(report::car_report(st(), Path(car), Query(params(json!({"month": arg_str(a, "month"), "tz": tz_of(a), "currency": default_currency()}))?)).await).await?
        }
        "trends" => {
            let car = car_or_default(s, a).await?;
            body(report::car_trends(st(), Path(car), Query(params(json!({"tz": tz_of(a), "currency": default_currency()}))?)).await).await?
        }
        "year_review" => {
            let car = car_or_default(s, a).await?;
            body(report::year_review(st(), Path(car), Query(params(json!({"year": arg_i64(a, "year")?, "tz": tz_of(a), "currency": default_currency()}))?)).await).await?
        }
        "battery_health" => {
            let car = car_or_default(s, a).await?;
            body(insights::battery(st(), Path(car), Query(params(json!({"summary": true, "tz": tz_of(a)}))?)).await).await?
        }
        "vampire_drain" => {
            let car = car_or_default(s, a).await?;
            body(insights::vampire(st(), Path(car), Query(params(json!({"days": arg_i64(a, "days")?, "tz": tz_of(a)}))?)).await).await?
        }
        "energy_by_temperature" => {
            let car = car_or_default(s, a).await?;
            body(temperature::temperature(st(), Path(car), Query(params(json!({"months": arg_i64(a, "months")?}))?)).await).await?
        }
        "charging_costs" => {
            let car = car_or_default(s, a).await?;
            body(report::charging_costs(st(), Path(car), Query(params(json!({"months": arg_i64(a, "months")?, "tz": tz_of(a), "currency": default_currency()}))?)).await).await?
        }
        "frequent_places" => {
            let car = car_or_default(s, a).await?;
            let mut v = body(places::places(st(), Path(car), Query(params(json!({"days": arg_i64(a, "days")?, "sort": arg_str(a, "sort"), "limit": limit_of(a)?}))?)).await).await?;
            // address ids are internal; names are what matters to an assistant
            if let Some(items) = v.get_mut("places").and_then(Value::as_array_mut) {
                for it in items { if let Some(o) = it.as_object_mut() { o.remove("address_ids"); } }
            }
            v
        }
        "list_journeys" => {
            let q = ListParams { car_id: arg_i64(a, "car_id")?, limit: Some(limit_of(a)?), offset: None, id: None, before: None, paged: None,
                q: arg_str(a, "query"), address_id: None, address_ids: None };
            body(journey::list(st(), Query(q)).await).await?
        }
        "get_journey" => body(journey::get(st(), Path(need_i64(a, "journey_id")?)).await).await?,
        "day_timeline" => {
            let car = car_or_default(s, a).await?;
            body(timeline::timeline(st(), Path(car), Query(params(json!({"date": arg_str(a, "date"), "tz": tz_of(a)}))?)).await).await?
        }
        _ => return Err(format!("unknown tool: {name}")),
    };
    if let Some(o) = v.as_object_mut() { o.remove("candidates"); }
    sanitize(&mut v);
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_drops_positions_everywhere() {
        let mut v = json!({"latitude": 1.0, "longitude": 2.0, "name": "Home", "vin": "X",
            "items": [{"lat": 1, "lng": 2, "start_lat": 3, "end_lng": 4, "address": "Somewhere"}],
            "position": {"latitude": 1.0, "battery_level": 80}, "tm": {"points": [1, 2], "health_pct": 95.0}});
        sanitize(&mut v);
        let t = v.to_string();
        for k in ["latitude", "longitude", "\"lat\"", "\"lng\"", "start_lat", "end_lng", "vin", "points"] { assert!(!t.contains(k), "{k} in {t}"); }
        assert!(t.contains("Somewhere") && t.contains("battery_level") && t.contains("health_pct"));
    }

    #[test]
    fn tools_are_read_only_and_valid() {
        let tools = tool_list();
        assert!(tools.len() >= 10);
        let mut names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
        for t in &tools {
            assert_eq!(t["annotations"]["readOnlyHint"], true);
            assert_eq!(t["inputSchema"]["type"], "object");
            let n = t["name"].as_str().unwrap();
            assert!(n.chars().all(|c| c.is_ascii_lowercase() || c == '_'), "{n}");
        }
        names.sort(); names.dedup();
        assert_eq!(names.len(), tools.len(), "unique names");
    }

    #[test]
    fn long_text_is_cut_on_a_char_boundary() {
        let v = json!({"s": "中".repeat(TEXT_MAX)});
        let t = to_text(&v);
        assert!(t.contains("[truncated"));
    }
}
