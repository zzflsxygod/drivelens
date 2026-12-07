// SPDX-License-Identifier: AGPL-3.0-or-later
//! api_level 24: frequent places. The TeslaMate addresses a car arrives at most often (drive ends), with the time
//! it stayed there (until its next drive started) and the charging sessions at each place, like the Locations
//! panels of TeslaMate's Grafana. Read-only; names follow the alias → geofence → address rule (REC-003).
use super::*;

#[derive(Deserialize)]
pub struct PlacesParams {
    /// Only arrivals / sessions in the last `days` days (1..=36500); omitted = all history.
    days: Option<i32>,
    /// `visits` (default) | `stay` | `charges`
    sort: Option<String>,
    /// Default 50, clamped to 1..=200.
    limit: Option<i64>,
    /// One address only (the place page).
    address_id: Option<i64>,
}

#[derive(Serialize, FromRow)]
pub struct PlaceRow {
    address_id: i64,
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
    #[serde(skip)]
    total: i64,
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
        Some(Err(_)) => return Ok(Json(serde_json::json!({"days": p.days, "sort": p.sort.as_deref().unwrap_or("visits"), "total": 0, "places": []})).into_response()),
        Some(Ok(a)) => Some(a),
        None => None,
    };
    let limit = p.limit.unwrap_or(50).clamp(1, 200);
    let al = alias_table(&s).await?;
    // `dr` runs over every drive of the car (also an open one), so LEAD finds the drive after each arrival even when
    // that drive is outside the `days` window or still running. Stays are counted only when the next drive started later.
    let sql = format!(
        r#"WITH dr AS (
             SELECT d.end_address_id AS aid, d.end_date, d.end_geofence_id AS gid, d.end_position_id AS pid,
                    LEAD(d.start_date) OVER (ORDER BY d.start_date, d.id) AS next_start
             FROM drives d WHERE d.car_id = $1),
           since AS (SELECT CASE WHEN $2::int4 IS NULL THEN NULL ELSE (now() AT TIME ZONE 'UTC') - make_interval(days => $2::int4) END AS t),
           v AS (
             SELECT aid, count(*)::int8 AS arrivals,
                    (COALESCE(sum(extract(epoch FROM next_start - end_date)) FILTER (WHERE next_start > end_date), 0) / 60)::int8 AS stay_min,
                    count(*) FILTER (WHERE next_start > end_date)::int8 AS stays,
                    min(end_date) AS first_t, max(end_date) AS last_t,
                    (array_agg(gid ORDER BY end_date DESC))[1] AS gid, (array_agg(pid ORDER BY end_date DESC))[1] AS pid
             FROM dr, since
             WHERE aid IS NOT NULL AND end_date IS NOT NULL AND (since.t IS NULL OR end_date >= since.t)
               AND ($3::int4 IS NULL OR aid = $3)
             GROUP BY aid),
           c AS (
             SELECT cp.address_id AS aid, count(*)::int8 AS charges, COALESCE(sum(cp.charge_energy_added), 0)::float8 AS energy_kwh,
                    min(cp.start_date) AS first_t, max(cp.start_date) AS last_t,
                    (array_agg(cp.geofence_id ORDER BY cp.start_date DESC))[1] AS gid, (array_agg(cp.position_id ORDER BY cp.start_date DESC))[1] AS pid
             FROM charging_processes cp, since
             WHERE cp.car_id = $1 AND cp.end_date IS NOT NULL AND cp.address_id IS NOT NULL AND (since.t IS NULL OR cp.start_date >= since.t)
               AND ($3::int4 IS NULL OR cp.address_id = $3)
             GROUP BY cp.address_id),
           p AS (
             SELECT COALESCE(v.aid, c.aid) AS aid, COALESCE(v.arrivals, 0) AS arrivals, COALESCE(v.stay_min, 0) AS stay_min,
                    CASE WHEN v.stays > 0 THEN (v.stay_min / v.stays)::int8 END AS avg_stay_min,
                    COALESCE(c.charges, 0) AS charges, round(COALESCE(c.energy_kwh, 0)::numeric, 1)::float8 AS energy_kwh,
                    LEAST(v.first_t, c.first_t) AS first_t, GREATEST(v.last_t, c.last_t) AS last_t,
                    COALESCE(v.gid, c.gid) AS gid, COALESCE(v.pid, c.pid) AS pid
             FROM v FULL JOIN c ON c.aid = v.aid)
         SELECT p.aid::int8 AS address_id,
                COALESCE(al.name, g.name, NULLIF(CONCAT_WS(', ', COALESCE(a.name, NULLIF(CONCAT_WS(' ', a.road, a.house_number), '')), a.city), '')) AS name,
                al.name AS alias, g.name AS geofence, a.city,
                pos.latitude::float8 AS lat, pos.longitude::float8 AS lng,
                p.arrivals, p.stay_min, p.avg_stay_min, p.charges, p.energy_kwh,
                to_char(p.first_t, '{TS}') AS first_visit, to_char(p.last_t, '{TS}') AS last_visit,
                count(*) OVER ()::int8 AS total
         FROM p
         LEFT JOIN addresses a ON a.id = p.aid
         LEFT JOIN {al} al ON al.address_id = p.aid
         LEFT JOIN geofences g ON g.id = p.gid
         LEFT JOIN positions pos ON pos.id = p.pid
         ORDER BY {order}, p.last_t DESC NULLS LAST, p.aid
         LIMIT $4"#
    );
    let rows = sqlx::query_as::<_, PlaceRow>(&sql).bind(car).bind(p.days).bind(addr).bind(limit).fetch_all(&s.db).await?;
    let total = rows.first().map_or(0, |r| r.total);
    Ok(Json(serde_json::json!({"days": p.days, "sort": p.sort.as_deref().unwrap_or("visits"), "total": total, "places": rows})).into_response())
}

#[cfg(test)]
mod places_tests {
    use super::order_by;

    #[test]
    fn sort_keys() {
        assert_eq!(order_by(None), Some("arrivals DESC, stay_min DESC"));
        assert_eq!(order_by(Some("stay")), Some("stay_min DESC, arrivals DESC"));
        assert_eq!(order_by(Some("charges")), Some("charges DESC, energy_kwh DESC"));
        assert_eq!(order_by(Some("name; DROP TABLE x")), None);
    }
}
