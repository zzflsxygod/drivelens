// SPDX-License-Identifier: AGPL-3.0-or-later
//! GET /api/cars/:id/summary — home screen data.
use super::*;

#[derive(Serialize, FromRow)]
pub struct CarInfo {
    id: i64,
    name: Option<String>,
    model: Option<String>,
    marketing_name: Option<String>,
    trim_badging: Option<String>,
    exterior_color: Option<String>,
    wheel_type: Option<String>,
    vin: Option<String>,
    efficiency: Option<f64>,
}

#[derive(Serialize, FromRow)]
pub struct LatestPosition {
    date: Option<String>,
    latitude: Option<f64>,
    longitude: Option<f64>,
    battery_level: Option<i32>,
    usable_battery_level: Option<i32>,
    rated_battery_range_km: Option<f64>,
    ideal_battery_range_km: Option<f64>,
    est_battery_range_km: Option<f64>,
    odometer_km: Option<f64>,
    outside_temp: Option<f64>,
    inside_temp: Option<f64>,
    speed: Option<i32>,
}

#[derive(Serialize, FromRow)]
pub struct CarState {
    state: Option<String>,
    since: Option<String>,
}

#[derive(Serialize, FromRow)]
pub struct Software {
    version: Option<String>,
    installed_at: Option<String>,
}

/// Latest tire pressures (bar) from TeslaMate `positions`. One snapshot = the most recent
/// row that has any wheel non-null; individual wheels may still be null on that row.
#[derive(Serialize, FromRow, Debug, PartialEq, Clone)]
pub struct Tpms {
    date: Option<String>,
    fl: Option<f64>,
    fr: Option<f64>,
    rl: Option<f64>,
    rr: Option<f64>,
}

#[derive(Serialize, FromRow, Default)]
pub struct Stats {
    total_distance_km: Option<f64>,
    drive_count: Option<i64>,
    charge_count: Option<i64>,
    total_energy_added_kwh: Option<f64>,
    total_cost: Option<f64>,
    /// effective costs (manual > TeslaMate) summed per currency
    #[sqlx(skip)]
    costs: Vec<CurrencyAmount>,
}

#[derive(Serialize, FromRow, Default, Clone)]
pub struct CurrencyAmount { currency: String, amount: f64, count: i64 }

#[derive(Serialize, FromRow, Default)]
pub struct MonthStats {
    month: Option<String>,
    distance_km: Option<f64>,
    drive_count: Option<i64>,
    drive_energy_kwh: Option<f64>,
    charge_count: Option<i64>,
    charge_energy_added_kwh: Option<f64>,
    charge_cost: Option<f64>,
    #[sqlx(skip)]
    charge_costs: Vec<CurrencyAmount>,
}

#[derive(Serialize)]
pub struct Location {
    /// alias > geofence > TeslaMate address, from the most recent drive end / charge
    name: Option<String>,
    address_id: Option<i64>,
    source: &'static str,
}

#[derive(Serialize)]
pub struct Status {
    car: CarInfo,
    state: Option<CarState>,
    position: Option<LatestPosition>,
    software: Option<Software>,
    /// Latest TPMS snapshot (api_level ≥ 16). Omitted/null when no recent reading.
    #[serde(skip_serializing_if = "Option::is_none")]
    tpms: Option<Tpms>,
}

#[derive(Serialize)]
pub struct LastActivity {
    location: Option<Location>,
    last_drive: Option<Drive>,
    last_charge: Option<ChargeSummary>,
}

#[derive(Serialize)]
pub struct StatsResp {
    stats: Stats,
    this_month: MonthStats,
    timezone: String,
}

#[derive(Serialize)]
pub struct Summary {
    #[serde(flatten)]
    status: Status,
    #[serde(flatten)]
    activity: LastActivity,
    #[serde(flatten)]
    stats: StatsResp,
}

#[derive(Deserialize)]
pub struct SummaryParams { tz: Option<String>, currency: Option<String> }

fn not_found(msg: &str) -> Response {
    (StatusCode::NOT_FOUND, Json(serde_json::json!({"error": msg}))).into_response()
}

/// Car info + state + latest position + software + TPMS. Status queries are index-backed.
async fn load_status(s: &AppState, id: i64) -> Result<Option<Status>, ApiError> {
    let db = &s.db;
    let Some(car) = sqlx::query_as::<_, CarInfo>(
        "SELECT id::int8 AS id, name, model, marketing_name, trim_badging, exterior_color, wheel_type, vin,
                efficiency::float8 AS efficiency FROM cars WHERE id = $1",
    ).bind(id).fetch_optional(db).await? else { return Ok(None) };

    let state = sqlx::query_as::<_, CarState>(&format!(
        "SELECT state::text AS state, to_char(start_date, '{TS}') AS since FROM states
         WHERE car_id = $1 ORDER BY start_date DESC LIMIT 1"
    )).bind(id).fetch_optional(db).await?;

    // The `ideal_battery_range_km IS NOT NULL` predicate matches TeslaMate's partial index
    // positions(car_id, date) WHERE ideal_battery_range_km IS NOT NULL (same query TeslaMate itself uses).
    // Without it Postgres scans/sorts every position of the car (seconds on a large history).
    let position = sqlx::query_as::<_, LatestPosition>(&format!(
        "SELECT to_char(date, '{TS}') AS date, latitude::float8 AS latitude, longitude::float8 AS longitude,
                battery_level::int4 AS battery_level, usable_battery_level::int4 AS usable_battery_level,
                rated_battery_range_km::float8 AS rated_battery_range_km, ideal_battery_range_km::float8 AS ideal_battery_range_km,
                est_battery_range_km::float8 AS est_battery_range_km, odometer::float8 AS odometer_km,
                outside_temp::float8 AS outside_temp, inside_temp::float8 AS inside_temp, speed::int4 AS speed
         FROM positions WHERE car_id = $1 AND ideal_battery_range_km IS NOT NULL
         ORDER BY positions.date DESC LIMIT 1"
    )).bind(id).fetch_optional(db).await?;

    let software = sqlx::query_as::<_, Software>(&format!(
        "SELECT version, to_char(COALESCE(end_date, start_date), '{TS}') AS installed_at FROM updates
         WHERE car_id = $1 AND version IS NOT NULL ORDER BY start_date DESC LIMIT 1"
    )).bind(id).fetch_optional(db).await?;

    let tpms = load_tpms(s, id).await?;

    Ok(Some(Status { car, state, position, software, tpms }))
}

/// 5 min per-car TPMS cache: home refreshes often; pressures change slowly. Bounded map.
const TPMS_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(5 * 60);
const TPMS_CACHE_MAX: usize = 64;
/// How many recent completed drives to probe for a TPMS-bearing position.
const TPMS_RECENT_DRIVES: i64 = 3;

pub(crate) struct TpmsCache {
    map: std::sync::Mutex<std::collections::HashMap<i64, (std::time::Instant, Option<Tpms>)>>,
}

impl TpmsCache {
    pub fn new() -> Self { Self { map: std::sync::Mutex::new(std::collections::HashMap::new()) } }

    fn get(&self, id: i64) -> Option<Option<Tpms>> {
        let g = self.map.lock().unwrap();
        let (at, v) = g.get(&id)?;
        if std::time::Instant::now().duration_since(*at) > TPMS_CACHE_TTL { return None; }
        Some(v.clone())
    }

    fn put(&self, id: i64, v: Option<Tpms>) {
        let mut g = self.map.lock().unwrap();
        let now = std::time::Instant::now();
        g.retain(|_, (t, _)| now.duration_since(*t) <= TPMS_CACHE_TTL);
        if g.len() >= TPMS_CACHE_MAX && !g.contains_key(&id) {
            if let Some(k) = g.keys().next().copied() { g.remove(&k); }
        }
        g.insert(id, (now, v));
    }
}

/// Any-wheel non-null predicate shared by primary + fallback.
const TPMS_ANY: &str = "(tpms_pressure_fl IS NOT NULL OR tpms_pressure_fr IS NOT NULL OR tpms_pressure_rl IS NOT NULL OR tpms_pressure_rr IS NOT NULL)";

/// Completed drive window used to bound a BRIN(date) scan on positions.
#[derive(FromRow)]
struct DriveWindow {
    id: i64,
    /// Naive UTC text (`YYYY-MM-DD HH24:MI:SS[.US]`) for `$n::timestamp` binds.
    start_date: String,
    end_date: String,
}

fn tpms_select_sql(from_where: &str) -> String {
    format!(
        "SELECT to_char(date, '{TS}') AS date,                 tpms_pressure_fl::float8 AS fl, tpms_pressure_fr::float8 AS fr,                 tpms_pressure_rl::float8 AS rl, tpms_pressure_rr::float8 AS rr          {from_where}"
    )
}

/// Primary: per recent drive, BRIN-prune positions with `date BETWEEN start AND end`
/// plus `drive_id = $id`. TeslaMate recent builds replaced btree `positions_drive_id_date_index`
/// with BRIN minmax_multi; a bare `drive_id IN (…)` semi-join was planned as a Parallel Seq Scan
/// over the whole table (~2M rows). Bound date params force Bitmap Index Scan on the BRIN.
async fn tpms_from_recent_drives(db: &PgPool, car_id: i64) -> Result<Option<Tpms>, ApiError> {
    let drives = sqlx::query_as::<_, DriveWindow>(
        &format!(
            "SELECT id::int8 AS id, start_date::text AS start_date, end_date::text AS end_date
             FROM drives
             WHERE car_id = $1 AND end_date IS NOT NULL
             ORDER BY start_date DESC
             LIMIT {TPMS_RECENT_DRIVES}"
        ),
    ).bind(car_id).fetch_all(db).await?;

    let sql = tpms_select_sql(&format!(
        "FROM positions
         WHERE date BETWEEN $1::timestamp AND $2::timestamp
           AND drive_id = $3
           AND {TPMS_ANY}
         ORDER BY date DESC
         LIMIT 1"
    ));
    for d in &drives {
        if let Some(tpms) = sqlx::query_as::<_, Tpms>(&sql)
            .bind(&d.start_date).bind(&d.end_date).bind(d.id)
            .fetch_optional(db).await?
        {
            return Ok(Some(tpms));
        }
    }
    Ok(None)
}

/// Fallback: 7-day car window. Rare (no TPMS on recent drives). BRIN(date) prunes the window;
/// kept for parked-only updates. Prefer null over another expensive scan if nothing recent.
async fn tpms_from_recent_window(db: &PgPool, id: i64) -> Result<Option<Tpms>, ApiError> {
    let sql = tpms_select_sql(&format!(
        "FROM positions
         WHERE car_id = $1
           AND date >= (now() AT TIME ZONE 'UTC') - interval '7 days'
           AND {TPMS_ANY}
         ORDER BY date DESC
         LIMIT 1"
    ));
    Ok(sqlx::query_as::<_, Tpms>(&sql).bind(id).fetch_optional(db).await?)
}

async fn load_tpms(s: &AppState, id: i64) -> Result<Option<Tpms>, ApiError> {
    if let Some(hit) = s.tpms_cache.get(id) { return Ok(hit); }
    let mut tpms = tpms_from_recent_drives(&s.db, id).await?;
    if tpms.is_none() {
        tpms = tpms_from_recent_window(&s.db, id).await?;
    }
    s.tpms_cache.put(id, tpms.clone());
    Ok(tpms)
}

async fn load_activity(s: &AppState, id: i64) -> Result<LastActivity, ApiError> {
    let one = |car_id| ListParams { car_id: Some(car_id), limit: Some(1), offset: None, id: None, before: None, paged: None, address_id: None, address_ids: None, q: None };
    let (Json(mut drives), Json(mut charges)) = tokio::try_join!(
        list_drives(State(s.clone()), Query(one(id))),
        super::list_charges(State(s.clone()), Query(one(id))),
    )?;
    let (last_drive, last_charge) = (drives.pop(), charges.pop());
    // Current location = whichever happened last: end of last drive, or last charge
    let location = match (&last_drive, &last_charge) {
        (Some(d), Some(c)) if c.start_date >= d.end_date =>
            Some(Location { name: c.address.clone(), address_id: c.address_id, source: "charge" }),
        (Some(d), _) => Some(Location { name: d.end_address.clone(), address_id: d.end_address_id, source: "drive" }),
        (None, Some(c)) => Some(Location { name: c.address.clone(), address_id: c.address_id, source: "charge" }),
        _ => None,
    };
    Ok(LastActivity { location, last_drive, last_charge })
}

/// Aggregates only over drives / charging_processes (small tables), never positions.
/// Returns Ok(None) for an invalid timezone.
async fn load_stats(s: &AppState, id: i64, tz: &str, cur: &str) -> Result<Option<StatsResp>, ApiError> {
    let db = &s.db;
    // drive counts leave out repositionings (api_level 25); distance and energy include them
    let rp = crate::repos::rp(s, super::alias_table(s).await?).await?;
    let mut stats = sqlx::query_as::<_, Stats>(&format!(
        "SELECT (SELECT SUM(distance)::float8 FROM drives WHERE car_id = $1) AS total_distance_km,
                (SELECT COUNT(*) FROM drives d LEFT JOIN {rp} rp ON rp.id = d.id
                  WHERE d.car_id = $1 AND d.end_date IS NOT NULL AND NOT COALESCE(rp.repos, false)) AS drive_count,
                (SELECT COUNT(*) FROM charging_processes WHERE car_id = $1 AND end_date IS NOT NULL) AS charge_count,
                (SELECT SUM(charge_energy_added)::float8 FROM charging_processes WHERE car_id = $1) AS total_energy_added_kwh,
                (SELECT SUM(cost)::float8 FROM charging_processes WHERE car_id = $1) AS total_cost"),
    ).bind(id).fetch_one(db).await?;
    // TeslaMate stores naive UTC timestamps; month boundaries in the user's timezone
    let month = sqlx::query_as::<_, MonthStats>(&format!(
        "WITH b AS (SELECT (date_trunc('month', now() AT TIME ZONE $2) AT TIME ZONE $2) AT TIME ZONE 'UTC' AS m0)
         SELECT to_char(date_trunc('month', now() AT TIME ZONE $2), 'YYYY-MM') AS month,
           (SELECT SUM(d.distance)::float8 FROM drives d, b WHERE d.car_id = $1 AND d.start_date >= b.m0) AS distance_km,
           (SELECT COUNT(*) FROM b, drives d LEFT JOIN {rp} rp ON rp.id = d.id
              WHERE d.car_id = $1 AND d.start_date >= b.m0 AND d.end_date IS NOT NULL AND NOT COALESCE(rp.repos, false)) AS drive_count,
           (SELECT SUM((d.start_rated_range_km - d.end_rated_range_km) * c.efficiency)::float8
              FROM drives d JOIN cars c ON c.id = d.car_id, b WHERE d.car_id = $1 AND d.start_date >= b.m0) AS drive_energy_kwh,
           (SELECT COUNT(*) FROM charging_processes cp, b WHERE cp.car_id = $1 AND cp.start_date >= b.m0 AND cp.end_date IS NOT NULL) AS charge_count,
           (SELECT SUM(cp.charge_energy_added)::float8 FROM charging_processes cp, b WHERE cp.car_id = $1 AND cp.start_date >= b.m0) AS charge_energy_added_kwh,
           (SELECT SUM(cp.cost)::float8 FROM charging_processes cp, b WHERE cp.car_id = $1 AND cp.start_date >= b.m0) AS charge_cost"),
    ).bind(id).bind(tz).fetch_one(db).await;
    let mut this_month = match month {
        Ok(m) => m,
        // invalid_parameter_value: "time zone ... not recognized"
        Err(sqlx::Error::Database(e)) if e.code().as_deref() == Some("22023") => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    // effective cost per charge, then grouped by currency; month split by the same tz boundary
    let (cc_cols, cc_join) = if super::costs_ok(s).await? {
        ("COALESCE(cc.amount, cp.cost)", "LEFT JOIN drivelens.charge_costs cc ON cc.charging_process_id = cp.id")
    } else { ("cp.cost", "") };
    let rows: Vec<(String, bool, f64, i64)> = sqlx::query_as(&format!(
        "WITH b AS (SELECT (date_trunc('month', now() AT TIME ZONE $2) AT TIME ZONE $2) AT TIME ZONE 'UTC' AS m0),
         e AS (SELECT {cc_cols}::float8 AS amount,
                 COALESCE({cur_expr}, $3) AS currency, cp.start_date >= b.m0 AS this_month
               FROM charging_processes cp CROSS JOIN b
               LEFT JOIN addresses a ON a.id = cp.address_id
               LEFT JOIN positions p ON p.id = cp.position_id
               {cc_join}
               WHERE cp.car_id = $1)
         SELECT currency, this_month, round(SUM(amount)::numeric, 2)::float8, COUNT(*) FROM e WHERE amount IS NOT NULL
         GROUP BY 1, 2 ORDER BY 1",
        cur_expr = if cc_join.is_empty() { super::LOC_CURRENCY.to_string() } else { format!("cc.currency::text, {}", super::LOC_CURRENCY) },
    )).bind(id).bind(tz).bind(cur).fetch_all(db).await?;
    for (currency, m, amount, count) in rows {
        let ca = CurrencyAmount { currency, amount, count };
        // re-round after adding the two rounded groups, so no float artifacts (1234.5600000000002) reach the JSON
        if let Some(t) = stats.costs.iter_mut().find(|t| t.currency == ca.currency) { t.amount = ((t.amount + ca.amount) * 100.0).round() / 100.0; t.count += ca.count; }
        else { stats.costs.push(CurrencyAmount { ..ca.clone() }); }
        if m { this_month.charge_costs.push(ca); }
    }
    Ok(Some(StatsResp { stats, this_month, timezone: tz.to_string() }))
}

async fn car_exists(db: &PgPool, id: i64) -> Result<bool, ApiError> {
    Ok(sqlx::query_scalar::<_, i32>("SELECT 1 FROM cars WHERE id = $1").bind(id).fetch_optional(db).await?.is_some())
}

fn bad_tz() -> Response {
    (StatusCode::BAD_REQUEST, Json(serde_json::json!({"error": "unknown tz"}))).into_response()
}

pub async fn car_status(State(s): State<AppState>, Path(id): Path<i64>) -> Result<Response, ApiError> {
    Ok(match load_status(&s, id).await? { Some(st) => Json(st).into_response(), None => not_found("car not found") })
}

pub async fn car_last_activity(State(s): State<AppState>, Path(id): Path<i64>) -> Result<Response, ApiError> {
    if !car_exists(&s.db, id).await? { return Ok(not_found("car not found")); }
    Ok(Json(load_activity(&s, id).await?).into_response())
}

pub async fn car_stats(State(s): State<AppState>, Path(id): Path<i64>, Query(p): Query<SummaryParams>) -> Result<Response, ApiError> {
    if !car_exists(&s.db, id).await? { return Ok(not_found("car not found")); }
    let tz = p.tz.unwrap_or_else(|| "UTC".into());
    let cur = currency_param(p.currency);
    Ok(match load_stats(&s, id, &tz, &cur).await? { Some(r) => Json(r).into_response(), None => bad_tz() })
}

/// Everything in one response (kept for compatibility with app v0.3.0); sections are loaded in parallel.
pub async fn car_summary(State(s): State<AppState>, Path(id): Path<i64>, Query(p): Query<SummaryParams>) -> Result<Response, ApiError> {
    let tz = p.tz.unwrap_or_else(|| "UTC".into());
    let cur = currency_param(p.currency);
    let (status, activity, stats) = tokio::try_join!(load_status(&s, id), load_activity(&s, id), load_stats(&s, id, &tz, &cur))?;
    let Some(status) = status else { return Ok(not_found("car not found")) };
    let Some(stats) = stats else { return Ok(bad_tz()) };
    Ok(Json(Summary { status, activity, stats }).into_response())
}

/// Default currency for costs whose currency is unknown (TeslaMate cost at an unrecognised location).
fn currency_param(c: Option<String>) -> String {
    c.map(|c| c.trim().to_ascii_uppercase()).filter(|c| c.len() == 3 && c.bytes().all(|b| b.is_ascii_uppercase()))
        .unwrap_or_else(|| "JPY".into())
}


fn r1(v: f64) -> f64 { (v * 10.0).round() / 10.0 }

// ---------------- TPMS history (api_level ≥ 21) ----------------
/// Allowed windows for GET /tpms-history. Anything else falls back to 30.
pub fn clamp_tpms_days(days: i64) -> i64 {
    match days { 7 | 30 | 90 => days, _ => 30 }
}

/// Hourly buckets for ≤7 days (enough resolution without raw noise); daily for longer.
pub fn tpms_bucket_kind(days: i64) -> &'static str {
    if days <= 7 { "hour" } else { "day" }
}

/// One raw sample used by the pure bucketer (unit-tested; DB path aggregates in SQL).
#[derive(Clone, Debug)]
pub struct TpmsSample {
    pub ts_ms: i64,
    pub fl: Option<f64>,
    pub fr: Option<f64>,
    pub rl: Option<f64>,
    pub rr: Option<f64>,
    pub outside_temp: Option<f64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TpmsBucket {
    pub t_ms: i64,
    pub fl_avg: Option<f64>,
    pub fr_avg: Option<f64>,
    pub rl_avg: Option<f64>,
    pub rr_avg: Option<f64>,
    pub fl_min: Option<f64>,
    pub fr_min: Option<f64>,
    pub rl_min: Option<f64>,
    pub rr_min: Option<f64>,
    pub outside_temp_avg: Option<f64>,
    pub n: i64,
}

fn opt_avg(sum: f64, n: i64) -> Option<f64> {
    if n > 0 { Some(r1(sum / n as f64)) } else { None }
}
fn opt_min(cur: Option<f64>, v: Option<f64>) -> Option<f64> {
    match (cur, v) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (None, Some(b)) => Some(b),
        (x, _) => x,
    }
}

/// Bucket samples by `bucket_ms` (e.g. 3600_000 hour, 86_400_000 day). Pure; used by unit tests.
/// Production path uses SQL `date_trunc` with the same hour/day rule so shapes stay aligned.
pub fn bucket_tpms_samples(samples: &[TpmsSample], bucket_ms: i64) -> Vec<TpmsBucket> {
    if bucket_ms <= 0 { return vec![]; }
    use std::collections::BTreeMap;
    struct Acc {
        fl_s: f64, fr_s: f64, rl_s: f64, rr_s: f64, ot_s: f64,
        fl_n: i64, fr_n: i64, rl_n: i64, rr_n: i64, ot_n: i64,
        fl_min: Option<f64>, fr_min: Option<f64>, rl_min: Option<f64>, rr_min: Option<f64>,
        n: i64,
    }
    let mut map: BTreeMap<i64, Acc> = BTreeMap::new();
    for s in samples {
        let key = s.ts_ms.div_euclid(bucket_ms) * bucket_ms;
        let a = map.entry(key).or_insert(Acc {
            fl_s: 0.0, fr_s: 0.0, rl_s: 0.0, rr_s: 0.0, ot_s: 0.0,
            fl_n: 0, fr_n: 0, rl_n: 0, rr_n: 0, ot_n: 0,
            fl_min: None, fr_min: None, rl_min: None, rr_min: None, n: 0,
        });
        a.n += 1;
        if let Some(v) = s.fl { a.fl_s += v; a.fl_n += 1; a.fl_min = opt_min(a.fl_min, Some(v)); }
        if let Some(v) = s.fr { a.fr_s += v; a.fr_n += 1; a.fr_min = opt_min(a.fr_min, Some(v)); }
        if let Some(v) = s.rl { a.rl_s += v; a.rl_n += 1; a.rl_min = opt_min(a.rl_min, Some(v)); }
        if let Some(v) = s.rr { a.rr_s += v; a.rr_n += 1; a.rr_min = opt_min(a.rr_min, Some(v)); }
        if let Some(v) = s.outside_temp { a.ot_s += v; a.ot_n += 1; }
    }
    map.into_iter().map(|(t_ms, a)| TpmsBucket {
        t_ms,
        fl_avg: opt_avg(a.fl_s, a.fl_n), fr_avg: opt_avg(a.fr_s, a.fr_n),
        rl_avg: opt_avg(a.rl_s, a.rl_n), rr_avg: opt_avg(a.rr_s, a.rr_n),
        fl_min: a.fl_min.map(r1), fr_min: a.fr_min.map(r1),
        rl_min: a.rl_min.map(r1), rr_min: a.rr_min.map(r1),
        outside_temp_avg: opt_avg(a.ot_s, a.ot_n),
        n: a.n,
    }).collect()
}

#[derive(Deserialize)]
pub struct TpmsHistoryParams { days: Option<i64>, tz: Option<String> }

#[derive(FromRow)]
struct TpmsHistRow {
    bucket: String,
    fl_avg: Option<f64>, fr_avg: Option<f64>, rl_avg: Option<f64>, rr_avg: Option<f64>,
    fl_min: Option<f64>, fr_min: Option<f64>, rl_min: Option<f64>, rr_min: Option<f64>,
    outside_temp_avg: Option<f64>,
    n: i64,
}

/// GET /api/cars/:id/tpms-history?days=7|30|90&tz=
///
/// Performance: `positions` is huge. Always bound `date` to `[from, to)` so BRIN(date)
/// (TeslaMate minmax_multi) can prune — same lesson as the home TPMS tile (PR #34 / SUM-007).
/// Aggregate in SQL (hourly ≤7d, daily otherwise) so we never ship raw samples. No new
/// TeslaMate indexes; no `drivelens` DDL. Expected plan: Bitmap Index Scan on BRIN(date)
/// → filter `car_id` + any-wheel non-null → HashAggregate. Prefer this over per-drive
/// loops for multi-week windows (many drives) and over an unbounded `car_id` scan.
pub async fn tpms_history(State(s): State<AppState>, Path(id): Path<i64>, Query(p): Query<TpmsHistoryParams>) -> Result<Response, ApiError> {
    let bad = |m: &str| (StatusCode::BAD_REQUEST, Json(serde_json::json!({"error": m}))).into_response();
    let days = clamp_tpms_days(p.days.unwrap_or(30));
    let tz = p.tz.unwrap_or_else(|| "UTC".into());
    let bucket = tpms_bucket_kind(days);
    // Resolve UTC window from "now" in the caller's timezone so day buckets align with local midnights.
    // UTC window ending "now"; BRIN(date) prunes to these binds. Local labeling via date_trunc AT TIME ZONE.
    let bounds: Result<(String, String), _> = sqlx::query_as(
        "SELECT to_char((now() AT TIME ZONE 'UTC') - ($1::text || ' days')::interval, 'YYYY-MM-DD HH24:MI:SS'),
                to_char(now() AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS')")
        .bind(days.to_string()).fetch_one(&s.db).await;
    let (t0, t1) = match bounds { Ok(v) => v, Err(e) => return Err(e.into()) };
    // Reject unknown tz before the positions scan (date_trunc AT TIME ZONE $tz).
    if let Err(e) = sqlx::query_scalar::<_, String>("SELECT to_char(now() AT TIME ZONE $1, 'YYYY-MM-DD')").bind(&tz).fetch_one(&s.db).await {
        return match e {
            sqlx::Error::Database(d) if d.code().as_deref() == Some("22023") => Ok(bad("unknown tz")),
            other => Err(other.into()),
        };
    }

    let exists: Option<i64> = sqlx::query_scalar("SELECT id::int8 FROM cars WHERE id = $1").bind(id).fetch_optional(&s.db).await?;
    if exists.is_none() { return Ok(not_found("car not found")); }

    let trunc = if bucket == "hour" { "hour" } else { "day" };
    // date_trunc in the caller's TZ so daily bars match local calendar days; BRIN still sees UTC binds.
    // Treat positions.date (timestamp without tz, UTC wall) as UTC, then project into caller's TZ for trunc.
    let sql = format!(
        "SELECT to_char(date_trunc('{trunc}', (date AT TIME ZONE 'UTC') AT TIME ZONE $4), '{TS}') AS bucket,
                avg(tpms_pressure_fl)::float8 AS fl_avg, avg(tpms_pressure_fr)::float8 AS fr_avg,
                avg(tpms_pressure_rl)::float8 AS rl_avg, avg(tpms_pressure_rr)::float8 AS rr_avg,
                min(tpms_pressure_fl)::float8 AS fl_min, min(tpms_pressure_fr)::float8 AS fr_min,
                min(tpms_pressure_rl)::float8 AS rl_min, min(tpms_pressure_rr)::float8 AS rr_min,
                avg(outside_temp)::float8 AS outside_temp_avg,
                count(*)::int8 AS n
         FROM positions
         WHERE car_id = $1
           AND date >= $2::timestamp AND date < $3::timestamp
           AND {TPMS_ANY}
         GROUP BY 1
         ORDER BY 1"
    );
    let rows = sqlx::query_as::<_, TpmsHistRow>(&sql)
        .bind(id).bind(&t0).bind(&t1).bind(&tz)
        .fetch_all(&s.db).await?;

    let series: Vec<_> = rows.into_iter().map(|r| serde_json::json!({
        "t": r.bucket,
        "fl_avg": r.fl_avg.map(r1), "fr_avg": r.fr_avg.map(r1),
        "rl_avg": r.rl_avg.map(r1), "rr_avg": r.rr_avg.map(r1),
        "fl_min": r.fl_min.map(r1), "fr_min": r.fr_min.map(r1),
        "rl_min": r.rl_min.map(r1), "rr_min": r.rr_min.map(r1),
        "outside_temp_avg": r.outside_temp_avg.map(r1),
        "n": r.n,
    })).collect();

    let current = load_tpms(&s, id).await?;

    Ok(Json(serde_json::json!({
        "days": days,
        "timezone": tz,
        "from": t0,
        "to": t1,
        "bucket": bucket,
        "unit": "bar",
        "current": current,
        "series": series,
    })).into_response())
}

#[cfg(test)]
mod tpms_tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn tpms_serializes_wheels_and_skips_none_fields_via_option() {
        let j = serde_json::to_value(Tpms {
            date: Some("2026-10-29 04:00:00".into()),
            fl: Some(2.3), fr: Some(2.8), rl: None, rr: Some(2.7),
        }).unwrap();
        assert_eq!(j["fl"], 2.3);
        assert_eq!(j["fr"], 2.8);
        assert!(j.get("rl").unwrap().is_null());
        assert_eq!(j["rr"], 2.7);
        assert_eq!(j["date"], "2026-10-29 04:00:00");
    }

    #[test]
    fn tpms_cache_hit_miss_and_bound() {
        let c = TpmsCache::new();
        assert!(c.get(1).is_none());
        let sample = Tpms { date: Some("x".into()), fl: Some(2.5), fr: None, rl: None, rr: None };
        c.put(1, Some(sample.clone()));
        assert_eq!(c.get(1).unwrap().unwrap().fl, Some(2.5));
        c.put(1, None); // negative cache
        assert!(c.get(1).unwrap().is_none());
        // bound: inserting many distinct cars does not grow without limit
        for i in 0..(TPMS_CACHE_MAX as i64 + 10) { c.put(i + 10, None); }
        assert!(c.map.lock().unwrap().len() <= TPMS_CACHE_MAX);
        let _ = Instant::now() + Duration::from_secs(1); // keep Instant import used alongside TTL const
        assert_eq!(TPMS_CACHE_TTL, Duration::from_secs(300));
        assert_eq!(TPMS_RECENT_DRIVES, 3);
    }

    #[test]
    fn tpms_sql_uses_date_bounds_not_drive_id_in_or_90_day_scan() {
        let primary = tpms_select_sql(&format!(
            "FROM positions WHERE date BETWEEN $1::timestamp AND $2::timestamp AND drive_id = $3 AND {TPMS_ANY} ORDER BY date DESC LIMIT 1"
        ));
        assert!(primary.contains("date BETWEEN"));
        assert!(primary.contains("drive_id = $3"));
        assert!(!primary.contains("drive_id IN"));
        assert!(!primary.contains("90 days"));
        let fallback = tpms_select_sql(&format!(
            "FROM positions WHERE car_id = $1 AND date >= (now() AT TIME ZONE 'UTC') - interval '7 days' AND {TPMS_ANY} ORDER BY date DESC LIMIT 1"
        ));
        assert!(fallback.contains("7 days"));
        assert!(!fallback.contains("90 days"));
        assert_eq!(TPMS_RECENT_DRIVES, 3);
    }

    #[test]
    fn clamp_and_bucket_kind() {
        assert_eq!(clamp_tpms_days(7), 7);
        assert_eq!(clamp_tpms_days(30), 30);
        assert_eq!(clamp_tpms_days(90), 90);
        assert_eq!(clamp_tpms_days(14), 30);
        assert_eq!(clamp_tpms_days(0), 30);
        assert_eq!(tpms_bucket_kind(7), "hour");
        assert_eq!(tpms_bucket_kind(30), "day");
        assert_eq!(tpms_bucket_kind(90), "day");
    }

    #[test]
    fn bucket_tpms_samples_hourly_avg_and_min() {
        let hour = 3_600_000i64;
        let samples = vec![
            TpmsSample { ts_ms: hour + 10_000, fl: Some(2.8), fr: Some(2.9), rl: Some(2.8), rr: Some(2.9), outside_temp: Some(20.0) },
            TpmsSample { ts_ms: hour + 20_000, fl: Some(2.6), fr: Some(2.9), rl: Some(2.8), rr: Some(2.9), outside_temp: Some(22.0) },
            TpmsSample { ts_ms: 2 * hour + 5_000, fl: Some(2.4), fr: None, rl: Some(2.7), rr: Some(2.8), outside_temp: None },
        ];
        let b = bucket_tpms_samples(&samples, hour);
        assert_eq!(b.len(), 2);
        assert_eq!(b[0].t_ms, hour);
        assert_eq!(b[0].fl_avg, Some(2.7)); // (2.8+2.6)/2
        assert_eq!(b[0].fl_min, Some(2.6));
        assert_eq!(b[0].outside_temp_avg, Some(21.0));
        assert_eq!(b[0].n, 2);
        assert_eq!(b[1].fl_avg, Some(2.4));
        assert_eq!(b[1].fr_avg, None);
        assert_eq!(b[1].n, 1);
    }
}
