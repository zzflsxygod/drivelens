// SPDX-License-Identifier: AGPL-3.0-or-later
//! api_level 24: frequent places. The TeslaMate addresses a car arrives at most often (drive ends), with the time
//! it stayed there (until its next drive started) and the charging sessions at each place, like the Locations
//! panels of TeslaMate's Grafana. Read-only; names follow the alias → geofence → address rule (REC-003).
//! api_level 25: one place = one place key (`repos::place_key`: same alias, else same geofence, else the address), so
//! addresses renamed to the same name are one row (`address_ids` lists them), and repositionings are not arrivals:
//! the stay of the arrival before them runs on until the next drive that is not a repositioning.
//! api_level 27: hidden places and home (issue #127). The user can hide any place from the list (its address ids are
//! kept in `drivelens.settings` key `places`, shared by every device; a place is hidden when any of its addresses is),
//! and each place says whether it is home: a place with an address the user set to the `home` charge category, or,
//! when no address has that category, the place of the inferred home address of the charge split (api-insights
//! INS-043, last 12 months) unless one of its addresses has another category.
use super::*;

#[derive(Deserialize)]
pub struct PlacesParams {
    /// Only arrivals / sessions in the last `days` days (1..=36500); omitted = all history.
    days: Option<i32>,
    /// `visits` (default) | `stay` | `charges`
    sort: Option<String>,
    /// Default 50, clamped to 1..=200.
    limit: Option<i64>,
    /// The place that contains this address (the place page). Hidden places are included then.
    address_id: Option<i64>,
    /// api_level 27: also list hidden places (each row says `hidden`); default false.
    include_hidden: Option<bool>,
}

#[derive(Serialize, FromRow)]
pub struct PlaceRow {
    /// The address of the latest arrival (or session); with `address_ids` for every address of the place
    address_id: i64,
    /// api_level 25: every TeslaMate address merged into this place (same alias or geofence), ascending
    address_ids: Vec<i64>,
    /// Display name: alias → geofence of the latest visit → address name / road + number, city (null when unknown)
    name: Option<String>,
    /// The user's alias (raw), null when none
    alias: Option<String>,
    geofence: Option<String>,
    city: Option<String>,
    /// Position of the latest arrival (or session when there was none)
    lat: Option<f64>,
    lng: Option<f64>,
    /// Drives that ended at this address
    arrivals: i64,
    /// Minutes from each arrival to the car's next drive; arrivals with no later drive are not counted
    stay_min: i64,
    /// stay_min / arrivals that have a next drive; null when none
    avg_stay_min: Option<i64>,
    /// Charging sessions at this address and the energy they added
    charges: i64,
    energy_kwh: f64,
    first_visit: Option<String>,
    last_visit: Option<String>,
    /// api_level 27: the user hid this place from the list
    hidden: bool,
    /// api_level 27: this place is home (see the module header)
    home: bool,
    #[serde(skip)]
    total: i64,
    #[serde(skip)]
    hidden_total: i64,
}

/// Sort keys: (name, ORDER BY). Each ends with the latest visit and the id, so the order is stable.
const SORTS: [(&str, &str); 3] = [
    ("visits", "arrivals DESC, stay_min DESC"),
    ("stay", "stay_min DESC, arrivals DESC"),
    ("charges", "charges DESC, energy_kwh DESC"),
];

fn order_by(sort: Option<&str>) -> Option<&'static str> {
    let s = sort.unwrap_or("visits");
    SORTS.iter().find(|(k, _)| *k == s).map(|(_, o)| *o)
}

pub async fn places(State(s): State<AppState>, Path(id): Path<i64>, Query(p): Query<PlacesParams>) -> Result<Response, ApiError> {
    let Some(order) = order_by(p.sort.as_deref()) else { return Ok(bad(StatusCode::BAD_REQUEST, "sort must be visits, stay or charges")) };
    if p.days.is_some_and(|d| !(1..=36500).contains(&d)) { return Ok(bad(StatusCode::BAD_REQUEST, "days must be 1-36500")); }
    let Ok(car) = i16::try_from(id) else { return Ok(bad(StatusCode::NOT_FOUND, "car not found")) };
    let exists: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM cars WHERE id = $1)").bind(car).fetch_one(&s.db).await?;
    if !exists { return Ok(bad(StatusCode::NOT_FOUND, "car not found")); }
    // an address id outside int4 matches nothing (as delete_alias)
    let addr = match p.address_id.map(i32::try_from) {
        Some(Err(_)) => return Ok(Json(serde_json::json!({"days": p.days, "sort": p.sort.as_deref().unwrap_or("visits"), "total": 0, "hidden": 0, "places": []})).into_response()),
        Some(Ok(a)) => Some(a),
        None => None,
    };
    let limit = p.limit.unwrap_or(50).clamp(1, 200);
    let al = alias_table(&s).await?;
    let cat = category_table(&s).await?;
    let rp = crate::repos::rp(&s, al).await?;
    let hidden = hidden_ids(&s).await?;
    let with_hidden = addr.is_some() || p.include_hidden.unwrap_or(false);
    let (dkey, ckey) = (crate::repos::place_key("dal", "d.end_geofence_id", "d.end_address_id"),
                        crate::repos::place_key("cal", "cp.geofence_id", "cp.address_id"));
    // `dr` runs over every drive of the car (also an open one) except repositionings, so LEAD finds the next real
    // departure after each arrival even when that drive is outside the `days` window or still running. Stays are
    // counted only when the next drive started later. Rows are grouped by place key (`pk`); the `address_id` filter
    // picks the place(s) that contain that address, after grouping.
    let sql = format!(
        r#"WITH dr AS (
             SELECT d.end_address_id AS aid, d.end_date, d.end_geofence_id AS gid, d.end_position_id AS pid, {dkey} AS pk,
                    COALESCE(rp.repos, false) AS repos,
                    LEAD(d.start_date) OVER (PARTITION BY COALESCE(rp.repos, false) ORDER BY d.start_date, d.id) AS next_start
             FROM drives d LEFT JOIN {rp} rp ON rp.id = d.id LEFT JOIN {al} dal ON dal.address_id = d.end_address_id
             WHERE d.car_id = $1),
           since AS (SELECT CASE WHEN $2::int4 IS NULL THEN NULL ELSE (now() AT TIME ZONE 'UTC') - make_interval(days => $2::int4) END AS t),
           v AS (
             SELECT pk, (array_agg(aid ORDER BY end_date DESC) FILTER (WHERE NOT repos))[1] AS aid, array_agg(DISTINCT aid::int8) AS aids,
                    count(*) FILTER (WHERE NOT repos)::int8 AS arrivals,
                    (COALESCE(sum(extract(epoch FROM next_start - end_date)) FILTER (WHERE NOT repos AND next_start > end_date), 0) / 60)::int8 AS stay_min,
                    count(*) FILTER (WHERE NOT repos AND next_start > end_date)::int8 AS stays,
                    min(end_date) FILTER (WHERE NOT repos) AS first_t, max(end_date) FILTER (WHERE NOT repos) AS last_t,
                    (array_agg(gid ORDER BY end_date DESC) FILTER (WHERE NOT repos))[1] AS gid,
                    (array_agg(pid ORDER BY end_date DESC) FILTER (WHERE NOT repos))[1] AS pid
             FROM dr, since
             WHERE aid IS NOT NULL AND end_date IS NOT NULL AND (since.t IS NULL OR end_date >= since.t)
             GROUP BY pk HAVING count(*) FILTER (WHERE NOT repos) > 0),
           c AS (
             SELECT {ckey} AS pk, (array_agg(cp.address_id ORDER BY cp.start_date DESC))[1] AS aid,
                    array_agg(DISTINCT cp.address_id::int8) AS aids, count(*)::int8 AS charges, COALESCE(sum(cp.charge_energy_added), 0)::float8 AS energy_kwh,
                    min(cp.start_date) AS first_t, max(cp.start_date) AS last_t,
                    (array_agg(cp.geofence_id ORDER BY cp.start_date DESC))[1] AS gid, (array_agg(cp.position_id ORDER BY cp.start_date DESC))[1] AS pid
             FROM charging_processes cp CROSS JOIN since LEFT JOIN {al} cal ON cal.address_id = cp.address_id
             WHERE cp.car_id = $1 AND cp.end_date IS NOT NULL AND cp.address_id IS NOT NULL AND (since.t IS NULL OR cp.start_date >= since.t)
             GROUP BY 1),
           p AS (
             SELECT COALESCE(v.aid, c.aid) AS aid,
                    ARRAY(SELECT DISTINCT x FROM unnest(COALESCE(v.aids, '{{}}') || COALESCE(c.aids, '{{}}')) x ORDER BY x) AS aids,
                    COALESCE(v.arrivals, 0) AS arrivals, COALESCE(v.stay_min, 0) AS stay_min,
                    CASE WHEN v.stays > 0 THEN (v.stay_min / v.stays)::int8 END AS avg_stay_min,
                    COALESCE(c.charges, 0) AS charges, round(COALESCE(c.energy_kwh, 0)::numeric, 1)::float8 AS energy_kwh,
                    LEAST(v.first_t, c.first_t) AS first_t, GREATEST(v.last_t, c.last_t) AS last_t,
                    COALESCE(v.gid, c.gid) AS gid, COALESCE(v.pid, c.pid) AS pid
             FROM v FULL JOIN c ON c.pk = v.pk
             WHERE $3::int4 IS NULL OR $3::int8 = ANY(COALESCE(v.aids, '{{}}') || COALESCE(c.aids, '{{}}'))),
           home_addr AS (
             SELECT address_id::int8 AS aid FROM charging_processes
             WHERE car_id = $1 AND address_id IS NOT NULL AND start_date >= (now() AT TIME ZONE 'UTC') - interval '12 months'
               AND duration_min > 0 AND charge_energy_added * 60 / duration_min < 22
             GROUP BY address_id ORDER BY count(*) DESC, address_id LIMIT 1),
           ph AS (
             SELECT p.*, p.aids && $5::int8[] AS hid,
                    CASE WHEN EXISTS (SELECT 1 FROM {cat} WHERE category = 'home')
                         THEN EXISTS (SELECT 1 FROM {cat} pc WHERE pc.category = 'home' AND pc.address_id::int8 = ANY(p.aids))
                         ELSE (SELECT aid FROM home_addr) = ANY(p.aids)
                              AND NOT EXISTS (SELECT 1 FROM {cat} pc WHERE pc.address_id::int8 = ANY(p.aids)) END AS home
             FROM p),
           pv AS (
             SELECT ph.*, count(*) FILTER (WHERE $6 OR NOT hid) OVER ()::int8 AS total, count(*) FILTER (WHERE hid) OVER ()::int8 AS hidden_total
             FROM ph)
         SELECT p.aid::int8 AS address_id, p.aids AS address_ids,
                COALESCE(al.name, g.name, NULLIF(CONCAT_WS(', ', COALESCE(a.name, NULLIF(CONCAT_WS(' ', a.road, a.house_number), '')), a.city), '')) AS name,
                al.name AS alias, g.name AS geofence, a.city,
                pos.latitude::float8 AS lat, pos.longitude::float8 AS lng,
                p.arrivals, p.stay_min, p.avg_stay_min, p.charges, p.energy_kwh,
                to_char(p.first_t, '{TS}') AS first_visit, to_char(p.last_t, '{TS}') AS last_visit,
                p.hid AS hidden, COALESCE(p.home, false) AS home, p.total, p.hidden_total
         FROM pv p
         LEFT JOIN addresses a ON a.id = p.aid
         LEFT JOIN {al} al ON al.address_id = p.aid
         LEFT JOIN geofences g ON g.id = p.gid
         LEFT JOIN positions pos ON pos.id = p.pid
         WHERE $6 OR NOT p.hid
         ORDER BY {order}, p.last_t DESC NULLS LAST, p.aid
         LIMIT $4"#
    );
    let rows = sqlx::query_as::<_, PlaceRow>(&sql).bind(car).bind(p.days).bind(addr).bind(limit).bind(&hidden).bind(with_hidden)
        .fetch_all(&s.db).await?;
    // an empty page has no window counts: when every place is hidden, ask once more for one row including them
    let (total, hidden_n) = match rows.first() {
        Some(r) => (r.total, r.hidden_total),
        None if with_hidden || hidden.is_empty() => (0, 0),
        None => {
            let r = sqlx::query_as::<_, PlaceRow>(&sql).bind(car).bind(p.days).bind(addr).bind(1i64).bind(&hidden).bind(true)
                .fetch_optional(&s.db).await?;
            (0, r.map_or(0, |r| r.hidden_total))
        }
    };
    Ok(Json(serde_json::json!({"days": p.days, "sort": p.sort.as_deref().unwrap_or("visits"), "total": total, "hidden": hidden_n, "places": rows}))
        .into_response())
}

/// The hidden address ids (`drivelens.settings` key `places`, `{"hidden": [ids]}`); none when the table is missing.
pub(crate) async fn hidden_ids(s: &AppState) -> Result<Vec<i64>, ApiError> {
    if !crate::repos::settings_ok(s, "SELECT").await? { return Ok(vec![]); }
    let v: Option<serde_json::Value> = sqlx::query_scalar("SELECT value FROM drivelens.settings WHERE key = 'places'").fetch_optional(&s.db).await?;
    Ok(parse_hidden(v.as_ref()))
}

fn parse_hidden(v: Option<&serde_json::Value>) -> Vec<i64> {
    let mut ids: Vec<i64> = v.and_then(|v| v.get("hidden")).and_then(|h| h.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_i64()).filter(|x| (1..=i32::MAX as i64).contains(x)).collect()).unwrap_or_default();
    ids.sort_unstable(); ids.dedup();
    ids
}

#[derive(Deserialize)]
pub struct HiddenBody { address_ids: Vec<i64>, hidden: bool }

/// PUT /api/places/hidden `{address_ids: [..], hidden: bool}` (api_level 27): hide a place (all its addresses) from
/// frequent places, or show it again. Answers `{hidden: [ids]}`. Full-access devices only (the middleware answers
/// 403 to read-only ones); 503 with a setup hint without a writable settings table.
pub async fn put_hidden(State(s): State<AppState>, Json(b): Json<HiddenBody>) -> Result<Response, ApiError> {
    if b.address_ids.is_empty() || b.address_ids.len() > 200 { return Ok(bad(StatusCode::BAD_REQUEST, "address_ids must list 1-200 ids")); }
    if b.address_ids.iter().any(|x| !(1..=i32::MAX as i64).contains(x)) { return Ok(bad(StatusCode::BAD_REQUEST, "address_ids must be address ids")); }
    if !crate::repos::settings_ok(&s, "SELECT,INSERT,UPDATE").await? { return Ok(bad(StatusCode::SERVICE_UNAVAILABLE, crate::repos::SETTINGS_MISSING)); }
    let mut tx = s.db.begin().await?;
    // lock the row (or the key, when it does not exist yet) so two devices do not lose each other's change
    sqlx::query("INSERT INTO drivelens.settings (key, value) VALUES ('places', '{}'::jsonb) ON CONFLICT (key) DO NOTHING").execute(&mut *tx).await?;
    let v: Option<serde_json::Value> = sqlx::query_scalar("SELECT value FROM drivelens.settings WHERE key = 'places' FOR UPDATE")
        .fetch_optional(&mut *tx).await?;
    let ids = apply_hidden(parse_hidden(v.as_ref()), &b.address_ids, b.hidden);
    let mut value = v.filter(|v| v.is_object()).unwrap_or_else(|| serde_json::json!({}));
    value["hidden"] = serde_json::json!(ids);
    sqlx::query("UPDATE drivelens.settings SET value = $1, updated_at = now() WHERE key = 'places'").bind(&value).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(Json(serde_json::json!({"hidden": ids})).into_response())
}

fn apply_hidden(mut ids: Vec<i64>, change: &[i64], hide: bool) -> Vec<i64> {
    if hide { ids.extend_from_slice(change); } else { ids.retain(|x| !change.contains(x)); }
    ids.sort_unstable(); ids.dedup();
    ids
}

#[cfg(test)]
mod places_tests {
    use super::{apply_hidden, order_by, parse_hidden};

    #[test]
    fn sort_keys() {
        assert_eq!(order_by(None), Some("arrivals DESC, stay_min DESC"));
        assert_eq!(order_by(Some("stay")), Some("stay_min DESC, arrivals DESC"));
        assert_eq!(order_by(Some("charges")), Some("charges DESC, energy_kwh DESC"));
        assert_eq!(order_by(Some("name; DROP TABLE x")), None);
    }

    #[test]
    fn hidden_ids() {
        assert_eq!(parse_hidden(None), Vec::<i64>::new());
        assert_eq!(parse_hidden(Some(&serde_json::json!({"hidden": [3, 1, 3, "x", -1, 0, 4294967296i64]}))), vec![1, 3]);
        assert_eq!(parse_hidden(Some(&serde_json::json!("junk"))), Vec::<i64>::new());
        assert_eq!(apply_hidden(vec![1, 3], &[2, 3], true), vec![1, 2, 3]);
        assert_eq!(apply_hidden(vec![1, 2, 3], &[2, 3, 9], false), vec![1]);
    }
}
