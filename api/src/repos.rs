// SPDX-License-Identifier: AGPL-3.0-or-later
//! api_level 25: re-parking ("repositioning") and server-side DriveLens settings.
//!
//! A drive is a *repositioning* when the car left a place again within `minutes` of arriving there, drove at most
//! `km`, and ended at the same place (place key below). It is folded into the arrival before it: frequent places count
//! one visit, and drive / stop counts skip it, while distance, energy and driving time still include it, so totals
//! match TeslaMate and Grafana. Nothing is written to TeslaMate: the flag is computed on every read from `drives`.
//!
//! Place key (one place = one key): the user's alias of the address (case-insensitive, trimmed) → the TeslaMate
//! geofence → the address. Addresses with the same alias or geofence are one place; nearby addresses are not merged.
//!
//! The thresholds live in `drivelens.settings` (key `reposition`), shared by every device. Without that table the
//! defaults apply and `PUT /api/settings` answers 503 with a setup hint.
use super::*;

pub(crate) const DEFAULT_MINUTES: i32 = 10;
pub(crate) const DEFAULT_KM: f64 = 1.0;
pub(crate) const MAX_MINUTES: i32 = 60;
pub(crate) const KM_RANGE: (f64, f64) = (0.1, 5.0);

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Cfg {
    /// 0 = off
    pub minutes: i32,
    pub km: f64,
}
impl Default for Cfg {
    fn default() -> Self { Cfg { minutes: DEFAULT_MINUTES, km: DEFAULT_KM } }
}
impl Cfg {
    pub fn on(&self) -> bool { self.minutes > 0 }
    /// Some(error) when out of range (minutes 0–60 whole minutes, km 0.1–5)
    pub fn invalid(&self) -> Option<&'static str> {
        if !(0..=MAX_MINUTES).contains(&self.minutes) { return Some("reposition.minutes must be 0-60"); }
        if !self.km.is_finite() || self.km < KM_RANGE.0 - 1e-9 || self.km > KM_RANGE.1 + 1e-9 { return Some("reposition.km must be 0.1-5"); }
        None
    }
}

/// Place key of an address seen at a drive end or a charge: `n:<alias>` | `g:<geofence id>` | `a:<address id>`.
/// `al` is the alias table alias joined on that address, `g` / `a` the geofence and address id columns.
pub(crate) fn place_key(al: &str, g: &str, a: &str) -> String {
    format!("(CASE WHEN {al}.name IS NOT NULL THEN 'n:' || lower(btrim({al}.name)) WHEN {g} IS NOT NULL THEN 'g:' || {g}::text \
             WHEN {a} IS NOT NULL THEN 'a:' || {a}::text END)")
}

/// A relation `(id int4, repos bool, parent_id int8, kids int8[])` over every finished drive of every car:
/// `repos` marks a repositioning, `parent_id` is the arrival it is folded into (the last drive before it that is not a
/// repositioning), and `kids` lists the repositionings folded into a drive (null when none). With the feature off the
/// relation is empty, so `LEFT JOIN … ON rp.id = d.id` + `COALESCE(rp.repos, false)` works in both cases.
/// The thresholds are validated numbers from `Cfg`, formatted into the SQL (no user text).
pub(crate) fn rp_sql(c: Cfg, al: &str) -> String {
    if !c.on() { return "(SELECT NULL::int4 AS id, false AS repos, NULL::int8 AS parent_id, NULL::int8[] AS kids WHERE false)".into(); }
    let key = place_key("kal", "d.end_geofence_id", "d.end_address_id");
    let (min, km) = (c.minutes, c.km);
    format!(
        r#"(SELECT g.id, g.repos,
             CASE WHEN g.repos THEN first_value(g.id::int8) OVER (PARTITION BY g.car_id, g.grp ORDER BY g.start_date, g.id) END AS parent_id,
             CASE WHEN NOT g.repos THEN array_agg(g.id::int8) FILTER (WHERE g.repos) OVER (PARTITION BY g.car_id, g.grp) END AS kids
           FROM (SELECT f.*, sum(CASE WHEN f.repos THEN 0 ELSE 1 END) OVER (PARTITION BY f.car_id ORDER BY f.start_date, f.id) AS grp
             FROM (SELECT k.id, k.car_id, k.start_date,
                     COALESCE(k.dist <= {km} AND k.ekey IS NOT NULL AND k.ekey = LAG(k.ekey) OVER w
                       AND k.start_date >= LAG(k.end_date) OVER w
                       AND k.start_date <= LAG(k.end_date) OVER w + make_interval(mins => {min}), false) AS repos
                   FROM (SELECT d.id, d.car_id, d.start_date, d.end_date, COALESCE(d.distance, 0) AS dist, {key} AS ekey
                         FROM drives d LEFT JOIN {al} kal ON kal.address_id = d.end_address_id
                         WHERE d.end_date IS NOT NULL) k
                   WINDOW w AS (PARTITION BY k.car_id ORDER BY k.start_date, k.id)) f) g)"#
    )
}

const SETTINGS_PRIVS: &str = "SELECT,INSERT,UPDATE,DELETE";
pub(crate) const SETTINGS_MISSING: &str = "settings table drivelens.settings is missing or not writable; run deploy/setup.sql and restart the API (see docs/install.md)";

/// Does the role hold `privs` on drivelens.settings? Checked on every call, like the alias table.
pub(crate) async fn settings_ok(s: &AppState, privs: &str) -> Result<bool, ApiError> {
    Ok(sqlx::query_scalar::<_, bool>(
        "SELECT to_regclass('drivelens.settings') IS NOT NULL AND has_table_privilege('drivelens.settings'::text, $1::text)")
        .bind(privs).fetch_one(&s.db).await
        .or_else(|e| match &e { sqlx::Error::Database(_) => Ok(false), _ => Err(e) })?)
}

/// Startup migration (idempotent, non-fatal): creates drivelens.settings when it is missing.
pub(crate) async fn try_migrate(db: &PgPool) {
    let exists: Option<String> = match sqlx::query_scalar("SELECT to_regclass('drivelens.settings')::text").fetch_one(db).await {
        Ok(v) => v,
        Err(e) => { tracing::warn!("settings: cannot check drivelens.settings ({e})"); return; }
    };
    if exists.is_some() { return; }
    if let Err(e) = sqlx::query(
        "CREATE TABLE IF NOT EXISTS drivelens.settings (
            key text PRIMARY KEY CHECK (length(key) BETWEEN 1 AND 64),
            value jsonb NOT NULL,
            updated_at timestamptz NOT NULL DEFAULT now())",
    ).execute(db).await {
        tracing::warn!("shared settings disabled (defaults apply): cannot create drivelens.settings ({e}); run deploy/setup.sql once as the TeslaMate DB admin (see docs/install.md)");
    }
}

/// The thresholds in effect: the stored value, else the defaults (also when the table is missing or unreadable).
pub(crate) async fn cfg(s: &AppState) -> Result<Cfg, ApiError> {
    if !settings_ok(s, "SELECT").await? { return Ok(Cfg::default()); }
    let v: Option<serde_json::Value> = sqlx::query_scalar("SELECT value FROM drivelens.settings WHERE key = 'reposition'")
        .fetch_optional(&s.db).await?;
    Ok(v.and_then(|v| serde_json::from_value::<Cfg>(v).ok()).filter(|c| c.invalid().is_none()).unwrap_or_default())
}

/// The relation for `LEFT JOIN {rp} rp ON rp.id = d.id`, with the thresholds in effect.
pub(crate) async fn rp(s: &AppState, al: &str) -> Result<String, ApiError> {
    Ok(rp_sql(cfg(s).await?, al))
}

/// Is drive `id` a repositioning with the thresholds in effect? (push: no trip summary for it). False on any error.
pub(crate) async fn is_repos(s: &AppState, id: i64) -> bool {
    let q = async {
        let c = cfg(s).await?;
        if !c.on() { return Ok::<bool, ApiError>(false); }
        let sql = format!("SELECT COALESCE((SELECT rp.repos FROM {} rp WHERE rp.id = $1), false)", rp_sql(c, alias_table(s).await?));
        Ok(sqlx::query_scalar::<_, bool>(&sql).bind(id as i32).fetch_one(&s.db).await?)
    };
    q.await.unwrap_or_else(|e| { tracing::warn!("drive {id}: repositioning check failed ({:#})", e.0); false })
}

async fn body(s: &AppState) -> Result<serde_json::Value, ApiError> {
    let available = settings_ok(s, SETTINGS_PRIVS).await?;
    Ok(serde_json::json!({"reposition": cfg(s).await?, "available": available,
        "mcp": {"enabled": s.mcp.is_on(), "locked": s.mcp.locked},
        "defaults": {"reposition": Cfg::default()}}))
}

/// GET /api/settings → `{reposition: {minutes, km}, available, mcp: {enabled, locked}, defaults}` (`mcp` since api_level 26)
pub async fn get(State(s): State<AppState>) -> Result<Response, ApiError> {
    Ok(Json(body(&s).await?).into_response())
}

#[derive(Deserialize)]
pub struct SettingsBody { reposition: Option<Cfg>, mcp: Option<McpSetting> }
#[derive(Deserialize, Serialize)]
pub struct McpSetting { enabled: bool }

/// PUT /api/settings `{reposition: {minutes, km}, mcp: {enabled}}` (either key optional) (full-access devices; read-only devices get 403 from the middleware)
pub async fn put(State(s): State<AppState>, Json(b): Json<SettingsBody>) -> Result<Response, ApiError> {
    if !settings_ok(&s, SETTINGS_PRIVS).await? { return Ok(bad(StatusCode::SERVICE_UNAVAILABLE, SETTINGS_MISSING)); }
    if let Some(mut c) = b.reposition {
        if let Some(e) = c.invalid() { return Ok(bad(StatusCode::BAD_REQUEST, e)); }
        c.km = (c.km * 10.0).round() / 10.0;
        sqlx::query(
            "INSERT INTO drivelens.settings (key, value, updated_at) VALUES ('reposition', $1, now())
             ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, updated_at = now()")
            .bind(serde_json::to_value(c)?).execute(&s.db).await?;
    }
    if let Some(m) = b.mcp {
        // api_level 26: switch /mcp and the OAuth routes at once; DRIVELENS_MCP=off locks it.
        if s.mcp.locked && m.enabled {
            return Ok(bad(StatusCode::CONFLICT, "the MCP server is locked off on this server (DRIVELENS_MCP=off); remove that variable and restart the API"));
        }
        if m.enabled { oauth::try_migrate(&s.db).await; }
        sqlx::query(
            "INSERT INTO drivelens.settings (key, value, updated_at) VALUES ('mcp', $1, now())
             ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, updated_at = now()")
            .bind(serde_json::to_value(&m)?).execute(&s.db).await?;
        s.mcp.set(m.enabled);
        tracing::info!("MCP server turned {} in settings", if m.enabled { "on" } else { "off" });
    }
    Ok(Json(body(&s).await?).into_response())
}

#[cfg(test)]
mod repos_tests {
    use super::*;

    #[test]
    fn ranges() {
        assert!(Cfg::default().invalid().is_none());
        assert!(Cfg { minutes: 0, km: 0.1 }.invalid().is_none());
        assert!(Cfg { minutes: 60, km: 5.0 }.invalid().is_none());
        assert!(Cfg { minutes: 61, km: 1.0 }.invalid().is_some());
        assert!(Cfg { minutes: -1, km: 1.0 }.invalid().is_some());
        assert!(Cfg { minutes: 10, km: 0.05 }.invalid().is_some());
        assert!(Cfg { minutes: 10, km: 5.5 }.invalid().is_some());
        assert!(Cfg { minutes: 10, km: f64::NAN }.invalid().is_some());
        assert!(!Cfg { minutes: 0, km: 1.0 }.on());
    }

    #[test]
    fn off_is_empty_relation() {
        let s = rp_sql(Cfg { minutes: 0, km: 1.0 }, "x");
        assert!(s.contains("WHERE false"));
        let s = rp_sql(Cfg::default(), "drivelens.address_aliases");
        assert!(s.contains("make_interval(mins => 10)") && s.contains("k.dist <= 1"));
    }
}
