// SPDX-License-Identifier: AGPL-3.0-or-later
//! api_level 23: day timeline. One local calendar day of a car as consecutive segments: driving, charging,
//! awake (online, not driving or charging), asleep, offline and unknown (no TeslaMate state). Read-only.
use super::*;
use crate::insights::{fmt_ts, parse_ts, VAMPIRE_ACTIVE_CHARGE_HOURS};

#[derive(Deserialize)]
pub struct TimelineParams {
    /// Local calendar day `YYYY-MM-DD` (default: today in `tz`).
    date: Option<String>,
    tz: Option<String>,
}

#[derive(FromRow)]
struct StateRow { state: String, start_date: String, end_date: Option<String> }

#[derive(FromRow)]
struct DriveRow {
    id: i64, start_date: String, end_date: String, ongoing: bool,
    distance_km: Option<f64>, start_address: Option<String>, end_address: Option<String>,
    start_soc: Option<i32>, end_soc: Option<i32>,
}

#[derive(FromRow)]
struct ChargeRow {
    id: i64, start_date: String, end_date: String, ongoing: bool,
    energy_kwh: Option<f64>, address: Option<String>, start_soc: Option<i32>, end_soc: Option<i32>,
}

/// One segment of the timeline (Unix seconds, half-open `[start, end)`).
#[derive(Clone, Debug, PartialEq)]
pub struct Seg {
    pub start: i64,
    pub end: i64,
    /// `drive` | `charge` | `online` | `asleep` | `offline` | `unknown`
    pub kind: &'static str,
    /// Drive / charge details (id, place, distance, SoC …); `Null` for states.
    pub detail: serde_json::Value,
}

/// TeslaMate state → segment kind. Unknown enum values (future TeslaMate versions) count as `unknown`.
fn state_kind(s: &str) -> &'static str {
    match s { "online" => "online", "asleep" => "asleep", "offline" => "offline", _ => "unknown" }
}

/// Cut `[a.start, a.end)` out of every segment of `base` and insert `a` (activities win over states).
fn overlay(base: Vec<Seg>, a: Seg) -> Vec<Seg> {
    let mut out = Vec::with_capacity(base.len() + 2);
    for s in base {
        if s.end <= a.start || s.start >= a.end { out.push(s); continue; }
        if s.start < a.start { out.push(Seg { end: a.start, ..s.clone() }); }
        if s.end > a.end { out.push(Seg { start: a.end, ..s }); }
    }
    out.push(a);
    out.sort_by_key(|s| (s.start, s.end));
    out
}

/// Build the day's segments from TeslaMate states and drive / charge intervals, all clipped to `[w0, w1)`.
/// - A state ends where the next state starts (TeslaMate leaves at most the latest row open; the caller
///   passes "now" as its end).
/// - Time with no state is `unknown` (TeslaMate not running, or before the first state).
/// - Charges are laid over states, and drives over charges, so no two segments overlap.
/// - Neighbouring state segments of the same kind are merged.
pub fn build_timeline(w0: i64, w1: i64, states: &[(String, i64, i64)], activities: &[Seg]) -> Vec<Seg> {
    if w1 <= w0 { return Vec::new(); }
    let mut sts: Vec<(&str, i64, i64)> = states.iter().map(|(k, s, e)| (state_kind(k), *s, *e)).collect();
    sts.sort_by_key(|s| s.1);
    let mut base: Vec<Seg> = Vec::new();
    let mut cursor = w0;
    for (i, (kind, s, e)) in sts.iter().enumerate() {
        let end = match sts.get(i + 1) { Some(n) => (*e).min(n.1), None => *e };
        let (s, end) = ((*s).max(w0), end.min(w1));
        if end <= s { continue; }
        if s > cursor { base.push(Seg { start: cursor, end: s, kind: "unknown", detail: serde_json::Value::Null }); }
        let s = s.max(cursor);
        if end <= s { continue; }
        base.push(Seg { start: s, end, kind, detail: serde_json::Value::Null });
        cursor = end;
    }
    if cursor < w1 { base.push(Seg { start: cursor, end: w1, kind: "unknown", detail: serde_json::Value::Null }); }
    let mut acts: Vec<&Seg> = activities.iter().filter(|a| a.end > w0 && a.start < w1 && a.end > a.start).collect();
    // charges first, then drives, so a drive wins where the two overlap
    acts.sort_by_key(|a| (a.kind == "drive", a.start));
    for a in acts {
        base = overlay(base, Seg { start: a.start.max(w0), end: a.end.min(w1), ..a.clone() });
    }
    let mut out: Vec<Seg> = Vec::with_capacity(base.len());
    for s in base {
        if let Some(last) = out.last_mut() {
            if last.kind == s.kind && last.end == s.start && last.detail.is_null() && s.detail.is_null() {
                last.end = s.end;
                continue;
            }
        }
        out.push(s);
    }
    out
}

/// Number of times the car woke up: an `asleep` segment followed by `online`, `drive` or `charge`
/// (`offline` means the car could not be reached, which is not counted as waking up).
pub fn wakeups(segs: &[Seg]) -> usize {
    segs.windows(2).filter(|w| w[0].kind == "asleep" && matches!(w[1].kind, "online" | "drive" | "charge")).count()
}

const KINDS: [&str; 6] = ["drive", "charge", "online", "asleep", "offline", "unknown"];

fn valid_date(d: &str) -> bool {
    let b = d.as_bytes();
    b.len() == 10 && b[4] == b'-' && b[7] == b'-'
        && d.chars().enumerate().all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit())
        && matches!(d[5..7].parse::<u8>(), Ok(1..=12)) && matches!(d[8..10].parse::<u8>(), Ok(1..=31))
}

/// GET /api/cars/:id/timeline?date=YYYY-MM-DD&tz=
/// The local day `date` in `tz`, from local midnight to the next one (or "now" for today).
pub async fn timeline(State(s): State<AppState>, Path(id): Path<i64>, Query(p): Query<TimelineParams>) -> Result<Response, ApiError> {
    let bad = |m: &str| (StatusCode::BAD_REQUEST, Json(serde_json::json!({"error": m}))).into_response();
    let tz = p.tz.unwrap_or_else(|| "UTC".into());
    if let Some(d) = &p.date { if !valid_date(d) { return Ok(bad("date must be YYYY-MM-DD")); } }
    let tz_ok: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_timezone_names WHERE name = $1)").bind(&tz).fetch_one(&s.db).await?;
    if !tz_ok { return Ok(bad("unknown tz")); }
    let exists: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM cars WHERE id = $1)").bind(id as i16).fetch_one(&s.db).await?;
    if !exists { return Ok((StatusCode::NOT_FOUND, Json(serde_json::json!({"error": "car not found"}))).into_response()); }
    // Local midnights of `date` and the next day, as TeslaMate naive UTC; today in `tz` when no date.
    // `to_date` rejects impossible dates such as 2026-02-30 (22008), answered as 400.
    let win: Result<(String, String, String, String), sqlx::Error> = sqlx::query_as(
        "WITH d AS (SELECT COALESCE(to_date($1, 'YYYY-MM-DD'), (now() AT TIME ZONE $2)::date) AS day)
         SELECT to_char(day, 'YYYY-MM-DD'),
                to_char((day::timestamp AT TIME ZONE $2) AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS'),
                to_char(((day + 1)::timestamp AT TIME ZONE $2) AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS'),
                to_char(now() AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS')
         FROM d")
        .bind(&p.date).bind(&tz).fetch_one(&s.db).await;
    let (day, from, to, now) = match win {
        Ok(v) => v,
        Err(sqlx::Error::Database(e)) if e.code().as_deref().is_some_and(|c| c.starts_with("22")) => return Ok(bad("date must be YYYY-MM-DD")),
        Err(e) => return Err(e.into()),
    };
    if p.date.as_deref().is_some_and(|d| d != day) { return Ok(bad("date must be YYYY-MM-DD")); }
    let (Some(w0), Some(day_end), Some(now_s)) = (parse_ts(&from), parse_ts(&to), parse_ts(&now)) else {
        return Err(anyhow::anyhow!("timeline window").into());
    };
    let w1 = day_end.min(now_s);
    let (mut segs, mut drives, mut charges) = (Vec::new(), 0usize, 0usize);
    if w1 > w0 {
        // Only the car's latest state may be open (TeslaMate keeps one open row); an open row that is not
        // the latest would otherwise cover everything up to now.
        let states = sqlx::query_as::<_, StateRow>(&format!(
            "SELECT state::text AS state, to_char(start_date, '{TS}') AS start_date, to_char(end_date, '{TS}') AS end_date
             FROM states
             WHERE car_id = $1 AND start_date < $3::timestamp
               AND (end_date > $2::timestamp
                    OR (end_date IS NULL AND id = (SELECT id FROM states WHERE car_id = $1 ORDER BY start_date DESC, id DESC LIMIT 1)))
             ORDER BY start_date, id"))
            .bind(id as i16).bind(&from).bind(&to).fetch_all(&s.db).await?;
        let al = alias_table(&s).await?;
        // Open drives / charges only count while recent (same rule as vampire drain): a stale open row
        // would otherwise run up to "now".
        let place = |p: &str| format!("COALESCE({p}al.name, {p}g.name, NULLIF(CONCAT_WS(', ', COALESCE({p}a.name, NULLIF(CONCAT_WS(' ', {p}a.road, {p}a.house_number), '')), {p}a.city), ''))");
        let dsql = format!(
            "SELECT d.id::int8 AS id, to_char(d.start_date, '{TS}') AS start_date,
                    to_char(COALESCE(d.end_date, now() AT TIME ZONE 'UTC'), '{TS}') AS end_date, d.end_date IS NULL AS ongoing,
                    d.distance::float8 AS distance_km, {sp} AS start_address, {ep} AS end_address,
                    sp.battery_level::int4 AS start_soc, ep.battery_level::int4 AS end_soc
             FROM drives d
             LEFT JOIN addresses sa ON sa.id = d.start_address_id
             LEFT JOIN addresses ea ON ea.id = d.end_address_id
             LEFT JOIN {al} sal ON sal.address_id = d.start_address_id
             LEFT JOIN {al} eal ON eal.address_id = d.end_address_id
             LEFT JOIN geofences sg ON sg.id = d.start_geofence_id
             LEFT JOIN geofences eg ON eg.id = d.end_geofence_id
             LEFT JOIN positions sp ON sp.id = d.start_position_id
             LEFT JOIN positions ep ON ep.id = d.end_position_id
             WHERE d.car_id = $1 AND d.start_date < $3::timestamp
               AND COALESCE(d.end_date, now() AT TIME ZONE 'UTC') > $2::timestamp
               AND (d.end_date IS NOT NULL OR d.start_date >= (now() AT TIME ZONE 'UTC') - make_interval(hours => $4))
             ORDER BY d.start_date, d.id",
            sp = place("s"), ep = place("e"));
        let drive_rows = sqlx::query_as::<_, DriveRow>(&dsql)
            .bind(id as i16).bind(&from).bind(&to).bind(VAMPIRE_ACTIVE_CHARGE_HOURS).fetch_all(&s.db).await?;
        let csql = format!(
            "SELECT cp.id::int8 AS id, to_char(cp.start_date, '{TS}') AS start_date,
                    to_char(COALESCE(cp.end_date, now() AT TIME ZONE 'UTC'), '{TS}') AS end_date, cp.end_date IS NULL AS ongoing,
                    cp.charge_energy_added::float8 AS energy_kwh, {cpl} AS address,
                    cp.start_battery_level::int4 AS start_soc, cp.end_battery_level::int4 AS end_soc
             FROM charging_processes cp
             LEFT JOIN addresses a ON a.id = cp.address_id
             LEFT JOIN {al} al ON al.address_id = cp.address_id
             LEFT JOIN geofences g ON g.id = cp.geofence_id
             WHERE cp.car_id = $1 AND cp.start_date < $3::timestamp
               AND COALESCE(cp.end_date, now() AT TIME ZONE 'UTC') > $2::timestamp
               AND (cp.end_date IS NOT NULL OR cp.start_date >= (now() AT TIME ZONE 'UTC') - make_interval(hours => $4))
             ORDER BY cp.start_date, cp.id",
            cpl = place(""));
        let charge_rows = sqlx::query_as::<_, ChargeRow>(&csql)
            .bind(id as i16).bind(&from).bind(&to).bind(VAMPIRE_ACTIVE_CHARGE_HOURS).fetch_all(&s.db).await?;
        let state_tuples: Vec<(String, i64, i64)> = states.iter().filter_map(|r| {
            let st = parse_ts(&r.start_date)?;
            let en = match &r.end_date { Some(e) => parse_ts(e)?, None => now_s };
            Some((r.state.clone(), st, en))
        }).collect();
        let mut acts: Vec<Seg> = Vec::new();
        for d in &drive_rows {
            let (Some(st), Some(en)) = (parse_ts(&d.start_date), parse_ts(&d.end_date)) else { continue };
            acts.push(Seg { start: st, end: en, kind: "drive", detail: serde_json::json!({
                "drive_id": d.id, "start_date": d.start_date, "end_date": if d.ongoing { None } else { Some(&d.end_date) },
                "distance_km": d.distance_km.map(|v| (v * 10.0).round() / 10.0),
                "start_address": d.start_address, "end_address": d.end_address,
                "start_soc": d.start_soc, "end_soc": d.end_soc, "ongoing": d.ongoing,
            }) });
        }
        for c in &charge_rows {
            let (Some(st), Some(en)) = (parse_ts(&c.start_date), parse_ts(&c.end_date)) else { continue };
            acts.push(Seg { start: st, end: en, kind: "charge", detail: serde_json::json!({
                "charge_id": c.id, "start_date": c.start_date, "end_date": if c.ongoing { None } else { Some(&c.end_date) },
                "energy_kwh": c.energy_kwh.map(|v| (v * 100.0).round() / 100.0), "address": c.address,
                "start_soc": c.start_soc, "end_soc": c.end_soc, "ongoing": c.ongoing,
            }) });
        }
        segs = build_timeline(w0, w1, &state_tuples, &acts);
        drives = drive_rows.len();
        charges = charge_rows.len();
    }
    let mut minutes = serde_json::Map::new();
    for k in KINDS {
        let secs: i64 = segs.iter().filter(|s| s.kind == k).map(|s| s.end - s.start).sum();
        minutes.insert(k.into(), serde_json::json!(((secs as f64) / 60.0).round() as i64));
    }
    let seg_json: Vec<_> = segs.iter().map(|s| {
        let mut o = serde_json::json!({
            "kind": s.kind, "start": fmt_ts(s.start), "end": fmt_ts(s.end),
            "minutes": ((s.end - s.start) as f64 / 60.0).round() as i64,
        });
        if let (Some(m), Some(d)) = (o.as_object_mut(), s.detail.as_object()) { for (k, v) in d { m.insert(k.clone(), v.clone()); } }
        o
    }).collect();
    Ok(Json(serde_json::json!({
        "date": day, "timezone": tz,
        "from": fmt_ts(w0), "to": fmt_ts(day_end), "until": fmt_ts(w1.max(w0)),
        "summary": { "minutes": minutes, "wakeups": wakeups(&segs), "drives": drives, "charges": charges },
        "segments": seg_json,
    })).into_response())
}

#[cfg(test)]
mod timeline_tests {
    use super::*;

    const H: i64 = 3600;
    fn st(k: &str, s: i64, e: i64) -> (String, i64, i64) { (k.to_string(), s * H, e * H) }
    fn act(kind: &'static str, s: i64, e: i64) -> Seg { Seg { start: s * H, end: e * H, kind, detail: serde_json::json!({"id": s}) } }
    fn kinds(v: &[Seg]) -> Vec<(&'static str, i64, i64)> { v.iter().map(|s| (s.kind, s.start / H, s.end / H)).collect() }

    #[test]
    fn states_clip_and_fill_unknown() {
        // asleep from the day before, a gap, online, then the open row clipped by the next state
        let v = build_timeline(0, 24 * H, &[st("asleep", -5, 6), st("online", 8, 30), st("asleep", 10, 24)], &[]);
        assert_eq!(kinds(&v), vec![("asleep", 0, 6), ("unknown", 6, 8), ("online", 8, 10), ("asleep", 10, 24)]);
        // no states at all → one unknown segment; empty or reversed window → nothing
        assert_eq!(kinds(&build_timeline(0, 24 * H, &[], &[])), vec![("unknown", 0, 24)]);
        assert!(build_timeline(5 * H, 5 * H, &[], &[]).is_empty());
        // an unknown TeslaMate state value counts as unknown and merges with the gap before it
        assert_eq!(kinds(&build_timeline(0, 4 * H, &[st("updating", 1, 4)], &[])), vec![("unknown", 0, 4)]);
    }

    #[test]
    fn activities_cut_states() {
        let states = [st("online", 0, 24)];
        let v = build_timeline(0, 24 * H, &states, &[act("drive", 8, 9), act("charge", 9, 12), act("drive", 17, 18)]);
        assert_eq!(kinds(&v), vec![("online", 0, 8), ("drive", 8, 9), ("charge", 9, 12), ("online", 12, 17), ("drive", 17, 18), ("online", 18, 24)]);
        // a drive that overlaps a charge wins; activities are clipped to the window
        let v = build_timeline(0, 24 * H, &states, &[act("charge", 20, 30), act("drive", 22, 23), act("drive", -2, 1)]);
        assert_eq!(kinds(&v), vec![("drive", 0, 1), ("online", 1, 20), ("charge", 20, 22), ("drive", 22, 23), ("charge", 23, 24)]);
        // two activities with details never merge, even when adjacent
        let v = build_timeline(0, 4 * H, &[], &[act("drive", 1, 2), act("drive", 2, 3)]);
        assert_eq!(kinds(&v), vec![("unknown", 0, 1), ("drive", 1, 2), ("drive", 2, 3), ("unknown", 3, 4)]);
    }

    #[test]
    fn wakeups_count_asleep_to_awake() {
        let v = build_timeline(0, 24 * H, &[st("asleep", 0, 3), st("online", 3, 4), st("asleep", 4, 10), st("offline", 10, 11), st("asleep", 11, 24)], &[act("drive", 3, 4)]);
        assert_eq!(wakeups(&v), 1, "asleep → drive counts, asleep → offline does not");
        assert_eq!(wakeups(&build_timeline(0, 4 * H, &[st("asleep", 2, 4)], &[])), 0, "unknown → asleep is no wake-up");
    }

    #[test]
    fn date_format() {
        assert!(valid_date("2026-12-07"));
        for d in ["2026-1-07", "2026-13-01", "2026-12-32", "20261207xx", "2026/12/07", "２０２６-12-07"] { assert!(!valid_date(d), "{d}"); }
    }
}
