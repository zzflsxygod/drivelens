// SPDX-License-Identifier: AGPL-3.0-or-later
//! api_level 28: energy use by outside temperature (issue #120). Drives are grouped into 5 °C bands of their
//! average outside temperature (TeslaMate `drives.outside_temp_avg`); each band reports drives, distance, energy
//! (rated range used × `cars.efficiency`, as the monthly report and trends) and Wh/km, plus the difference to the
//! 15–25 °C reference. Short drives (< 2 km) are skipped because they distort Wh/km. Read-only, no DDL.
use super::*;
use std::collections::BTreeMap;

/// Drives shorter than this are left out (warm-up and parking manoeuvres dominate their Wh/km).
pub const MIN_DRIVE_KM: f64 = 2.0;
/// Band width in °C.
pub const BAND_C: i32 = 5;
/// Reference band: drives with 15 °C ≤ outside < 25 °C.
pub const REF_MIN: i32 = 15;
pub const REF_MAX: i32 = 25;
/// A band with fewer drives or less distance than this is flagged `low_data` (no `diff_pct`).
pub const LOW_DRIVES: i64 = 3;
pub const LOW_KM: f64 = 30.0;

#[derive(Deserialize)]
pub struct TempParams {
    /// Look-back window in months from now (1..=120, default 12); 0 = all history.
    months: Option<i32>,
}

#[derive(FromRow)]
struct Row { distance_km: f64, energy_kwh: f64, outside: f64, inside: Option<f64> }

/// One qualifying drive: distance (km), energy (kWh), outside and inside average temperature (°C).
#[derive(Clone, Debug)]
pub struct TempDrive { pub distance_km: f64, pub energy_kwh: f64, pub outside: f64, pub inside: Option<f64> }

#[derive(Default)]
struct Agg { n: i64, km: f64, kwh: f64, inside_sum: f64, inside_n: i64 }
impl Agg {
    fn add(&mut self, d: &TempDrive) {
        self.n += 1; self.km += d.distance_km; self.kwh += d.energy_kwh;
        if let Some(i) = d.inside { self.inside_sum += i; self.inside_n += 1; }
    }
    fn wh_km(&self) -> Option<f64> { (self.km > 0.0).then(|| self.kwh * 1000.0 / self.km) }
    fn low(&self) -> bool { self.n < LOW_DRIVES || self.km < LOW_KM }
}

fn r1(v: f64) -> f64 { (v * 10.0).round() / 10.0 }

/// Lower edge of the band that holds `t` (°C), e.g. -0.1 → -5, 0 → 0, 24.9 → 20.
pub fn band_of(t: f64) -> i32 { (t / BAND_C as f64).floor() as i32 * BAND_C }

/// Pure aggregation (tested): `{reference, bands, total}`.
pub fn build_temperature(drives: &[TempDrive]) -> serde_json::Value {
    let mut bands: BTreeMap<i32, Agg> = BTreeMap::new();
    let (mut rf, mut total) = (Agg::default(), Agg::default());
    for d in drives {
        bands.entry(band_of(d.outside)).or_default().add(d);
        total.add(d);
        if d.outside >= REF_MIN as f64 && d.outside < REF_MAX as f64 { rf.add(d); }
    }
    let ref_wh = if rf.low() { None } else { rf.wh_km() };
    let band_json: Vec<_> = bands.iter().map(|(lo, a)| {
        let wh = a.wh_km();
        let diff = match (ref_wh, wh, a.low()) {
            (Some(r), Some(w), false) if r > 0.0 => Some(r1((w / r - 1.0) * 100.0)),
            _ => None,
        };
        serde_json::json!({
            "min": lo, "max": lo + BAND_C, "drive_count": a.n, "distance_km": r1(a.km), "energy_kwh": r1(a.kwh),
            "wh_km": wh.map(r1), "inside_temp_avg": (a.inside_n > 0).then(|| r1(a.inside_sum / a.inside_n as f64)),
            "diff_pct": diff, "low_data": a.low(),
        })
    }).collect();
    serde_json::json!({
        "reference": {"min": REF_MIN, "max": REF_MAX, "drive_count": rf.n, "distance_km": r1(rf.km),
            "wh_km": rf.wh_km().map(r1), "low_data": rf.low()},
        "bands": band_json,
        "total": {"drive_count": total.n, "distance_km": r1(total.km), "energy_kwh": r1(total.kwh), "wh_km": total.wh_km().map(r1)},
    })
}

/// GET /api/cars/:id/temperature?months=12
pub async fn temperature(State(s): State<AppState>, Path(id): Path<i64>, Query(p): Query<TempParams>) -> Result<Response, ApiError> {
    let months = match p.months { Some(m) if m <= 0 => None, m => Some(m.unwrap_or(12).clamp(1, 120)) };
    let exists: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM cars WHERE id = $1)").bind(id as i16).fetch_one(&s.db).await?;
    if !exists { return Ok((StatusCode::NOT_FOUND, Json(serde_json::json!({"error": "car not found"}))).into_response()); }
    // TeslaMate stores naive UTC; the window is a plain "now − N months" (no calendar months, so no tz).
    let from: Option<String> = match months {
        Some(m) => Some(sqlx::query_scalar(&format!(
            "SELECT to_char((now() AT TIME ZONE 'UTC') - make_interval(months => $1), '{TS}')")).bind(m).fetch_one(&s.db).await?),
        None => None,
    };
    let base = "FROM drives d JOIN cars c ON c.id = d.car_id
         WHERE d.car_id = $1 AND d.end_date IS NOT NULL
           AND ($2::text IS NULL OR d.start_date >= replace(replace($2, 'T', ' '), 'Z', '')::timestamp)";
    let rows = sqlx::query_as::<_, Row>(&format!(
        "SELECT d.distance::float8 AS distance_km,
                ((d.start_rated_range_km - d.end_rated_range_km) * c.efficiency)::float8 AS energy_kwh,
                d.outside_temp_avg::float8 AS outside, d.inside_temp_avg::float8 AS inside
         {base} AND d.distance >= $3 AND d.outside_temp_avg IS NOT NULL
           AND d.start_rated_range_km IS NOT NULL AND d.end_rated_range_km IS NOT NULL AND c.efficiency IS NOT NULL"))
        .bind(id as i16).bind(&from).bind(MIN_DRIVE_KM).fetch_all(&s.db).await?;
    let all: i64 = sqlx::query_scalar(&format!("SELECT count(*) {base}")).bind(id as i16).bind(&from).fetch_one(&s.db).await?;
    let drives: Vec<TempDrive> = rows.into_iter()
        .map(|r| TempDrive { distance_km: r.distance_km, energy_kwh: r.energy_kwh, outside: r.outside, inside: r.inside }).collect();
    let mut v = build_temperature(&drives);
    let o = v.as_object_mut().unwrap();
    o.insert("months".into(), serde_json::json!(months));
    o.insert("from".into(), serde_json::json!(from));
    o.insert("min_distance_km".into(), serde_json::json!(MIN_DRIVE_KM));
    o.insert("skipped".into(), serde_json::json!((all - drives.len() as i64).max(0)));
    Ok(Json(v).into_response())
}

#[cfg(test)]
mod temperature_tests {
    use super::*;
    fn d(km: f64, kwh: f64, t: f64) -> TempDrive { TempDrive { distance_km: km, energy_kwh: kwh, outside: t, inside: Some(21.0) } }

    #[test]
    fn bands_floor_to_five_degrees() {
        assert_eq!(band_of(-0.1), -5);
        assert_eq!(band_of(0.0), 0);
        assert_eq!(band_of(4.9), 0);
        assert_eq!(band_of(24.9), 20);
        assert_eq!(band_of(-12.0), -15);
    }

    #[test]
    fn diff_against_reference_band() {
        // reference 15–25 °C: 3 drives, 60 km, 9 kWh → 150 Wh/km; cold −5–0 °C: 3 drives, 60 km, 11.52 kWh → 192 Wh/km (+28 %)
        let mut v = vec![d(20.0, 3.0, 16.0), d(20.0, 3.0, 19.0), d(20.0, 3.0, 24.9)];
        v.extend([d(20.0, 3.84, -1.0), d(20.0, 3.84, -2.0), d(20.0, 3.84, -4.5)]);
        v.push(d(5.0, 1.0, 31.0)); // one hot drive: low data
        let j = build_temperature(&v);
        assert_eq!(j["reference"]["wh_km"], 150.0);
        assert_eq!(j["reference"]["low_data"], false);
        let b = j["bands"].as_array().unwrap();
        assert_eq!(b.iter().map(|x| x["min"].as_i64().unwrap()).collect::<Vec<_>>(), vec![-5, 15, 20, 30]);
        assert_eq!(b[0]["wh_km"], 192.0);
        assert_eq!(b[0]["diff_pct"], 28.0);
        assert_eq!(b[0]["inside_temp_avg"], 21.0);
        assert_eq!(b[3]["low_data"], true);
        assert!(b[3]["diff_pct"].is_null());
        assert_eq!(j["total"]["drive_count"], 7);
        assert_eq!(j["total"]["distance_km"], 125.0);
    }

    #[test]
    fn no_reference_means_no_diff() {
        let j = build_temperature(&[d(20.0, 4.0, 1.0), d(20.0, 4.0, 2.0), d(20.0, 4.0, 3.0)]);
        assert!(j["reference"]["wh_km"].is_null());
        assert!(j["bands"][0]["diff_pct"].is_null());
        assert_eq!(j["bands"][0]["wh_km"], 200.0);
        let empty = build_temperature(&[]);
        assert_eq!(empty["bands"].as_array().unwrap().len(), 0);
        assert!(empty["total"]["wh_km"].is_null());
    }
}
