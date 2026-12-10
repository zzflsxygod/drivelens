// DriveLens - a companion app for TeslaMate.
// Copyright (C) 2026 zzflsxygod
// SPDX-License-Identifier: AGPL-3.0-or-later
//
// This program is free software: you can redistribute it and/or modify it under
// the terms of the GNU Affero General Public License as published by the Free
// Software Foundation, either version 3 of the License, or (at your option) any
// later version. This program is distributed in the hope that it will be useful,
// but WITHOUT ANY WARRANTY; without even the implied warranty of MERCHANTABILITY
// or FITNESS FOR A PARTICULAR PURPOSE. See the GNU Affero General Public License
// for more details. You should have received a copy of it along with this
// program (the LICENSE file); if not, see <https://www.gnu.org/licenses/>.

//! DriveLens API: reads TeslaMate data. All numeric/timestamp columns are cast in SQL
//! (float8 / ISO8601 text) so the code is robust to TeslaMate's numeric & timestamp types.
use axum::{
    extract::{Path, Query, Request, State},
    http::{header, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use serde::{Deserialize, Serialize};
use sqlx::{postgres::PgPoolOptions, FromRow, PgPool};
use std::sync::Arc;
use tower_http::cors::{Any, CorsLayer};

mod summary;
mod report;
mod journey;
mod phase2;
mod insights;
mod push;
mod auth;
mod timeline;
mod places;
mod temperature;
mod repos;
mod mcp;
mod oauth;

#[derive(Clone)]
struct AppState {
    db: PgPool,
    /// drivelens.charge_costs exists (checked lazily; once true it stays true)
    costs_ok: Arc<std::sync::atomic::AtomicBool>,
    journeys_ok: Arc<std::sync::atomic::AtomicBool>,
    dismiss_ok: Arc<std::sync::atomic::AtomicBool>,
    cover_ok: Arc<std::sync::atomic::AtomicBool>,
    weather_ok: Arc<std::sync::atomic::AtomicBool>,
    push_ok: Arc<std::sync::atomic::AtomicBool>,
    /// VAPID key pair (env override or generated once and stored in drivelens.push_state)
    vapid: Arc<tokio::sync::RwLock<Option<Arc<push::Vapid>>>>,
    /// Web Push deliveries only (see push::push_client: no redirects, public addresses only)
    http: reqwest::Client,
    /// owner key, device-token index and failure limits (see auth.rs)
    auth: Arc<auth::AuthState>,
    /// Per-car TPMS snapshot (5 min TTL); home status refreshes often (see summary::TpmsCache).
    tpms_cache: Arc<summary::TpmsCache>,
    /// /mcp and the OAuth endpoints are served while on (api_level 26; switched in the web app, see mcp::Switch)
    mcp: Arc<mcp::Switch>,
}

/// Is the optional manual-cost table available? Re-checked until it appears, so a table that
/// becomes usable after startup is picked up without restarting the API.
pub(crate) async fn costs_ok(s: &AppState) -> Result<bool, ApiError> {
    use std::sync::atomic::Ordering;
    if s.costs_ok.load(Ordering::Relaxed) { return Ok(true); }
    let t: Option<String> = sqlx::query_scalar("SELECT to_regclass('drivelens.charge_costs')::text").fetch_one(&s.db).await?;
    let ok = t.is_some() && sqlx::query_scalar::<_, bool>(
        "SELECT has_table_privilege('drivelens.charge_costs', 'SELECT,INSERT,UPDATE,DELETE')").fetch_one(&s.db).await?;
    if ok { s.costs_ok.store(true, Ordering::Relaxed); }
    Ok(ok)
}

/// Does the role hold `privs` on drivelens.address_aliases? Checked on every call (like api-push), so read
/// queries follow the table appearing or disappearing. `false` when the table or schema is missing.
pub(crate) async fn aliases_ok(s: &AppState, privs: &str) -> Result<bool, ApiError> {
    Ok(sqlx::query_scalar::<_, bool>(
        "SELECT to_regclass('drivelens.address_aliases') IS NOT NULL AND has_table_privilege('drivelens.address_aliases'::text, $1::text)")
        .bind(privs).fetch_one(&s.db).await
        .or_else(|e| match &e { sqlx::Error::Database(_) => Ok(false), _ => Err(e) })?)
}

/// Empty stand-in with the alias table's columns: joined instead of drivelens.address_aliases when that
/// is not readable, so place names fall back to geofence / address and the reads keep working.
const NO_ALIASES: &str = "(SELECT NULL::int4 AS address_id, NULL::text AS name WHERE false)";

/// The relation that read queries join for place aliases (`LEFT JOIN {al} sal ON …`).
pub(crate) async fn alias_table(s: &AppState) -> Result<&'static str, ApiError> {
    Ok(if aliases_ok(s, "SELECT").await? { "drivelens.address_aliases" } else { NO_ALIASES })
}

/// Does the role hold `privs` on drivelens.address_categories (per-place charge category)? Same rules as `aliases_ok`.
pub(crate) async fn categories_ok(s: &AppState, privs: &str) -> Result<bool, ApiError> {
    Ok(sqlx::query_scalar::<_, bool>(
        "SELECT to_regclass('drivelens.address_categories') IS NOT NULL AND has_table_privilege('drivelens.address_categories'::text, $1::text)")
        .bind(privs).fetch_one(&s.db).await
        .or_else(|e| match &e { sqlx::Error::Database(_) => Ok(false), _ => Err(e) })?)
}

/// Empty stand-in with the category table's columns (see `NO_ALIASES`): classification is then fully automatic.
const NO_CATEGORIES: &str = "(SELECT NULL::int4 AS address_id, NULL::text AS category WHERE false)";

/// The relation that the charge classification joins for per-place category overrides.
pub(crate) async fn category_table(s: &AppState) -> Result<&'static str, ApiError> {
    Ok(if categories_ok(s, "SELECT").await? { "drivelens.address_categories" } else { NO_CATEGORIES })
}

/// Currency guessed from the charge location: TeslaMate's addresses.country (localized name
/// or English), then a Japan bounding box on the position. NULL = unknown (client default).
pub(crate) const LOC_CURRENCY: &str = r#"(CASE
    WHEN a.country ILIKE ANY (ARRAY['japan','日本%','jp']) THEN 'JPY'
    WHEN a.country ILIKE ANY (ARRAY['china','中国','中华人民共和国','cn']) THEN 'CNY'
    WHEN a.country ILIKE ANY (ARRAY['taiwan','台湾','臺灣','台灣']) THEN 'TWD'
    WHEN a.country ILIKE ANY (ARRAY['hong kong','香港%']) THEN 'HKD'
    WHEN a.country ILIKE ANY (ARRAY['south korea','korea%','大韩民国','韓国','대한민국']) THEN 'KRW'
    WHEN a.country ILIKE ANY (ARRAY['united states%','usa','美国','アメリカ合衆国']) THEN 'USD'
    WHEN a.country ILIKE ANY (ARRAY['united kingdom','英国','イギリス']) THEN 'GBP'
    WHEN a.country ILIKE ANY (ARRAY['canada','加拿大','カナダ']) THEN 'CAD'
    WHEN a.country ILIKE ANY (ARRAY['australia','澳大利亚','オーストラリア']) THEN 'AUD'
    WHEN a.country ILIKE ANY (ARRAY['singapore','新加坡','シンガポール']) THEN 'SGD'
    WHEN a.country ILIKE ANY (ARRAY['switzerland','schweiz%','suisse','瑞士','スイス']) THEN 'CHF'
    WHEN a.country ILIKE ANY (ARRAY['germany','deutschland','france','italia','italy','españa','spain','nederland','netherlands','belgi%','österreich','austria','portugal','suomi%','finland','ireland','éire%','ελλάδα','greece','德国','法国','意大利','西班牙','荷兰','ドイツ','フランス','イタリア','スペイン']) THEN 'EUR'
    WHEN a.country IS NULL AND p.latitude BETWEEN 24 AND 45.6 AND p.longitude BETWEEN 129 AND 146 THEN 'JPY'
    ELSE NULL END)"#;


struct ApiError(anyhow::Error);
impl<E: Into<anyhow::Error>> From<E> for ApiError {
    fn from(e: E) -> Self { ApiError(e.into()) }
}
impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        tracing::error!("{:#}", self.0);
        (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({"error": "internal error"}))).into_response()
    }
}
type ApiResult<T> = Result<Json<T>, ApiError>;

#[derive(Deserialize)]
struct ListParams {
    car_id: Option<i64>,
    limit: Option<i64>,
    offset: Option<i64>,
    #[serde(skip)]
    id: Option<i64>,
    /// keyset cursor "<start_date ISO>~<id>" (exclusive); a bare date (e.g. month jump) is allowed
    before: Option<String>,
    /// paged=true → {items, next_cursor}; otherwise a plain array (compatibility)
    paged: Option<bool>,
    /// place search (drives only): case-insensitive partial match on start/end display names
    q: Option<String>,
    /// one TeslaMate address (api_level 24): drives that start or end there, charges at it
    address_id: Option<i64>,
    /// several addresses, comma-separated (api_level 25: a merged place): drives that start or end at any, charges at any
    address_ids: Option<String>,
}
impl ListParams {
    /// (timestamp text without zone, id) for keyset pagination
    fn cursor(&self) -> (Option<String>, i32) {
        let Some(b) = self.before.as_deref().filter(|b| !b.is_empty()) else { return (None, i32::MAX) };
        let (d, id) = match b.rsplit_once('~') { Some((d, i)) => (d, i.parse().unwrap_or(i32::MAX)), None => (b, i32::MAX) };
        (Some(d.to_string()), id)
    }
    fn limit(&self) -> i64 { self.limit.unwrap_or(50).clamp(1, 500) }
    fn offset(&self) -> i64 { self.offset.unwrap_or(0).max(0) }
    /// `address_ids` as int4 ids (at most 200; ids outside int4 or not numbers are dropped). None when absent or empty.
    fn address_list(&self) -> Option<Vec<i32>> {
        let v: Vec<i32> = self.address_ids.as_deref()?.split(',').filter_map(|x| x.trim().parse::<i64>().ok())
            .filter_map(|x| i32::try_from(x).ok()).take(200).collect();
        (!v.is_empty() || self.address_ids.as_deref().is_some_and(|x| !x.trim().is_empty())).then_some(v)
    }
    /// Trimmed `q` for drives/journeys place search: empty → None; longer than 100 chars truncated; `!`/`%`/`_` escaped for ILIKE (ESCAPE '!').
    fn search_pattern(&self) -> Option<String> {
        let raw = self.q.as_deref()?.trim();
        if raw.is_empty() { return None; }
        let cut: String = raw.chars().take(100).collect();
        Some(ilike_pattern(&cut))
    }
}

/// Build an ILIKE pattern with ESCAPE '!': wrap in `%`, escape `!` `%` `_`.
pub(crate) fn ilike_pattern(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('%');
    for c in s.chars() {
        // ESCAPE '!' in SQL — avoid backslash quoting issues in PostgreSQL string literals.
        if matches!(c, '!' | '%' | '_') { out.push('!'); }
        out.push(c);
    }
    out.push('%');
    out
}

#[cfg(test)]
mod search_tests {
    use super::ilike_pattern;

    #[test]
    fn ilike_pattern_wraps_and_escapes() {
        assert_eq!(ilike_pattern("羽田"), "%羽田%");
        assert_eq!(ilike_pattern("a%b_c"), "%a!%b!_c%");
        assert_eq!(ilike_pattern("x!y"), "%x!!y%");
    }

    #[test]
    fn search_pattern_trims_empty_and_caps() {
        use super::ListParams;
        let empty = ListParams { car_id: None, limit: None, offset: None, id: None, before: None, paged: None, address_id: None, address_ids: None, q: Some("  ".into()) };
        assert_eq!(empty.search_pattern(), None);
        let none = ListParams { car_id: None, limit: None, offset: None, id: None, before: None, paged: None, address_id: None, address_ids: None, q: None };
        assert_eq!(none.search_pattern(), None);
        let long: String = "あ".repeat(120);
        let p = ListParams { car_id: None, limit: None, offset: None, id: None, before: None, paged: None, address_id: None, address_ids: None, q: Some(long) };
        let pat = p.search_pattern().unwrap();
        // 100 chars + two % 
        assert_eq!(pat.chars().count(), 102);
        assert!(pat.starts_with('%') && pat.ends_with('%'));
    }
}


const TS: &str = "YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"";

#[derive(Serialize, FromRow)]
struct Car {
    id: i64,
    name: Option<String>,
    model: Option<String>,
    marketing_name: Option<String>,
    vin: Option<String>,
    efficiency: Option<f64>,
}

#[derive(Serialize, FromRow)]
struct ChargeSummary {
    id: i64,
    car_id: i64,
    start_date: Option<String>,
    end_date: Option<String>,
    address: Option<String>,
    geofence: Option<String>,
    address_id: Option<i64>,
    /// user-defined alias (if any); already applied to `address`
    alias: Option<String>,
    latitude: Option<f64>,
    longitude: Option<f64>,
    charge_energy_added: Option<f64>,
    charge_energy_used: Option<f64>,
    /// effective cost: manual entry > TeslaMate cost
    cost: Option<f64>,
    /// ISO 4217; NULL for a TeslaMate cost at an unknown location (client applies its default)
    currency: Option<String>,
    /// 'manual' | 'teslamate' | NULL
    cost_source: Option<String>,
    cost_note: Option<String>,
    teslamate_cost: Option<f64>,
    /// currency guessed from the charge location (for the entry dialog)
    default_currency: Option<String>,
    start_battery_level: Option<i32>,
    end_battery_level: Option<i32>,
    duration_min: Option<i32>,
    outside_temp_avg: Option<f64>,
}

#[derive(Serialize, FromRow)]
struct ChargePoint {
    date: Option<String>,
    battery_level: Option<i32>,
    charge_energy_added: Option<f64>,
    charger_power: Option<i32>,
    charger_voltage: Option<i32>,
    charger_actual_current: Option<i32>,
    charger_phases: Option<i32>,
    fast_charger_present: Option<bool>,
    /// Best-effort charging power in kW (see `fill_power`)
    #[sqlx(default)]
    power_kw: Option<f64>,
    /// "reported" | "voltage_current" | "energy_delta"
    #[sqlx(default)]
    power_source: Option<String>,
    #[serde(skip)]
    #[sqlx(default)]
    epoch: Option<f64>,
}

/// TeslaMate stores `charger_power` as reported by the car (0 when the API returned null).
/// On some cars / API paths it stays 0 for the whole session (seen especially on DC fast charging,
/// where charger_voltage/current describe the idle onboard AC charger, e.g. ~2 V / 0 A).
/// Fallbacks: AC voltage × current × phases, then the slope of charge_energy_added over time.
fn fill_power(points: &mut [ChargePoint]) {
    // If the car reported power at all during this session, trust it (a 0 then really means "not charging").
    let reported = points.iter().any(|p| p.charger_power.unwrap_or(0) > 0);
    for i in 0..points.len() {
        let p = &points[i];
        let (power, src) = if reported {
            (p.charger_power.map(|v| v.max(0) as f64), "reported")
        } else if p.charger_power.unwrap_or(0) > 0 {
            (Some(p.charger_power.unwrap() as f64), "reported")
        } else if !p.fast_charger_present.unwrap_or(false)
            && p.charger_voltage.unwrap_or(0) > 50 && p.charger_actual_current.unwrap_or(0) > 0 {
            let phases = p.charger_phases.filter(|&ph| ph >= 1 && ph <= 3).unwrap_or(1) as f64;
            (Some(p.charger_voltage.unwrap() as f64 * p.charger_actual_current.unwrap() as f64 * phases / 1000.0), "voltage_current")
        } else {
            // energy slope over a window of neighbours (energy is reported with 0.01 kWh resolution)
            let lo = i.saturating_sub(2);
            let hi = (i + 2).min(points.len() - 1);
            match (points[lo].epoch, points[hi].epoch, points[lo].charge_energy_added, points[hi].charge_energy_added) {
                (Some(t0), Some(t1), Some(e0), Some(e1)) if t1 - t0 >= 20.0 && e1 >= e0 =>
                    (Some((e1 - e0) / ((t1 - t0) / 3600.0)), "energy_delta"),
                _ => (None, "energy_delta"),
            }
        };
        points[i].power_kw = power.map(|v| (v * 10.0).round() / 10.0);
        points[i].power_source = power.map(|_| src.to_string());
    }
}

#[derive(Serialize)]
struct ChargeDetail {
    #[serde(flatten)]
    summary: ChargeSummary,
    /// per-place category override of the session's address ('home' | 'supercharger' | 'other'), null = automatic
    category: Option<String>,
    /// the session's effective charge type, as counted by the report / trends / cost stats (null while charging)
    charge_kind: Option<String>,
    points: Vec<ChargePoint>,
}

#[derive(Serialize, FromRow)]
struct Drive {
    id: i64,
    car_id: i64,
    start_date: Option<String>,
    end_date: Option<String>,
    start_address: Option<String>,
    end_address: Option<String>,
    start_address_id: Option<i64>,
    end_address_id: Option<i64>,
    start_alias: Option<String>,
    end_alias: Option<String>,
    distance_km: Option<f64>,
    duration_min: Option<i32>,
    speed_max: Option<i32>,
    start_battery_level: Option<i32>,
    end_battery_level: Option<i32>,
    /// kWh consumed (estimated from rated range * car efficiency, same as TeslaMate's Grafana)
    energy_kwh: Option<f64>,
    /// Wh/km
    efficiency_wh_km: Option<f64>,
    outside_temp_avg: Option<f64>,
    /// journey this drive belongs to (absent when the journeys tables are not installed)
    start_lat: Option<f64>,
    start_lng: Option<f64>,
    end_lat: Option<f64>,
    end_lng: Option<f64>,
    #[sqlx(default)]
    journey_id: Option<i64>,
    #[sqlx(default)]
    journey_name: Option<String>,
    /// api_level 25: this drive is a repositioning (re-park at the same place); the arrival it is folded into
    #[sqlx(default)]
    reposition_of: Option<i64>,
    /// api_level 25: repositionings folded into this drive, oldest first (null when none)
    #[sqlx(default)]
    repositions: Option<Vec<i64>>,
}

#[derive(Serialize, FromRow)]
struct PathPoint {
    date: Option<String>,
    lat: f64,
    lng: f64,
    speed: Option<i32>,
    elevation: Option<i32>,
    battery_level: Option<i32>,
}

/// Charge columns + joins (no WHERE). `al` is the alias relation from `alias_table`.
pub(crate) fn charge_select(costs: bool, al: &str) -> String {
    let (cost_cols, cost_join) = if costs {
        ("COALESCE(cc.amount, cp.cost)::float8 AS cost,
          CASE WHEN cc.amount IS NOT NULL THEN cc.currency::text WHEN cp.cost IS NOT NULL THEN LOCCUR END AS currency,
          CASE WHEN cc.amount IS NOT NULL THEN 'manual' WHEN cp.cost IS NOT NULL THEN 'teslamate' END AS cost_source,
          cc.note AS cost_note,", "LEFT JOIN drivelens.charge_costs cc ON cc.charging_process_id = cp.id")
    } else {
        ("cp.cost::float8 AS cost,
          CASE WHEN cp.cost IS NOT NULL THEN LOCCUR END AS currency,
          CASE WHEN cp.cost IS NOT NULL THEN 'teslamate' END AS cost_source,
          NULL::text AS cost_note,", "")
    };
    let cost_cols = cost_cols.replace("LOCCUR", LOC_CURRENCY);
    format!(
        r#"SELECT cp.id::int8 AS id, cp.car_id::int8 AS car_id,
          to_char(cp.start_date, '{TS}') AS start_date, to_char(cp.end_date, '{TS}') AS end_date,
          COALESCE(al.name, g.name, NULLIF(CONCAT_WS(', ', COALESCE(a.name, NULLIF(CONCAT_WS(' ', a.road, a.house_number), '')), a.city), '')) AS address,
          g.name AS geofence, cp.address_id::int8 AS address_id, al.name AS alias,
          p.latitude::float8 AS latitude, p.longitude::float8 AS longitude,
          cp.charge_energy_added::float8 AS charge_energy_added,
          cp.charge_energy_used::float8 AS charge_energy_used,
          {cost_cols} cp.cost::float8 AS teslamate_cost, {LOC_CURRENCY} AS default_currency,
          cp.start_battery_level::int4 AS start_battery_level, cp.end_battery_level::int4 AS end_battery_level,
          cp.duration_min::int4 AS duration_min, cp.outside_temp_avg::float8 AS outside_temp_avg
        FROM charging_processes cp
        LEFT JOIN addresses a ON a.id = cp.address_id
        LEFT JOIN {al} al ON al.address_id = cp.address_id
        LEFT JOIN geofences g ON g.id = cp.geofence_id
        LEFT JOIN positions p ON p.id = cp.position_id
        {cost_join}"#
    )
}

/// Bump when endpoints are added or changed (the app gates features on it).
/// 3 = split home endpoints (v0.3.1) · 4 = charge power_kw (v0.3.2) · 5 = manual costs (v0.4.0)
/// 6 = monthly report (v0.5.0) · 7 = JSON /health with version (v0.5.1) · 8 = journeys (v0.6.0) · 9 = dismiss suggestions (v0.6.1) · 10 = keyset paging + /cars/:id/months (v0.6.2) · 11 = journey cover, weather, speed bands (v0.7.0) · 12 = battery degradation, report footprint + 12-month trends (v0.9.0) · 13 = web push (v0.12.0) · 14 = TeslaMate-identical battery health, /battery `tm` (v0.13.0) · 15 = device auth: /api/auth/*, device tokens, pairing codes, read-only devices (v0.14.0) · 16 = place search (drives/journeys q) + car status TPMS (v0.15.0) · 17 = vampire drain parked SoC/range stats + optional push alert (unreleased) · 18 = charging cost stats: cross-month ¥/kWh, ¥/100 km, home/SuC/other (unreleased) · 19 = battery health trend rates/projections/spark on /battery `tm.trend` (unreleased) · 20 = year in review annual totals/highlights/YoY (unreleased) · 21 = TPMS history chart over positions (unreleased) · 22 = per-place charge category override: /api/addresses/categories, /api/addresses/:id/category, charge detail `category` / `charge_kind` (v0.17.0) · 23 = day timeline: /cars/:id/timeline (drive / charge / awake / asleep / offline segments of one local day) (unreleased) · 24 = frequent places: /cars/:id/places (arrivals, stay time, charges per address) + `address_id` filter on /drives and /charges (v0.18.0) · 25 = repositioning: /api/settings (shared thresholds), drive `reposition_of` / `repositions`, places merged by alias / geofence with `address_ids`, `address_ids` filter on /drives and /charges, counts without repositionings (v0.19.0) · 26 = MCP server: /mcp (read-only tools; switched on in the web app via /api/settings `mcp`), OAuth for MCP clients (/.well-known/oauth-*, /oauth/*), `mcp` on /health (unreleased) · 27 = hidden places and home in frequent places: place `hidden` / `home`, `include_hidden`, response `hidden`, PUT /api/places/hidden (unreleased) · 28 = energy use by outside temperature: /cars/:id/temperature (5 °C bands, Wh/km vs 15–25 °C) (unreleased)
pub(crate) const API_LEVEL: u32 = 28;

/// Unauthenticated and DB-free (cheap; also used as the container health/version probe).
/// {items, next_cursor} when ?paged=true, else the plain array (old clients).
fn paged<T: Serialize>(rows: Vec<T>, limit: i64, paged: bool, key: impl Fn(&T) -> String) -> Response {
    if !paged { return Json(rows).into_response(); }
    let next = (rows.len() as i64 == limit).then(|| rows.last().map(&key)).flatten();
    Json(serde_json::json!({"items": rows, "next_cursor": next})).into_response()
}
async fn drives_route(State(s): State<AppState>, Query(q): Query<ListParams>) -> Result<Response, ApiError> {
    let (limit, pg) = (q.limit(), q.paged.unwrap_or(false));
    let Json(rows) = list_drives(State(s), Query(q)).await?;
    Ok(paged(rows, limit, pg, |d| format!("{}~{}", d.start_date.clone().unwrap_or_default(), d.id)))
}
async fn charges_route(State(s): State<AppState>, Query(q): Query<ListParams>) -> Result<Response, ApiError> {
    let (limit, pg) = (q.limit(), q.paged.unwrap_or(false));
    let Json(rows) = list_charges(State(s), Query(q)).await?;
    Ok(paged(rows, limit, pg, |c| format!("{}~{}", c.start_date.clone().unwrap_or_default(), c.id)))
}

#[derive(Deserialize)]
struct MonthsParams { tz: Option<String> }
#[derive(Serialize, FromRow)]
struct MonthRow { month: String, drive_count: i64, distance_km: f64, duration_min: i64, charge_count: i64, energy_added_kwh: f64 }

/// Per-month totals (user's tz) for list section headers and the month picker.
/// `drive_count` leaves out repositionings (api_level 25); distance and duration include them.
async fn car_months(State(s): State<AppState>, Path(id): Path<i64>, Query(p): Query<MonthsParams>) -> Result<Response, ApiError> {
    let tz = p.tz.unwrap_or_else(|| "UTC".into());
    let rp = repos::rp(&s, alias_table(&s).await?).await?;
    let r = sqlx::query_as::<_, MonthRow>(&format!(
        "WITH d AS (SELECT to_char((d.start_date AT TIME ZONE 'UTC') AT TIME ZONE $2, 'YYYY-MM') AS month,
                      count(*) FILTER (WHERE NOT COALESCE(rp.repos, false)) AS n,
                      COALESCE(sum(d.distance), 0)::float8 AS km, COALESCE(sum(d.duration_min), 0)::int8 AS dur
                    FROM drives d LEFT JOIN {rp} rp ON rp.id = d.id WHERE d.car_id = $1 AND d.end_date IS NOT NULL GROUP BY 1),
              c AS (SELECT to_char((start_date AT TIME ZONE 'UTC') AT TIME ZONE $2, 'YYYY-MM') AS month, count(*) AS n,
                      COALESCE(sum(charge_energy_added), 0)::float8 AS kwh
                    FROM charging_processes WHERE car_id = $1 AND end_date IS NOT NULL GROUP BY 1)
         SELECT COALESCE(d.month, c.month) AS month, COALESCE(d.n, 0)::int8 AS drive_count, round(COALESCE(d.km, 0)::numeric, 1)::float8 AS distance_km,
                COALESCE(d.dur, 0)::int8 AS duration_min, COALESCE(c.n, 0)::int8 AS charge_count, round(COALESCE(c.kwh, 0)::numeric, 1)::float8 AS energy_added_kwh
         FROM d FULL JOIN c ON c.month = d.month ORDER BY 1 DESC")).bind(id).bind(&tz).fetch_all(&s.db).await;
    Ok(match r {
        Ok(rows) => Json(rows).into_response(),
        Err(sqlx::Error::Database(e)) if e.code().as_deref() == Some("22023") => bad(StatusCode::BAD_REQUEST, "unknown tz"),
        Err(e) => return Err(e.into()),
    })
}

async fn health(State(s): State<AppState>) -> Json<serde_json::Value> {
    Json(serde_json::json!({"status": "ok", "version": env!("CARGO_PKG_VERSION"), "api_level": API_LEVEL, "mcp": s.mcp.is_on()}))
}

/// Authenticated variant: also checks the database connection.
async fn health_full(State(s): State<AppState>) -> Response {
    let db = sqlx::query_scalar::<_, i32>("SELECT 1").fetch_one(&s.db).await.is_ok();
    let code = if db { StatusCode::OK } else { StatusCode::SERVICE_UNAVAILABLE };
    (code, Json(serde_json::json!({"status": if db {"ok"} else {"db_error"}, "version": env!("CARGO_PKG_VERSION"),
        "api_level": API_LEVEL, "database": db, "manual_costs": costs_ok(&s).await.unwrap_or(false),
        "journeys": journey::tables_ok(&s).await.unwrap_or(false),
        "suggestion_dismissal": journey::dismiss_ok(&s).await.unwrap_or(false),
        "journey_cover": phase2::cover_ok(&s).await.unwrap_or(false), "weather": phase2::weather_ok(&s).await.unwrap_or(false),
        "web_push": push::push_ok(&s).await.unwrap_or(false),
        "mcp": s.mcp.is_on(), "mcp_oauth": s.mcp.is_on() && oauth::tables_ok(&s).await}))).into_response()
}

async fn list_cars(State(s): State<AppState>) -> ApiResult<Vec<Car>> {
    let rows = sqlx::query_as::<_, Car>(
        "SELECT id::int8 AS id, name, model, marketing_name, vin, efficiency::float8 AS efficiency FROM cars ORDER BY display_priority, id",
    ).fetch_all(&s.db).await?;
    Ok(Json(rows))
}

async fn list_charges(State(s): State<AppState>, Query(q): Query<ListParams>) -> ApiResult<Vec<ChargeSummary>> {
    let sql = format!(
        "{} WHERE ($1::int8 IS NULL OR cp.car_id = $1) AND cp.end_date IS NOT NULL
           AND ($4::timestamptz IS NULL OR (cp.start_date, cp.id) < (($4::timestamptz AT TIME ZONE 'UTC'), $5::int4))
           AND ($6::int8 IS NULL OR cp.address_id = $6)
           AND ($7::int4[] IS NULL OR cp.address_id = ANY($7))
         ORDER BY cp.start_date DESC, cp.id DESC LIMIT $2 OFFSET $3",
        charge_select(costs_ok(&s).await?, alias_table(&s).await?)
    );
    let (before, bid) = q.cursor();
    let rows = sqlx::query_as::<_, ChargeSummary>(&sql)
        .bind(q.car_id).bind(q.limit()).bind(q.offset()).bind(before).bind(bid).bind(q.address_id).bind(q.address_list())
        .fetch_all(&s.db).await?;
    Ok(Json(rows))
}

async fn get_charge(State(s): State<AppState>, Path(id): Path<i64>) -> Result<Response, ApiError> {
    let sql = format!("{} WHERE cp.id = $1", charge_select(costs_ok(&s).await?, alias_table(&s).await?));
    let Some(summary) = sqlx::query_as::<_, ChargeSummary>(&sql).bind(id).fetch_optional(&s.db).await? else {
        return Ok((StatusCode::NOT_FOUND, Json(serde_json::json!({"error": "not found"}))).into_response());
    };
    let points = sqlx::query_as::<_, ChargePoint>(&format!(
        r#"SELECT to_char(date, '{TS}') AS date, battery_level::int4 AS battery_level,
             charge_energy_added::float8 AS charge_energy_added, charger_power::int4 AS charger_power,
             charger_voltage::int4 AS charger_voltage, charger_actual_current::int4 AS charger_actual_current,
             charger_phases::int4 AS charger_phases, fast_charger_present,
             extract(epoch from charges.date)::float8 AS epoch
           FROM charges WHERE charging_process_id = $1 ORDER BY charges.date"#
    )).bind(id).fetch_all(&s.db).await?;
    let mut points = points;
    fill_power(&mut points);
    let (category, charge_kind) = report::session_kind(&s, id).await;
    Ok(Json(ChargeDetail { summary, category, charge_kind, points }).into_response())
}

/// Drive columns + joins (no WHERE). With `journeys`, also the journey id/name of each drive. `al` as in `charge_select`,
/// `rp` the repositioning relation from `repos::rp` (joined as `rp`).
pub(crate) fn drive_select(journeys: bool, al: &str, rp: &str) -> String {
    let (jcols, jjoin) = if journeys {
        (", jd.journey_id::int8 AS journey_id, j.name AS journey_name",
         "LEFT JOIN drivelens.journey_drives jd ON jd.drive_id = d.id LEFT JOIN drivelens.journeys j ON j.id = jd.journey_id")
    } else { ("", "") };
    format!(
        r#"SELECT d.id::int8 AS id, d.car_id::int8 AS car_id,
             to_char(d.start_date, '{TS}') AS start_date, to_char(d.end_date, '{TS}') AS end_date,
             COALESCE(sal.name, gs.name, NULLIF(CONCAT_WS(', ', COALESCE(sa.name, NULLIF(CONCAT_WS(' ', sa.road, sa.house_number), '')), sa.city), '')) AS start_address,
             COALESCE(eal.name, ge.name, NULLIF(CONCAT_WS(', ', COALESCE(ea.name, NULLIF(CONCAT_WS(' ', ea.road, ea.house_number), '')), ea.city), '')) AS end_address,
             d.start_address_id::int8 AS start_address_id, d.end_address_id::int8 AS end_address_id,
             sal.name AS start_alias, eal.name AS end_alias,
             d.distance::float8 AS distance_km, d.duration_min::int4 AS duration_min, d.speed_max::int4 AS speed_max,
             sp.battery_level::int4 AS start_battery_level, ep.battery_level::int4 AS end_battery_level,
             ((d.start_rated_range_km - d.end_rated_range_km) * c.efficiency)::float8 AS energy_kwh,
             CASE WHEN d.distance > 0 THEN ((d.start_rated_range_km - d.end_rated_range_km) * c.efficiency * 1000 / d.distance)::float8 END AS efficiency_wh_km,
             d.outside_temp_avg::float8 AS outside_temp_avg,
             sp.latitude::float8 AS start_lat, sp.longitude::float8 AS start_lng,
             ep.latitude::float8 AS end_lat, ep.longitude::float8 AS end_lng,
             CASE WHEN rp.repos THEN rp.parent_id END AS reposition_of, rp.kids AS repositions{jcols}
           FROM drives d
           JOIN cars c ON c.id = d.car_id
           LEFT JOIN addresses sa ON sa.id = d.start_address_id
           LEFT JOIN addresses ea ON ea.id = d.end_address_id
           LEFT JOIN {al} sal ON sal.address_id = d.start_address_id
           LEFT JOIN {al} eal ON eal.address_id = d.end_address_id
           LEFT JOIN geofences gs ON gs.id = d.start_geofence_id
           LEFT JOIN geofences ge ON ge.id = d.end_geofence_id
           LEFT JOIN positions sp ON sp.id = d.start_position_id
           LEFT JOIN positions ep ON ep.id = d.end_position_id
           LEFT JOIN {rp} rp ON rp.id = d.id
           {jjoin}"#
    )
}

async fn list_drives(State(s): State<AppState>, Query(q): Query<ListParams>) -> ApiResult<Vec<Drive>> {
    // Place expressions match REC-003 / drive_select display names (alias → geofence → name/road+city).
    let sql = format!(
        "{} WHERE ($1::int8 IS NULL OR d.car_id = $1) AND ($4::int8 IS NULL OR d.id = $4) AND d.end_date IS NOT NULL
           AND ($5::timestamptz IS NULL OR (d.start_date, d.id) < (($5::timestamptz AT TIME ZONE 'UTC'), $6::int4))
           AND ($7::text IS NULL OR
                COALESCE(sal.name, gs.name, CONCAT_WS(', ', COALESCE(sa.name, NULLIF(CONCAT_WS(' ', sa.road, sa.house_number), '')), sa.city)) ILIKE $7 ESCAPE '!'
             OR COALESCE(eal.name, ge.name, CONCAT_WS(', ', COALESCE(ea.name, NULLIF(CONCAT_WS(' ', ea.road, ea.house_number), '')), ea.city)) ILIKE $7 ESCAPE '!')
           AND ($8::int8 IS NULL OR d.start_address_id = $8 OR d.end_address_id = $8)
           AND ($9::int4[] IS NULL OR d.start_address_id = ANY($9) OR d.end_address_id = ANY($9))
           ORDER BY d.start_date DESC, d.id DESC LIMIT $2 OFFSET $3",
        { let al = alias_table(&s).await?; drive_select(journey::tables_ok(&s).await?, al, &repos::rp(&s, al).await?) }
    );
    let (before, bid) = q.cursor();
    let pat = q.search_pattern();
    let rows = sqlx::query_as::<_, Drive>(&sql)
        .bind(q.car_id).bind(q.limit()).bind(q.offset()).bind(q.id).bind(before).bind(bid).bind(pat).bind(q.address_id).bind(q.address_list())
        .fetch_all(&s.db).await?;
    Ok(Json(rows))
}

async fn get_drive(State(s): State<AppState>, Path(id): Path<i64>) -> Result<Response, ApiError> {
    let q = ListParams { car_id: None, limit: Some(1), offset: None, id: Some(id), before: None, paged: None, address_id: None, address_ids: None, q: None };
    let Json(mut rows) = list_drives(State(s), Query(q)).await?;
    Ok(match rows.pop() {
        Some(d) => Json(d).into_response(),
        None => (StatusCode::NOT_FOUND, Json(serde_json::json!({"error": "not found"}))).into_response(),
    })
}

#[derive(Serialize, FromRow)]
struct AliasRow {
    address_id: i64,
    name: String,
    original_name: Option<String>,
    updated_at: Option<String>,
}

#[derive(Deserialize)]
struct AliasBody { name: String }

fn alias_select() -> String {
    format!(
        r#"SELECT al.address_id::int8 AS address_id, al.name,
             COALESCE(a.name, NULLIF(CONCAT_WS(' ', a.road, a.house_number), ''), a.display_name) AS original_name,
             to_char(al.updated_at AT TIME ZONE 'UTC', '{TS}') AS updated_at
           FROM drivelens.address_aliases al LEFT JOIN addresses a ON a.id = al.address_id"#
    )
}

const ALIASES_MISSING: &str = "place alias table drivelens.address_aliases is missing or not writable; run deploy/setup.sql and restart the API (see docs/install.md)";
const ALIAS_PRIVS: &str = "SELECT,INSERT,UPDATE,DELETE";

async fn list_aliases(State(s): State<AppState>) -> Result<Response, ApiError> {
    if !aliases_ok(&s, "SELECT").await? { return Ok(bad(StatusCode::SERVICE_UNAVAILABLE, ALIASES_MISSING)); }
    let rows = sqlx::query_as::<_, AliasRow>(&format!("{} ORDER BY al.name", alias_select()))
        .fetch_all(&s.db).await?;
    Ok(Json(rows).into_response())
}

fn bad(code: StatusCode, msg: &str) -> Response {
    (code, Json(serde_json::json!({"error": msg}))).into_response()
}

async fn put_alias(State(s): State<AppState>, Path(id): Path<i64>, Json(b): Json<AliasBody>) -> Result<Response, ApiError> {
    if !aliases_ok(&s, ALIAS_PRIVS).await? { return Ok(bad(StatusCode::SERVICE_UNAVAILABLE, ALIASES_MISSING)); }
    let name = b.name.trim();
    if name.is_empty() || name.chars().count() > 200 {
        return Ok(bad(StatusCode::BAD_REQUEST, "name must be 1-200 characters"));
    }
    let exists: Option<i32> = sqlx::query_scalar("SELECT 1 FROM addresses WHERE id = $1").bind(id).fetch_optional(&s.db).await?;
    if exists.is_none() { return Ok(bad(StatusCode::NOT_FOUND, "address not found")); }
    sqlx::query(
        "INSERT INTO drivelens.address_aliases (address_id, name, updated_at) VALUES ($1, $2, now())
         ON CONFLICT (address_id) DO UPDATE SET name = EXCLUDED.name, updated_at = now()",
    ).bind(id as i32).bind(name).execute(&s.db).await?;
    let row = sqlx::query_as::<_, AliasRow>(&format!("{} WHERE al.address_id = $1", alias_select()))
        .bind(id as i32).fetch_one(&s.db).await?;
    Ok(Json(row).into_response())
}

async fn delete_alias(State(s): State<AppState>, Path(id): Path<i64>) -> Result<Response, ApiError> {
    // an id outside i32 matches no address; `as i32` would wrap onto another row (range check first: it needs no table)
    let Ok(id) = i32::try_from(id) else { return Ok(bad(StatusCode::NOT_FOUND, "no alias")) };
    if !aliases_ok(&s, ALIAS_PRIVS).await? { return Ok(bad(StatusCode::SERVICE_UNAVAILABLE, ALIASES_MISSING)); }
    let r = sqlx::query("DELETE FROM drivelens.address_aliases WHERE address_id = $1").bind(id).execute(&s.db).await?;
    Ok(if r.rows_affected() == 0 { bad(StatusCode::NOT_FOUND, "no alias") } else { StatusCode::NO_CONTENT.into_response() })
}

/// Per-place charge category override (issue #84): pins the report / trends / cost-stats charge type of every
/// session at a TeslaMate address. No row = automatic classification (report::charges_sql).
pub(crate) const CATEGORIES: [&str; 3] = ["home", "supercharger", "other"];

#[derive(Serialize, FromRow)]
struct CategoryRow {
    address_id: i64,
    category: String,
    /// TeslaMate's address name (as `AliasRow::original_name`)
    original_name: Option<String>,
    updated_at: Option<String>,
}

#[derive(Deserialize)]
struct CategoryBody { category: String }

fn category_select() -> String {
    format!(
        r#"SELECT pc.address_id::int8 AS address_id, pc.category,
             COALESCE(a.name, NULLIF(CONCAT_WS(' ', a.road, a.house_number), ''), a.display_name) AS original_name,
             to_char(pc.updated_at AT TIME ZONE 'UTC', '{TS}') AS updated_at
           FROM drivelens.address_categories pc LEFT JOIN addresses a ON a.id = pc.address_id"#
    )
}

const CATEGORIES_MISSING: &str = "place category table drivelens.address_categories is missing or not writable; run deploy/setup.sql and restart the API (see docs/install.md)";

async fn list_categories(State(s): State<AppState>) -> Result<Response, ApiError> {
    if !categories_ok(&s, "SELECT").await? { return Ok(bad(StatusCode::SERVICE_UNAVAILABLE, CATEGORIES_MISSING)); }
    let rows = sqlx::query_as::<_, CategoryRow>(&format!("{} ORDER BY pc.address_id", category_select()))
        .fetch_all(&s.db).await?;
    Ok(Json(rows).into_response())
}

async fn put_category(State(s): State<AppState>, Path(id): Path<i64>, Json(b): Json<CategoryBody>) -> Result<Response, ApiError> {
    if !categories_ok(&s, ALIAS_PRIVS).await? { return Ok(bad(StatusCode::SERVICE_UNAVAILABLE, CATEGORIES_MISSING)); }
    let cat = b.category.trim();
    if !CATEGORIES.contains(&cat) { return Ok(bad(StatusCode::BAD_REQUEST, "category must be home, supercharger or other")); }
    let exists: Option<i32> = sqlx::query_scalar("SELECT 1 FROM addresses WHERE id = $1").bind(id).fetch_optional(&s.db).await?;
    if exists.is_none() { return Ok(bad(StatusCode::NOT_FOUND, "address not found")); }
    sqlx::query(
        "INSERT INTO drivelens.address_categories (address_id, category, updated_at) VALUES ($1, $2, now())
         ON CONFLICT (address_id) DO UPDATE SET category = EXCLUDED.category, updated_at = now()",
    ).bind(id as i32).bind(cat).execute(&s.db).await?;
    let row = sqlx::query_as::<_, CategoryRow>(&format!("{} WHERE pc.address_id = $1", category_select()))
        .bind(id as i32).fetch_one(&s.db).await?;
    Ok(Json(row).into_response())
}

async fn delete_category(State(s): State<AppState>, Path(id): Path<i64>) -> Result<Response, ApiError> {
    // as delete_alias: an id outside i32 matches no address (checked before the table probe)
    let Ok(id) = i32::try_from(id) else { return Ok(bad(StatusCode::NOT_FOUND, "no category")) };
    if !categories_ok(&s, ALIAS_PRIVS).await? { return Ok(bad(StatusCode::SERVICE_UNAVAILABLE, CATEGORIES_MISSING)); }
    let r = sqlx::query("DELETE FROM drivelens.address_categories WHERE address_id = $1").bind(id).execute(&s.db).await?;
    Ok(if r.rows_affected() == 0 { bad(StatusCode::NOT_FOUND, "no category") } else { StatusCode::NO_CONTENT.into_response() })
}

#[derive(Deserialize)]
struct CostBody { amount: f64, currency: String, note: Option<String> }

const COSTS_MISSING: &str = "manual cost table drivelens.charge_costs is missing or not writable; run deploy/setup.sql and restart the API (see docs/install.md)";

async fn charge_response(s: &AppState, id: i64) -> Result<Response, ApiError> {
    let sql = format!("{} WHERE cp.id = $1", charge_select(costs_ok(s).await?, alias_table(s).await?));
    Ok(match sqlx::query_as::<_, ChargeSummary>(&sql).bind(id).fetch_optional(&s.db).await? {
        Some(c) => Json(c).into_response(),
        None => bad(StatusCode::NOT_FOUND, "charge not found"),
    })
}

async fn put_cost(State(s): State<AppState>, Path(id): Path<i64>, Json(b): Json<CostBody>) -> Result<Response, ApiError> {
    if !costs_ok(&s).await? { return Ok(bad(StatusCode::SERVICE_UNAVAILABLE, COSTS_MISSING)); }
    if !b.amount.is_finite() || b.amount < 0.0 || b.amount >= 1e9 {
        return Ok(bad(StatusCode::BAD_REQUEST, "amount must be 0..1e9"));
    }
    let cur = b.currency.trim().to_ascii_uppercase();
    if cur.len() != 3 || !cur.bytes().all(|c| c.is_ascii_uppercase()) {
        return Ok(bad(StatusCode::BAD_REQUEST, "currency must be a 3-letter ISO 4217 code"));
    }
    let note = b.note.as_deref().map(str::trim).filter(|n| !n.is_empty());
    if note.map_or(false, |n| n.chars().count() > 500) { return Ok(bad(StatusCode::BAD_REQUEST, "note too long")); }
    let exists: Option<i32> = sqlx::query_scalar("SELECT 1 FROM charging_processes WHERE id = $1").bind(id).fetch_optional(&s.db).await?;
    if exists.is_none() { return Ok(bad(StatusCode::NOT_FOUND, "charge not found")); }
    sqlx::query(
        "INSERT INTO drivelens.charge_costs (charging_process_id, amount, currency, note, updated_at)
         VALUES ($1, $2::float8::numeric(12,2), $3, $4, now())
         ON CONFLICT (charging_process_id) DO UPDATE
         SET amount = EXCLUDED.amount, currency = EXCLUDED.currency, note = EXCLUDED.note, updated_at = now()",
    ).bind(id as i32).bind(b.amount).bind(&cur).bind(note).execute(&s.db).await?;
    charge_response(&s, id).await
}

async fn delete_cost(State(s): State<AppState>, Path(id): Path<i64>) -> Result<Response, ApiError> {
    if !costs_ok(&s).await? { return Ok(bad(StatusCode::SERVICE_UNAVAILABLE, COSTS_MISSING)); }
    // an id outside i32 matches no session; `as i32` would wrap onto another row
    let Ok(cid) = i32::try_from(id) else { return Ok(bad(StatusCode::NOT_FOUND, "charge not found")) };
    sqlx::query("DELETE FROM drivelens.charge_costs WHERE charging_process_id = $1").bind(cid).execute(&s.db).await?;
    // idempotent: returns the charge with the TeslaMate cost (if any) now in effect
    charge_response(&s, id).await
}

const SETUP_HINT: &str = "run deploy/setup.sql once as the TeslaMate DB admin (see docs/install.md)";

/// Our own schema; TeslaMate's tables are never modified. Idempotent and never fatal:
/// - fresh install (setup.sql made the API role owner of / CREATE on schema `drivelens`): everything is created here;
/// - older installs where an admin pre-created the tables and the API role has no CREATE right: every step sees
///   the object already exists and does nothing; anything missing just disables that feature with a log line.
/// (Deliberately not sqlx's migrator: its bookkeeping table would itself need CREATE rights and would conflict
///  with schemas created by the old SQL files.)
async fn migrate(db: &PgPool) -> anyhow::Result<()> {
    let has_schema: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_namespace WHERE nspname = 'drivelens')").fetch_one(db).await?;
    if !has_schema {
        if let Err(e) = sqlx::query("CREATE SCHEMA IF NOT EXISTS drivelens").execute(db).await {
            tracing::error!("schema drivelens does not exist and cannot be created ({e}); {SETUP_HINT}. Read-only features still work.");
            return Ok(());
        }
    }
    let exists: Option<String> = sqlx::query_scalar("SELECT to_regclass('drivelens.address_aliases')::text").fetch_one(db).await?;
    if exists.is_none() {
        if let Err(e) = sqlx::query(
            "CREATE TABLE IF NOT EXISTS drivelens.address_aliases (
                address_id integer PRIMARY KEY REFERENCES public.addresses(id) ON DELETE CASCADE,
                name text NOT NULL CHECK (length(btrim(name)) > 0),
                updated_at timestamptz NOT NULL DEFAULT now())",
        ).execute(db).await { tracing::warn!("place aliases disabled: cannot create drivelens.address_aliases ({e}); {SETUP_HINT}"); }
    }
    let exists: Option<String> = sqlx::query_scalar("SELECT to_regclass('drivelens.address_categories')::text").fetch_one(db).await?;
    if exists.is_none() {
        if let Err(e) = sqlx::query(
            "CREATE TABLE IF NOT EXISTS drivelens.address_categories (
                address_id integer PRIMARY KEY REFERENCES public.addresses(id) ON DELETE CASCADE,
                category text NOT NULL CHECK (category IN ('home', 'supercharger', 'other')),
                updated_at timestamptz NOT NULL DEFAULT now())",
        ).execute(db).await { tracing::warn!("place categories disabled: cannot create drivelens.address_categories ({e}); {SETUP_HINT}"); }
    }
    let has: Option<String> = sqlx::query_scalar("SELECT to_regclass('drivelens.charge_costs')::text").fetch_one(db).await?;
    if has.is_none() {
        if let Err(e) = sqlx::query(
            "CREATE TABLE IF NOT EXISTS drivelens.charge_costs (
                charging_process_id integer PRIMARY KEY REFERENCES public.charging_processes(id) ON DELETE CASCADE,
                amount numeric(12,2) NOT NULL CHECK (amount >= 0),
                currency char(3) NOT NULL CHECK (currency ~ '^[A-Z]{3}$'),
                note text,
                updated_at timestamptz NOT NULL DEFAULT now())",
        ).execute(db).await { tracing::warn!("manual charge costs disabled: cannot create drivelens.charge_costs ({e}); {SETUP_HINT}"); }
    }
    journey::try_create_tables(db).await;
    phase2::try_migrate(db).await;
    push::try_migrate(db).await;
    auth::try_migrate(db).await;   // after push: links push_subscriptions to devices
    repos::try_migrate(db).await;
    Ok(())
}

/// One startup line per feature so a misconfigured install is obvious in `docker compose logs drivelens-api`.
async fn log_features(s: &AppState) {
    let teslamate: bool = sqlx::query_scalar("SELECT to_regclass('public.drives') IS NOT NULL AND has_table_privilege('public.drives', 'SELECT')")
        .fetch_one(&s.db).await.unwrap_or(false);
    if !teslamate { tracing::error!("cannot read TeslaMate tables (public.drives); {SETUP_HINT}"); }
    let f = [("teslamate read", teslamate), ("place aliases", aliases_ok(s, ALIAS_PRIVS).await.unwrap_or(false)),
        ("place categories", categories_ok(s, ALIAS_PRIVS).await.unwrap_or(false)),
        ("manual costs", costs_ok(s).await.unwrap_or(false)), ("journeys", journey::tables_ok(s).await.unwrap_or(false)),
        ("suggestion dismissal", journey::dismiss_ok(s).await.unwrap_or(false)),
        ("journey cover", phase2::cover_ok(s).await.unwrap_or(false)), ("weather cache", phase2::weather_ok(s).await.unwrap_or(false)),
        ("web push", push::push_ok(s).await.unwrap_or(false)), ("device auth", s.auth.available()),
        ("shared settings", repos::settings_ok(s, "SELECT,INSERT,UPDATE,DELETE").await.unwrap_or(false))];
    let off: Vec<&str> = f.iter().filter(|x| !x.1).map(|x| x.0).collect();
    if off.is_empty() { tracing::info!("all features enabled (API level {API_LEVEL})"); }
    else { tracing::warn!("disabled features: {} — {SETUP_HINT}", off.join(", ")); }
}

async fn drive_path(State(s): State<AppState>, Path(id): Path<i64>) -> ApiResult<Vec<PathPoint>> {
    let rows = sqlx::query_as::<_, PathPoint>(&format!(
        r#"SELECT to_char(date, '{TS}') AS date, latitude::float8 AS lat, longitude::float8 AS lng,
             speed::int4 AS speed, elevation::int4 AS elevation, battery_level::int4 AS battery_level
           FROM positions WHERE drive_id = $1 ORDER BY positions.date"#
    )).bind(id).fetch_all(&s.db).await?;
    Ok(Json(rows))
}

/// Official hosted web app (PWA). Apps (Tauri) are always allowed as well.
const DEFAULT_WEB_ORIGIN: &str = "https://drivelens-app.oharuru.com";
/// Tauri webview origins: macOS/iOS (tauri://localhost), Windows/Android (http(s)://tauri.localhost).
const TAURI_ORIGINS: [&str; 3] = ["tauri://localhost", "http://tauri.localhost", "https://tauri.localhost"];

/// Parsed CORS policy: `None` = any origin, else the explicit list (always incl. the Tauri origins).
/// DRIVELENS_CORS_ORIGINS (or the older CORS_ORIGINS): comma-separated origins, `*` = any origin.
/// Unset → the official web app + Tauri apps. Auth is a bearer token (no cookies), so CORS is about
/// which web pages may use the API from a browser, not about authentication.
fn cors_origins(raw: Option<String>) -> Option<Vec<String>> {
    let raw = raw.filter(|v| !v.trim().is_empty()).unwrap_or_else(|| DEFAULT_WEB_ORIGIN.to_string());
    let mut list: Vec<String> = Vec::new();
    for o in raw.split(',').map(|o| o.trim().trim_end_matches('/')).filter(|o| !o.is_empty()) {
        if o == "*" { return None; }
        if !list.iter().any(|x| x.eq_ignore_ascii_case(o)) { list.push(o.to_ascii_lowercase()); }
    }
    for t in TAURI_ORIGINS { if !list.iter().any(|x| x == t) { list.push(t.to_string()); } }
    Some(list)
}

fn cors_layer() -> CorsLayer {
    let raw = std::env::var("DRIVELENS_CORS_ORIGINS").ok().filter(|v| !v.trim().is_empty())
        .or_else(|| std::env::var("CORS_ORIGINS").ok());
    let base = CorsLayer::new()
        .allow_methods([axum::http::Method::GET, axum::http::Method::POST, axum::http::Method::PATCH, axum::http::Method::PUT, axum::http::Method::DELETE, axum::http::Method::OPTIONS])
        .allow_headers([header::AUTHORIZATION, header::CONTENT_TYPE])
        .max_age(std::time::Duration::from_secs(600))
        // Chrome Private Network Access: lets the https web app reach an https server on a LAN / tailnet address
        .allow_private_network(true);
    match cors_origins(raw) {
        None => { tracing::info!("CORS: any origin"); base.allow_origin(Any) }
        Some(list) => {
            tracing::info!("CORS: allowed origins {}", list.join(", "));
            let vals: Vec<axum::http::HeaderValue> = list.iter().filter_map(|o| match o.parse() {
                Ok(v) => Some(v), Err(_) => { tracing::warn!("CORS: ignoring invalid origin {o:?}"); None } }).collect();
            base.allow_origin(vals)
        }
    }
}

#[cfg(test)]
mod cors_tests {
    use super::*;
    #[test]
    fn default_is_official_web_plus_tauri() {
        let l = cors_origins(None).unwrap();
        assert_eq!(l[0], DEFAULT_WEB_ORIGIN);
        assert!(l.contains(&"tauri://localhost".to_string()) && l.contains(&"http://tauri.localhost".to_string()));
    }
    #[test]
    fn star_means_any() { assert!(cors_origins(Some("https://a.example, *".into())).is_none()); }
    #[test]
    fn custom_list_keeps_tauri_and_dedups() {
        let l = cors_origins(Some(" https://A.example/ ,https://a.example,,tauri://localhost".into())).unwrap();
        assert_eq!(l, vec!["https://a.example", "tauri://localhost", "http://tauri.localhost", "https://tauri.localhost"]);
    }
    async fn preflight(origin: &str) -> axum::http::Response<axum::body::Body> {
        use tower::ServiceExt;
        let app: Router = Router::new().route("/api/cars", get(|| async { "x" })).layer(cors_layer());
        app.oneshot(axum::http::Request::builder().method("OPTIONS").uri("/api/cars")
            .header("origin", origin).header("access-control-request-method", "GET")
            .header("access-control-request-headers", "authorization")
            .body(axum::body::Body::empty()).unwrap()).await.unwrap()
    }
    #[tokio::test]
    async fn preflight_default_policy() {
        let r = preflight(DEFAULT_WEB_ORIGIN).await;
        let h = r.headers();
        assert_eq!(h.get("access-control-allow-origin").unwrap(), DEFAULT_WEB_ORIGIN);
        assert!(h.get("access-control-allow-headers").unwrap().to_str().unwrap().contains("authorization"));
        assert_eq!(preflight("http://tauri.localhost").await.headers().get("access-control-allow-origin").unwrap(), "http://tauri.localhost");
        assert!(preflight("https://evil.example").await.headers().get("access-control-allow-origin").is_none());
    }
}

#[cfg(test)]
mod auth_tests {
    use super::*;
    use auth::{client_key, record_failure, FailMap, FAIL_MAX_KEYS};
    fn req(peer: &str, hdrs: &[(&str, &str)]) -> Request {
        let mut b = axum::http::Request::builder().uri("/api/cars");
        for (k, v) in hdrs { b = b.header(*k, *v); }
        let mut r = b.body(axum::body::Body::empty()).unwrap();
        r.extensions_mut().insert(axum::extract::ConnectInfo::<std::net::SocketAddr>(peer.parse().unwrap()));
        r
    }
    #[test]
    fn headers_ignored_by_default() {
        let r = req("203.0.113.9:5555", &[("cf-connecting-ip", "1.2.3.4"), ("x-forwarded-for", "5.6.7.8")]);
        assert_eq!(client_key(&r, false), "203.0.113.9");
        let r = req("127.0.0.1:5555", &[("cf-connecting-ip", "1.2.3.4")]);
        assert_eq!(client_key(&r, false), "127.0.0.1");
    }
    #[test]
    fn headers_trusted_only_from_local_proxy() {
        assert_eq!(client_key(&req("172.18.0.3:1", &[("cf-connecting-ip", "1.2.3.4")]), true), "1.2.3.4");
        assert_eq!(client_key(&req("127.0.0.1:1", &[("x-forwarded-for", "9.9.9.9, 5.6.7.8")]), true), "5.6.7.8");
        // a public peer cannot pick its own bucket
        assert_eq!(client_key(&req("203.0.113.9:1", &[("cf-connecting-ip", "1.2.3.4")]), true), "203.0.113.9");
        // garbage header values are ignored (no unbounded keys)
        assert_eq!(client_key(&req("127.0.0.1:1", &[("x-forwarded-for", &"a".repeat(5000))]), true), "127.0.0.1");
        assert_eq!(client_key(&req("[2001:db8:1:2:3:4:5:6]:1", &[]), false), "2001:db8:1:2::/64");
    }
    #[test]
    fn map_is_bounded() {
        let m: FailMap = Default::default();
        let now = std::time::Instant::now();
        for i in 0..(FAIL_MAX_KEYS + 500) { record_failure(&m, format!("10.0.{}.{}", i / 256, i % 256), now); }
        assert_eq!(m.lock().unwrap().len(), FAIL_MAX_KEYS + 1);   // + the shared overflow bucket
        assert_eq!(record_failure(&m, "10.0.0.0".into(), now), 2);
    }

    fn test_state(db: PgPool, a: auth::AuthState) -> AppState {
        AppState { db, costs_ok: Arc::new(Default::default()), journeys_ok: Arc::new(Default::default()), dismiss_ok: Arc::new(Default::default()),
            cover_ok: Arc::new(Default::default()), weather_ok: Arc::new(Default::default()), push_ok: Arc::new(Default::default()),
            vapid: Arc::new(Default::default()), http: push::push_client().unwrap(), auth: Arc::new(a),
            tpms_cache: Arc::new(summary::TpmsCache::new()), mcp: Arc::new(mcp::Switch::new(true, false)) }
    }
    /// The real router, with a lazy (never connected) pool: only routes that need no database are reached.
    fn real_app(a: auth::AuthState) -> Router {
        router(test_state(PgPoolOptions::new().connect_lazy("postgres://nobody@127.0.0.1:1/none").unwrap(), a))
    }

    async fn send(app: &Router, method: &str, path: &str, token: Option<&str>, body: Option<serde_json::Value>) -> (StatusCode, serde_json::Value) {
        use tower::ServiceExt;
        let mut b = axum::http::Request::builder().method(method).uri(path).header("user-agent", "drivelens-test");
        if let Some(t) = token { b = b.header("authorization", format!("Bearer {t}")); }
        if body.is_some() { b = b.header("content-type", "application/json"); }
        let r = b.body(body.map_or(axum::body::Body::empty(), |v| axum::body::Body::from(v.to_string()))).unwrap();
        let res = app.clone().oneshot(r).await.unwrap();
        let st = res.status();
        let bytes = axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap();
        (st, serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null))
    }

    /// Minimal stand-in for the TeslaMate tables the db_* tests reach: only the columns read by /api/cars, the
    /// drive / charge / address selects (journey detail, charge cost, place alias) and get_charge. Idempotent:
    /// existing tables (e.g. testdata/schema.sql) are left alone, and the seed rows (TM_SEED, obviously fictional) are
    /// only added when no usable row exists. Test databases only — DriveLens itself never writes to these tables.
    const TM_TABLES: [&str; 10] = [
        "CREATE TABLE IF NOT EXISTS public.cars (id smallserial PRIMARY KEY, name text, model varchar(255), marketing_name varchar(255),
            vin text, efficiency double precision, display_priority smallint NOT NULL DEFAULT 1)",
        "CREATE TABLE IF NOT EXISTS public.addresses (id serial PRIMARY KEY, display_name varchar(512), name varchar(255),
            house_number varchar(255), road varchar(255), city varchar(255), country varchar(255))",
        "CREATE TABLE IF NOT EXISTS public.geofences (id serial PRIMARY KEY, name varchar(255) NOT NULL)",
        "CREATE TABLE IF NOT EXISTS public.positions (id serial PRIMARY KEY, date timestamp NOT NULL, latitude numeric(8,6) NOT NULL,
            longitude numeric(9,6) NOT NULL, battery_level smallint, car_id smallint NOT NULL REFERENCES public.cars(id))",
        "CREATE TABLE IF NOT EXISTS public.drives (id serial PRIMARY KEY, start_date timestamp NOT NULL, end_date timestamp,
            outside_temp_avg numeric(4,1), speed_max smallint, distance double precision, duration_min smallint,
            car_id smallint NOT NULL REFERENCES public.cars(id), start_address_id int REFERENCES public.addresses(id),
            end_address_id int REFERENCES public.addresses(id), start_rated_range_km numeric(6,2), end_rated_range_km numeric(6,2),
            start_position_id int, end_position_id int, start_geofence_id int REFERENCES public.geofences(id),
            end_geofence_id int REFERENCES public.geofences(id))",
        "CREATE TABLE IF NOT EXISTS public.charging_processes (id serial PRIMARY KEY, start_date timestamp NOT NULL, end_date timestamp,
            charge_energy_added numeric(8,2), start_battery_level smallint, end_battery_level smallint, duration_min smallint,
            outside_temp_avg numeric(4,1), car_id smallint NOT NULL REFERENCES public.cars(id),
            position_id int NOT NULL REFERENCES public.positions(id), address_id int REFERENCES public.addresses(id),
            geofence_id int REFERENCES public.geofences(id), charge_energy_used numeric(8,2), cost numeric(6,2))",
        "CREATE TABLE IF NOT EXISTS public.charges (id serial PRIMARY KEY, date timestamp NOT NULL, battery_level smallint,
            charge_energy_added numeric(8,2) NOT NULL, charger_actual_current smallint, charger_phases smallint,
            charger_power smallint NOT NULL, charger_voltage smallint, fast_charger_present boolean,
            ideal_battery_range_km numeric(6,2) NOT NULL, charging_process_id int NOT NULL REFERENCES public.charging_processes(id))",
        // read by the report's charge classification (report::charges_sql); also added to test tables made by older fixtures
        // read by energy by temperature (temperature.rs)
        "ALTER TABLE public.drives ADD COLUMN IF NOT EXISTS inside_temp_avg numeric(4,1)",
        "ALTER TABLE public.charges ADD COLUMN IF NOT EXISTS fast_charger_brand varchar(255), ADD COLUMN IF NOT EXISTS fast_charger_type varchar(255)",
        // read by the day timeline (TeslaMate's column is an enum; the API reads it as text)
        "CREATE TABLE IF NOT EXISTS public.states (id serial PRIMARY KEY, state varchar(16) NOT NULL, start_date timestamp NOT NULL,
            end_date timestamp, car_id smallint NOT NULL REFERENCES public.cars(id))",
    ];
    const TM_SEED: [&str; 6] = [
        "INSERT INTO public.cars (name, model, efficiency) SELECT 'Test Car', '3', 0.15 WHERE NOT EXISTS (SELECT 1 FROM public.cars)",
        "INSERT INTO public.addresses (display_name, name, city, country) SELECT 'Test Place, Testville', 'Test Place', 'Testville', 'Testland'
            WHERE NOT EXISTS (SELECT 1 FROM public.addresses)",
        "INSERT INTO public.positions (date, latitude, longitude, battery_level, car_id)
            SELECT '2001-01-01 10:00:00', 0.0001, 0.0001, 80, min(id) FROM public.cars HAVING NOT EXISTS (SELECT 1 FROM public.positions)",
        // a finished drive that is in no journey (db_journey_note_and_auth_reload deletes its journey at the end)
        "INSERT INTO public.drives (start_date, end_date, distance, duration_min, speed_max, start_rated_range_km, end_rated_range_km, car_id,
                start_address_id, end_address_id, start_position_id, end_position_id)
            SELECT '2001-01-01 10:00:00', '2001-01-01 10:30:00', 20.5, 30, 90, 300, 280, c.id, a.id, a.id, p.id, p.id
            FROM (SELECT min(id) AS id FROM public.cars) c, (SELECT min(id) AS id FROM public.addresses) a, (SELECT min(id) AS id FROM public.positions) p
            WHERE NOT EXISTS (SELECT 1 FROM public.drives d WHERE d.end_date IS NOT NULL
                AND d.id NOT IN (SELECT drive_id FROM drivelens.journey_drives))",
        "INSERT INTO public.charging_processes (start_date, end_date, charge_energy_added, charge_energy_used, start_battery_level,
                end_battery_level, duration_min, car_id, position_id, address_id)
            SELECT '2001-01-01 11:00:00', '2001-01-01 12:00:00', 10.5, 11.2, 60, 80, 60, c.id, p.id, a.id
            FROM (SELECT min(id) AS id FROM public.cars) c, (SELECT min(id) AS id FROM public.addresses) a, (SELECT min(id) AS id FROM public.positions) p
            WHERE NOT EXISTS (SELECT 1 FROM public.charging_processes)",
        "INSERT INTO public.charges (date, battery_level, charge_energy_added, charger_power, charger_voltage, charger_actual_current,
                charger_phases, fast_charger_present, ideal_battery_range_km, charging_process_id)
            SELECT '2001-01-01 11:30:00', 70, 5.2, 11, 230, 16, 3, false, 290, min(id) FROM public.charging_processes
            HAVING NOT EXISTS (SELECT 1 FROM public.charges)",
    ];

    /// Pool for the db_* tests (DRIVELENS_TEST_DATABASE_URL, a throwaway database; may start empty): creates the
    /// TeslaMate tables above, runs the first migration (its foreign keys need those tables) and seeds the rows. All
    /// under an advisory lock, because the tests run in parallel and concurrent DDL on a fresh database can fail.
    async fn test_db(url: &str) -> PgPool {
        let db = PgPoolOptions::new().max_connections(3).connect(url).await.unwrap();
        let mut lock = db.acquire().await.unwrap();
        sqlx::query("SELECT pg_advisory_lock(72620078)").execute(&mut *lock).await.unwrap();
        for q in TM_TABLES { sqlx::query(q).execute(&mut *lock).await.unwrap_or_else(|e| panic!("test fixture: {e}\n{q}")); }
        migrate(&db).await.unwrap();
        for q in TM_SEED { sqlx::query(q).execute(&mut *lock).await.unwrap_or_else(|e| panic!("test seed: {e}\n{q}")); }
        sqlx::query("SELECT pg_advisory_unlock(72620078)").execute(&mut *lock).await.unwrap();
        db
    }

    /// Needs DRIVELENS_TEST_DATABASE_URL=postgres://… pointing at a throwaway database (skipped otherwise); an empty
    /// database is enough, `test_db` creates the TeslaMate tables it reads. Migration twice more (idempotent),
    /// owner key → device → pairing → read device → revoke.
    #[tokio::test]
    async fn db_device_flow() {
        let Ok(url) = std::env::var("DRIVELENS_TEST_DATABASE_URL") else { eprintln!("db_device_flow skipped: DRIVELENS_TEST_DATABASE_URL is not set"); return };
        let db = test_db(&url).await;
        migrate(&db).await.unwrap();
        migrate(&db).await.unwrap();
        let key = "test-owner-key-0123456789abcdef";
        let a = auth::AuthState::init(db.clone(), key, auth::OwnerKeyMode::Full).await;
        assert!(a.available(), "device auth tables");
        let state = test_state(db.clone(), a);
        let app = router(state.clone());
        let (st, me) = send(&app, "GET", "/api/auth/me", Some(key), None).await;
        assert_eq!((st, me["kind"].as_str(), me["device_auth"].as_bool()), (StatusCode::OK, Some("owner"), Some(true)));
        let (st, v) = send(&app, "POST", "/api/auth/devices", Some(key), Some(serde_json::json!({"name": " db test \u{0007}"}))).await;
        assert_eq!(st, StatusCode::CREATED, "{v}");
        let t1 = v["token"].as_str().unwrap().to_string();
        assert_eq!(v["device"]["name"], "db test");
        assert_eq!(v["device"]["user_agent"], "drivelens-test");
        let id1 = v["device"]["id"].as_i64().unwrap();
        assert_eq!(send(&app, "GET", "/api/cars", Some(&t1), None).await.0, StatusCode::OK);
        // a device cannot exchange the owner key; full devices issue codes
        assert_eq!(send(&app, "POST", "/api/auth/devices", Some(&t1), Some(serde_json::json!({"name": "x"}))).await.0, StatusCode::FORBIDDEN);
        assert_eq!(send(&app, "POST", "/api/auth/pairings", Some(&t1), Some(serde_json::json!({"scope": "full", "device_ttl_days": 7}))).await.0, StatusCode::BAD_REQUEST);
        let (st, v) = send(&app, "POST", "/api/auth/pairings", Some(&t1), Some(serde_json::json!({"scope": "read", "device_ttl_days": 7}))).await;
        assert_eq!(st, StatusCode::CREATED, "{v}");
        let code = v["code"].as_str().unwrap().to_lowercase();
        assert_eq!(code.len(), 9);
        let (st, v) = send(&app, "POST", "/api/auth/pair", None, Some(serde_json::json!({"code": code, "name": "family"}))).await;
        assert_eq!(st, StatusCode::CREATED, "{v}");
        let t2 = v["token"].as_str().unwrap().to_string();
        let id2 = v["device"]["id"].as_i64().unwrap();
        assert_eq!(v["device"]["scope"], "read");
        assert!(v["device"]["expires_at"].is_string());
        let (st, v) = send(&app, "POST", "/api/auth/pair", None, Some(serde_json::json!({"code": code, "name": "again"}))).await;
        assert_eq!((st, v["code"].as_str()), (StatusCode::BAD_REQUEST, Some("invalid_code")), "single use");
        assert_eq!(send(&app, "GET", "/api/cars", Some(&t2), None).await.0, StatusCode::OK);
        let (st, v) = send(&app, "PUT", "/api/addresses/1/alias", Some(&t2), Some(serde_json::json!({"name": "x"}))).await;
        assert_eq!((st, v["code"].as_str()), (StatusCode::FORBIDDEN, Some("read_only")));
        assert_eq!(send(&app, "GET", "/api/auth/devices", Some(&t2), None).await.0, StatusCode::FORBIDDEN);
        let (st, list) = send(&app, "GET", "/api/auth/devices", Some(&t1), None).await;
        assert_eq!(st, StatusCode::OK);
        let list = list.as_array().unwrap();
        assert!(list.iter().any(|d| d["id"] == id1 && d["current"] == true));
        assert!(list.iter().any(|d| d["id"] == id2 && d["current"] == false));
        let (st, v) = send(&app, "PATCH", "/api/auth/devices/current", Some(&t2), Some(serde_json::json!({"name": "family iPad"}))).await;
        assert_eq!((st, v["name"].as_str()), (StatusCode::OK, Some("family iPad")));
        assert_eq!(send(&app, "DELETE", &format!("/api/auth/devices/{id2}"), Some(&t1), None).await.0, StatusCode::NO_CONTENT);
        assert_eq!(send(&app, "GET", "/api/cars", Some(&t2), None).await.0, StatusCode::UNAUTHORIZED, "revoked at once");
        // a reload from the database (as after a restart) keeps device 1 and does not bring device 2 back
        state.auth.refresh(&db).await;
        assert_eq!(send(&app, "GET", "/api/cars", Some(&t1), None).await.0, StatusCode::OK);
        assert_eq!(send(&app, "GET", "/api/cars", Some(&t2), None).await.0, StatusCode::UNAUTHORIZED);
        let fresh = router(test_state(db.clone(), auth::AuthState::init(db.clone(), key, auth::OwnerKeyMode::Full).await));
        assert_eq!(send(&fresh, "GET", "/api/cars", Some(&t1), None).await.0, StatusCode::OK, "after restart");
        assert_eq!(send(&app, "DELETE", "/api/auth/devices/current", Some(&t1), None).await.0, StatusCode::NO_CONTENT);
        assert_eq!(send(&app, "GET", "/api/cars", Some(&t1), None).await.0, StatusCode::UNAUTHORIZED);
    }


    async fn raw(app: &Router, method: &str, path: &str, hdrs: &[(&str, &str)], body: Option<String>) -> (StatusCode, axum::http::HeaderMap, String) {
        use tower::ServiceExt;
        let mut b = axum::http::Request::builder().method(method).uri(path).header("host", "drivelens.example.com").header("user-agent", "mcp-test");
        for (k, v) in hdrs { b = b.header(*k, *v); }
        let mut r = b.body(body.map_or(axum::body::Body::empty(), axum::body::Body::from)).unwrap();
        r.extensions_mut().insert(axum::extract::ConnectInfo::<std::net::SocketAddr>("10.9.0.1:1".parse().unwrap()));
        let res = app.clone().oneshot(r).await.unwrap();
        let (st, h) = (res.status(), res.headers().clone());
        let bytes = axum::body::to_bytes(res.into_body(), 1 << 22).await.unwrap();
        (st, h, String::from_utf8_lossy(&bytes).into_owned())
    }
    async fn rpc(app: &Router, token: &str, hdrs: &[(&str, &str)], body: serde_json::Value) -> (StatusCode, serde_json::Value) {
        let auth = format!("Bearer {token}");
        let mut h = vec![("authorization", auth.as_str()), ("content-type", "application/json"), ("accept", "application/json, text/event-stream")];
        h.extend_from_slice(hdrs);
        let (st, _, b) = raw(app, "POST", "/mcp", &h, Some(body.to_string())).await;
        (st, serde_json::from_str(&b).unwrap_or(serde_json::Value::Null))
    }

    /// /mcp protocol and auth rules that need no database (device tokens in memory).
    #[tokio::test]
    async fn mcp_protocol_and_auth() {
        const OWNER: &str = "owner-key-0123456789abcdefghijklmnop";
        const READ: &str = "dlt_RRRRRRRRRRRRRRRRRRRRRRRRRRRRRRRRRRRRRRRRRRR";
        const FULL: &str = "dlt_FFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFF";
        let mk = || { let a = auth::AuthState::for_tests(OWNER, auth::OwnerKeyMode::Full, true);
            a.add_test_device(READ, 7, auth::Scope::Read, None); a.add_test_device(FULL, 8, auth::Scope::Full, None); real_app(a) };
        let app = mk();
        // unauthenticated: 401 + resource metadata pointer (starts OAuth)
        let (st, h, _) = raw(&app, "POST", "/mcp", &[("content-type", "application/json")], Some("{}".into())).await;
        assert_eq!(st, StatusCode::UNAUTHORIZED);
        let www = h.get("www-authenticate").unwrap().to_str().unwrap();
        assert!(www.contains("resource_metadata=\"https://drivelens.example.com/.well-known/oauth-protected-resource/mcp\""), "{www}");
        let init = serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}}});
        assert_eq!(rpc(&app, OWNER, &[], init.clone()).await.0, StatusCode::UNAUTHORIZED, "owner key refused");
        assert_eq!(rpc(&app, FULL, &[], init.clone()).await.0, StatusCode::FORBIDDEN, "full device refused");
        assert_eq!(rpc(&app, "dlt_nopenopenopenopenopenopenopenopenopenopenope", &[], init.clone()).await.0, StatusCode::UNAUTHORIZED);
        // legacy handshake
        let (st, v) = rpc(&app, READ, &[], init).await;
        assert_eq!(st, StatusCode::OK, "{v}");
        assert_eq!(v["result"]["protocolVersion"], "2025-06-18");
        assert_eq!(v["result"]["serverInfo"]["name"], "drivelens");
        let (st, _, b) = raw(&app, "POST", "/mcp", &[("authorization", &format!("Bearer {READ}")), ("mcp-protocol-version", "2025-06-18")],
            Some(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#.into())).await;
        assert_eq!((st, b.as_str()), (StatusCode::ACCEPTED, ""));
        let (st, v) = rpc(&app, READ, &[("mcp-protocol-version", "2025-06-18")], serde_json::json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"})).await;
        assert_eq!(st, StatusCode::OK);
        let tools = v["result"]["tools"].as_array().unwrap();
        assert!(tools.iter().any(|t| t["name"] == "list_drives") && tools.iter().all(|t| t["annotations"]["readOnlyHint"] == true));
        assert!(v["result"].get("resultType").is_none(), "legacy results stay as they were");
        // modern (2026-07-28): per-request _meta, headers must match the body
        let meta = serde_json::json!({"io.modelcontextprotocol/protocolVersion": "2026-07-28", "io.modelcontextprotocol/clientCapabilities": {}});
        let disc = serde_json::json!({"jsonrpc": "2.0", "id": "d", "method": "server/discover", "params": {"_meta": meta}});
        let (st, v) = rpc(&app, READ, &[("mcp-protocol-version", "2026-07-28"), ("mcp-method", "server/discover")], disc.clone()).await;
        assert_eq!(st, StatusCode::OK, "{v}");
        assert_eq!(v["result"]["resultType"], "complete");
        assert_eq!(v["result"]["supportedVersions"][0], "2026-07-28");
        assert_eq!(v["result"]["_meta"]["io.modelcontextprotocol/serverInfo"]["name"], "drivelens");
        let (st, v) = rpc(&app, READ, &[("mcp-protocol-version", "2026-07-28"), ("mcp-method", "tools/list")], disc.clone()).await;
        assert_eq!((st, v["error"]["code"].as_i64()), (StatusCode::BAD_REQUEST, Some(-32020)), "Mcp-Method mismatch");
        let call = serde_json::json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "nope", "arguments": {}, "_meta": meta}});
        let (st, v) = rpc(&app, READ, &[("mcp-protocol-version", "2026-07-28"), ("mcp-method", "tools/call"), ("mcp-name", "list_cars")], call.clone()).await;
        assert_eq!((st, v["error"]["code"].as_i64()), (StatusCode::BAD_REQUEST, Some(-32020)), "Mcp-Name mismatch");
        let (st, v) = rpc(&app, READ, &[("mcp-protocol-version", "2026-07-28"), ("mcp-method", "tools/call"), ("mcp-name", "=?base64?bm9wZQ==?=")], call).await;
        assert_eq!((st, v["error"]["code"].as_i64()), (StatusCode::OK, Some(-32602)), "base64 Mcp-Name decoded; unknown tool");
        let (st, v) = rpc(&app, READ, &[("mcp-protocol-version", "1900-01-01")], serde_json::json!({"jsonrpc": "2.0", "id": 4, "method": "tools/list"})).await;
        assert_eq!((st, v["error"]["code"].as_i64()), (StatusCode::BAD_REQUEST, Some(-32022)));
        assert_eq!(v["error"]["data"]["supported"][0], "2026-07-28");
        let (st, v) = rpc(&app, READ, &[("mcp-protocol-version", "2026-07-28"), ("mcp-method", "nope/nope")],
            serde_json::json!({"jsonrpc": "2.0", "id": 5, "method": "nope/nope", "params": {"_meta": meta}})).await;
        assert_eq!((st, v["error"]["code"].as_i64()), (StatusCode::NOT_FOUND, Some(-32601)));
        // bad origin, GET stream
        let (st, _, _) = raw(&app, "POST", "/mcp", &[("authorization", &format!("Bearer {READ}")), ("origin", "https://evil.example.net")], Some("{}".into())).await;
        assert_eq!(st, StatusCode::FORBIDDEN);
        assert_eq!(raw(&app, "GET", "/mcp", &[("authorization", &format!("Bearer {READ}"))], None).await.0, StatusCode::METHOD_NOT_ALLOWED);
        // discovery documents
        let (st, _, b) = raw(&app, "GET", "/.well-known/oauth-protected-resource/mcp", &[], None).await;
        let v: serde_json::Value = serde_json::from_str(&b).unwrap();
        assert_eq!((st, v["resource"].as_str(), v["authorization_servers"][0].as_str()),
            (StatusCode::OK, Some("https://drivelens.example.com/mcp"), Some("https://drivelens.example.com")));
        let (_, _, b) = raw(&app, "GET", "/.well-known/oauth-authorization-server", &[], None).await;
        let v: serde_json::Value = serde_json::from_str(&b).unwrap();
        assert_eq!(v["code_challenge_methods_supported"][0], "S256");
        assert_eq!(v["registration_endpoint"], "https://drivelens.example.com/oauth/register");
        // off: 404 everywhere, the rest of the API unchanged
        let a = auth::AuthState::for_tests(OWNER, auth::OwnerKeyMode::Full, true);
        a.add_test_device(READ, 7, auth::Scope::Read, None);
        let mut st_off = test_state(PgPoolOptions::new().connect_lazy("postgres://nobody@127.0.0.1:1/none").unwrap(), a);
        st_off.mcp = Arc::new(mcp::Switch::new(false, false));
        let off = router(st_off);
        for (m, p) in [("POST", "/mcp"), ("GET", "/.well-known/oauth-protected-resource"), ("GET", "/.well-known/oauth-authorization-server"),
                       ("POST", "/oauth/register"), ("GET", "/oauth/authorize"), ("POST", "/oauth/token")] {
            assert_eq!(raw(&off, m, p, &[("authorization", &format!("Bearer {READ}"))], None).await.0, StatusCode::NOT_FOUND, "{m} {p}");
        }
        let (_, _, b) = raw(&off, "GET", "/health", &[], None).await;
        assert!(b.contains("\"mcp\":false"), "{b}");
    }

    /// Full OAuth flow against a throwaway database: register → authorize page → read-only pairing code → code →
    /// token (PKCE) → /mcp tools → refresh rotation → revoke the device.
    #[tokio::test]
    async fn db_mcp_oauth_flow() {
        let Ok(url) = std::env::var("DRIVELENS_TEST_DATABASE_URL") else { eprintln!("db_mcp_oauth_flow skipped: DRIVELENS_TEST_DATABASE_URL is not set"); return };
        let db = test_db(&url).await;
        oauth::try_migrate(&db).await;
        oauth::try_migrate(&db).await;   // idempotent
        let key = "test-owner-key-mcp-0123456789abcdef";
        let a = auth::AuthState::init(db.clone(), key, auth::OwnerKeyMode::Full).await;
        let state = test_state(db.clone(), a);
        assert!(oauth::tables_ok(&state).await);
        let app = router(state.clone());
        let json_of = |b: &str| serde_json::from_str::<serde_json::Value>(b).unwrap_or(serde_json::Value::Null);
        // DCR
        let (st, _, b) = raw(&app, "POST", "/oauth/register", &[("content-type", "application/json")],
            Some(r#"{"redirect_uris":["http://evil.example.net/cb"],"client_name":"x"}"#.into())).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{b}");
        let (st, _, b) = raw(&app, "POST", "/oauth/register", &[("content-type", "application/json")],
            Some(r#"{"redirect_uris":["https://claude.ai/api/mcp/auth_callback"],"client_name":"Test Client","token_endpoint_auth_method":"none"}"#.into())).await;
        assert_eq!(st, StatusCode::CREATED, "{b}");
        let client = json_of(&b)["client_id"].as_str().unwrap().to_string();
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        let challenge = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
        let qs = format!("response_type=code&client_id={client}&redirect_uri=https%3A%2F%2Fclaude.ai%2Fapi%2Fmcp%2Fauth_callback&code_challenge={challenge}&code_challenge_method=S256&state=st4te&scope=read&resource=https%3A%2F%2Fdrivelens.example.com%2Fmcp");
        let (st, h, b) = raw(&app, "GET", &format!("/oauth/authorize?{qs}"), &[("accept-language", "zh-CN")], None).await;
        assert_eq!(st, StatusCode::OK, "{b}");
        assert!(b.contains("Test Client") && b.contains("claude.ai") && b.contains("连接码"), "{b}");
        assert_eq!(h.get("x-frame-options").unwrap(), "DENY");
        assert!(h.get("content-security-policy").unwrap().to_str().unwrap().contains("form-action 'self' https:;"), "the redirect after the form post, and any https redirect after it, is allowed");
        // unknown redirect: error page, never a redirect
        let (st, h, _) = raw(&app, "GET", &format!("/oauth/authorize?response_type=code&client_id={client}&redirect_uri=https%3A%2F%2Fevil.example.net%2F&code_challenge={challenge}&code_challenge_method=S256"), &[], None).await;
        assert!(st == StatusCode::BAD_REQUEST && h.get("location").is_none());
        // a full-access code is refused and kept; a wrong code counts as a failure
        let form = |code: &str| format!("{qs}&code={code}&action=allow");
        let ct = [("content-type", "application/x-www-form-urlencoded")];
        let (_, v) = send(&app, "POST", "/api/auth/pairings", Some(key), Some(serde_json::json!({"scope": "full"}))).await;
        let full = v["code"].as_str().unwrap().to_string();
        let (st, h, b) = raw(&app, "POST", "/oauth/authorize", &ct, Some(form(&full))).await;
        assert!(st == StatusCode::OK && h.get("location").is_none() && b.contains("full-access"), "{b}");
        let (st, _, _) = raw(&app, "POST", "/oauth/authorize", &ct, Some(form("ZZZZ-ZZZZ"))).await;
        assert_eq!(st, StatusCode::OK);
        // deny
        let (st, h, _) = raw(&app, "POST", "/oauth/authorize", &ct, Some(format!("{qs}&action=deny"))).await;
        assert_eq!(st, StatusCode::FOUND);
        assert!(h.get("location").unwrap().to_str().unwrap().contains("error=access_denied"));
        // the read-only code from "Connect AI assistant"
        let (_, v) = send(&app, "POST", "/api/auth/pairings", Some(key), Some(serde_json::json!({"scope": "read", "device_ttl_days": 30}))).await;
        let code = v["code"].as_str().unwrap().to_string();
        let (st, h, b) = raw(&app, "POST", "/oauth/authorize", &ct, Some(form(&code))).await;
        assert_eq!(st, StatusCode::FOUND, "{b}");
        let loc = reqwest::Url::parse(h.get("location").unwrap().to_str().unwrap()).unwrap();
        assert_eq!(loc.host_str(), Some("claude.ai"));
        let q: std::collections::HashMap<String, String> = loc.query_pairs().into_owned().collect();
        assert_eq!(q["state"], "st4te");
        assert_eq!(q["iss"], "https://drivelens.example.com");
        let auth_code = q["code"].clone();
        assert!(raw(&app, "POST", "/oauth/authorize", &ct, Some(form(&code))).await.2.contains("XXXX-XXXX"), "pairing code used up");
        // token: wrong verifier fails and burns the code
        let tok = |c: &str, v: &str| format!("grant_type=authorization_code&code={c}&redirect_uri=https%3A%2F%2Fclaude.ai%2Fapi%2Fmcp%2Fauth_callback&client_id={client}&code_verifier={v}");
        let (st, h, b) = raw(&app, "POST", "/oauth/token", &ct, Some(tok(&auth_code, verifier))).await;
        assert_eq!(st, StatusCode::OK, "{b}");
        assert_eq!(h.get("cache-control").unwrap(), "no-store");
        let t = json_of(&b);
        let (access, refresh) = (t["access_token"].as_str().unwrap().to_string(), t["refresh_token"].as_str().unwrap().to_string());
        assert!(access.starts_with("dlm_") && refresh.starts_with("dlr_") && t["expires_in"] == 3600);
        let (st, _, b) = raw(&app, "POST", "/oauth/token", &ct, Some(tok(&auth_code, verifier))).await;
        assert_eq!((st, json_of(&b)["error"].as_str()), (StatusCode::BAD_REQUEST, Some("invalid_grant")), "code is single use");
        // the device shows up as read-only "Test Client (MCP)" with the code's lifetime
        let (_, list) = send(&app, "GET", "/api/auth/devices", Some(key), None).await;
        let dev = list.as_array().unwrap().iter().find(|d| d["name"] == "Test Client (MCP)").unwrap().clone();
        assert_eq!(dev["scope"], "read");
        assert!(dev["expires_at"].is_string());
        // tools over the OAuth token
        let call = |n: &str, args: serde_json::Value| serde_json::json!({"jsonrpc": "2.0", "id": 9, "method": "tools/call", "params": {"name": n, "arguments": args}});
        let full_schema = sqlx::query_scalar::<_, bool>("SELECT to_regclass('public.updates') IS NOT NULL").fetch_one(&db).await.unwrap();
        const FULL_SCHEMA_ONLY: [&str; 3] = ["car_status", "battery_health", "vampire_drain"];
        for (n, args) in [("list_cars", serde_json::json!({})), ("car_status", serde_json::json!({})), ("list_drives", serde_json::json!({"from": "2000-12-01", "to": "2001-01-31", "tz": "UTC"})),
                          ("list_charges", serde_json::json!({"limit": 5})), ("get_charge", serde_json::json!({"charge_id": 1})), ("monthly_report", serde_json::json!({"month": "2001-01"})),
                          ("trends", serde_json::json!({})), ("year_review", serde_json::json!({"year": 2001})), ("battery_health", serde_json::json!({})), ("vampire_drain", serde_json::json!({})),
                          ("charging_costs", serde_json::json!({})), ("frequent_places", serde_json::json!({})), ("energy_by_temperature", serde_json::json!({})), ("list_journeys", serde_json::json!({})),
                          ("day_timeline", serde_json::json!({"date": "2001-01-01", "tz": "UTC"}))] {
            // the minimal fixture lacks the tables the home summary reads (testdata/schema.sql has them)
            if FULL_SCHEMA_ONLY.contains(&n) && !full_schema { continue; }
            let (st, v) = rpc(&app, &access, &[("mcp-protocol-version", "2025-11-25")], call(n, args)).await;
            assert_eq!(st, StatusCode::OK, "{n}: {v}");
            assert_eq!(v["result"]["isError"], false, "{n}: {v}");
            let text = v["result"]["content"][0]["text"].as_str().unwrap();
            for k in ["latitude", "longitude", "\"lat\"", "\"lng\"", "start_lat", "end_lng", "\"vin\""] { assert!(!text.contains(k), "{n} leaks {k}: {text}"); }
        }
        // a date range around the newest drive finds it
        let day: String = sqlx::query_scalar("SELECT to_char(max(start_date), 'YYYY-MM-DD') FROM drives WHERE end_date IS NOT NULL AND car_id = (SELECT id FROM cars ORDER BY display_priority, id LIMIT 1)").fetch_one(&db).await.unwrap();
        let (_, v) = rpc(&app, &access, &[], call("list_drives", serde_json::json!({"from": day, "to": day, "tz": "UTC"}))).await;
        let d: serde_json::Value = serde_json::from_str(v["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert!(d["count"].as_i64().unwrap() >= 1, "{d}");
        assert!(d["items"].as_array().unwrap().iter().all(|i| i["start_date"].as_str().unwrap().starts_with(&day)), "{d}");
        let (_, v) = rpc(&app, &access, &[], call("get_drive", serde_json::json!({"drive_id": 999999}))).await;
        assert_eq!(v["result"]["isError"], true, "not found → tool error: {v}");
        let (_, v) = rpc(&app, &access, &[], call("list_drives", serde_json::json!({"tz": "Mars/Base"}))).await;
        assert_eq!(v["result"]["isError"], false, "no dates → tz unused: {v}");
        let (_, v) = rpc(&app, &access, &[], call("list_drives", serde_json::json!({"from": "2001-01-01", "tz": "Mars/Base"}))).await;
        assert_eq!(v["result"]["isError"], true, "{v}");
        // refresh rotates; the old refresh token is gone
        let rf = |r: &str| format!("grant_type=refresh_token&refresh_token={r}&client_id={client}");
        let (st, _, b) = raw(&app, "POST", "/oauth/token", &ct, Some(rf(&refresh))).await;
        assert_eq!(st, StatusCode::OK, "{b}");
        let access2 = json_of(&b)["access_token"].as_str().unwrap().to_string();
        assert_eq!(json_of(&raw(&app, "POST", "/oauth/token", &ct, Some(rf(&refresh))).await.2)["error"], "invalid_grant");
        assert_eq!(rpc(&app, &access2, &[], call("list_cars", serde_json::json!({}))).await.0, StatusCode::OK);
        // revoking the device ends every token at once
        assert_eq!(send(&app, "DELETE", &format!("/api/auth/devices/{}", dev["id"]), Some(key), None).await.0, StatusCode::NO_CONTENT);
        assert_eq!(rpc(&app, &access2, &[], call("list_cars", serde_json::json!({}))).await.0, StatusCode::UNAUTHORIZED);
        let n: i64 = sqlx::query_scalar("SELECT count(*) FROM drivelens.oauth_tokens WHERE device_id = $1").bind(dev["id"].as_i64().unwrap()).fetch_one(&db).await.unwrap();
        assert_eq!(n, 0, "tokens deleted with the device");
    }

    /// The MCP switch in /api/settings (api_level 26): off → 404 at once, on → served again; read devices cannot
    /// change it; DRIVELENS_MCP=off locks it; the choice is stored and read back at startup.
    #[tokio::test]
    async fn db_mcp_switch() {
        let Ok(url) = std::env::var("DRIVELENS_TEST_DATABASE_URL") else { eprintln!("db_mcp_switch skipped: DRIVELENS_TEST_DATABASE_URL is not set"); return };
        let db = test_db(&url).await;
        let key = "test-owner-key-switch-0123456789ab";
        let read = "dlt_test-read-switch-0123456789abcdef0123";
        let a = auth::AuthState::init(db.clone(), key, auth::OwnerKeyMode::Full).await;
        a.add_test_device(read, 9_000_001, auth::Scope::Read, None);
        let mut state = test_state(db.clone(), a);
        state.mcp = Arc::new(mcp::Switch::new(false, false));
        let app = router(state.clone());
        let ping = serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "ping"});
        let (st, v) = send(&app, "GET", "/api/settings", Some(key), None).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(v["mcp"], serde_json::json!({"enabled": false, "locked": false}));
        assert_eq!(rpc(&app, read, &[("mcp-protocol-version", "2025-06-18")], ping.clone()).await.0, StatusCode::NOT_FOUND);
        // read-only devices cannot switch it
        assert_eq!(send(&app, "PUT", "/api/settings", Some(read), Some(serde_json::json!({"mcp": {"enabled": true}}))).await.0, StatusCode::FORBIDDEN);
        // on: served at once, OAuth tables created, stored
        let (st, v) = send(&app, "PUT", "/api/settings", Some(key), Some(serde_json::json!({"mcp": {"enabled": true}}))).await;
        assert_eq!(st, StatusCode::OK, "{v}");
        assert_eq!(v["mcp"]["enabled"], true);
        assert!(oauth::tables_ok(&state).await);
        assert_eq!(rpc(&app, read, &[("mcp-protocol-version", "2025-06-18")], ping.clone()).await.0, StatusCode::OK);
        assert_eq!(mcp::stored(&db).await, Some(true));
        assert!(raw(&app, "GET", "/health", &[], None).await.2.contains("\"mcp\":true"));
        // off again
        let (st, v) = send(&app, "PUT", "/api/settings", Some(key), Some(serde_json::json!({"mcp": {"enabled": false}}))).await;
        assert_eq!((st, &v["mcp"]["enabled"]), (StatusCode::OK, &serde_json::json!(false)));
        assert_eq!(rpc(&app, read, &[("mcp-protocol-version", "2025-06-18")], ping.clone()).await.0, StatusCode::NOT_FOUND);
        assert_eq!(mcp::stored(&db).await, Some(false));
        // locked by DRIVELENS_MCP=off: cannot be turned on
        let mut locked = state.clone();
        locked.mcp = Arc::new(mcp::Switch::new(true, true));
        assert!(!locked.mcp.is_on());
        let lapp = router(locked);
        let (st, v) = send(&lapp, "PUT", "/api/settings", Some(key), Some(serde_json::json!({"mcp": {"enabled": true}}))).await;
        assert_eq!(st, StatusCode::CONFLICT, "{v}");
        assert_eq!(send(&lapp, "GET", "/api/settings", Some(key), None).await.1["mcp"], serde_json::json!({"enabled": false, "locked": true}));
    }

    /// Every route of the real router: only POST /api/auth/pair is reachable without Authorization.
    #[tokio::test]
    async fn only_pair_is_public() {
        use tower::ServiceExt;
        let routes = [("GET", "/api/health"), ("GET", "/api/cars"), ("GET", "/api/cars/1/summary"), ("GET", "/api/cars/1/status"),
            ("GET", "/api/cars/1/last-activity"), ("GET", "/api/cars/1/stats"), ("GET", "/api/cars/1/report"), ("GET", "/api/cars/1/trends"),
            ("GET", "/api/cars/1/footprint"), ("GET", "/api/cars/1/battery"), ("GET", "/api/cars/1/vampire"), ("GET", "/api/cars/1/charging-costs"), ("GET", "/api/cars/1/year-review"), ("GET", "/api/cars/1/tpms-history"), ("GET", "/api/cars/1/timeline"), ("GET", "/api/cars/1/places"), ("GET", "/api/cars/1/temperature"), ("PUT", "/api/places/hidden"), ("GET", "/api/charges"), ("GET", "/api/charges/1"),
            ("PUT", "/api/charges/1/cost"), ("DELETE", "/api/charges/1/cost"), ("GET", "/api/drives"), ("GET", "/api/cars/1/months"),
            ("GET", "/api/journeys"), ("POST", "/api/journeys"), ("GET", "/api/journeys/suggestions"), ("POST", "/api/journeys/suggestions/dismiss"),
            ("DELETE", "/api/journeys/suggestions/dismissed"), ("GET", "/api/journeys/1"), ("PATCH", "/api/journeys/1"), ("DELETE", "/api/journeys/1"),
            ("PUT", "/api/journeys/1/drives"), ("GET", "/api/journeys/1/path"), ("GET", "/api/journeys/1/cover"), ("PUT", "/api/journeys/1/cover"),
            ("DELETE", "/api/journeys/1/cover"), ("GET", "/api/journeys/1/weather"), ("GET", "/api/journeys/1/speed-bands"), ("GET", "/api/drives/1"),
            ("GET", "/api/drives/1/path"), ("GET", "/api/push/key"), ("POST", "/api/push/subscription"), ("POST", "/api/push/subscription/status"),
            ("POST", "/api/push/unsubscribe"), ("POST", "/api/push/test"), ("GET", "/api/addresses/aliases"), ("PUT", "/api/addresses/1/alias"),
            ("DELETE", "/api/addresses/1/alias"), ("GET", "/api/addresses/categories"), ("PUT", "/api/addresses/1/category"), ("DELETE", "/api/addresses/1/category"), ("GET", "/api/auth/me"), ("GET", "/api/auth/devices"), ("POST", "/api/auth/devices"),
            ("DELETE", "/api/auth/devices?except=current"), ("PATCH", "/api/auth/devices/current"), ("DELETE", "/api/auth/devices/current"),
            ("PATCH", "/api/auth/devices/3"), ("DELETE", "/api/auth/devices/3"), ("POST", "/api/auth/pairings")];
        for (i, (m, p)) in routes.iter().enumerate() {
            let app = real_app(auth::AuthState::for_tests(&"k".repeat(32), auth::OwnerKeyMode::Full, false));
            let mut r = axum::http::Request::builder().method(*m).uri(*p).body(axum::body::Body::empty()).unwrap();
            // a fresh client address per request, so the failure limit (429) does not kick in
            r.extensions_mut().insert(axum::extract::ConnectInfo::<std::net::SocketAddr>(format!("10.1.{}.{}:1", i / 200, i % 200).parse().unwrap()));
            assert_eq!(app.oneshot(r).await.unwrap().status(), StatusCode::UNAUTHORIZED, "{m} {p}");
        }
        // the public pairing route is reached (no 401): without device auth it answers 503 device_auth_unavailable
        let app = real_app(auth::AuthState::for_tests(&"k".repeat(32), auth::OwnerKeyMode::Full, false));
        let mut r = axum::http::Request::builder().method("POST").uri("/api/auth/pair").header("content-type", "application/json")
            .body(axum::body::Body::from(r#"{"code":"7KQ2-M9XD","name":"x"}"#)).unwrap();
        r.extensions_mut().insert(axum::extract::ConnectInfo::<std::net::SocketAddr>("10.2.0.1:1".parse().unwrap()));
        let res = app.oneshot(r).await.unwrap();
        assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
        let body = axum::body::to_bytes(res.into_body(), 1 << 16).await.unwrap();
        assert!(String::from_utf8_lossy(&body).contains("device_auth_unavailable"));
        // unauthenticated /health still works and reports current API_LEVEL
        let app = real_app(auth::AuthState::for_tests(&"k".repeat(32), auth::OwnerKeyMode::Full, false));
        let res = app.oneshot(axum::http::Request::builder().uri("/health").body(axum::body::Body::empty()).unwrap()).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let body = axum::body::to_bytes(res.into_body(), 1 << 16).await.unwrap();
        assert!(String::from_utf8_lossy(&body).contains(&format!("\"api_level\":{API_LEVEL}")));
    }

    /// GET /api/auth/me without device auth: owner, device_auth false, mode full.
    #[tokio::test]
    async fn me_without_device_auth() {
        use tower::ServiceExt;
        let key = "k".repeat(32);
        let app = real_app(auth::AuthState::for_tests(&key, auth::OwnerKeyMode::Full, false));
        let res = app.oneshot(axum::http::Request::builder().uri("/api/auth/me").header("authorization", format!("Bearer {key}"))
            .body(axum::body::Body::empty()).unwrap()).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let v: serde_json::Value = serde_json::from_slice(&axum::body::to_bytes(res.into_body(), 1 << 16).await.unwrap()).unwrap();
        assert_eq!(v, serde_json::json!({"kind": "owner", "device": null, "device_auth": false, "owner_key_mode": "full"}));
    }

    /// api-records CB-1: a DELETE id outside i32 answers 404 before any query (the pool here is never connected).
    #[tokio::test]
    async fn delete_out_of_range_id_is_404() {
        let key = "k".repeat(32);
        let state = test_state(PgPoolOptions::new().connect_lazy("postgres://nobody@127.0.0.1:1/none").unwrap(),
            auth::AuthState::for_tests(&key, auth::OwnerKeyMode::Full, false));
        state.costs_ok.store(true, std::sync::atomic::Ordering::Relaxed);
        let app = router(state);
        for id in [4294967297i64, -4294967295, i64::MAX] {
            let (st, v) = send(&app, "DELETE", &format!("/api/addresses/{id}/alias"), Some(&key), None).await;
            assert_eq!((st, v), (StatusCode::NOT_FOUND, serde_json::json!({"error": "no alias"})), "alias {id}");
            let (st, v) = send(&app, "DELETE", &format!("/api/addresses/{id}/category"), Some(&key), None).await;
            assert_eq!((st, v), (StatusCode::NOT_FOUND, serde_json::json!({"error": "no category"})), "category {id}");
            let (st, v) = send(&app, "DELETE", &format!("/api/charges/{id}/cost"), Some(&key), None).await;
            assert_eq!((st, v), (StatusCode::NOT_FOUND, serde_json::json!({"error": "charge not found"})), "cost {id}");
        }
    }

    /// Needs DRIVELENS_TEST_DATABASE_URL (see db_device_flow). api-records CB-1: DELETE with id + 2^32 must not
    /// remove the cost / alias of record `id`.
    #[tokio::test]
    async fn db_delete_out_of_range_keeps_other_rows() {
        let Ok(url) = std::env::var("DRIVELENS_TEST_DATABASE_URL") else { eprintln!("db_delete_out_of_range_keeps_other_rows skipped: DRIVELENS_TEST_DATABASE_URL is not set"); return };
        let db = test_db(&url).await;
        migrate(&db).await.unwrap();
        let key = "test-owner-key-range-0123456789abcdef";
        let app = router(test_state(db.clone(), auth::AuthState::init(db.clone(), key, auth::OwnerKeyMode::Full).await));
        let charge: i64 = sqlx::query_scalar("SELECT id::int8 FROM charging_processes ORDER BY id LIMIT 1").fetch_one(&db).await.unwrap();
        let (st, c) = send(&app, "PUT", &format!("/api/charges/{charge}/cost"), Some(key), Some(serde_json::json!({"amount": 12.5, "currency": "EUR"}))).await;
        assert_eq!((st, c["cost_source"].as_str()), (StatusCode::OK, Some("manual")), "{c}");
        assert_eq!(send(&app, "DELETE", &format!("/api/charges/{}/cost", charge + (1 << 32)), Some(key), None).await.0, StatusCode::NOT_FOUND);
        let (_, c) = send(&app, "GET", &format!("/api/charges/{charge}"), Some(key), None).await;
        assert_eq!(c["cost_source"], "manual", "cost kept");
        assert_eq!(send(&app, "DELETE", &format!("/api/charges/{charge}/cost"), Some(key), None).await.0, StatusCode::OK);

        let addr: i64 = sqlx::query_scalar("SELECT id::int8 FROM addresses ORDER BY id LIMIT 1").fetch_one(&db).await.unwrap();
        assert_eq!(send(&app, "PUT", &format!("/api/addresses/{addr}/alias"), Some(key), Some(serde_json::json!({"name": "range test"}))).await.0, StatusCode::OK);
        assert_eq!(send(&app, "DELETE", &format!("/api/addresses/{}/alias", addr + (1 << 32)), Some(key), None).await.0, StatusCode::NOT_FOUND);
        let (_, list) = send(&app, "GET", "/api/addresses/aliases", Some(key), None).await;
        assert!(list.as_array().unwrap().iter().any(|a| a["address_id"] == addr), "alias kept: {list}");
        assert_eq!(send(&app, "DELETE", &format!("/api/addresses/{addr}/alias"), Some(key), None).await.0, StatusCode::NO_CONTENT);
    }

    /// Report split counts, trend kWh and charging-cost split counts (home, supercharger, other) of `car` for the current UTC month.
    async fn charge_kinds(app: &Router, key: &str, car: i64, month: &str) -> ([i64; 3], [f64; 3], [i64; 3]) {
        let (st, r) = send(app, "GET", &format!("/api/cars/{car}/report?month={month}&tz=UTC"), Some(key), None).await;
        assert_eq!(st, StatusCode::OK, "{r}");
        let (st, t) = send(app, "GET", &format!("/api/cars/{car}/trends?month={month}&tz=UTC"), Some(key), None).await;
        assert_eq!(st, StatusCode::OK, "{t}");
        let (st, c) = send(app, "GET", &format!("/api/cars/{car}/charging-costs?months=1&tz=UTC"), Some(key), None).await;
        assert_eq!(st, StatusCode::OK, "{c}");
        let count = |v: &serde_json::Value, k: &str| v.as_array().unwrap().iter().find(|b| b["kind"] == k).unwrap()["count"].as_i64().unwrap();
        let m = t["months"].as_array().unwrap().iter().find(|m| m["month"] == month).unwrap();
        let ks = ["home", "supercharger", "other"];
        (ks.map(|k| count(&r["split"], k)), ks.map(|k| m[format!("{k}_kwh")].as_f64().unwrap()), ks.map(|k| count(&c["split"], k)))
    }

    /// Needs DRIVELENS_TEST_DATABASE_URL (see db_device_flow). Issue #84 (api-insights INS-046 – INS-049, api-records
    /// REC-097 – REC-099 / REC-110, api-storage STOR-072): a per-place category wins over the automatic charge type in the monthly report, trends and
    /// charging cost stats; clearing it restores the automatic type; unknown values are rejected; without the table
    /// (privilege revoked) classification stays automatic and the category endpoints answer 503.
    #[tokio::test]
    async fn db_place_category() {
        let Ok(url) = std::env::var("DRIVELENS_TEST_DATABASE_URL") else { eprintln!("db_place_category skipped: DRIVELENS_TEST_DATABASE_URL is not set"); return };
        let db = test_db(&url).await;
        let ex = |q: &'static str| { let db = db.clone(); async move { sqlx::query(q).execute(&db).await.unwrap_or_else(|e| panic!("{e}\n{q}")); } };
        // left over from an earlier run that failed half-way
        ex("GRANT ALL ON drivelens.address_categories TO CURRENT_USER").await;
        ex("DELETE FROM public.charges WHERE charging_process_id IN (SELECT cp.id FROM public.charging_processes cp JOIN public.cars c ON c.id = cp.car_id WHERE c.name = 'Category Test Car')").await;
        ex("DELETE FROM public.charging_processes WHERE car_id IN (SELECT id FROM public.cars WHERE name = 'Category Test Car')").await;
        ex("DELETE FROM public.positions WHERE car_id IN (SELECT id FROM public.cars WHERE name = 'Category Test Car')").await;
        ex("DELETE FROM public.cars WHERE name = 'Category Test Car'").await;
        ex("DELETE FROM public.addresses WHERE display_name LIKE 'Category Test %'").await;

        // own car and places; sessions early in the current UTC month, so report, trends and the 1-month cost window see them.
        // H: two AC sessions (inferred home → home), B: one AC session (→ other), A: one DC session whose
        // brand is '<invalid>' at a place without a Supercharger name (→ other).
        let car: i64 = sqlx::query_scalar("INSERT INTO public.cars (name, model, efficiency) VALUES ('Category Test Car', 'Y', 0.15) RETURNING id::int8")
            .fetch_one(&db).await.unwrap();
        let mut addr = std::collections::HashMap::new();
        for p in ["H", "B", "A"] {
            let id: i64 = sqlx::query_scalar("INSERT INTO public.addresses (display_name, name, city, country) VALUES ('Category Test ' || $1, 'Place ' || $1, 'Testville', 'Testland') RETURNING id::int8")
                .bind(p).fetch_one(&db).await.unwrap();
            addr.insert(p, id);
        }
        let pos: i32 = sqlx::query_scalar("INSERT INTO public.positions (date, latitude, longitude, battery_level, car_id)
            VALUES (date_trunc('month', now() AT TIME ZONE 'UTC'), 0.0002, 0.0002, 50, $1) RETURNING id").bind(car as i16).fetch_one(&db).await.unwrap();
        let mut ses = std::collections::HashMap::new();
        for (i, (p, kwh, min, cost)) in [("H", 10.0, 60, 100.0), ("H", 10.0, 60, 100.0), ("B", 12.0, 60, 200.0), ("A", 30.0, 30, 900.0)].into_iter().enumerate() {
            let id: i64 = sqlx::query_scalar("INSERT INTO public.charging_processes (start_date, end_date, charge_energy_added, duration_min, car_id, position_id, address_id, cost)
                SELECT t, t + make_interval(mins => $3), $2, $3, $4, $5, $6, $7
                FROM (SELECT date_trunc('month', now() AT TIME ZONE 'UTC') + make_interval(hours => $1) AS t) x RETURNING id::int8")
                .bind(2 + 2 * i as i32).bind(kwh).bind(min).bind(car as i16).bind(pos).bind(addr[p] as i32).bind(cost).fetch_one(&db).await.unwrap();
            ses.insert(p, id);
        }
        sqlx::query("INSERT INTO public.charges (date, battery_level, charge_energy_added, charger_power, ideal_battery_range_km, charging_process_id,
                fast_charger_present, fast_charger_brand, fast_charger_type)
            SELECT start_date + interval '10 minutes', 60, 15, 60, 300, id, true, '<invalid>', '<invalid>' FROM public.charging_processes WHERE id = $1")
            .bind(ses["A"] as i32).execute(&db).await.unwrap();

        let key = "test-owner-key-category-0123456789abcdef";
        let app = router(test_state(db.clone(), auth::AuthState::init(db.clone(), key, auth::OwnerKeyMode::Full).await));
        let month: String = sqlx::query_scalar("SELECT to_char(now() AT TIME ZONE 'UTC', 'YYYY-MM')").fetch_one(&db).await.unwrap();
        let auto = ([2, 0, 2], [20.0, 0.0, 42.0], [2, 0, 2]);
        assert_eq!(charge_kinds(&app, key, car, &month).await, auto, "automatic classification");
        let detail = |p: &'static str| { let app = app.clone(); let id = ses[p]; async move {
            let (st, c) = send(&app, "GET", &format!("/api/charges/{id}"), Some(key), None).await;
            assert_eq!(st, StatusCode::OK, "{c}");
            (c["category"].as_str().map(String::from), c["charge_kind"].as_str().map(String::from))
        } };
        assert_eq!(detail("A").await, (None, Some("other".into())));
        assert_eq!(detail("H").await, (None, Some("home".into())));
        let put = |p: &'static str, cat: &'static str| { let app = app.clone(); let a = addr[p]; async move {
            send(&app, "PUT", &format!("/api/addresses/{a}/category"), Some(key), Some(serde_json::json!({"category": cat}))).await
        } };
        let del = |p: &'static str| { let app = app.clone(); let a = addr[p]; async move {
            send(&app, "DELETE", &format!("/api/addresses/{a}/category"), Some(key), None).await
        } };

        // each kind wins over the automatic type: DC 'other' → supercharger, AC 'other' → home, inferred home → other
        let (st, v) = put("A", "supercharger").await;
        assert_eq!((st, v["address_id"].as_i64(), v["category"].as_str(), v["original_name"].as_str()),
            (StatusCode::OK, Some(addr["A"]), Some("supercharger"), Some("Place A")), "{v}");
        assert_eq!(charge_kinds(&app, key, car, &month).await, ([2, 1, 1], [20.0, 30.0, 12.0], [2, 1, 1]));
        assert_eq!(put("B", " home ").await.0, StatusCode::OK);
        assert_eq!(charge_kinds(&app, key, car, &month).await, ([3, 1, 0], [32.0, 30.0, 0.0], [3, 1, 0]));
        assert_eq!(put("H", "other").await.0, StatusCode::OK);
        assert_eq!(charge_kinds(&app, key, car, &month).await, ([1, 1, 2], [12.0, 30.0, 20.0], [1, 1, 2]));
        assert_eq!(detail("A").await, (Some("supercharger".into()), Some("supercharger".into())));
        assert_eq!(detail("H").await, (Some("other".into()), Some("other".into())));
        let (st, list) = send(&app, "GET", "/api/addresses/categories", Some(key), None).await;
        assert_eq!(st, StatusCode::OK);
        let mine: Vec<_> = list.as_array().unwrap().iter().filter(|r| addr.values().any(|a| r["address_id"] == *a)).collect();
        assert_eq!(mine.len(), 3, "{list}");
        assert!(mine.iter().all(|r| r["updated_at"].is_string()));

        // validation: unknown category, unknown address
        assert_eq!(put("A", "fast").await, (StatusCode::BAD_REQUEST, serde_json::json!({"error": "category must be home, supercharger or other"})));
        assert_eq!(put("A", "").await.0, StatusCode::BAD_REQUEST);
        let (st, v) = send(&app, "PUT", "/api/addresses/2147483000/category", Some(key), Some(serde_json::json!({"category": "home"}))).await;
        assert_eq!((st, v), (StatusCode::NOT_FOUND, serde_json::json!({"error": "address not found"})));

        // clearing restores the automatic type
        for p in ["A", "B", "H"] { assert_eq!(del(p).await.0, StatusCode::NO_CONTENT, "{p}"); }
        assert_eq!(del("A").await, (StatusCode::NOT_FOUND, serde_json::json!({"error": "no category"})));
        assert_eq!(charge_kinds(&app, key, car, &month).await, auto, "cleared");
        assert_eq!(detail("A").await, (None, Some("other".into())));

        // degradation: table not readable → automatic classification, charge detail without category, endpoints 503
        // (a superuser keeps every privilege, so this part needs a normal role like drivelens_ro)
        let superuser: bool = sqlx::query_scalar("SELECT rolsuper FROM pg_roles WHERE rolname = current_user").fetch_one(&db).await.unwrap();
        assert_eq!(put("A", "supercharger").await.0, StatusCode::OK);
        if superuser {
            eprintln!("db_place_category: degradation part skipped (superuser)");
        } else {
            ex("REVOKE ALL ON drivelens.address_categories FROM CURRENT_USER").await;
            assert_eq!(charge_kinds(&app, key, car, &month).await, auto, "override ignored without the table");
            assert_eq!(detail("A").await, (None, Some("other".into())));
            let off = |st: StatusCode, v: serde_json::Value| st == StatusCode::SERVICE_UNAVAILABLE && v["error"] == CATEGORIES_MISSING;
            let (st, v) = send(&app, "GET", "/api/addresses/categories", Some(key), None).await;
            assert!(off(st, v.clone()), "{st} {v}");
            let (st, v) = put("B", "home").await;
            assert!(off(st, v.clone()), "{st} {v}");
            let (st, v) = del("A").await;
            assert!(off(st, v.clone()), "{st} {v}");
            ex("GRANT ALL ON drivelens.address_categories TO CURRENT_USER").await;
        }
        assert_eq!(charge_kinds(&app, key, car, &month).await.0, [2, 1, 1], "override back with the table");

        assert_eq!(del("A").await.0, StatusCode::NO_CONTENT);
        ex("DELETE FROM public.charges WHERE charging_process_id IN (SELECT cp.id FROM public.charging_processes cp JOIN public.cars c ON c.id = cp.car_id WHERE c.name = 'Category Test Car')").await;
        ex("DELETE FROM public.charging_processes WHERE car_id IN (SELECT id FROM public.cars WHERE name = 'Category Test Car')").await;
        ex("DELETE FROM public.positions WHERE car_id IN (SELECT id FROM public.cars WHERE name = 'Category Test Car')").await;
        ex("DELETE FROM public.cars WHERE name = 'Category Test Car'").await;
        ex("DELETE FROM public.addresses WHERE display_name LIKE 'Category Test %'").await;
    }

    /// Needs DRIVELENS_TEST_DATABASE_URL (see db_device_flow). api-journeys CB-2: repeated drive ids are ignored. api-journeys CB-1: PATCH `note: null` / "" clears the note,
    /// an absent `note` keeps it. api-auth CB-1: a reload that cannot reach the database keeps device tokens working,
    /// and the 401 for an unknown token keeps its `{"error":"unauthorized"}` body (the app signs out only on that).
    #[tokio::test]
    async fn db_journey_note_and_auth_reload() {
        let Ok(url) = std::env::var("DRIVELENS_TEST_DATABASE_URL") else { eprintln!("db_journey_note_and_auth_reload skipped: DRIVELENS_TEST_DATABASE_URL is not set"); return };
        let db = test_db(&url).await;
        migrate(&db).await.unwrap();
        let key = "test-owner-key-note-0123456789abcdef";
        let a = auth::AuthState::init(db.clone(), key, auth::OwnerKeyMode::Full).await;
        let state = test_state(db.clone(), a);
        let app = router(state.clone());
        let drive: i64 = sqlx::query_scalar("SELECT d.id::int8 FROM drives d WHERE d.end_date IS NOT NULL
            AND d.id NOT IN (SELECT drive_id FROM drivelens.journey_drives) ORDER BY d.id LIMIT 1").fetch_one(&db).await.unwrap();
        // api-journeys CB-2: a repeated id is ignored on create and on replace (no misleading 409)
        let (st, j) = send(&app, "POST", "/api/journeys", Some(key), Some(serde_json::json!({"name": "note test", "note": "first", "drive_ids": [drive, drive]}))).await;
        assert_eq!(st, StatusCode::OK, "{j}");
        let id = j["id"].as_i64().unwrap();
        let path = format!("/api/journeys/{id}");
        let (st, j) = send(&app, "PUT", &format!("{path}/drives"), Some(key), Some(serde_json::json!({"drive_ids": [drive, drive]}))).await;
        assert_eq!(st, StatusCode::OK, "duplicate ids on replace: {j}");
        let (st, j) = send(&app, "PATCH", &path, Some(key), Some(serde_json::json!({"name": "renamed"}))).await;
        assert_eq!((st, j["name"].as_str(), j["note"].as_str()), (StatusCode::OK, Some("renamed"), Some("first")), "absent note = unchanged");
        let (_, j) = send(&app, "PATCH", &path, Some(key), Some(serde_json::json!({"note": null}))).await;
        assert!(j["note"].is_null(), "null clears: {j}");
        let (_, j) = send(&app, "PATCH", &path, Some(key), Some(serde_json::json!({"note": "second"}))).await;
        assert_eq!(j["note"], "second");
        let (_, j) = send(&app, "PATCH", &path, Some(key), Some(serde_json::json!({"name": "renamed", "note": ""}))).await;
        assert!(j["note"].is_null(), "\"\" clears: {j}");
        assert_eq!(send(&app, "DELETE", &path, Some(key), None).await.0, StatusCode::NO_CONTENT);

        // device token, then a reload whose database is unreachable
        let (st, v) = send(&app, "POST", "/api/auth/devices", Some(key), Some(serde_json::json!({"name": "reload test"}))).await;
        assert_eq!(st, StatusCode::CREATED, "{v}");
        let t = v["token"].as_str().unwrap().to_string();
        let down = PgPoolOptions::new().connect_lazy(&url).unwrap();
        down.close().await;
        state.auth.refresh(&down).await;
        assert!(state.auth.available());
        assert_eq!(send(&app, "GET", "/api/cars", Some(&t), None).await.0, StatusCode::OK, "device token survives a failed reload");
        let (st, body) = send(&app, "GET", "/api/cars", Some("dlt_unknownunknownunknownunknownunknownunknown"), None).await;
        assert_eq!((st, body), (StatusCode::UNAUTHORIZED, serde_json::json!({"error": "unauthorized"})));
        assert_eq!(send(&app, "DELETE", "/api/auth/devices/current", Some(&t), None).await.0, StatusCode::NO_CONTENT);
        assert_eq!(send(&app, "GET", "/api/cars", Some(&t), None).await.0, StatusCode::UNAUTHORIZED, "revoked = 401");
    }

    /// Needs DRIVELENS_TEST_DATABASE_URL (see db_device_flow). api-records CB-3 / api-summary CB-3: a place with no
    /// alias, geofence or address parts is `null`, not `""`. api-journeys CB-3: a journey cost whose currency is
    /// unknown keeps `currency: null` (the app's default currency) instead of falling back to JPY.
    #[tokio::test]
    async fn db_unnamed_place_and_unknown_currency() {
        let Ok(url) = std::env::var("DRIVELENS_TEST_DATABASE_URL") else { eprintln!("db_unnamed_place_and_unknown_currency skipped: DRIVELENS_TEST_DATABASE_URL is not set"); return };
        let db = test_db(&url).await;
        let key = "test-owner-key-place-0123456789abcdef";
        let app = router(test_state(db.clone(), auth::AuthState::init(db.clone(), key, auth::OwnerKeyMode::Full).await));
        // fixture rows of a car of its own (fictional; the position is outside every currency box, no country)
        let car: i64 = sqlx::query_scalar("INSERT INTO public.cars (name, model) VALUES ('Unnamed Place Car', '3') RETURNING id::int8")
            .fetch_one(&db).await.unwrap();
        let addr: i32 = sqlx::query_scalar("INSERT INTO public.addresses (display_name) VALUES (NULL) RETURNING id").fetch_one(&db).await.unwrap();
        let pos: i32 = sqlx::query_scalar("INSERT INTO public.positions (date, latitude, longitude, car_id)
            VALUES ('2002-02-02 10:00:00', 0.0002, 0.0002, $1) RETURNING id").bind(car as i32).fetch_one(&db).await.unwrap();
        let drive: i64 = sqlx::query_scalar("INSERT INTO public.drives (start_date, end_date, distance, duration_min, car_id,
                start_address_id, end_address_id, start_position_id, end_position_id)
            VALUES ('2002-02-02 10:00:00', '2002-02-02 11:00:00', 30, 60, $1, $2, $2, $3, $3) RETURNING id::int8")
            .bind(car as i32).bind(addr).bind(pos).fetch_one(&db).await.unwrap();
        sqlx::query("INSERT INTO public.charging_processes (start_date, end_date, charge_energy_added, duration_min, car_id, position_id, address_id, cost)
            VALUES ('2002-02-02 10:20:00', '2002-02-02 10:40:00', 8, 20, $1, $2, $3, 500)")
            .bind(car as i32).bind(pos).bind(addr).execute(&db).await.unwrap();

        let (st, d) = send(&app, "GET", &format!("/api/drives?car_id={car}"), Some(key), None).await;
        assert_eq!(st, StatusCode::OK, "{d}");
        let row = d.as_array().unwrap().iter().find(|r| r["id"] == drive).unwrap_or_else(|| panic!("drive listed: {d}"));
        assert!(row["start_address"].is_null() && row["end_address"].is_null(), "empty place = null: {row}");
        let (st, a) = send(&app, "GET", &format!("/api/cars/{car}/last-activity"), Some(key), None).await;
        assert_eq!(st, StatusCode::OK, "{a}");
        assert!(a["location"].is_object() && a["location"]["name"].is_null(), "location name null: {a}");

        let (st, j) = send(&app, "POST", "/api/journeys", Some(key), Some(serde_json::json!({"name": "currency test", "drive_ids": [drive]}))).await;
        assert_eq!(st, StatusCode::OK, "{j}");
        assert_eq!(j["summary"]["costs"], serde_json::json!([{"currency": null, "amount": 500.0}]), "{j}");
        assert!(j["summary"]["end_address"].is_null(), "{j}");
        assert_eq!(send(&app, "DELETE", &format!("/api/journeys/{}", j["id"]), Some(key), None).await.0, StatusCode::NO_CONTENT);
    }

    /// Day timeline: states of a car of its own, cut by one drive and one charge; the day is read in a time zone 9 h
    /// ahead of UTC, so the window is 2003-03-02 15:00 – 2003-03-03 15:00 UTC.
    #[tokio::test]
    async fn db_timeline() {
        let Ok(url) = std::env::var("DRIVELENS_TEST_DATABASE_URL") else { eprintln!("db_timeline skipped: DRIVELENS_TEST_DATABASE_URL is not set"); return };
        let db = test_db(&url).await;
        let key = "test-owner-key-timeline-0123456789abcdef";
        let app = router(test_state(db.clone(), auth::AuthState::init(db.clone(), key, auth::OwnerKeyMode::Full).await));
        let car: i32 = sqlx::query_scalar("INSERT INTO public.cars (name, model) VALUES ('Timeline Test Car', '3') RETURNING id::int4")
            .fetch_one(&db).await.unwrap();
        let addr: i32 = sqlx::query_scalar("INSERT INTO public.addresses (display_name, name, city) VALUES ('Timeline Place', 'Timeline Place', 'Testville') RETURNING id")
            .fetch_one(&db).await.unwrap();
        let pos: i32 = sqlx::query_scalar("INSERT INTO public.positions (date, latitude, longitude, battery_level, car_id)
            VALUES ('2003-03-03 00:00:00', 0.0003, 0.0003, 70, $1) RETURNING id").bind(car).fetch_one(&db).await.unwrap();
        for (st, a, b) in [("asleep", "2003-03-02 10:00:00", "2003-03-02 23:00:00"), ("online", "2003-03-02 23:00:00", "2003-03-03 03:00:00"),
                           ("asleep", "2003-03-03 03:00:00", "2003-03-03 06:00:00"), ("offline", "2003-03-03 06:00:00", "2003-03-03 07:00:00")] {
            // a literal (not a text parameter), so it fits TeslaMate's enum column as well as the fixture's varchar
            sqlx::query(&format!("INSERT INTO public.states (state, start_date, end_date, car_id) VALUES ('{st}', $1::timestamp, $2::timestamp, $3)"))
                .bind(a).bind(b).bind(car as i16).execute(&db).await.unwrap();
        }
        let drive: i64 = sqlx::query_scalar("INSERT INTO public.drives (start_date, end_date, distance, duration_min, car_id,
                start_address_id, end_address_id, start_position_id, end_position_id)
            VALUES ('2003-03-03 00:00:00', '2003-03-03 01:00:00', 42.04, 60, $1, $2, $2, $3, $3) RETURNING id::int8")
            .bind(car).bind(addr).bind(pos).fetch_one(&db).await.unwrap();
        let charge: i64 = sqlx::query_scalar("INSERT INTO public.charging_processes (start_date, end_date, charge_energy_added, start_battery_level,
                end_battery_level, duration_min, car_id, position_id, address_id)
            VALUES ('2003-03-03 01:30:00', '2003-03-03 02:30:00', 12.5, 40, 60, 60, $1, $2, $3) RETURNING id::int8")
            .bind(car).bind(pos).bind(addr).fetch_one(&db).await.unwrap();

        let (st, t) = send(&app, "GET", &format!("/api/cars/{car}/timeline?date=2003-03-03&tz=Asia/Tokyo"), Some(key), None).await;
        assert_eq!(st, StatusCode::OK, "{t}");
        assert_eq!((t["from"].as_str(), t["to"].as_str()), (Some("2003-03-02T15:00:00Z"), Some("2003-03-03T15:00:00Z")), "{t}");
        let segs: Vec<(String, String, String)> = t["segments"].as_array().unwrap().iter()
            .map(|s| (s["kind"].as_str().unwrap().into(), s["start"].as_str().unwrap()[11..16].into(), s["end"].as_str().unwrap()[11..16].into())).collect();
        let want = [("asleep", "15:00", "23:00"), ("online", "23:00", "00:00"), ("drive", "00:00", "01:00"), ("online", "01:00", "01:30"),
                    ("charge", "01:30", "02:30"), ("online", "02:30", "03:00"), ("asleep", "03:00", "06:00"), ("offline", "06:00", "07:00"), ("unknown", "07:00", "15:00")];
        assert_eq!(segs, want.map(|(a, b, c)| (a.to_string(), b.to_string(), c.to_string())).to_vec(), "{t}");
        let d = &t["segments"][2];
        assert_eq!((d["drive_id"].as_i64(), d["distance_km"].as_f64(), d["start_address"].as_str()), (Some(drive), Some(42.0), Some("Timeline Place, Testville")), "{d}");
        let c = &t["segments"][4];
        assert_eq!((c["charge_id"].as_i64(), c["energy_kwh"].as_f64(), c["start_soc"].as_i64(), c["end_soc"].as_i64()), (Some(charge), Some(12.5), Some(40), Some(60)), "{c}");
        let m = &t["summary"]["minutes"];
        assert_eq!((m["asleep"].as_i64(), m["online"].as_i64(), m["drive"].as_i64(), m["charge"].as_i64(), m["offline"].as_i64(), m["unknown"].as_i64()),
                   (Some(660), Some(120), Some(60), Some(60), Some(60), Some(480)), "{t}");
        assert_eq!((t["summary"]["wakeups"].as_i64(), t["summary"]["drives"].as_i64(), t["summary"]["charges"].as_i64()), (Some(1), Some(1), Some(1)), "{t}");
        // bad input, unknown car
        assert_eq!(send(&app, "GET", &format!("/api/cars/{car}/timeline?date=2003-02-30"), Some(key), None).await.0, StatusCode::BAD_REQUEST);
        assert_eq!(send(&app, "GET", &format!("/api/cars/{car}/timeline?tz=Nowhere/City"), Some(key), None).await.0, StatusCode::BAD_REQUEST);
        assert_eq!(send(&app, "GET", "/api/cars/32000/timeline", Some(key), None).await.0, StatusCode::NOT_FOUND);
    }

    /// Frequent places (api-insights INS-220 – INS-226) and the `address_id` filter of /drives and /charges (REC-034, REC-052):
    /// a car of its own commutes A → B → A → B → A over two days in 2003 and charges once at A.
    #[tokio::test]
    async fn db_places() {
        let Ok(url) = std::env::var("DRIVELENS_TEST_DATABASE_URL") else { eprintln!("db_places skipped: DRIVELENS_TEST_DATABASE_URL is not set"); return };
        let db = test_db(&url).await;
        let key = "test-owner-key-places-0123456789abcdef";
        let app = router(test_state(db.clone(), auth::AuthState::init(db.clone(), key, auth::OwnerKeyMode::Full).await));
        let car: i32 = sqlx::query_scalar("INSERT INTO public.cars (name, model) VALUES ('Places Test Car', '3') RETURNING id::int4")
            .fetch_one(&db).await.unwrap();
        let mut addr = Vec::new();
        for n in ["Places Home", "Places Office"] {
            addr.push(sqlx::query_scalar::<_, i32>("INSERT INTO public.addresses (display_name, name, city) VALUES ($1, $1, 'Testville') RETURNING id")
                .bind(n).fetch_one(&db).await.unwrap());
        }
        let (a, b) = (addr[0], addr[1]);
        let pos: i32 = sqlx::query_scalar("INSERT INTO public.positions (date, latitude, longitude, battery_level, car_id)
            VALUES ('2003-04-01 08:00:00', 0.0004, 0.0004, 80, $1) RETURNING id").bind(car).fetch_one(&db).await.unwrap();
        for (s, e, from, to) in [("2003-04-01 08:00:00", "2003-04-01 08:30:00", a, b), ("2003-04-01 17:30:00", "2003-04-01 18:00:00", b, a),
                                 ("2003-04-02 08:00:00", "2003-04-02 08:30:00", a, b), ("2003-04-02 12:00:00", "2003-04-02 12:30:00", b, a)] {
            sqlx::query("INSERT INTO public.drives (start_date, end_date, distance, duration_min, car_id, start_address_id, end_address_id, start_position_id, end_position_id)
                VALUES ($1::timestamp, $2::timestamp, 10, 30, $3, $4, $5, $6, $6)")
                .bind(s).bind(e).bind(car).bind(from).bind(to).bind(pos).execute(&db).await.unwrap();
        }
        sqlx::query("INSERT INTO public.charging_processes (start_date, end_date, charge_energy_added, start_battery_level, end_battery_level, duration_min, car_id, position_id, address_id)
            VALUES ('2003-04-01 20:00:00', '2003-04-01 22:00:00', 25, 50, 80, 120, $1, $2, $3)").bind(car).bind(pos).bind(a).execute(&db).await.unwrap();

        let (st, v) = send(&app, "GET", &format!("/api/cars/{car}/places"), Some(key), None).await;
        assert_eq!(st, StatusCode::OK, "{v}");
        assert_eq!(v["total"].as_i64(), Some(2), "{v}");
        let row = |p: &serde_json::Value| (p["address_id"].as_i64().unwrap() as i32, p["arrivals"].as_i64().unwrap(), p["stay_min"].as_i64().unwrap(),
            p["avg_stay_min"].as_i64(), p["charges"].as_i64().unwrap(), p["energy_kwh"].as_f64().unwrap());
        // A: arrivals 18:00 (stay 14 h until 08:00) and 12:30 (no later drive: not counted); B: 9 h + 3.5 h
        assert_eq!(v["places"].as_array().unwrap().iter().map(row).collect::<Vec<_>>(),
            vec![(a, 2, 840, Some(840), 1, 25.0), (b, 2, 750, Some(375), 0, 0.0)], "{v}");
        let p0 = &v["places"][0];
        assert_eq!((p0["name"].as_str(), p0["city"].as_str(), p0["last_visit"].as_str(), p0["first_visit"].as_str()),
            (Some("Places Home, Testville"), Some("Testville"), Some("2003-04-02T12:30:00Z"), Some("2003-04-01T18:00:00Z")), "{p0}");
        // sorting, one place, a window that excludes 2003, an alias
        let (_, v) = send(&app, "GET", &format!("/api/cars/{car}/places?sort=charges&limit=1"), Some(key), None).await;
        assert_eq!((v["places"].as_array().unwrap().len(), v["places"][0]["address_id"].as_i64(), v["total"].as_i64()), (1, Some(a as i64), Some(2)), "{v}");
        let (_, v) = send(&app, "GET", &format!("/api/cars/{car}/places?address_id={b}"), Some(key), None).await;
        assert_eq!((v["total"].as_i64(), v["places"][0]["address_id"].as_i64()), (Some(1), Some(b as i64)), "{v}");
        let (_, v) = send(&app, "GET", &format!("/api/cars/{car}/places?days=30"), Some(key), None).await;
        assert_eq!((v["total"].as_i64(), v["places"].as_array().map(Vec::len)), (Some(0), Some(0)), "{v}");
        assert_eq!(send(&app, "PUT", &format!("/api/addresses/{b}/alias"), Some(key), Some(serde_json::json!({"name": "Test Office"}))).await.0, StatusCode::OK);
        let (_, v) = send(&app, "GET", &format!("/api/cars/{car}/places?address_id={b}"), Some(key), None).await;
        assert_eq!((v["places"][0]["name"].as_str(), v["places"][0]["alias"].as_str()), (Some("Test Office"), Some("Test Office")), "{v}");
        assert_eq!(send(&app, "DELETE", &format!("/api/addresses/{b}/alias"), Some(key), None).await.0, StatusCode::NO_CONTENT);
        // api_level 27 (INS-240 – INS-246): home from the `home` category, hiding a place
        assert_eq!(send(&app, "PUT", &format!("/api/addresses/{b}/category"), Some(key), Some(serde_json::json!({"category": "home"}))).await.0, StatusCode::OK);
        let (_, v) = send(&app, "GET", &format!("/api/cars/{car}/places"), Some(key), None).await;
        let flags = |v: &serde_json::Value| v["places"].as_array().unwrap().iter()
            .map(|p| (p["address_id"].as_i64().unwrap() as i32, p["home"].as_bool().unwrap(), p["hidden"].as_bool().unwrap())).collect::<Vec<_>>();
        assert_eq!((flags(&v), v["hidden"].as_i64()), (vec![(a, false, false), (b, true, false)], Some(0)), "{v}");
        let (st, h) = send(&app, "PUT", "/api/places/hidden", Some(key), Some(serde_json::json!({"address_ids": [b], "hidden": true}))).await;
        assert_eq!(st, StatusCode::OK, "{h}");
        assert!(h["hidden"].as_array().unwrap().contains(&serde_json::json!(b)), "{h}");
        let (_, v) = send(&app, "GET", &format!("/api/cars/{car}/places"), Some(key), None).await;
        assert_eq!((flags(&v), v["total"].as_i64(), v["hidden"].as_i64()), (vec![(a, false, false)], Some(1), Some(1)), "{v}");
        let (_, v) = send(&app, "GET", &format!("/api/cars/{car}/places?include_hidden=true"), Some(key), None).await;
        assert_eq!((flags(&v), v["total"].as_i64(), v["hidden"].as_i64()), (vec![(a, false, false), (b, true, true)], Some(2), Some(1)), "{v}");
        let (_, v) = send(&app, "GET", &format!("/api/cars/{car}/places?address_id={b}"), Some(key), None).await;
        assert_eq!(flags(&v), vec![(b, true, true)], "the place page still finds a hidden place: {v}");
        // every place hidden: an empty page still counts them
        assert_eq!(send(&app, "PUT", "/api/places/hidden", Some(key), Some(serde_json::json!({"address_ids": [a], "hidden": true}))).await.0, StatusCode::OK);
        let (_, v) = send(&app, "GET", &format!("/api/cars/{car}/places"), Some(key), None).await;
        assert_eq!((v["places"].as_array().map(Vec::len), v["total"].as_i64(), v["hidden"].as_i64()), (Some(0), Some(0), Some(2)), "{v}");
        let (_, h) = send(&app, "PUT", "/api/places/hidden", Some(key), Some(serde_json::json!({"address_ids": [a, b], "hidden": false}))).await;
        assert!(!h["hidden"].as_array().unwrap().iter().any(|x| x == &serde_json::json!(a) || x == &serde_json::json!(b)), "{h}");
        assert_eq!(send(&app, "PUT", "/api/places/hidden", Some(key), Some(serde_json::json!({"address_ids": [], "hidden": true}))).await.0, StatusCode::BAD_REQUEST);
        assert_eq!(send(&app, "PUT", "/api/places/hidden", Some(key), Some(serde_json::json!({"address_ids": [0], "hidden": true}))).await.0, StatusCode::BAD_REQUEST);
        assert_eq!(send(&app, "PUT", &format!("/api/addresses/{b}/category"), Some(key), Some(serde_json::json!({"category": "other"}))).await.0, StatusCode::OK);
        let (_, v) = send(&app, "GET", &format!("/api/cars/{car}/places"), Some(key), None).await;
        assert_eq!(flags(&v), vec![(a, false, false), (b, false, false)], "{v}");
        assert_eq!(send(&app, "DELETE", &format!("/api/addresses/{b}/category"), Some(key), None).await.0, StatusCode::NO_CONTENT);
        // drives touching B (start or end), charges at A / B
        let (_, d) = send(&app, "GET", &format!("/api/drives?car_id={car}&address_id={b}"), Some(key), None).await;
        assert_eq!(d.as_array().map(Vec::len), Some(4), "{d}");
        let (_, c) = send(&app, "GET", &format!("/api/charges?car_id={car}&address_id={a}"), Some(key), None).await;
        assert_eq!(c.as_array().map(Vec::len), Some(1), "{c}");
        let (_, c) = send(&app, "GET", &format!("/api/charges?car_id={car}&address_id={b}"), Some(key), None).await;
        assert_eq!(c.as_array().map(Vec::len), Some(0), "{c}");
        // bad input, unknown car
        assert_eq!(send(&app, "GET", &format!("/api/cars/{car}/places?sort=name"), Some(key), None).await.0, StatusCode::BAD_REQUEST);
        assert_eq!(send(&app, "GET", &format!("/api/cars/{car}/places?days=0"), Some(key), None).await.0, StatusCode::BAD_REQUEST);
        assert_eq!(send(&app, "GET", "/api/cars/32000/places", Some(key), None).await.0, StatusCode::NOT_FOUND);
    }

    /// Energy by outside temperature (api-insights INS-250 – INS-257): a car of its own with three mild drives, three cold
    /// ones, one short drive and one without a temperature, recent (inside the 12-month window) and one older drive.
    #[tokio::test]
    async fn db_temperature() {
        let Ok(url) = std::env::var("DRIVELENS_TEST_DATABASE_URL") else { eprintln!("db_temperature skipped: DRIVELENS_TEST_DATABASE_URL is not set"); return };
        let db = test_db(&url).await;
        let key = "test-owner-key-temperature-0123456789abc";
        let app = router(test_state(db.clone(), auth::AuthState::init(db.clone(), key, auth::OwnerKeyMode::Full).await));
        let car: i32 = sqlx::query_scalar("INSERT INTO public.cars (name, model, efficiency) VALUES ('Temp Test Car', '3', 0.15) RETURNING id::int4")
            .fetch_one(&db).await.unwrap();
        // (days ago, km, rated km used, outside °C): mild 20 km × 20 rated km = 150 Wh/km; cold 20 km × 25.6 = 192 Wh/km (+28 %)
        for (ago, km, used, temp) in [(10, 20.0, 20.0, Some(18.0)), (11, 20.0, 20.0, Some(20.0)), (12, 20.0, 20.0, Some(22.0)),
                                      (40, 20.0, 25.6, Some(-1.0)), (41, 20.0, 25.6, Some(-2.0)), (42, 20.0, 25.6, Some(-3.0)),
                                      (5, 1.0, 2.0, Some(-1.0)), (6, 20.0, 20.0, None), (800, 20.0, 40.0, Some(-1.0))] {
            sqlx::query("INSERT INTO public.drives (start_date, end_date, distance, duration_min, car_id, start_rated_range_km, end_rated_range_km, outside_temp_avg)
                VALUES ((now() AT TIME ZONE 'UTC') - make_interval(days => $1), (now() AT TIME ZONE 'UTC') - make_interval(days => $1) + interval '30 minutes',
                        $2, 30, $3, 300, 300 - $4, $5)")
                .bind(ago).bind(km).bind(car).bind(used).bind(temp).execute(&db).await.unwrap();
        }
        let (st, v) = send(&app, "GET", &format!("/api/cars/{car}/temperature"), Some(key), None).await;
        assert_eq!(st, StatusCode::OK, "{v}");
        assert_eq!((v["months"].as_i64(), v["skipped"].as_i64(), v["total"]["drive_count"].as_i64()), (Some(12), Some(2), Some(6)), "{v}");
        assert_eq!(v["reference"]["wh_km"].as_f64(), Some(150.0), "{v}");
        let b = v["bands"].as_array().unwrap();
        assert_eq!((b[0]["min"].as_i64(), b[0]["wh_km"].as_f64(), b[0]["diff_pct"].as_f64(), b[0]["drive_count"].as_i64()),
            (Some(-5), Some(192.0), Some(28.0), Some(3)), "{v}");
        // all history adds the old cold drive; unknown car
        let (_, all) = send(&app, "GET", &format!("/api/cars/{car}/temperature?months=0"), Some(key), None).await;
        assert_eq!((all["months"].is_null(), all["from"].is_null(), all["bands"][0]["drive_count"].as_i64()), (true, true, Some(4)), "{all}");
        assert_eq!(send(&app, "GET", "/api/cars/32000/temperature", Some(key), None).await.0, StatusCode::NOT_FOUND);
    }

    /// api_level 25: repositionings (re-park at the same place) and places merged by alias, with the shared
    /// thresholds in drivelens.settings. Restores the default thresholds at the end.
    #[tokio::test]
    async fn db_repositioning() {
        let Ok(url) = std::env::var("DRIVELENS_TEST_DATABASE_URL") else { eprintln!("db_repositioning skipped: DRIVELENS_TEST_DATABASE_URL is not set"); return };
        let db = test_db(&url).await;
        let key = "test-owner-key-repos-0123456789abcdef";
        let app = router(test_state(db.clone(), auth::AuthState::init(db.clone(), key, auth::OwnerKeyMode::Full).await));
        assert_eq!(send(&app, "PUT", "/api/settings", Some(key), Some(serde_json::json!({"reposition": {"minutes": 10, "km": 1.0}}))).await.0, StatusCode::OK);
        let car: i32 = sqlx::query_scalar("INSERT INTO public.cars (name, model) VALUES ('Repos Test Car', 'Y') RETURNING id::int4")
            .fetch_one(&db).await.unwrap();
        let mut addr = Vec::new();
        for n in ["Repos Home", "Repos Home Lot", "Repos Office"] {
            addr.push(sqlx::query_scalar::<_, i32>("INSERT INTO public.addresses (display_name, name, city) VALUES ($1, $1, 'Testville') RETURNING id")
                .bind(n).fetch_one(&db).await.unwrap());
        }
        let (h, h2, o) = (addr[0], addr[1], addr[2]);
        let pos: i32 = sqlx::query_scalar("INSERT INTO public.positions (date, latitude, longitude, battery_level, car_id)
            VALUES ('2004-05-01 08:00:00', 0.0004, 0.0004, 80, $1) RETURNING id").bind(car).fetch_one(&db).await.unwrap();
        let mut ids = Vec::new();
        for (s, e, km, from, to) in [("2004-05-01 08:00:00", "2004-05-01 08:30:00", 10.0, h, o), ("2004-05-01 17:30:00", "2004-05-01 18:00:00", 10.0, o, h),
                                     ("2004-05-01 18:05:00", "2004-05-01 18:07:00", 0.2, h, h2), ("2004-05-01 18:10:00", "2004-05-01 18:12:00", 0.1, h2, h2),
                                     ("2004-05-02 08:00:00", "2004-05-02 08:30:00", 10.0, h2, o)] {
            ids.push(sqlx::query_scalar::<_, i32>("INSERT INTO public.drives (start_date, end_date, distance, duration_min, car_id, start_address_id, end_address_id, start_position_id, end_position_id)
                VALUES ($1::timestamp, $2::timestamp, $3, 30, $4, $5, $6, $7, $7) RETURNING id")
                .bind(s).bind(e).bind(km).bind(car).bind(from).bind(to).bind(pos).fetch_one(&db).await.unwrap() as i64);
        }
        let flags = |v: &serde_json::Value| -> Vec<(i64, Option<i64>, Option<Vec<i64>>)> { let mut x: Vec<_> = v.as_array().unwrap().iter().map(|d| (d["id"].as_i64().unwrap(),
            d["reposition_of"].as_i64(), d["repositions"].as_array().map(|a| a.iter().map(|i| i.as_i64().unwrap()).collect()))).collect(); x.sort(); x };
        // different addresses: only the second re-park (same address, 3 min, 0.1 km) is a repositioning
        let (_, d) = send(&app, "GET", &format!("/api/drives?car_id={car}"), Some(key), None).await;
        assert_eq!(flags(&d), vec![(ids[0], None, None), (ids[1], None, None), (ids[2], None, Some(vec![ids[3]])), (ids[3], Some(ids[2]), None), (ids[4], None, None)], "{d}");
        // same alias (case and spaces ignored): one place, both re-parks fold into the arrival at 18:00
        for (a, n) in [(h, "Repos Garage"), (h2, " repos garage ")] {
            assert_eq!(send(&app, "PUT", &format!("/api/addresses/{a}/alias"), Some(key), Some(serde_json::json!({"name": n}))).await.0, StatusCode::OK);
        }
        let (_, d) = send(&app, "GET", &format!("/api/drives?car_id={car}"), Some(key), None).await;
        assert_eq!(flags(&d), vec![(ids[0], None, None), (ids[1], None, Some(vec![ids[2], ids[3]])), (ids[2], Some(ids[1]), None), (ids[3], Some(ids[1]), None), (ids[4], None, None)], "{d}");
        let (_, v) = send(&app, "GET", &format!("/api/cars/{car}/places"), Some(key), None).await;
        let row = |p: &serde_json::Value| (p["address_ids"].as_array().unwrap().iter().map(|i| i.as_i64().unwrap() as i32).collect::<Vec<_>>(),
            p["arrivals"].as_i64().unwrap(), p["stay_min"].as_i64().unwrap());
        // garage: one arrival 18:00 → 08:00 (840 min); office: 08:30 → 17:30 (540), the last arrival has no next drive
        assert_eq!(v["places"].as_array().unwrap().iter().map(row).collect::<Vec<_>>(), vec![(vec![o], 2, 540), (vec![h, h2], 1, 840)], "{v}");
        let (_, v) = send(&app, "GET", &format!("/api/cars/{car}/places?address_id={h2}"), Some(key), None).await;
        assert_eq!((v["total"].as_i64(), v["places"][0]["address_ids"].as_array().map(Vec::len)), (Some(1), Some(2)), "{v}");
        let (_, d) = send(&app, "GET", &format!("/api/drives?car_id={car}&address_ids={h},{h2}"), Some(key), None).await;
        assert_eq!(d.as_array().map(Vec::len), Some(5), "{d}");
        let (_, d) = send(&app, "GET", &format!("/api/drives?car_id={car}&address_ids=x"), Some(key), None).await;
        assert_eq!(d.as_array().map(Vec::len), Some(0), "{d}");
        // counts skip repositionings, distance keeps them
        let (_, m) = send(&app, "GET", &format!("/api/cars/{car}/months?tz=UTC"), Some(key), None).await;
        assert_eq!((m[0]["drive_count"].as_i64(), m[0]["distance_km"].as_f64()), (Some(3), Some(30.3)), "{m}");
        let (_, r) = send(&app, "GET", &format!("/api/cars/{car}/report?month=2004-05&tz=UTC"), Some(key), None).await;
        assert_eq!((r["overview"]["drive_count"].as_i64(), r["overview"]["distance_km"].as_f64()), (Some(3), Some(30.3)), "{r}");
        let (st, v) = send(&app, "GET", &format!("/api/cars/{car}/stats?tz=UTC"), Some(key), None).await;
        assert_eq!((st, v["stats"]["drive_count"].as_i64()), (StatusCode::OK, Some(3)), "{v}");
        let (st, v) = send(&app, "GET", &format!("/api/cars/{car}/trends?month=2004-05&tz=UTC"), Some(key), None).await;
        assert_eq!((st, v["months"][11]["drive_count"].as_i64()), (StatusCode::OK, Some(3)), "{v}");
        let (st, v) = send(&app, "GET", &format!("/api/cars/{car}/year-review?year=2004&tz=UTC"), Some(key), None).await;
        assert_eq!((st, v["totals"]["drive_count"].as_i64()), (StatusCode::OK, Some(3)), "{v}");
        // a journey over all five drives: 3 drives, 2 stops (the re-parks are not stops)
        let (st, j) = send(&app, "POST", "/api/journeys", Some(key), Some(serde_json::json!({"name": "Repos trip", "drive_ids": ids}))).await;
        assert_eq!(st, StatusCode::OK, "{j}");
        assert_eq!((j["drives"].as_array().map(Vec::len), j["stops"].as_array().map(Vec::len)), (Some(5), Some(2)), "{j}");
        let (_, l) = send(&app, "GET", &format!("/api/journeys?car_id={car}"), Some(key), None).await;
        assert_eq!(l[0]["drive_count"].as_i64(), Some(3), "{l}");
        assert_eq!(send(&app, "DELETE", &format!("/api/journeys/{}", j["id"]), Some(key), None).await.0, StatusCode::NO_CONTENT);
        // settings: validation, off (0 min) → nothing folded
        let (st, v) = send(&app, "GET", "/api/settings", Some(key), None).await;
        assert_eq!((st, v["reposition"].clone(), v["available"].as_bool()), (StatusCode::OK, serde_json::json!({"minutes": 10, "km": 1.0}), Some(true)), "{v}");
        for bad in [serde_json::json!({"minutes": 61, "km": 1.0}), serde_json::json!({"minutes": 5, "km": 0.05}), serde_json::json!({"minutes": 5, "km": 6})] {
            assert_eq!(send(&app, "PUT", "/api/settings", Some(key), Some(serde_json::json!({"reposition": bad}))).await.0, StatusCode::BAD_REQUEST);
        }
        let (st, v) = send(&app, "PUT", "/api/settings", Some(key), Some(serde_json::json!({"reposition": {"minutes": 0, "km": 2.04}}))).await;
        assert_eq!((st, v["reposition"].clone()), (StatusCode::OK, serde_json::json!({"minutes": 0, "km": 2.0})), "{v}");
        let (_, d) = send(&app, "GET", &format!("/api/drives?car_id={car}"), Some(key), None).await;
        assert!(flags(&d).iter().all(|f| f.1.is_none() && f.2.is_none()), "{d}");
        let (_, v) = send(&app, "GET", &format!("/api/cars/{car}/places"), Some(key), None).await;
        assert_eq!(v["places"][0]["arrivals"].as_i64(), Some(3), "{v}");
        // threshold: 2 min is shorter than both 5 min / 3 min gaps
        send(&app, "PUT", "/api/settings", Some(key), Some(serde_json::json!({"reposition": {"minutes": 2, "km": 1.0}}))).await;
        let (_, d) = send(&app, "GET", &format!("/api/drives?car_id={car}"), Some(key), None).await;
        assert!(flags(&d).iter().all(|f| f.1.is_none()), "{d}");
        assert_eq!(send(&app, "PUT", "/api/settings", Some(key), Some(serde_json::json!({"reposition": {"minutes": 10, "km": 1.0}}))).await.0, StatusCode::OK);
        for a in [h, h2] { send(&app, "DELETE", &format!("/api/addresses/{a}/alias"), Some(key), None).await; }
    }
}

/// All routes. /api/* except /api/auth/pair go through the auth middleware (`route_layer` only wraps the routes
/// added before it; the pairing route is merged afterwards and stays public).
fn router(state: AppState) -> Router {
    use axum::routing::{delete, patch, post, put};
    let api = Router::new()
        .route("/health", get(health_full))
        .route("/cars", get(list_cars))
        .route("/cars/{id}/summary", get(summary::car_summary))
        .route("/cars/{id}/status", get(summary::car_status))
        .route("/cars/{id}/last-activity", get(summary::car_last_activity))
        .route("/cars/{id}/stats", get(summary::car_stats))
        .route("/cars/{id}/report", get(report::car_report))
        .route("/cars/{id}/trends", get(report::car_trends))
        .route("/cars/{id}/footprint", get(insights::footprint))
        .route("/cars/{id}/battery", get(insights::battery))
        .route("/cars/{id}/vampire", get(insights::vampire))
        .route("/cars/{id}/charging-costs", get(report::charging_costs))
        .route("/cars/{id}/year-review", get(report::year_review))
        .route("/cars/{id}/tpms-history", get(summary::tpms_history))
        .route("/cars/{id}/timeline", get(timeline::timeline))
        .route("/cars/{id}/places", get(places::places))
        .route("/cars/{id}/temperature", get(temperature::temperature))
        .route("/places/hidden", put(places::put_hidden))
        .route("/settings", get(repos::get).put(repos::put))
        .route("/charges", get(charges_route))
        .route("/charges/{id}", get(get_charge))
        .route("/charges/{id}/cost", put(put_cost).delete(delete_cost))
        .route("/drives", get(drives_route))
        .route("/cars/{id}/months", get(car_months))
        .route("/journeys", get(journey::list).post(journey::create))
        .route("/journeys/suggestions", get(journey::suggestions))
        .route("/journeys/suggestions/dismiss", post(journey::dismiss))
        .route("/journeys/suggestions/dismissed", delete(journey::restore_dismissed))
        .route("/journeys/{id}", get(journey::get).patch(journey::update).delete(journey::delete))
        .route("/journeys/{id}/drives", put(journey::set_drives))
        .route("/journeys/{id}/path", get(journey::path))
        .route("/journeys/{id}/cover", get(phase2::get_cover).put(phase2::put_cover).delete(phase2::delete_cover))
        .route("/journeys/{id}/weather", get(phase2::weather))
        .route("/journeys/{id}/speed-bands", get(phase2::speed_bands))
        .route("/drives/{id}", get(get_drive))
        .route("/drives/{id}/path", get(drive_path))
        .route("/push/key", get(push::key))
        .route("/push/subscription", post(push::subscribe))
        .route("/push/subscription/status", post(push::status))
        .route("/push/unsubscribe", post(push::unsubscribe))
        .route("/push/test", post(push::test))
        .route("/addresses/aliases", get(list_aliases))
        .route("/addresses/{id}/alias", put(put_alias).delete(delete_alias))
        .route("/addresses/categories", get(list_categories))
        .route("/addresses/{id}/category", put(put_category).delete(delete_category))
        .route("/auth/me", get(auth::me))
        .route("/auth/devices", get(auth::list).post(auth::exchange).delete(auth::revoke_others))
        .route("/auth/devices/current", patch(auth::rename_current).delete(auth::revoke_current))
        .route("/auth/devices/{id}", patch(auth::rename).delete(auth::revoke))
        .route("/auth/pairings", post(auth::create_pairing))
        .route_layer(middleware::from_fn_with_state(state.clone(), auth::middleware))
        .merge(Router::new().route("/auth/pair", post(auth::pair)));

    // MCP + OAuth (api_level 26): public, bearer-token or form based (no cookies), so any origin may call them;
    // /mcp checks the Origin header itself (DNS rebinding). Answer 404 while DRIVELENS_MCP is off.
    let mcp = Router::new()
        .route("/mcp", post(mcp::handle).get(mcp::method_not_allowed).delete(mcp::method_not_allowed))
        .route("/.well-known/oauth-protected-resource", get(oauth::protected_resource))
        .route("/.well-known/oauth-protected-resource/mcp", get(oauth::protected_resource))
        .route("/.well-known/oauth-authorization-server", get(oauth::authorization_server))
        .route("/.well-known/oauth-authorization-server/mcp", get(oauth::authorization_server))
        .route("/oauth/register", post(oauth::register))
        .route("/oauth/authorize", get(oauth::authorize_page).post(oauth::authorize_submit))
        .route("/oauth/token", post(oauth::token))
        .route("/oauth/revoke", post(oauth::revoke))
        .route_layer(middleware::from_fn_with_state(state.clone(), mcp_gate))
        .layer(CorsLayer::new().allow_origin(Any).allow_methods(Any).allow_headers(Any)
            .expose_headers([header::WWW_AUTHENTICATE]).max_age(std::time::Duration::from_secs(600)));

    Router::new()
        .route("/health", get(health))
        .nest("/api", api)
        .layer(cors_layer())
        .merge(mcp)
        .layer(tower_http::trace::TraceLayer::new_for_http())
        .with_state(state)
}
/// 404 for the MCP / OAuth routes while MCP is off (nothing else changes).
async fn mcp_gate(State(s): State<AppState>, req: Request, next: Next) -> Response {
    if s.mcp.is_on() { return next.run(req).await; }
    (StatusCode::NOT_FOUND, Json(serde_json::json!({"error": "the MCP server is off on this DriveLens server (turn it on in the DriveLens web app: Settings > Connect AI assistant)", "code": "mcp_off"}))).into_response()
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(std::env::var("RUST_LOG").unwrap_or_else(|_| "info,tower_http=info".into()))
        .init();
    let db_url = std::env::var("DATABASE_URL").map_err(|_| anyhow::anyhow!("DATABASE_URL is required"))?;
    let token = std::env::var("API_TOKEN").map_err(|_| anyhow::anyhow!("API_TOKEN is required"))?;
    anyhow::ensure!(token.len() >= 16, "API_TOKEN must be at least 16 characters (recommended: 32+ random characters, e.g. `openssl rand -hex 24`)");
    let classes = [token.bytes().any(|b| b.is_ascii_lowercase()), token.bytes().any(|b| b.is_ascii_uppercase()), token.bytes().any(|b| b.is_ascii_digit()), token.bytes().any(|b| !b.is_ascii_alphanumeric())].iter().filter(|x| **x).count();
    let distinct = token.bytes().collect::<std::collections::HashSet<_>>().len();
    if token.len() < 32 || distinct < 10 || classes < 2 { tracing::warn!("API_TOKEN looks weak (use 32+ random characters, e.g. `openssl rand -hex 24`)"); }
    let bind = std::env::var("BIND_ADDR").unwrap_or_else(|_| "127.0.0.1:8080".into());
    let mode = auth::OwnerKeyMode::from_env()?;

    let db = PgPoolOptions::new().max_connections(5).connect(&db_url).await?;
    migrate(&db).await?;
    let mcp = Arc::new(mcp::init(&db).await);
    let auth = auth::AuthState::init(db.clone(), &token, mode).await;
    let state = AppState { db, costs_ok: Arc::new(Default::default()), journeys_ok: Arc::new(Default::default()), dismiss_ok: Arc::new(Default::default()), cover_ok: Arc::new(Default::default()), weather_ok: Arc::new(Default::default()),
        push_ok: Arc::new(Default::default()), vapid: Arc::new(Default::default()),
        http: push::push_client()?, auth: Arc::new(auth),
        tpms_cache: Arc::new(summary::TpmsCache::new()), mcp };
    log_features(&state).await;
    if state.mcp.locked {
        tracing::info!("MCP server locked off (DRIVELENS_MCP=off)");
    } else if state.mcp.is_on() {
        tracing::info!("MCP server on: POST /mcp (read-only devices only), OAuth {}", if oauth::tables_ok(&state).await { "available" } else { "NOT available (header tokens only)" });
    } else {
        tracing::info!("MCP server off (turn it on in the web app: Settings > Connect AI assistant)");
    }
    push::spawn(state.clone());
    auth::spawn(state.clone());
    let app = router(state);

    let listener = tokio::net::TcpListener::bind(&bind).await?;
    tracing::info!("listening on {bind}");
    // ConnectInfo: the TCP peer address is the rate-limit key (see client_key)
    // graceful shutdown on SIGTERM / Ctrl-C: in the image the binary is PID 1, which the kernel does not
    // terminate on SIGTERM by default, so without this `docker stop` and Watchtower waited for SIGKILL
    axum::serve(listener, app.into_make_service_with_connect_info::<std::net::SocketAddr>())
        .with_graceful_shutdown(shutdown_signal()).await?;
    tracing::info!("shut down");
    Ok(())
}

/// Resolves on Ctrl-C or SIGTERM; in-flight requests then finish, new connections are refused.
async fn shutdown_signal() {
    let ctrl_c = async { let _ = tokio::signal::ctrl_c().await; };
    #[cfg(unix)]
    let term = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut s) => { s.recv().await; }
            Err(e) => { tracing::warn!("cannot listen for SIGTERM: {e}"); std::future::pending::<()>().await; }
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! { _ = ctrl_c => {}, _ = term => {} }
    tracing::info!("shutdown signal received");
}
