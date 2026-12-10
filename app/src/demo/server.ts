// SPDX-License-Identifier: AGPL-3.0-or-later
// Demo Mode "server": answers every DriveLens API endpoint the app uses in demo mode from the generated dataset (gen.ts),
// mirroring the Rust API's response shapes and rules (api/src/*.rs). Not implemented (404): /api/cars/{id}/summary and
// /api/push/* — the app never calls them in demo mode. Writes live in memory and are persisted per demo session.
import { generate, hav, climate, DEMO_CAR_ID, type DB, type DDrive, type DCharge, type Pos } from "./gen";
// Shared with scripts/check-demo-tpms.mjs (plain ESM, no DOM).
// @ts-expect-error no .d.ts for sibling .mjs under bundler resolution
import { buildTpmsDemoHistory, checkTpmsRangeAgreement, TPMS_DEMO_CURRENT } from "./tpms-demo.mjs";

// Demo always reports the newest server the app knows (set by ../demo.ts from FEATURE_LEVEL / LATEST_SERVER)
let DEMO_API_LEVEL = 12;
let DEMO_SERVER_VERSION = "0.10.1";
export function configure(level: number, version: string) { DEMO_API_LEVEL = level; DEMO_SERVER_VERSION = version; }
export const attribution = () => db?.attribution ?? "";

// ---------------- mutable demo state (persisted) ----------------
type Kind = "home" | "supercharger" | "other";
const KINDS: Kind[] = ["home", "supercharger", "other"];
interface State { day: string; aliases: Record<number, { name: string; at: number }>; categories: Record<number, { category: Kind; at: number }>; costs: Record<number, { amount: number; currency: string; note: string | null } | null>;
  journeys: { id: number; name: string; note: string | null; drive_ids: number[]; cover: string | null; cover_at: number | null }[]; nextJ: number; dismissed: number[];
  /** shared re-park thresholds (api_level 25, GET/PUT /api/settings); absent = defaults */
  reposition?: { minutes: number; km: number };
  /** MCP switch (api_level 26, PUT /api/settings `mcp`); absent = on, so the demo shows the whole card */
  mcp?: boolean;
  /** address ids hidden from frequent places (api_level 27, PUT /api/places/hidden); absent = none */
  hiddenPlaces?: number[] }
const SKEY = "drivelens-demo-state";
let db: DB; let st: State;
const tokyoDay = (ms: number) => new Date(ms + 9 * 3600e3).toISOString().slice(0, 10);
function fresh(): State {
  return { day: tokyoDay(db.now), aliases: {}, categories: {}, costs: {}, journeys: db.journeys.map(j => ({ ...j, cover: null, cover_at: null })), nextJ: 100, dismissed: [] };
}
function save() { try { localStorage.setItem(SKEY, JSON.stringify(st)); } catch { try { localStorage.setItem(SKEY, JSON.stringify({ ...st, journeys: st.journeys.map(j => ({ ...j, cover: null })) })); } catch { /* quota */ } } }
export function initDemo(nowMs = Date.now(), persist = true) {
  db = generate(nowMs);
  let s: State | null = null;
  if (persist) { try { s = JSON.parse(localStorage.getItem(SKEY) || "null"); } catch { s = null; } }
  // a new (Tokyo) day regenerates the timeline; earlier edits would point at shifted drives → start fresh
  st = s && s.day === tokyoDay(db.now) ? s : fresh();
  st.categories ??= {};   // state saved by an app before place categories
  persistOn = persist; if (persist) save();
}
let persistOn = true;
const commit = () => { if (persistOn) save(); };
export function resetDemoState() { try { localStorage.removeItem(SKEY); } catch { /* ignore */ } }

// ---------------- helpers ----------------
const TS = (ms: number) => new Date(Math.floor(ms / 1000) * 1000).toISOString().replace(/\.\d{3}Z$/, "Z");
const r1 = (v: number) => Math.round(v * 10) / 10;
const r2 = (v: number) => Math.round(v * 100) / 100;
const fmtCache = new Map<string, Intl.DateTimeFormat>();
function parts(ms: number, tz: string) {
  let f = fmtCache.get(tz);
  if (!f) { f = new Intl.DateTimeFormat("en-US", { timeZone: tz, hourCycle: "h23", year: "numeric", month: "2-digit", day: "2-digit", hour: "2-digit", minute: "2-digit", second: "2-digit" }); fmtCache.set(tz, f); }
  const o: Record<string, number> = {}; for (const p of f.formatToParts(new Date(ms))) if (p.type !== "literal") o[p.type] = Number(p.value);
  return { y: o.year, m: o.month, d: o.day, h: o.hour % 24, mi: o.minute, s: o.second };
}
const validTz = (tz: string) => { try { parts(0, tz); return true; } catch { return false; } };
/** local wall time in tz → UTC ms */
function zoned(y: number, m: number, d: number, tz: string) {
  let g = Date.UTC(y, m - 1, d);
  for (let i = 0; i < 3; i++) { const p = parts(g, tz); const asUtc = Date.UTC(p.y, p.m - 1, p.d, p.h, p.mi, p.s); g += Date.UTC(y, m - 1, d) - asUtc; }
  return g;
}
const ym = (ms: number, tz: string) => { const p = parts(ms, tz); return `${p.y}-${String(p.m).padStart(2, "0")}`; };
const ymd = (ms: number, tz: string) => { const p = parts(ms, tz); return `${p.y}-${String(p.m).padStart(2, "0")}-${String(p.d).padStart(2, "0")}`; };
const shiftM = (m: string, by: number) => { const [y, mo] = m.split("-").map(Number); const d = new Date(Date.UTC(y, mo - 1 + by, 1)); return `${d.getUTCFullYear()}-${String(d.getUTCMonth() + 1).padStart(2, "0")}`; };
const monthStart = (m: string, tz: string) => { const [y, mo] = m.split("-").map(Number); return zoned(y, mo, 1, tz); };
const validMonth = (m: string) => /^\d{4}-(0[1-9]|1[0-2])$/.test(m);
const curParam = (c: string | null) => { const u = (c ?? "").trim().toUpperCase(); return /^[A-Z]{3}$/.test(u) ? u : "JPY"; };

const addr = (id: number | null) => db.addresses.find(a => a.id === id) ?? null;
const geo = (id: number | null) => db.geofences.find(g => g.id === id) ?? null;
const aliasOf = (id: number | null) => id != null ? st.aliases[id]?.name ?? null : null;
const place = (aid: number | null, gid: number | null) => aliasOf(aid) ?? geo(gid)?.name ?? (() => { const a = addr(aid); return a ? [a.name, a.city].filter(Boolean).join(", ") : null; })();
const energy = (d: DDrive) => (d.srr - d.err) * db.car.efficiency;
// ----- re-parking (api_level 25), same rules as api/src/repos.rs -----
const REPOS_DEFAULT = { minutes: 10, km: 1 };
const reposCfg = () => st.reposition ?? REPOS_DEFAULT;
/** place key: alias (case-insensitive, trimmed) → geofence → address */
const placeKey = (aid: number | null, gid: number | null) => { const a = aliasOf(aid); return a != null ? `n:${a.trim().toLowerCase()}` : gid != null ? `g:${gid}` : aid != null ? `a:${aid}` : null; };
let reposMemo: { sig: string; of: Map<number, number>; kids: Map<number, number[]> } | null = null;
/** of: repositioning → the drive it is folded into; kids: drive → its repositionings (oldest first) */
function repos() {
  const c = reposCfg(), sig = `${c.minutes}|${c.km}|${JSON.stringify(st.aliases)}|${db.drives.length}|${db.now}`;
  if (reposMemo?.sig === sig) return reposMemo;
  const of = new Map<number, number>(), kids = new Map<number, number[]>();
  if (c.minutes > 0) {
    const ds = [...db.drives].sort((a, b) => a.start - b.start || a.id - b.id);
    let parent: number | null = null;
    ds.forEach((d, i) => {
      const p = ds[i - 1], k = placeKey(d.ea, d.eg);
      const r = !!p && k != null && k === placeKey(p.ea, p.eg) && d.distance <= c.km + 1e-9
        && Math.floor(d.start / 1000) >= Math.floor(p.end / 1000) && d.start - p.end <= c.minutes * 60e3;
      if (r && parent != null) { of.set(d.id, parent); kids.set(parent, [...(kids.get(parent) ?? []), d.id]); }
      else parent = d.id;
    });
  }
  return (reposMemo = { sig, of, kids });
}
const isRepos = (d: DDrive) => repos().of.has(d.id);
const countDrives = (ds: DDrive[]) => ds.filter(d => !isRepos(d)).length;
const journeyOf = (driveId: number) => st.journeys.find(j => j.drive_ids.includes(driveId)) ?? null;
const driveById = (id: number) => db.drives.find(d => d.id === id) ?? null;
const chargeById = (id: number) => db.charges.find(c => c.id === id) ?? null;

function driveJson(d: DDrive) {
  const j = journeyOf(d.id), s = d.pos[0], e = d.pos[d.pos.length - 1];
  return { id: d.id, car_id: DEMO_CAR_ID, start_date: TS(d.start), end_date: TS(d.end), start_address: place(d.sa, d.sg), end_address: place(d.ea, d.eg),
    start_address_id: d.sa, end_address_id: d.ea, start_alias: aliasOf(d.sa), end_alias: aliasOf(d.ea), distance_km: d.distance, duration_min: d.duration_min,
    speed_max: d.speed_max, start_battery_level: s.battery_level, end_battery_level: e.battery_level, energy_kwh: energy(d),
    efficiency_wh_km: d.distance > 0 ? energy(d) * 1000 / d.distance : null, outside_temp_avg: d.temp,
    start_lat: s.lat, start_lng: s.lng, end_lat: e.lat, end_lng: e.lng, journey_id: j?.id ?? null, journey_name: j?.name ?? null,
    reposition_of: repos().of.get(d.id) ?? null, repositions: repos().kids.get(d.id) ?? null };
}
/** effective cost: manual (demo edits > bundled manual) > TeslaMate */
function costOf(c: DCharge) {
  const m = c.id in st.costs ? st.costs[c.id] : db.manualCosts[c.id] ?? null;
  if (m) return { cost: m.amount, currency: m.currency, cost_source: "manual" as const, cost_note: m.note };
  if (c.cost != null) return { cost: c.cost, currency: "JPY", cost_source: "teslamate" as const, cost_note: null };
  return { cost: null, currency: null, cost_source: null, cost_note: null };
}
function chargeJson(c: DCharge) {
  const k = costOf(c);
  return { id: c.id, car_id: DEMO_CAR_ID, start_date: TS(c.start), end_date: TS(c.end), address: place(c.addr, c.geo), geofence: geo(c.geo)?.name ?? null,
    address_id: c.addr, alias: aliasOf(c.addr), latitude: c.lat, longitude: c.lng, charge_energy_added: c.added, charge_energy_used: c.used,
    cost: k.cost, currency: k.currency, cost_source: k.cost_source, cost_note: k.cost_note, teslamate_cost: c.cost, default_currency: "JPY",
    start_battery_level: c.sl, end_battery_level: c.el, duration_min: c.duration_min, outside_temp_avg: c.temp };
}
function chargePoints(c: DCharge) {
  return c.points.map(p => ({ date: TS(p.date), battery_level: p.battery_level, charge_energy_added: p.charge_energy_added, charger_power: p.charger_power,
    charger_voltage: p.charger_voltage, charger_actual_current: p.charger_actual_current, charger_phases: p.charger_phases, fast_charger_present: p.fast,
    fast_charger_brand: p.fast_charger_brand, fast_charger_type: p.fast_charger_type,
    power_kw: p.charger_power, power_source: "reported" }));
}
const isFast = (c: DCharge) => c.points.some(p => p.fast);
const isTeslaFc = (c: DCharge) => c.points.some(p =>
  (p.fast_charger_brand != null && /^tesla$/i.test(p.fast_charger_brand))
  || (p.fast_charger_type != null && /^tesla/i.test(p.fast_charger_type)));
function kindOf(c: DCharge, home: number | null): Kind {
  // a per-place category wins over the automatic rules (report.rs charges_sql)
  const pinned = st.categories[c.addr]?.category; if (pinned) return pinned;
  const a = addr(c.addr); const txt = [aliasOf(c.addr), geo(c.geo)?.name, a?.name].filter(Boolean).join(" ");
  // Match api/src/report.rs: DC + (Tesla brand/type OR name fallback).
  if (isFast(c) && (isTeslaFc(c) || /(supercharger|超充|スーパーチャージャー|tesla)/i.test(txt))) return "supercharger";
  if (!isFast(c) && (/(home|自宅|家|うち|house)/i.test([aliasOf(c.addr), geo(c.geo)?.name].filter(Boolean).join(" ")) || c.addr === home)) return "home";
  return "other";
}
function homeAddr(before: number) {
  const n = new Map<number, number>();
  for (const c of db.charges) if (c.start >= before - 365 * 864e5 && c.duration_min > 0 && c.added * 60 / c.duration_min < 22) n.set(c.addr, (n.get(c.addr) ?? 0) + 1);
  let best: number | null = null, bn = 0; for (const [k, v] of n) if (v > bn) { best = k; bn = v; } return best;
}
/** Charge detail `category` / `charge_kind` (report.rs session_kind: home address as for the session's UTC month). */
function sessionKind(c: DCharge) {
  const d = new Date(c.start), m1 = Date.UTC(d.getUTCFullYear(), d.getUTCMonth() + 1, 1);
  return { category: st.categories[c.addr]?.category ?? null, charge_kind: kindOf(c, homeAddr(m1)) };
}
const categoryJson = (id: number, c: { category: Kind; at: number }) =>
  ({ address_id: id, category: c.category, original_name: addr(id)?.name ?? null, updated_at: TS(c.at) });
type Money = { currency: string; amount: number };
function addMoney(v: Money[], cur: string, a: number) { const m = v.find(x => x.currency === cur); if (m) m.amount += a; else { v.push({ currency: cur, amount: a }); v.sort((x, y) => x.currency.localeCompare(y.currency)); } }
const roundMoney = (v: { amount: number }[]) => v.forEach(m => m.amount = r2(m.amount));
const byStartDesc = <T extends { start: number; id: number }>(a: T, b: T) => b.start - a.start || b.id - a.id;

// ---------------- endpoints ----------------
type Res = { status: number; body?: unknown };
const ok = (body: unknown): Res => ({ status: 200, body });
const err = (status: number, error: string): Res => ({ status, body: { error } });

/** /health: public shape. /api/health: the authenticated shape of health_full() in api/src/main.rs (database + feature flags). */
const mcpOn = () => st?.mcp !== false;
function health() {
  // api_level 26: MCP is on unless switched off in Settings › Connect AI assistant (kept in the demo state)
  return { status: "ok", version: DEMO_SERVER_VERSION, api_level: DEMO_API_LEVEL, ...(DEMO_API_LEVEL >= 26 ? { mcp: mcpOn() } : {}) };
}
function healthFull() {
  // web_push stays false: /api/push/* is not mocked (notifications are simulated in the app, see notify.ts)
  return { ...health(), database: true, manual_costs: true, journeys: true, suggestion_dismissal: true, journey_cover: true, weather: true, web_push: false, ...(DEMO_API_LEVEL >= 26 ? { mcp_oauth: mcpOn() } : {}) };
}
const cars = () => [{ id: DEMO_CAR_ID, name: db.car.name, model: db.car.model, marketing_name: db.car.marketing_name, vin: db.car.vin, efficiency: db.car.efficiency }];

function lastEvent() {
  const d = db.drives[db.drives.length - 1], c = db.charges[db.charges.length - 1];
  return { d, c };
}
function status() {
  const { d, c } = lastEvent();
  const lastPos: Pos = d.pos[d.pos.length - 1];
  const charged = c && c.start >= d.end;
  const lvl = charged ? c.el : lastPos.battery_level;
  const r100 = lastPos.rated / Math.max(1, lastPos.battery_level) * 100;
  const end = charged ? c.end : d.end;
  const asleep = db.now - end > 25 * 60e3;
  // TPMS snapshot: FL deliberately low (2.3) so the home warning is visible in demo (issue #24).
  const tpmsDate = TS(Math.max(end - 45 * 60e3, end - 3600e3));
  return { car: { ...db.car, id: DEMO_CAR_ID },
    state: { state: asleep ? "asleep" : "online", since: TS(asleep ? end + 25 * 60e3 : end) },
    position: { date: TS(end), latitude: charged ? c.lat : lastPos.lat, longitude: charged ? c.lng : lastPos.lng, battery_level: lvl, usable_battery_level: lvl,
      rated_battery_range_km: r1(lvl / 100 * r100), ideal_battery_range_km: r1(lvl / 100 * r100 * 1.02), est_battery_range_km: r1(lvl / 100 * r100 * 0.89),
      odometer_km: charged ? c.odometer : lastPos.odometer, outside_temp: r1(climate(db.now)), inside_temp: asleep ? r1(climate(db.now) + 3) : 21.5, speed: null },
    software: { version: db.software.version, installed_at: TS(db.software.installed) },
    tpms: { date: tpmsDate, fl: 2.3, fr: 2.8, rl: 2.7, rr: 2.8 } };
}
function lastActivity() {
  const d = [...db.drives].sort(byStartDesc)[0], c = [...db.charges].sort(byStartDesc)[0];
  const dj = d ? driveJson(d) : null, cj = c ? chargeJson(c) : null;
  let location = null;
  if (dj && cj && cj.start_date >= dj.end_date) location = { name: cj.address, address_id: cj.address_id, source: "charge" };
  else if (dj) location = { name: dj.end_address, address_id: dj.end_address_id, source: "drive" };
  else if (cj) location = { name: cj.address, address_id: cj.address_id, source: "charge" };
  return { location, last_drive: dj, last_charge: cj };
}
function stats(q: URLSearchParams) {
  const tz = q.get("tz") || "UTC"; if (!validTz(tz)) return err(400, "unknown tz");
  const cur = curParam(q.get("currency"));
  const m = ym(db.now, tz), m0 = monthStart(m, tz);
  const sum = <T>(a: T[], f: (x: T) => number) => a.reduce((s, x) => s + f(x), 0);
  const dm = db.drives.filter(d => d.start >= m0), cm = db.charges.filter(c => c.start >= m0);
  const costs: (Money & { count: number })[] = [], monthCosts: (Money & { count: number })[] = [];
  const groups = new Map<string, { amount: number; count: number; m: boolean }>();
  for (const c of db.charges) { const k = costOf(c); if (k.cost == null) continue; const key = `${k.currency ?? cur}|${c.start >= m0}`;
    const g = groups.get(key) ?? { amount: 0, count: 0, m: c.start >= m0 }; g.amount += k.cost; g.count++; groups.set(key, g); }
  for (const [key, g] of [...groups].sort((a, b) => a[0].localeCompare(b[0]))) {
    const currency = key.split("|")[0], ca = { currency, amount: r2(g.amount), count: g.count };
    const t = costs.find(x => x.currency === currency); if (t) { t.amount += ca.amount; t.count += ca.count; } else costs.push({ ...ca });
    if (g.m) monthCosts.push(ca);
  }
  const tmCost = (a: DCharge[]) => { const v = a.filter(c => c.cost != null); return v.length ? sum(v, c => c.cost!) : null; };
  return ok({ stats: { total_distance_km: sum(db.drives, d => d.distance), drive_count: countDrives(db.drives), charge_count: db.charges.length,
      total_energy_added_kwh: sum(db.charges, c => c.added), total_cost: tmCost(db.charges), costs },
    this_month: { month: m, distance_km: dm.length ? sum(dm, d => d.distance) : null, drive_count: countDrives(dm), drive_energy_kwh: dm.length ? sum(dm, energy) : null,
      charge_count: cm.length, charge_energy_added_kwh: cm.length ? sum(cm, c => c.added) : null, charge_cost: tmCost(cm), charge_costs: monthCosts },
    timezone: tz });
}
function months(q: URLSearchParams) {
  const tz = q.get("tz") || "UTC"; if (!validTz(tz)) return err(400, "unknown tz");
  const by = new Map<string, { month: string; drive_count: number; distance_km: number; duration_min: number; charge_count: number; energy_added_kwh: number }>();
  const g = (m: string) => { let o = by.get(m); if (!o) { o = { month: m, drive_count: 0, distance_km: 0, duration_min: 0, charge_count: 0, energy_added_kwh: 0 }; by.set(m, o); } return o; };
  for (const d of db.drives) { const o = g(ym(d.start, tz)); if (!isRepos(d)) o.drive_count++; o.distance_km += d.distance; o.duration_min += d.duration_min; }
  for (const c of db.charges) { const o = g(ym(c.start, tz)); o.charge_count++; o.energy_added_kwh += c.added; }
  return ok([...by.values()].sort((a, b) => b.month.localeCompare(a.month)).map(o => ({ ...o, distance_km: r1(o.distance_km), energy_added_kwh: r1(o.energy_added_kwh) })));
}
function cursor(q: URLSearchParams): [number | null, number] {
  const b = q.get("before"); if (!b) return [null, Number.MAX_SAFE_INTEGER];
  const i = b.lastIndexOf("~"); const d = i >= 0 ? b.slice(0, i) : b; const id = i >= 0 ? Number(b.slice(i + 1)) || Number.MAX_SAFE_INTEGER : Number.MAX_SAFE_INTEGER;
  const t = Date.parse(/[zZ]|[+-]\d\d:?\d\d$/.test(d) ? d : d.length <= 10 ? d + "T00:00:00Z" : d + "Z");
  return [isNaN(t) ? null : t, id];
}
function list<T extends { start: number; id: number }>(rows: T[], q: URLSearchParams, json: (x: T) => { start_date: string; id: number }) {
  const limit = Math.min(500, Math.max(1, Number(q.get("limit") ?? 50) || 50)), offset = Math.max(0, Number(q.get("offset") ?? 0) || 0);
  const [bt, bid] = cursor(q);
  const out = rows.filter(r => bt == null || r.start < bt || (Math.floor(r.start / 1000) * 1000 === bt && r.id < bid)).sort(byStartDesc).slice(offset, offset + limit).map(json);
  if (q.get("paged") !== "true") return ok(out);
  const last = out[out.length - 1];
  return ok({ items: out, next_cursor: out.length === limit && last ? `${last.start_date}~${last.id}` : null });
}
function drivePath(id: number) {
  const d = driveById(id); if (!d) return ok([]);
  return ok(d.pos.map(p => ({ date: TS(p.date), lat: p.lat, lng: p.lng, speed: p.speed, elevation: p.elevation, battery_level: p.battery_level })));
}

// ----- report / trends -----
function reportRows(t0: number, t1: number, cur0: number, tz: string) {
  const home = homeAddr(t1);
  const drives = db.drives.filter(d => d.start >= t0 && d.start < t1).map(d => ({ d, day: ymd(d.start, tz), cur: d.start >= cur0 }));
  const charges = db.charges.filter(c => c.start >= t0 && c.start < t1).map(c => ({ c, day: ymd(c.start, tz), cur: c.start >= cur0, kind: kindOf(c, home), k: costOf(c),
    peak: c.points.length ? Math.max(...c.points.map(p => p.charger_power)) : null }));
  return { drives, charges };
}
function report(q: URLSearchParams) {
  const tz = q.get("tz") || "UTC"; if (!validTz(tz)) return err(400, "unknown tz");
  const mp = q.get("month"); if (mp && !validMonth(mp)) return err(400, "month must be YYYY-MM");
  const defCur = curParam(q.get("currency"));
  const nowM = ym(db.now, tz), month = mp || nowM;
  if (month > nowM) return err(400, "month is in the future");
  const p0 = monthStart(shiftM(month, -1), tz), m0 = monthStart(month, tz), m1 = monthStart(shiftM(month, 1), tz);
  const [yy, mm] = month.split("-").map(Number); const dim = new Date(Date.UTC(yy, mm, 0)).getUTCDate();
  const np = parts(db.now, tz); const elapsedRaw = Math.floor((Date.UTC(np.y, np.m - 1, np.d) - Date.UTC(yy, mm - 1, 1)) / 864e5) + 1;
  const { drives, charges } = reportRows(p0, m1, m0, tz);
  const ov = () => ({ distance_km: 0, drive_duration_min: 0, drive_count: 0, energy_used_kwh: 0, energy_added_kwh: 0, charge_count: 0, costs: [] as Money[], efficiency_wh_km: null as number | null });
  const o = ov(), pr = ov();
  const days = new Map<string, [number, number]>(); for (let i = 1; i <= dim; i++) days.set(`${month}-${String(i).padStart(2, "0")}`, [0, 0]);
  for (const x of drives) { const t = x.cur ? o : pr; t.distance_km += x.d.distance; t.drive_duration_min += x.d.duration_min; if (!isRepos(x.d)) t.drive_count++; t.energy_used_kwh += Math.max(0, energy(x.d)); if (x.cur) { const e = days.get(x.day); if (e) e[0] += x.d.distance; } }
  const split = ["home", "supercharger", "other"].map(kind => ({ kind, count: 0, energy_kwh: 0, costs: [] as Money[] }));
  for (const x of charges) { const cur = x.k.currency ?? defCur, t = x.cur ? o : pr;
    t.energy_added_kwh += x.c.added; t.charge_count++; if (x.k.cost != null) addMoney(t.costs, cur, x.k.cost);
    if (x.cur) { const e = days.get(x.day); if (e) e[1] += x.c.added; const b = split.find(s => s.kind === x.kind)!; b.count++; b.energy_kwh += x.c.added; if (x.k.cost != null) addMoney(b.costs, cur, x.k.cost); } }
  for (const t of [o, pr]) { t.efficiency_wh_km = t.distance_km > 0 ? r1(t.energy_used_kwh * 1000 / t.distance_km) : null; t.distance_km = r1(t.distance_km); t.energy_used_kwh = r1(t.energy_used_kwh); t.energy_added_kwh = r1(t.energy_added_kwh); roundMoney(t.costs); }
  for (const b of split) { b.energy_kwh = r1(b.energy_kwh); roundMoney(b.costs); }
  const cd = drives.filter(x => x.cur), cc = charges.filter(x => x.cur);
  const dr = (x: typeof cd[0]) => { const j = driveJson(x.d); return { id: j.id, start_date: j.start_date, start_address: j.start_address, end_address: j.end_address, distance_km: j.distance_km, duration_min: j.duration_min, speed_max: j.speed_max }; };
  const cr = (x: typeof cc[0]) => ({ id: x.c.id, start_date: TS(x.c.start), address: place(x.c.addr, x.c.geo), energy_kwh: x.c.added, cost: x.k.cost, currency: x.k.cost != null ? x.k.currency ?? defCur : null,
    peak_kw: x.peak, start_battery_level: x.c.sl, end_battery_level: x.c.el, duration_min: x.c.duration_min });
  const maxBy = <T>(a: T[], f: (x: T) => number) => a.reduce<T | null>((b, x) => b == null || f(x) >= f(b) ? x : b, null);
  const withCost = cc.filter(x => x.k.cost != null);
  const exp = maxBy(withCost.filter(x => (x.k.currency ?? defCur) === defCur), x => x.k.cost!) ?? maxBy(withCost, x => x.k.cost!);
  const fastest = maxBy(cc.filter(x => (x.peak ?? 0) > 0), x => x.peak!);
  const first = db.drives.length ? ym(Math.min(...db.drives.map(d => d.start)), tz) : null;
  return ok({ month, timezone: tz, is_current: month === nowM, first_month: first, days_in_month: dim, days_elapsed: Math.min(Math.max(elapsedRaw, 0), dim),
    overview: o, previous: pr, split, daily: [...days].map(([date, [km, kwh]]) => ({ date, distance_km: r1(km), energy_added_kwh: r1(kwh) })),
    records: { longest_drive: (x => x ? dr(x) : null)(maxBy(cd, x => x.d.distance)), top_speed_drive: (x => x ? dr(x) : null)(maxBy(cd, x => x.d.speed_max)),
      most_expensive_charge: exp ? cr(exp) : null, fastest_charge: fastest ? cr(fastest) : null } });
}
function trends(q: URLSearchParams) {
  const tz = q.get("tz") || "UTC"; if (!validTz(tz)) return err(400, "unknown tz");
  const mp = q.get("month"); if (mp && !validMonth(mp)) return err(400, "month must be YYYY-MM");
  const defCur = curParam(q.get("currency")); const month = mp || ym(db.now, tz);
  const ms = Array.from({ length: 12 }, (_, i) => shiftM(month, i - 11));
  const t0 = monthStart(ms[0], tz), t1 = monthStart(shiftM(month, 1), tz);
  const { drives, charges } = reportRows(t0, t1, t0, tz);
  const by = new Map(ms.map(m => [m, { month: m, distance_km: 0, energy_used_kwh: 0, energy_added_kwh: 0, efficiency_wh_km: null as number | null, drive_count: 0, charge_count: 0, costs: [] as Money[], home_kwh: 0, supercharger_kwh: 0, other_kwh: 0 }]));
  for (const x of drives) { const m = by.get(x.day.slice(0, 7)); if (!m) continue; m.distance_km += x.d.distance; m.energy_used_kwh += Math.max(0, energy(x.d)); if (!isRepos(x.d)) m.drive_count++; }
  for (const x of charges) { const m = by.get(x.day.slice(0, 7)); if (!m) continue; m.energy_added_kwh += x.c.added; m.charge_count++;
    if (x.kind === "home") m.home_kwh += x.c.added; else if (x.kind === "supercharger") m.supercharger_kwh += x.c.added; else m.other_kwh += x.c.added;
    if (x.k.cost != null) addMoney(m.costs, x.k.currency ?? defCur, x.k.cost); }
  const out = [...by.values()].map(m => ({ ...m, efficiency_wh_km: m.distance_km > 1 ? r1(m.energy_used_kwh * 1000 / m.distance_km) : null, distance_km: r1(m.distance_km), energy_used_kwh: r1(m.energy_used_kwh),
    energy_added_kwh: r1(m.energy_added_kwh), home_kwh: r1(m.home_kwh), supercharger_kwh: r1(m.supercharger_kwh), other_kwh: r1(m.other_kwh), costs: (roundMoney(m.costs), m.costs) }));
  return ok({ months: out, timezone: tz });
}
function footprint(q: URLSearchParams) {
  const tz = q.get("tz") || "UTC"; if (!validTz(tz)) return err(400, "unknown tz");
  const mp = q.get("month"); if (mp && !validMonth(mp)) return err(400, "month must be YYYY-MM");
  const month = mp || ym(db.now, tz), t0 = monthStart(month, tz), t1 = monthStart(shiftM(month, 1), tz);
  const rows = db.drives.flatMap(d => d.pos.filter(p => p.date >= t0 && p.date < t1)).sort((a, b) => (a.drive_id! - b.drive_id!) || a.date - b.date);
  const dist = (a: [number, number], b: [number, number]) => { const k = Math.cos(a[1] * Math.PI / 180); return Math.hypot((a[0] - b[0]) * k, a[1] - b[1]) * 111320; };
  const thin = (step: number) => {
    const lines: [number, number][][] = []; let cd = -1, last: [number, number] = [0, 0], pend: [number, number] | null = null;
    for (const r of rows) { const pt: [number, number] = [r.lng, r.lat];
      if (r.drive_id !== cd) { if (lines.length && pend) lines[lines.length - 1].push(pend); pend = null; lines.push([pt]); cd = r.drive_id!; last = pt; continue; }
      if (dist(pt, last) >= step) { lines[lines.length - 1].push(pt); last = pt; pend = null; } else pend = pt; }
    if (lines.length && pend) lines[lines.length - 1].push(pend);
    return lines.filter(l => l.length > 1);
  };
  let step = 25, lines = thin(step);
  const total = () => lines.reduce((s, l) => s + l.length, 0);
  while (total() > 8000 && step < 1600) { step *= 2; lines = thin(step); }
  if (total() > 8000) { const k = Math.ceil(total() / 8000); lines = lines.map(l => l.filter((_, i) => i % k === 0 || i === l.length - 1)); }
  lines = lines.map(l => l.map(p => [Math.round(p[0] * 1e5) / 1e5, Math.round(p[1] * 1e5) / 1e5] as [number, number]));
  return ok({ lines, points: total(), raw_points: rows.length });
}
function battery(q: URLSearchParams) {
  const pts = db.charges.filter(c => c.el >= 50 && c.err > 0).sort((a, b) => a.end - b.end).map(c => ({ date: TS(c.end), odometer_km: c.odometer, range100_km: c.err / c.el * 100, end_level: c.el,
    capacity_kwh: c.el - c.sl >= 30 && c.added > 0 ? c.added / (c.el - c.sl) * 100 : null }));
  const med = (v: number[]) => { if (!v.length) return null; const s = [...v].sort((a, b) => a - b); return s[Math.floor(s.length / 2)]; };
  const k = Math.min(10, pts.length);
  const initial = med(pts.slice(0, k).map(p => p.range100_km)), current = med(pts.slice(pts.length - k).map(p => p.range100_km));
  const monthsOut: { month: string; range100_km: number; capacity_kwh: number | null; odometer_km: number | null; n: number }[] = [];
  for (let i = 0; i < pts.length;) { const m = pts[i].date.slice(0, 7); let j = i; while (j < pts.length && pts[j].date.slice(0, 7) === m) j++; const g = pts.slice(i, j);
    const cm = med(g.map(p => p.capacity_kwh).filter((x): x is number => x != null));
    monthsOut.push({ month: m, range100_km: r1(med(g.map(p => p.range100_km)) ?? 0), capacity_kwh: cm == null ? null : r1(cm), odometer_km: Math.max(...g.map(p => p.odometer_km)), n: g.length }); i = j; }
  const capNow = med(pts.slice().reverse().map(p => p.capacity_kwh).filter((x): x is number => x != null).slice(0, 10));
  const eff = db.car.efficiency, summary = q.get("summary") === "true";
  return ok({ points: summary ? [] : pts, months: summary ? [] : monthsOut, n_points: pts.length, first_date: pts[0]?.date ?? null,
    initial_range100_km: initial == null ? null : r1(initial), current_range100_km: current == null ? null : r1(current),
    retained_pct: initial && current ? r1(current / initial * 100) : null, efficiency_kwh_km: eff, capacity_from_range_kwh: current != null ? r1(current * eff) : null,
    capacity_from_energy_kwh: capNow == null ? null : r1(capNow), tm: tmHealth(summary) });
}
/** api_level 14 mock of the TeslaMate "Battery Health" numbers (same formulas as tm_health() in the API, on the demo sessions:
 *  one "last sample" per session = end rated range × efficiency ÷ end level, with a little sensor jitter). */
function tmHealth(summary: boolean) {
  const r2 = (v: number) => Math.round(v * 100) / 100;
  const counts = new Map<number, number>();
  for (const c of db.charges) if (c.duration_min > 10 && c.el <= 95 && c.added > 0 && c.err - c.srr !== 0) { const v = Math.round(c.added / (c.err - c.srr) * 1000) / 1000; counts.set(v, (counts.get(v) ?? 0) + 1); }
  const mode = [...counts].sort((a, b) => b[1] - a[1] || b[0] - a[0])[0];
  const eff = mode ? Math.round(mode[0] * 1000) / 10 : db.car.efficiency * 100;
  const jit = (id: number) => (((id * 2654435761) >>> 0) % 1000 / 1000 - 0.5) * 0.35;
  // Capacity samples follow demo rated-range fade in gen.ts (no extra odo fade — would double-count).
  const raw = db.charges.filter(c => c.end < db.now && c.added >= eff && c.el > 0).sort((a, b) => a.end - b.end);
  const q = raw.map(c => ({ c, cap: c.err * eff / c.el + jit(c.id) })).filter(x => x.cap >= 20 && x.cap <= 150);
  if (!q.length) return { method: "teslamate-battery-health", efficiency_kwh_100km: r2(eff), efficiency_source: mode ? "derived" : "car", capacity_now_kwh: null, now_samples: 0,
    capacity_max_kwh: null, capacity_new_kwh: null, new_source: "max", health_pct: null, degradation_pct: null, cycles: null, energy_added_kwh: null, charges: 0, points: [], half_months: [], trend: null };
  const last = q.slice(-100), now = last.reduce((a, x) => a + x.cap, 0) / last.length, max = Math.max(...q.map(x => x.cap));
  const tot = db.charges.filter(c => c.added > 0.01), kwh = tot.reduce((a, c) => a + c.added, 0), ratio = now * 100 / max;
  const day = (ms: number) => tokyoDay(ms), byDay = new Map<string, typeof q>(), byHalf = new Map<string, typeof q>();
  for (const x of q) { const d = day(x.c.end); byDay.set(d, [...(byDay.get(d) ?? []), x]); const h = d.slice(0, 4) + d.slice(5, 7) + (Number(d.slice(8, 10)) <= 15 ? "1" : "2"); byHalf.set(h, [...(byHalf.get(h) ?? []), x]); }
  const avg = (v: number[]) => v.reduce((a, b) => a + b, 0) / v.length;
  const pct50 = (v: number[]) => { const s2 = [...v].sort((a, b) => a - b), i = (s2.length - 1) / 2, lo = Math.floor(i); return s2[lo] + (s2[Math.ceil(i)] - s2[lo]) * (i - lo); };
  const half_months = [...byHalf].map(([h, g]) => ({ period: h, odometer_km: Math.round(Math.min(...g.map(x => x.c.odometer))), capacity_kwh: r1(pct50(g.map(x => x.cap))), n: g.length }))
    .sort((a, b) => a.period.localeCompare(b.period));
  const trend = demoBatteryTrend(half_months, max);
  return { method: "teslamate-battery-health", efficiency_kwh_100km: r2(eff), efficiency_source: mode ? "derived" : "car", capacity_now_kwh: r2(now), now_samples: Math.min(100, last.length),
    capacity_max_kwh: r2(max), capacity_new_kwh: r2(max), new_source: "max", health_pct: r1(Math.min(100, ratio)), degradation_pct: r1(Math.max(0, 100 - ratio)),
    cycles: Math.floor(kwh / max), energy_added_kwh: r1(kwh), charges: tot.length,
    points: summary ? [] : [...byDay].map(([d, g]) => ({ date: d, odometer_km: r1(avg(g.map(x => x.c.odometer))), capacity_kwh: r2(avg(g.map(x => x.cap))) })),
    half_months: summary ? [] : half_months,
    trend };
}
/** Mirror of api `compute_battery_trend` so demo card/page match production numbers. */
function demoBatteryTrend(halves: { period: string; odometer_km: number | null; capacity_kwh: number }[], newKwh: number) {
  const spark = halves.slice(-12).map(h => r1(h.capacity_kwh));
  const empty = { enough_time: false, enough_odo: false, pct_per_10k_km: null as number | null, pct_per_year: null as number | null,
    no_measurable_degradation: false, projections: [] as { odometer_km: number; capacity_kwh: number; health_pct: number }[],
    spark, months_span: 0, km_span: 0, n_halves: halves.length };
  if (!(newKwh > 0) || halves.length < 4) return empty;
  const periodDay = (p: string) => {
    if (p.length < 7) return null;
    const y = Number(p.slice(0, 4)), m = Number(p.slice(4, 6)), day = p.endsWith("1") ? 8 : 23;
    if (!(m >= 1 && m <= 12)) return null;
    return y * 365.25 + (m - 1) * 30.4375 + day;
  };
  const fit = (xs: number[], ys: number[]) => {
    const n = xs.length; if (n < 2) return null;
    const mx = xs.reduce((a, b) => a + b, 0) / n, my = ys.reduce((a, b) => a + b, 0) / n;
    let sxy = 0, sxx = 0; for (let i = 0; i < n; i++) { sxy += (xs[i] - mx) * (ys[i] - my); sxx += (xs[i] - mx) ** 2; }
    if (Math.abs(sxx) < 1e-12) return null; const b = sxy / sxx; return { a: my - b * mx, b };
  };
  const tPairs = halves.map(h => ({ x: periodDay(h.period), y: h.capacity_kwh })).filter((p): p is { x: number; y: number } => p.x != null);
  const tXs = tPairs.map(p => p.x), tYs = tPairs.map(p => p.y);
  const monthsSpan = tXs.length >= 2 ? (Math.max(...tXs) - Math.min(...tXs)) / 30.4375 : 0;
  const enoughTime = tXs.length >= 4 && monthsSpan >= 3;
  let pctYear: number | null = null;
  if (enoughTime) { const f = fit(tXs, tYs); if (f) { const pct = f.b * 365.25 / newKwh * 100; pctYear = pct >= -0.05 ? 0 : r1(pct); } }
  const oPairs = halves.filter(h => h.odometer_km != null && h.odometer_km > 0).map(h => ({ x: h.odometer_km!, y: h.capacity_kwh }));
  const oXs = oPairs.map(p => p.x), oYs = oPairs.map(p => p.y);
  const odoMin = oXs.length ? Math.min(...oXs) : 0, odoMax = oXs.length ? Math.max(...oXs) : 0;
  const kmSpan = odoMax - odoMin;
  const enoughOdo = oXs.length >= 4 && kmSpan >= 5000;
  let pct10k: number | null = null; let fitOdo: { a: number; b: number } | null = null;
  if (enoughOdo) { const f = fit(oXs, oYs); if (f) { fitOdo = f; const pct = f.b * 10000 / newKwh * 100; pct10k = pct >= -0.05 ? 0 : r1(pct); } }
  let noMeas = false;
  if (pct10k != null && pctYear != null) noMeas = pct10k >= -0.05 && pctYear >= -0.05;
  else if (pct10k != null) noMeas = pct10k >= -0.05;
  else if (pctYear != null) noMeas = pctYear >= -0.05;
  const projections: { odometer_km: number; capacity_kwh: number; health_pct: number }[] = [];
  if (fitOdo) {
    for (const target of [100_000, 200_000]) {
      if (target <= odoMax + 1) continue;
      let cap = fitOdo.a + fitOdo.b * target;
      const lo = Math.max(newKwh * 0.5, 20);
      cap = Math.min(newKwh, Math.max(lo, cap));
      projections.push({ odometer_km: target, capacity_kwh: r1(cap), health_pct: r1(Math.min(100, cap / newKwh * 100)) });
    }
  }
  return { enough_time: enoughTime, enough_odo: enoughOdo, pct_per_10k_km: pct10k, pct_per_year: pctYear,
    no_measurable_degradation: noMeas, projections, spark, months_span: r1(monthsSpan), km_span: r1(kmSpan), n_halves: halves.length };
}

/** api_level 20 — year in review. Same drives/charges as report/stats/charging-costs (reportRows + costOf + kindOf + energy). */
function yearReview(q: URLSearchParams) {
  const tz = q.get("tz") || "UTC"; if (!validTz(tz)) return err(400, "unknown tz");
  const defCur = curParam(q.get("currency"));
  const nowY = Number(ym(db.now, tz).slice(0, 4));
  const year = Number(q.get("year") || nowY);
  if (!(year >= 2000 && year <= 2100)) return err(400, "year must be 2000–2100");
  if (year > nowY) return err(400, "year is in the future");
  const monthKeys = Array.from({ length: 12 }, (_, i) => `${year}-${String(i + 1).padStart(2, "0")}`);
  const isCurrent = year === nowY;
  const dataTo = isCurrent ? ym(db.now, tz) : `${year}-12`;
  const t0 = monthStart(`${year}-01`, tz);
  const t1 = monthStart(`${year + 1}-01`, tz);
  const { drives, charges } = reportRows(t0, t1, t0, tz);

  type MT = { distance_km: number; drive_count: number; drive_duration_min: number; energy_used_kwh: number;
    energy_added_kwh: number; charge_count: number; priced_kwh: number; costs: Money[]; home_kwh: number; supercharger_kwh: number; other_kwh: number };
  const empty = (): MT => ({ distance_km: 0, drive_count: 0, drive_duration_min: 0, energy_used_kwh: 0, energy_added_kwh: 0, charge_count: 0, priced_kwh: 0, costs: [], home_kwh: 0, supercharger_kwh: 0, other_kwh: 0 });
  const by = new Map(monthKeys.map(m => [m, empty()]));
  let longest: typeof drives[0] | null = null;
  const places = new Map<string, number>();
  const scPlaces = new Set<string>();

  for (const x of drives) {
    const month = x.day.slice(0, 7);
    const m = by.get(month); if (!m) continue;
    m.distance_km += x.d.distance;
    if (!isRepos(x.d)) m.drive_count += 1;
    m.drive_duration_min += x.d.duration_min;
    m.energy_used_kwh += Math.max(0, energy(x.d));
    if (!longest || x.d.distance > longest.d.distance) longest = x;
    const endName = place(x.d.ea, x.d.eg) || "—";
    if (endName !== "—" && !isRepos(x.d)) places.set(endName, (places.get(endName) ?? 0) + 1);
  }
  for (const x of charges) {
    const month = x.day.slice(0, 7);
    const m = by.get(month); if (!m) continue;
    const e = Math.max(0, x.c.added);
    m.energy_added_kwh += e; m.charge_count += 1;
    if (x.kind === "home") m.home_kwh += e;
    else if (x.kind === "supercharger") {
      m.supercharger_kwh += e;
      const nm = place(x.c.addr, x.c.geo);
      if (nm) scPlaces.add(nm);
    } else m.other_kwh += e;
    if (x.k.cost != null) { m.priced_kwh += e; addMoney(m.costs, x.k.currency ?? defCur, x.k.cost); }
  }

  const sum = empty();
  for (const m of by.values()) {
    sum.distance_km += m.distance_km; sum.drive_count += m.drive_count; sum.drive_duration_min += m.drive_duration_min;
    sum.energy_used_kwh += m.energy_used_kwh; sum.energy_added_kwh += m.energy_added_kwh; sum.charge_count += m.charge_count;
    sum.priced_kwh += m.priced_kwh;
    sum.home_kwh += m.home_kwh; sum.supercharger_kwh += m.supercharger_kwh; sum.other_kwh += m.other_kwh;
    for (const c of m.costs) addMoney(sum.costs, c.currency, c.amount);
  }
  const months = monthKeys.map(k => {
    const m = by.get(k)!;
    roundMoney(m.costs);
    return { month: k, distance_km: r1(m.distance_km), drive_count: m.drive_count, drive_duration_min: m.drive_duration_min,
      energy_used_kwh: r1(m.energy_used_kwh), energy_added_kwh: r1(m.energy_added_kwh), charge_count: m.charge_count, costs: m.costs };
  });
  const totDist = r1(sum.distance_km);
  const monthsSum = Math.round(months.reduce((a, m) => a + m.distance_km, 0) * 10) / 10;
  if (Math.abs(totDist - monthsSum) >= 0.05) {
    const i = months.map((m, idx) => m.distance_km > 0 ? idx : -1).filter(i => i >= 0).pop();
    if (i != null) months[i] = { ...months[i], distance_km: r1(months[i].distance_km + (totDist - monthsSum)) };
  }
  roundMoney(sum.costs);
  const totals = {
    distance_km: totDist, drive_count: sum.drive_count, drive_duration_min: sum.drive_duration_min,
    energy_used_kwh: r1(sum.energy_used_kwh),
    efficiency_wh_km: sum.distance_km > 1 ? r1(sum.energy_used_kwh * 1000 / sum.distance_km) : null,
    charge_count: sum.charge_count, energy_added_kwh: r1(sum.energy_added_kwh),
    priced_kwh: r1(sum.priced_kwh),
    costs: sum.costs,
    cost_per_kwh: sum.priced_kwh > 0 ? sum.costs.map(c => ({ currency: c.currency, amount: r2(c.amount / sum.priced_kwh) })) : [],
    cost_per_100km: sum.costs.map(c => ({ currency: c.currency, amount: r2(c.amount / Math.max(sum.distance_km, 1e-9) * 100) })).filter(c => sum.distance_km > 0),
    home_kwh: r1(sum.home_kwh), supercharger_kwh: r1(sum.supercharger_kwh), other_kwh: r1(sum.other_kwh),
  };
  const busiest = [...months].sort((a, b) => b.distance_km - a.distance_km)[0];
  const top = [...places.entries()].sort((a, b) => b[1] - a[1] || a[0].localeCompare(b[0])).slice(0, 5)
    .map(([name, visits]) => ({ name, visits }));
  let dataFrom: string | null = null;
  for (const m of months) if (m.drive_count || m.charge_count) { dataFrom = m.month; break; }
  const partial = (dataFrom != null && dataFrom > `${year}-01`) || (isCurrent && dataTo < `${year}-12`);
  const longestDrive = longest ? {
    id: longest.d.id, start_date: TS(longest.d.start),
    start_address: place(longest.d.sa, longest.d.sg), end_address: place(longest.d.ea, longest.d.eg),
    distance_km: r1(longest.d.distance), duration_min: longest.d.duration_min,
  } : null;
  let longestJourney: { id: number; name: string; start_date: string; end_date: string; start_address: string | null; end_address: string | null; distance_km: number; duration_min: number } | null = null;
  for (const j of st.journeys) {
    const ds = j.drive_ids.map(driveById).filter((d): d is DDrive => !!d);
    if (!ds.length) continue;
    const start = Math.min(...ds.map(d => d.start));
    if (start < t0 || start >= t1) continue;
    const dist = ds.reduce((a, d) => a + d.distance, 0);
    if (!longestJourney || dist > longestJourney.distance_km) {
      longestJourney = {
        id: j.id, name: j.name, start_date: TS(start), end_date: TS(Math.max(...ds.map(d => d.end))),
        start_address: place(ds[0].sa, ds[0].sg), end_address: place(ds[ds.length - 1].ea, ds[ds.length - 1].eg),
        distance_km: r1(dist), duration_min: ds.reduce((a, d) => a + d.duration_min, 0),
      };
    }
  }

  // Demo consistency: calendar year must not exceed lifetime / trailing-12m windows.
  const lifeKm = db.drives.reduce((s, d) => s + d.distance, 0);
  const lifeDrives = countDrives(db.drives);
  const lifeCharges = db.charges.length;
  const lifeKwh = db.charges.reduce((s, c) => s + c.added, 0);
  if (totals.distance_km > r1(lifeKm) + 0.15 || totals.drive_count > lifeDrives
    || totals.charge_count > lifeCharges || totals.energy_added_kwh > r1(lifeKwh) + 0.15) {
    console.warn("[demo year-review] inconsistency vs lifetime", { totals, lifeKm: r1(lifeKm), lifeDrives, lifeCharges, lifeKwh: r1(lifeKwh) });
  }

  return ok({
    year, timezone: tz, is_current: isCurrent, partial,
    data_from: dataFrom && dataFrom > `${year}-01` ? dataFrom : null,
    data_to: dataTo, totals, months,
    highlights: {
      longest_drive: longestDrive, longest_journey: longestJourney,
      busiest_month: busiest && busiest.distance_km > 0 ? { month: busiest.month, distance_km: busiest.distance_km } : null,
      top_destinations: top, superchargers_visited: scPlaces.size,
      charge_split: { home_kwh: totals.home_kwh, supercharger_kwh: totals.supercharger_kwh, other_kwh: totals.other_kwh },
    },
    yoy: null,
  });
}

/** Pure check used by Playwright / scripts: year ≤ lifetime, year ≤ trailing-12m charging-costs, month bar = this_month. */
export function demoConsistencySnapshot(tz = "Asia/Tokyo") {
  if (!db) initDemo();
  const lifeKm = r1(db.drives.reduce((s, d) => s + d.distance, 0));
  const lifeDrives = countDrives(db.drives);
  const lifeCharges = db.charges.length;
  const lifeKwh = r1(db.charges.reduce((s, c) => s + c.added, 0));
  const year = Number(ym(db.now, tz).slice(0, 4));
  const yrRes = yearReview(new URLSearchParams({ year: String(year), tz, currency: "JPY" }));
  const yrBody = (yrRes.body ?? {}) as {
    totals?: { distance_km: number; drive_count: number; charge_count: number; energy_added_kwh: number; costs: Money[]; efficiency_wh_km: number | null };
    months?: { month: string; distance_km: number }[];
  };
  const totals = yrBody.totals!;
  const yearCost = r2(totals.costs.reduce((s, c) => s + c.amount, 0));
  const curMonth = ym(db.now, tz);
  const novKm = yrBody.months?.find(m => m.month === curMonth)?.distance_km ?? 0;
  const statsRes = stats(new URLSearchParams({ tz, currency: "JPY" }));
  const stBody = (statsRes.body ?? {}) as { this_month?: { distance_km: number | null } };
  const thisMonthKm = r1(stBody.this_month?.distance_km ?? 0);
  const ccRes = chargingCosts(new URLSearchParams({ months: "12", tz, currency: "JPY" }));
  const cc = ((ccRes.body ?? {}) as { summary?: { charge_count: number; energy_added_kwh: number; costs: Money[] } }).summary!;
  const ccCost = r2(cc.costs.reduce((s, c) => s + c.amount, 0));
  const issues: string[] = [];
  if (totals.distance_km > lifeKm + 0.15) issues.push(`year km ${totals.distance_km} > life ${lifeKm}`);
  if (totals.drive_count > lifeDrives) issues.push(`year drives ${totals.drive_count} > life ${lifeDrives}`);
  if (totals.charge_count > lifeCharges) issues.push(`year charges ${totals.charge_count} > life ${lifeCharges}`);
  if (totals.energy_added_kwh > lifeKwh + 0.15) issues.push(`year kWh ${totals.energy_added_kwh} > life ${lifeKwh}`);
  if (totals.charge_count > cc.charge_count) issues.push(`year charges ${totals.charge_count} > 12m ${cc.charge_count}`);
  if (totals.energy_added_kwh > cc.energy_added_kwh + 0.15) issues.push(`year kWh ${totals.energy_added_kwh} > 12m ${cc.energy_added_kwh}`);
  if (yearCost > ccCost + 0.5) issues.push(`year cost ${yearCost} > 12m ${ccCost}`);
  if (Math.abs(novKm - thisMonthKm) >= 0.15) issues.push(`month bar ${novKm} != this_month ${thisMonthKm}`);
  for (const c of totals.costs) if (c.currency !== "JPY") issues.push(`unexpected currency ${c.currency}`);
  const tpmsAgree = checkTpmsRangeAgreement({ nowMs: db.now, tz, current: { ...TPMS_DEMO_CURRENT } });
  if (!tpmsAgree.ok) for (const i of tpmsAgree.issues) issues.push(`tpms: ${i}`);
  return {
    ok: issues.length === 0,
    issues,
    life: { km: lifeKm, drives: lifeDrives, charges: lifeCharges, kwh: lifeKwh },
    year: { km: totals.distance_km, drives: totals.drive_count, charges: totals.charge_count, kwh: totals.energy_added_kwh, cost: yearCost, eff: totals.efficiency_wh_km, costs: totals.costs },
    trailing12m: { charges: cc.charge_count, kwh: cc.energy_added_kwh, cost: ccCost },
    month: { key: curMonth, bar: novKm, thisMonth: thisMonthKm },
  };
}

// ----- journeys -----
function journeyRow(j: State["journeys"][0]) {
  const ds = j.drive_ids.map(driveById).filter((d): d is DDrive => !!d).sort((a, b) => a.start - b.start);
  const f = ds[0], l = ds[ds.length - 1];
  return { id: j.id, car_id: DEMO_CAR_ID, name: j.name, note: j.note, start_date: f ? TS(f.start) : null, end_date: l ? TS(Math.max(...ds.map(d => d.end))) : null,
    start_address: f ? place(f.sa, f.sg) : null, end_address: l ? place(l.ea, l.eg) : null, drive_count: countDrives(ds),
    distance_km: ds.length ? r1(ds.reduce((s, d) => s + d.distance, 0)) : null, duration_min: ds.length ? ds.reduce((s, d) => s + d.duration_min, 0) : null,
    energy_kwh: ds.length ? r1(ds.reduce((s, d) => s + energy(d), 0)) : null, _s0: f?.start ?? -Infinity };
}
function journeyList(q: URLSearchParams) {
  const limit = Math.min(500, Math.max(1, Number(q.get("limit") ?? 50) || 50)), offset = Math.max(0, Number(q.get("offset") ?? 0) || 0);
  const raw = (q.get("q") ?? "").trim().slice(0, 100);
  let rows = st.journeys.map(journeyRow);
  if (raw) {
    const needle = raw.toLowerCase();
    rows = rows.filter(j => {
      if (j.name.toLowerCase().includes(needle)) return true;
      if ((j.start_address ?? "").toLowerCase().includes(needle) || (j.end_address ?? "").toLowerCase().includes(needle)) return true;
      const orig = st.journeys.find(x => x.id === j.id);
      return !!orig?.drive_ids.some(id => {
        const d = driveById(id); if (!d) return false;
        const s = (place(d.sa, d.sg) ?? "").toLowerCase();
        const e = (place(d.ea, d.eg) ?? "").toLowerCase();
        return s.includes(needle) || e.includes(needle);
      });
    });
  }
  return ok(rows.sort((a, b) => b._s0 - a._s0 || b.id - a.id).slice(offset, offset + limit).map(({ _s0, ...r }) => { void _s0; return r; }));
}
function journeyDetail(id: number): Res {
  const j = st.journeys.find(x => x.id === id); if (!j) return err(404, "journey not found");
  const ds = j.drive_ids.map(driveById).filter((d): d is DDrive => !!d).sort((a, b) => a.start - b.start);
  const drives = ds.map(driveJson);
  const t0 = ds[0]?.start, t1 = ds.length ? ds[ds.length - 1].end : undefined;
  const charges = t0 != null && t1 != null ? db.charges.filter(c => c.start >= Math.floor(t0 / 1000) * 1000 && c.start <= t1).sort((a, b) => a.start - b.start).map(chargeJson) : [];
  const candidates = t0 != null && t1 != null ? db.drives.filter(d => d.start >= t0 - 864e5 && d.start <= t1 + 864e5 && !j.drive_ids.includes(d.id)).sort((a, b) => a.start - b.start).map(driveJson) : [];
  const sm = { start_date: drives[0]?.start_date ?? null, end_date: drives[drives.length - 1]?.end_date ?? null, start_address: drives[0]?.start_address ?? null, end_address: drives[drives.length - 1]?.end_address ?? null,
    distance_km: 0, driving_min: 0, stop_min: 0, elapsed_min: ds.length ? Math.floor((Math.floor(ds[ds.length - 1].end / 1000) - Math.floor(ds[0].start / 1000)) / 60) : 0, energy_used_kwh: 0, charged_kwh: 0, charge_count: 0,
    costs: [] as { currency: string | null; amount: number }[], efficiency_wh_km: null as number | null, speed_max: null as number | null };
  for (const d of drives) { sm.distance_km += d.distance_km; sm.driving_min += d.duration_min; sm.energy_used_kwh += Math.max(0, d.energy_kwh); sm.speed_max = Math.max(sm.speed_max ?? 0, d.speed_max); }
  sm.stop_min = Math.max(0, sm.elapsed_min - sm.driving_min);
  for (const c of charges) { sm.charged_kwh += c.charge_energy_added; sm.charge_count++; if (c.cost != null) { const cur = c.currency ?? c.default_currency ?? null; const m = sm.costs.find(x => x.currency === cur); if (m) m.amount += c.cost; else sm.costs.push({ currency: cur, amount: c.cost }); } }
  roundMoney(sm.costs);
  sm.efficiency_wh_km = sm.distance_km > 0 ? r1(sm.energy_used_kwh * 1000 / sm.distance_km) : null;
  sm.distance_km = r1(sm.distance_km); sm.energy_used_kwh = r1(sm.energy_used_kwh); sm.charged_kwh = r1(sm.charged_kwh);
  const ep = (s: string) => Math.floor(Date.parse(s) / 1000);
  const main = drives.filter(d => d.reposition_of == null);   // a re-park is not a stop
  const stops = main.slice(1).map((b, i) => { const a = main[i]; const ta = ep(a.end_date), tb = ep(b.start_date);
    const ch = charges.filter(c => { const t = ep(c.start_date); return t >= ta - 120 && t <= tb; });
    return { after_drive_id: a.id, before_drive_id: b.id, start_date: a.end_date, end_date: b.start_date, duration_min: Math.max(0, Math.floor((tb - ta) / 60)), address: a.end_address,
      lat: a.end_lat, lng: a.end_lng, charge_ids: ch.map(c => c.id), charged_kwh: r1(ch.reduce((s, c) => s + c.charge_energy_added, 0)) }; });
  return ok({ id: j.id, car_id: DEMO_CAR_ID, name: j.name, note: j.note, has_cover: !!j.cover, summary: sm, drives, charges, stops, candidates });
}
function cleanName(n: unknown) { const s = typeof n === "string" ? n.trim() : ""; return s && [...s].length <= 200 ? s : null; }
/** trimmed note, "" → null; `false` when longer than `max` characters (journeys 2000, costs 500, like the API) */
function cleanNote(n: unknown, max: number): string | null | false { const s = typeof n === "string" ? n.trim() : ""; return [...s].length > max ? false : s || null; }
/** like check_drives() in api/src/journey.rs: de-duplicate first, then 1-500 / exist / not taken. Returns the unique ids. */
function checkDrives(ids: unknown, own: number | null): Res | number[] {
  const u = Array.isArray(ids) ? [...new Set(ids.map(Number))] : [];
  if (!u.length || u.length > 500) return err(400, "drive_ids must contain 1-500 drives");
  if (u.some(i => !driveById(i))) return err(404, "some drives were not found");
  const taken = u.filter(i => { const j = journeyOf(i); return j && j.id !== own; });
  if (taken.length) return { status: 409, body: { error: "some drives already belong to another journey", drive_ids: taken } };
  return u;
}
function suggestions(q: URLSearchParams) {
  const gap = Math.min(1440, Math.max(1, Number(q.get("gap_min") ?? 60) || 60)) * 60, cgap = Math.min(1440, Math.max(1, Number(q.get("charge_gap_min") ?? 120) || 120)) * 60;
  const limit = Math.min(50, Math.max(1, Number(q.get("limit") ?? 10) || 10));
  const ds = [...db.drives].sort(byStartDesc).slice(0, 400).reverse().map(driveJson);
  const ep = (s: string | null) => s ? Math.floor(Date.parse(s) / 1000) : 0;
  const cs = db.charges.map(c => Math.floor(c.start / 1000));
  const between = (a: number, b: number) => cs.filter(t => t >= a - 120 && t <= b).length;
  const groups: [number[], number][] = []; let cur: number[] = [], cc = 0;
  for (let i = 0; i < ds.length; i++) {
    if (ds[i].journey_id != null || st.dismissed.includes(ds[i].id)) { if (cur.length > 1) groups.push([cur, cc]); cur = []; cc = 0; continue; }
    if (cur.length) { const last = cur[cur.length - 1], a = ep(ds[last].end_date), b = ep(ds[i].start_date), n = between(a, b);
      const span = ep(ds[i].end_date) - ep(ds[cur[0]].start_date) <= 3 * 86400;
      if (span && ((b - a) < gap || (n > 0 && (b - a) < cgap))) { cur.push(i); cc += n; continue; }
      if (cur.length > 1) groups.push([cur, cc]); }
    cur = [i]; cc = 0;
  }
  if (cur.length > 1) groups.push([cur, cc]);
  return ok(groups.reverse().slice(0, limit).map(([g, n]) => { const xs = g.map(i => ds[i]), f = xs[0], l = xs[xs.length - 1];
    const o: [number, number] = [f.start_lat, f.start_lng];
    const far = xs.reduce<{ d: number; x: typeof f } | null>((b, x) => { const d = hav(o, [x.end_lat, x.end_lng]); return !b || d > b.d ? { d, x } : b; }, null);
    const round = hav(o, [l.end_lat, l.end_lng]) < 1;
    return { drive_ids: xs.map(x => x.id), name: `${f.start_address ?? "?"} → ${(far ? far.x.end_address : l.end_address) ?? "?"}${round ? "（往返）" : ""}`, start_date: f.start_date, end_date: l.end_date,
      start_address: f.start_address, end_address: l.end_address, distance_km: r1(xs.reduce((s, x) => s + x.distance_km, 0)), duration_min: xs.reduce((s, x) => s + x.duration_min, 0), charge_count: n }; }));
}
function journeyPath(id: number) {
  const j = st.journeys.find(x => x.id === id); if (!j) return err(404, "journey not found");
  const rows = j.drive_ids.map(driveById).filter((d): d is DDrive => !!d).flatMap(d => d.pos).sort((a, b) => a.date - b.date);
  const total = rows.length, step = Math.max(1, Math.ceil(total / 3000)); let km = 0; const out = [];
  for (let i = 0; i < total; i++) { const p = rows[i]; const same = i > 0 && rows[i - 1].drive_id === p.drive_id;
    if (same) km += hav([rows[i - 1].lat, rows[i - 1].lng], [p.lat, p.lng]);
    const edge = !same || i + 1 === total || rows[i + 1].drive_id !== p.drive_id;
    if (edge || i % step === 0) out.push({ drive_id: p.drive_id, lat: p.lat, lng: p.lng, speed: p.speed, elevation: p.elevation, km: r2(km) }); }
  return ok({ points: out, total_points: total, downsampled: step > 1 });
}
function weather(id: number) {
  const j = st.journeys.find(x => x.id === id); if (!j) return ok({ drives: [], partial: false, attribution: "Demo data (synthetic weather)" });
  const ds = j.drive_ids.map(driveById).filter((d): d is DDrive => !!d).sort((a, b) => a.start - b.start);
  return ok({ drives: ds.map(d => ({ drive_id: d.id, temp_c: r1(climate(Math.floor(d.start / 3600e3) * 3600e3) - d.pos[0].elevation! * 0.0065 + ((d.id % 7) - 3) * 0.3), precip_mm: d.precip,
    source: db.now - d.start < 4 * 864e5 ? "forecast" : "archive" })), partial: false, attribution: "Demo data (synthetic weather, no Open-Meteo request)" });
}
function speedBands(id: number) {
  const j = st.journeys.find(x => x.id === id); if (!j || !j.drive_ids.length) return ok({ bands: [], method: "none" });
  const dist = [0, 0, 0], en = [0, 0, 0], dur = [0, 0, 0]; let measured = 0;
  for (const d of j.drive_ids.map(driveById).filter((d): d is DDrive => !!d)) {
    const segs: { b: number; km: number; kwh: number; dt: number }[] = [];
    for (let i = 1; i < d.pos.length; i++) { const p = d.pos[i], q = d.pos[i - 1]; const dt = (p.date - q.date) / 1000; if (dt >= 600) continue;
      const v = ((p.speed ?? q.speed ?? 0) + (q.speed ?? p.speed ?? 0)) / 2; const km = hav([q.lat, q.lng], [p.lat, p.lng]);
      segs.push({ b: v < 40 ? 0 : v <= 80 ? 1 : 2, km, kwh: p.power != null && q.power != null ? (p.power + q.power) / 2 * dt / 3600 : 0, dt }); }
    const te = Math.max(0, energy(d)), sum = segs.reduce((s, x) => s + x.kwh, 0), segkm = segs.reduce((s, x) => s + x.km, 0); measured += segkm;
    const scale = te > 0 && sum > 0 ? te / sum : 1, dscale = d.distance > 0 && segkm > 0 ? d.distance / segkm : 1;
    for (const s of segs) { dist[s.b] += s.km * dscale; en[s.b] += s.kwh * scale; dur[s.b] += s.dt; }
  }
  const tot = dist.reduce((a, b) => a + b, 0); const names = [["city", "市区"], ["suburb", "郊外"], ["highway", "高速"]];
  return ok({ bands: [0, 1, 2].map(b => ({ key: names[b][0], label: names[b][1], distance_km: r1(dist[b]), energy_kwh: r2(en[b]), wh_km: dist[b] >= 0.5 ? Math.round(en[b] * 1000 / dist[b]) : null,
    duration_min: r1(dur[b] / 60), share: tot > 0 ? Math.round(dist[b] / tot * 1000) / 10 : 0 })), method: tot > 0 && measured / tot > 0.5 ? "power" : "distance", thresholds_kmh: [40, 80] });
}



function chargingCosts(q: URLSearchParams) {
  const tz = q.get("tz") || "UTC"; if (!validTz(tz)) return err(400, "unknown tz");
  const nMonths = Math.min(24, Math.max(1, Number(q.get("months") || 12) || 12));
  const defCur = curParam(q.get("currency"));
  const toMonth = ym(db.now, tz);
  const months = Array.from({ length: nMonths }, (_, i) => shiftM(toMonth, i - (nMonths - 1)));
  const fromMonth = months[0];
  const t0 = monthStart(fromMonth, tz), t1 = monthStart(shiftM(toMonth, 1), tz);
  const { drives, charges } = reportRows(t0, t1, t0, tz);
  const rate = (amount: number, div: number) => div > 0 ? r2(amount / div) : null;
  const per100 = (amount: number, km: number) => km > 0 ? r2(amount / km * 100) : null;
  const moneyList = (map: Map<string, number>) => [...map.entries()].sort((a, b) => a[0].localeCompare(b[0])).map(([currency, amount]) => ({ currency, amount: r2(amount) }));
  const rateList = (map: Map<string, number>, div: number) => moneyList(map).flatMap(m => { const a = rate(m.amount, div); return a == null ? [] : [{ currency: m.currency, amount: a }]; });
  const per100List = (map: Map<string, number>, km: number) => moneyList(map).flatMap(m => { const a = per100(m.amount, km); return a == null ? [] : [{ currency: m.currency, amount: a }]; });

  const byDist = new Map(months.map(m => [m, 0]));
  for (const x of drives) { const m = x.day.slice(0, 7); if (byDist.has(m)) byDist.set(m, (byDist.get(m) ?? 0) + x.d.distance); }
  const split = new Map(["home", "supercharger", "other"].map(k => [k, { count: 0, energy: 0, costs: new Map<string, number>(), pricedE: 0 }]));
  const byMonth = new Map(months.map(m => [m, { energy: 0, charge_count: 0, priced_count: 0, priced_kwh: 0, costs: new Map<string, number>() }]));
  let energy = 0, charge_count = 0, priced_count = 0, priced_kwh = 0;
  const totals = new Map<string, number>();
  for (const x of charges) {
    const m = x.day.slice(0, 7); const agg = byMonth.get(m); if (!agg) continue;
    const e = Math.max(0, x.c.added); energy += e; charge_count++; agg.energy += e; agg.charge_count++;
    const b = split.get(x.kind)!; b.count++; b.energy += e;
    if (x.k.cost != null) {
      const cur = x.k.currency ?? defCur;
      priced_count++; priced_kwh += e; agg.priced_count++; agg.priced_kwh += e; b.pricedE += e;
      totals.set(cur, (totals.get(cur) ?? 0) + x.k.cost);
      agg.costs.set(cur, (agg.costs.get(cur) ?? 0) + x.k.cost);
      b.costs.set(cur, (b.costs.get(cur) ?? 0) + x.k.cost);
    }
  }
  const distance = [...byDist.values()].reduce((a, b) => a + b, 0);
  const coverage = energy > 0 ? r1(priced_kwh / energy * 100) : null;
  return ok({
    months: nMonths, timezone: tz, from_month: fromMonth, to_month: toMonth,
    summary: {
      distance_km: r1(distance), energy_added_kwh: r1(energy), charge_count, priced_count, priced_kwh: r1(priced_kwh),
      costs: moneyList(totals), cost_per_kwh: rateList(totals, priced_kwh), cost_per_100km: per100List(totals, distance),
      coverage_pct: coverage,
    },
    split: ["home", "supercharger", "other"].map(kind => {
      const b = split.get(kind)!;
      return { kind, count: b.count, energy_kwh: r1(b.energy), costs: moneyList(b.costs), cost_per_kwh: rateList(b.costs, b.pricedE) };
    }),
    monthly: months.map(month => {
      const m = byMonth.get(month)!; const dist = byDist.get(month) ?? 0;
      return { month, distance_km: r1(dist), energy_added_kwh: r1(m.energy), charge_count: m.charge_count, priced_count: m.priced_count,
        costs: moneyList(m.costs), cost_per_kwh: rateList(m.costs, m.priced_kwh), cost_per_100km: per100List(m.costs, dist) };
    }),
  });
}



function tpmsHistory(q: URLSearchParams) {
  const tz = q.get("tz") || "UTC"; if (!validTz(tz)) return err(400, "unknown tz");
  const raw = Number(q.get("days") || 30);
  const st = status() as { tpms: { date: string; fl: number; fr: number; rl: number; rr: number } };
  const cur = { ...st.tpms };
  const built = buildTpmsDemoHistory({ days: raw, tz, nowMs: db.now, current: { fl: cur.fl, fr: cur.fr, rl: cur.rl, rr: cur.rr } });
  const TSISO = (ms: number) => TS(ms);
  const series = built.series.map((b: { tMs: number; fl_avg: number; fr_avg: number; rl_avg: number; rr_avg: number; fl_min: number; fr_min: number; rl_min: number; rr_min: number; outside_temp_avg: number; n: number }) => ({
    t: TSISO(b.tMs),
    fl_avg: b.fl_avg, fr_avg: b.fr_avg, rl_avg: b.rl_avg, rr_avg: b.rr_avg,
    fl_min: b.fl_min, fr_min: b.fr_min, rl_min: b.rl_min, rr_min: b.rr_min,
    outside_temp_avg: b.outside_temp_avg,
    n: b.n,
  }));
  return ok({
    days: built.days, timezone: tz, from: TSISO(built.t0), to: TSISO(built.t1),
    bucket: built.bucket, unit: "bar", current: cur, series,
  });
}


/** api_level 28 — energy by outside temperature; same rules as api/src/temperature.rs (5 °C bands, ≥ 2 km, 15–25 °C reference). */
function temperature(q: URLSearchParams) {
  const raw = Number(q.get("months") ?? 12);
  const months = Number.isFinite(raw) && raw <= 0 ? null : Math.min(120, Math.max(1, Math.round(raw) || 12));
  const from = months == null ? null : (() => { const d = new Date(db.now); d.setUTCMonth(d.getUTCMonth() - months); return d.getTime(); })();
  const inWin = db.drives.filter(d => from == null || d.start >= from);
  const used = inWin.filter(d => d.distance >= 2 && Number.isFinite(d.temp));
  // demo cabin: heated a little below the set point in the cold, cooled a little above it in the heat (fictional)
  const cabin = (t: number) => r1(t < 10 ? 20 + t * 0.05 : t > 28 ? 22 + (t - 28) * 0.2 : 21.5);
  type Agg = { n: number; km: number; kwh: number; inS: number };
  const add = (a: Agg, d: DDrive) => { a.n++; a.km += d.distance; a.kwh += energy(d); a.inS += cabin(d.temp); };
  const low = (a: Agg) => a.n < 3 || a.km < 30;
  const wh = (a: Agg) => a.km > 0 ? a.kwh * 1000 / a.km : null;
  const bands = new Map<number, Agg>(); const rf: Agg = { n: 0, km: 0, kwh: 0, inS: 0 }, tot: Agg = { n: 0, km: 0, kwh: 0, inS: 0 };
  for (const d of used) {
    const lo = Math.floor(d.temp / 5) * 5;
    if (!bands.has(lo)) bands.set(lo, { n: 0, km: 0, kwh: 0, inS: 0 });
    add(bands.get(lo)!, d); add(tot, d);
    if (d.temp >= 15 && d.temp < 25) add(rf, d);
  }
  const refWh = low(rf) ? null : wh(rf);
  const bandRows = [...bands.entries()].sort((a, b) => a[0] - b[0]).map(([lo, a]) => {
    const w = wh(a);
    return { min: lo, max: lo + 5, drive_count: a.n, distance_km: r1(a.km), energy_kwh: r1(a.kwh), wh_km: w == null ? null : r1(w),
      inside_temp_avg: a.n ? r1(a.inS / a.n) : null,
      diff_pct: refWh != null && w != null && !low(a) && refWh > 0 ? r1((w / refWh - 1) * 100) : null, low_data: low(a) };
  });
  const tw = wh(tot), rw = wh(rf);
  return ok({
    reference: { min: 15, max: 25, drive_count: rf.n, distance_km: r1(rf.km), wh_km: rw == null ? null : r1(rw), low_data: low(rf) },
    bands: bandRows,
    total: { drive_count: tot.n, distance_km: r1(tot.km), energy_kwh: r1(tot.kwh), wh_km: tw == null ? null : r1(tw) },
    months, from: from == null ? null : new Date(from).toISOString().replace(/\.\d{3}Z$/, "Z"), min_distance_km: 2, skipped: inWin.length - used.length,
  });
}

function vampire(q: URLSearchParams) {
  const days = Math.min(90, Math.max(1, Number(q.get("days") || 30) || 30));
  const tz = q.get("tz") || "UTC"; if (!validTz(tz)) return err(400, "unknown tz");
  const from = db.now - days * 864e5;
  // Full rated ≈ 440 km. Seeds mix clear SoC drops with a flat-SoC / small-range case (shows <0.1% or 0.x%).
  const FULL = 440;
  const seeds: { hAgo: number; hours: number; rangeLost: number; soc: number; flatSoc?: boolean; ongoing?: boolean }[] = [
    { hAgo: 0, hours: 12, rangeLost: 4.4, soc: 70, ongoing: true },           // −1.0%
    { hAgo: 30, hours: 18, rangeLost: 4.4, soc: 72 },                           // −1.0%
    { hAgo: 72, hours: 24, rangeLost: 2.8, soc: 71, flatSoc: true },            // SoC 71→71, −0.6% via range
    { hAgo: 120, hours: 16, rangeLost: 4.4, soc: 60 },                          // −1.0%
    { hAgo: 190, hours: 54, rangeLost: 13.2, soc: 78 },                         // −3.0%
    { hAgo: 270, hours: 20, rangeLost: 0.2, soc: 55, flatSoc: true },           // tiny → rounds to 0.0, UI "<0.1%"
  ];
  const periods = [];
  for (const s of seeds) {
    const endMs = db.now - s.hAgo * 3600e3;
    const startMs = endMs - s.hours * 3600e3;
    if (endMs < from) continue;
    const startRated = r1(s.soc / 100 * FULL);
    const endRated = r1(startRated - s.rangeLost);
    const endSoc = s.flatSoc ? s.soc : Math.max(1, Math.round(endRated / FULL * 100));
    const pct = r1(s.rangeLost / FULL * 100);
    periods.push({
      start: TS(startMs), end: TS(endMs), duration_hours: r1(s.hours),
      start_soc: s.soc, end_soc: endSoc, soc_lost: pct,
      start_rated_km: startRated, end_rated_km: endRated, range_lost_km: r1(s.rangeLost),
      ongoing: !!s.ongoing, after_drive_id: null, before_drive_id: null,
    });
  }
  const parked = periods.reduce((s, x) => s + x.duration_hours, 0);
  const soc = r1(periods.reduce((s, x) => s + (x.soc_lost ?? 0), 0));
  const range = periods.reduce((s, x) => s + (x.range_lost_km ?? 0), 0);
  const parkedDays = parked > 0 ? parked / 24 : 0;
  return ok({
    days, timezone: tz, from: TS(from),
    summary: {
      parked_hours: r1(parked),
      soc_lost_pct: periods.length ? soc : null,
      range_lost_km: periods.length ? r1(range) : null,
      avg_soc_per_day: parkedDays > 0 ? r1(soc / parkedDays) : null,
      avg_range_km_per_day: parkedDays > 0 ? r1(range / parkedDays) : null,
      period_count: periods.length,
    },
    periods,
  });
}

// ---------------- day timeline (api_level 23), same rules as api/src/timeline.rs ----------------
type TSeg = { start: number; end: number; kind: string; detail: Record<string, unknown> | null };
function overlaySeg(base: TSeg[], a: TSeg): TSeg[] {
  const out: TSeg[] = [];
  for (const s of base) {
    if (s.end <= a.start || s.start >= a.end) { out.push(s); continue; }
    if (s.start < a.start) out.push({ ...s, end: a.start });
    if (s.end > a.end) out.push({ ...s, start: a.end });
  }
  out.push(a);
  return out.sort((x, y) => x.start - y.start || x.end - y.end);
}
function timeline(q: URLSearchParams) {
  const tz = q.get("tz") || "UTC"; if (!validTz(tz)) return err(400, "unknown tz");
  const raw = q.get("date");
  let day = raw ?? ymd(db.now, tz);
  if (!/^\d{4}-\d{2}-\d{2}$/.test(day)) return err(400, "date must be YYYY-MM-DD");
  const [y, m, d] = day.split("-").map(Number);
  const check = new Date(Date.UTC(y, m - 1, d));
  if (check.getUTCFullYear() !== y || check.getUTCMonth() !== m - 1 || check.getUTCDate() !== d) return err(400, "date must be YYYY-MM-DD");
  day = `${y}-${String(m).padStart(2, "0")}-${String(d).padStart(2, "0")}`;
  const next = new Date(Date.UTC(y, m - 1, d + 1));
  const w0 = zoned(y, m, d, tz), dayEnd = zoned(next.getUTCFullYear(), next.getUTCMonth() + 1, next.getUTCDate(), tz);
  const w1 = Math.min(dayEnd, db.now);
  const MIN = 60e3;
  let segs: TSeg[] = [];
  let nDrives = 0, nCharges = 0;
  if (w1 > w0) {
    const first = Math.min(...db.drives.map(x => x.start));
    // The demo car sleeps when parked: awake 5 min before a drive and 25 min after a drive or charge (as on Home),
    // a short nightly wake-up around 03:00, and a 40-minute "offline" spell on some afternoons.
    let st: TSeg[] = [{ start: Math.max(w0, first), end: w1, kind: "asleep", detail: null }];
    const awake = (a: number, b: number) => { if (b > w0 && a < w1) st = overlaySeg(st, { start: Math.max(a, w0), end: Math.min(b, w1), kind: "online", detail: null }); };
    for (let k = -1; k <= 1; k++) {
      const t3 = zoned(y, m, d + k, tz) + 3 * 3600e3 + ((d + k) % 3) * 7 * MIN;
      awake(t3, t3 + 12 * MIN);
      if ((d + k) % 4 === 1) {
        const off = zoned(y, m, d + k, tz) + 14 * 3600e3;
        if (off + 40 * MIN > w0 && off < w1) st = overlaySeg(st, { start: Math.max(off, w0), end: Math.min(off + 40 * MIN, w1), kind: "offline", detail: null });
      }
    }
    for (const x of db.drives) awake(x.start - 5 * MIN, x.end + 25 * MIN);
    for (const c of db.charges) awake(c.start - 2 * MIN, c.end + 25 * MIN);
    // gaps before the demo history starts are "unknown"
    if (first > w0) st = overlaySeg(st, { start: w0, end: Math.min(first, w1), kind: "unknown", detail: null });
    const acts: TSeg[] = [];
    for (const c of db.charges) if (c.end > w0 && c.start < w1) {
      nCharges++;
      acts.push({ start: c.start, end: c.end, kind: "charge", detail: { charge_id: c.id, start_date: TS(c.start), end_date: TS(c.end), energy_kwh: r2(c.added),
        address: place(c.addr, c.geo), start_soc: c.sl, end_soc: c.el, ongoing: false } });
    }
    for (const x of db.drives) if (x.end > w0 && x.start < w1) {
      nDrives++;
      acts.push({ start: x.start, end: x.end, kind: "drive", detail: { drive_id: x.id, start_date: TS(x.start), end_date: TS(x.end), distance_km: r1(x.distance),
        start_address: place(x.sa, x.sg), end_address: place(x.ea, x.eg), start_soc: x.pos[0].battery_level, end_soc: x.pos[x.pos.length - 1].battery_level, ongoing: false } });
    }
    for (const a of acts.sort((p, r) => Number(p.kind === "drive") - Number(r.kind === "drive") || p.start - r.start))
      st = overlaySeg(st, { ...a, start: Math.max(a.start, w0), end: Math.min(a.end, w1) });
    for (const s of st) {
      const last = segs[segs.length - 1];
      if (last && last.kind === s.kind && last.end === s.start && !last.detail && !s.detail) last.end = s.end; else segs.push({ ...s });
    }
    segs = segs.filter(s => s.end > s.start);
  }
  const kinds = ["drive", "charge", "online", "asleep", "offline", "unknown"];
  const minutes = Object.fromEntries(kinds.map(k => [k, Math.round(segs.filter(s => s.kind === k).reduce((n, s) => n + s.end - s.start, 0) / MIN)]));
  let wakeups = 0;
  for (let i = 1; i < segs.length; i++) if (segs[i - 1].kind === "asleep" && ["online", "drive", "charge"].includes(segs[i].kind)) wakeups++;
  return ok({
    date: day, timezone: tz, from: TS(w0), to: TS(dayEnd), until: TS(Math.max(w0, w1)),
    summary: { minutes, wakeups, drives: nDrives, charges: nCharges },
    segments: segs.map(s => ({ kind: s.kind, start: TS(s.start), end: TS(s.end), minutes: Math.round((s.end - s.start) / MIN), ...(s.detail ?? {}) })),
  });
}

// ---------------- frequent places (api_level 24/25), same rules as api/src/places.rs ----------------
// one place = one place key (alias → geofence → address); re-parks are not arrivals, a stay runs to the next real departure
function places(q: URLSearchParams) {
  const sort = q.get("sort") ?? "visits";
  if (!["visits", "stay", "charges"].includes(sort)) return err(400, "sort must be visits, stay or charges");
  const rawDays = q.get("days"), days = rawDays == null ? null : Number(rawDays);
  if (days != null && !(Number.isInteger(days) && days >= 1 && days <= 36500)) return err(400, "days must be 1-36500");
  const limit = Math.min(200, Math.max(1, Number(q.get("limit") ?? 50) || 50));
  const only = q.get("address_id") == null ? null : Number(q.get("address_id"));
  const v27 = DEMO_API_LEVEL >= 27, withHidden = only != null || q.get("include_hidden") === "true";
  const since = days == null ? -Infinity : db.now - days * 86400e3;
  type P = { key: string; aid: number; aids: Set<number>; arrivals: number; stay: number; stays: number; charges: number; kwh: number; first: number; last: number; lastArr: number;
    lastCh: number; geo: number | null; lat: number | null; lng: number | null };
  const by = new Map<string, P>();
  const get = (key: string, aid: number) => { let x = by.get(key); if (!x) by.set(key, x = { key, aid, aids: new Set(), arrivals: 0, stay: 0, stays: 0, charges: 0, kwh: 0,
    first: Infinity, last: -Infinity, lastArr: -Infinity, lastCh: -Infinity, geo: null, lat: null, lng: null }); x.aids.add(aid); return x; };
  const all = [...db.drives].sort((a, b) => a.start - b.start || a.id - b.id);
  const real = all.filter(d => !isRepos(d));
  for (const d of all) if (isRepos(d) && d.end >= since) get(placeKey(d.ea, d.eg)!, d.ea);   // re-park addresses belong to the place
  real.forEach((d, i) => {
    if (d.end < since) return;
    const x = get(placeKey(d.ea, d.eg)!, d.ea), next = real[i + 1];
    x.arrivals++;
    if (next && next.start > d.end) { x.stay += (next.start - d.end) / 60e3; x.stays++; }
    x.first = Math.min(x.first, d.end); x.last = Math.max(x.last, d.end);
    if (d.end > x.lastArr) { const e = d.pos[d.pos.length - 1]; x.lastArr = d.end; x.aid = d.ea; x.geo = d.eg; x.lat = e.lat; x.lng = e.lng; }
  });
  for (const c of db.charges) {
    if (c.start < since) continue;
    const x = get(placeKey(c.addr, c.geo)!, c.addr);
    x.charges++; x.kwh += c.added;
    x.first = Math.min(x.first, c.start); x.last = Math.max(x.last, c.start);
    if (x.lastArr === -Infinity && c.start > x.lastCh) { x.lastCh = c.start; x.aid = c.addr; x.geo = c.geo; x.lat = c.lat; x.lng = c.lng; }
  }
  const rows = [...by.values()].filter(x => (x.arrivals > 0 || x.charges > 0) && (only == null || x.aids.has(only))).map(x => ({ ...x, stay: Math.floor(x.stay) }));
  const key: Record<string, (a: P, b: P) => number> = {
    visits: (a, b) => b.arrivals - a.arrivals || b.stay - a.stay,
    stay: (a, b) => b.stay - a.stay || b.arrivals - a.arrivals,
    charges: (a, b) => b.charges - a.charges || b.kwh - a.kwh,
  };
  rows.sort((a, b) => key[sort](a, b) || b.last - a.last || a.aid - b.aid);
  // api_level 27, as places.rs: hidden = any address hidden; home = a `home` category, else the inferred home address
  const hid = new Set(st.hiddenPlaces ?? []), cats = Object.entries(st.categories);
  const anyHome = cats.some(([, c]) => c.category === "home"), inferred = homeAddr(db.now);
  const isHidden = (x: P) => [...x.aids].some(a => hid.has(a));
  const isHome = (x: P) => anyHome ? [...x.aids].some(a => st.categories[a]?.category === "home")
    : inferred != null && x.aids.has(inferred) && ![...x.aids].some(a => st.categories[a]);
  const hiddenN = v27 ? rows.filter(isHidden).length : 0;
  const listed = v27 && !withHidden ? rows.filter(x => !isHidden(x)) : rows;
  return ok({ days, sort, total: listed.length, ...(v27 ? { hidden: hiddenN } : {}), places: listed.slice(0, limit).map(x => ({
    ...(v27 ? { hidden: isHidden(x), home: isHome(x) } : {}),
    address_id: x.aid, address_ids: [...x.aids].sort((a, b) => a - b), name: place(x.aid, x.geo), alias: aliasOf(x.aid), geofence: geo(x.geo)?.name ?? null, city: addr(x.aid)?.city ?? null,
    lat: x.lat, lng: x.lng, arrivals: x.arrivals, stay_min: x.stay, avg_stay_min: x.stays ? Math.floor(x.stay / x.stays) : null,
    charges: x.charges, energy_kwh: r1(x.kwh), first_visit: TS(x.first), last_visit: TS(x.last) })) });
}

/** GET/PUT /api/settings (api_level 25): shared re-park thresholds, kept in the demo state; `mcp` switch since 26 */
function settings(M: string, B: Record<string, unknown>): Res {
  const body = () => ({ reposition: reposCfg(), available: true, ...(DEMO_API_LEVEL >= 26 ? { mcp: { enabled: mcpOn(), locked: false } } : {}),
    defaults: { reposition: REPOS_DEFAULT } });
  if (M === "GET") return ok(body());
  if (M === "PUT") {
    const r = B.reposition as { minutes?: unknown; km?: unknown } | undefined;
    if (r != null) {
      const minutes = Number(r.minutes), km = Number(r.km);
      if (!Number.isInteger(minutes) || minutes < 0 || minutes > 60) return err(400, "reposition.minutes must be 0-60");
      if (!Number.isFinite(km) || km < 0.1 || km > 5) return err(400, "reposition.km must be 0.1-5");
      st.reposition = { minutes, km: r1(km) }; commit();
    }
    const m = B.mcp as { enabled?: unknown } | undefined;
    if (m != null && DEMO_API_LEVEL >= 26) {
      if (typeof m.enabled !== "boolean") return err(400, "mcp.enabled must be a boolean");
      st.mcp = m.enabled; commit();
    }
    return ok(body());
  }
  return err(405, "method not allowed");
}

/** `address_ids=1,2` (api_level 25); null when absent */
const idList = (q: URLSearchParams) => { const r = q.get("address_ids"); return r == null || !r.trim() ? null : new Set(r.split(",").map(x => Number(x.trim())).filter(Number.isInteger)); };

// ---------------- router ----------------
export function handle(method: string, url: string, body: unknown): Res {
  if (!db) initDemo();
  const u = new URL(url, "https://demo.invalid"); const p = u.pathname.replace(/\/+$/, ""), q = u.searchParams;
  let m: RegExpMatchArray | null;
  const M = method.toUpperCase();
  const B = (body ?? {}) as Record<string, unknown>;
  if (p === "/health") return ok(health());
  if (p === "/api/health") return ok(healthFull());
  if (p === "/api/cars" && M === "GET") return ok(cars());
  if ((m = p.match(/^\/api\/cars\/(\d+)\/(status|last-activity|stats|months|report|trends|footprint|battery|vampire|charging-costs|year-review|tpms-history|timeline|places|temperature)$/))) {
    // the demo has a single car: any car id (e.g. one remembered from a real server) is answered as the demo car
    switch (m[2]) { case "status": return ok(status()); case "last-activity": return ok(lastActivity()); case "stats": return stats(q); case "months": return months(q);
      case "report": return report(q); case "trends": return trends(q); case "footprint": return footprint(q); case "battery": return battery(q); case "vampire": return vampire(q); case "charging-costs": return chargingCosts(q); case "year-review": return yearReview(q); case "tpms-history": return tpmsHistory(q); case "timeline": return timeline(q); case "places": return places(q); case "temperature": return temperature(q); }
  }
  if (p === "/api/drives") {
    const raw = (q.get("q") ?? "").trim().slice(0, 100);
    let rows = db.drives;
    const aid = q.get("address_id"), aids = idList(q);
    if (aid != null) rows = rows.filter(d => d.sa === Number(aid) || d.ea === Number(aid));
    if (aids) rows = rows.filter(d => aids.has(d.sa) || aids.has(d.ea));
    if (raw) {
      const needle = raw.toLowerCase();
      rows = rows.filter(d => {
        const s = (place(d.sa, d.sg) ?? "").toLowerCase();
        const e = (place(d.ea, d.eg) ?? "").toLowerCase();
        return s.includes(needle) || e.includes(needle);
      });
    }
    return list(rows, q, driveJson);
  }
  if ((m = p.match(/^\/api\/drives\/(\d+)$/))) { const d = driveById(Number(m[1])); return d ? ok(driveJson(d)) : err(404, "not found"); }
  if ((m = p.match(/^\/api\/drives\/(\d+)\/path$/))) return drivePath(Number(m[1]));
  if (p === "/api/charges") { const aid = q.get("address_id"), aids = idList(q);
    return list(db.charges.filter(c => (aid == null || c.addr === Number(aid)) && (!aids || aids.has(c.addr))), q, chargeJson); }
  if (p === "/api/settings") return settings(M, B);
  if (p === "/api/places/hidden" && M === "PUT" && DEMO_API_LEVEL >= 27) {
    const ids = B.address_ids, hide = B.hidden;
    if (!Array.isArray(ids) || !ids.length || ids.length > 200) return err(400, "address_ids must list 1-200 ids");
    if (!ids.every(x => Number.isInteger(x) && x >= 1 && x <= 2147483647)) return err(400, "address_ids must be address ids");
    const set = new Set(st.hiddenPlaces ?? []);
    for (const x of ids as number[]) if (hide === true) set.add(x); else set.delete(x);
    st.hiddenPlaces = [...set].sort((a, b) => a - b); commit();
    return ok({ hidden: st.hiddenPlaces });
  }
  if ((m = p.match(/^\/api\/charges\/(\d+)$/))) { const c = chargeById(Number(m[1])); return c ? ok({ ...chargeJson(c), ...sessionKind(c), points: chargePoints(c) }) : err(404, "not found"); }
  if ((m = p.match(/^\/api\/charges\/(\d+)\/cost$/))) {
    const c = chargeById(Number(m[1])); if (!c) return err(404, "charge not found");
    if (M === "PUT") { const amount = Number(B.amount), cur = String(B.currency ?? "").trim().toUpperCase();
      if (!isFinite(amount) || amount < 0 || amount >= 1e9) return err(400, "amount must be 0..1e9");
      if (!/^[A-Z]{3}$/.test(cur)) return err(400, "currency must be a 3-letter ISO 4217 code");
      const note = cleanNote(B.note, 500); if (note === false) return err(400, "note too long");
      st.costs[c.id] = { amount: Math.round(amount * 100) / 100, currency: cur, note }; commit(); return ok(chargeJson(c)); }
    if (M === "DELETE") { st.costs[c.id] = null; commit(); return ok(chargeJson(c)); }
  }
  if (p === "/api/addresses/aliases") return ok(Object.entries(st.aliases).map(([id, a]) => ({ address_id: Number(id), name: a.name, original_name: addr(Number(id))?.name ?? null, updated_at: TS(a.at) })).sort((a, b) => a.name.localeCompare(b.name)));
  if ((m = p.match(/^\/api\/addresses\/(\d+)\/alias$/))) {
    const id = Number(m[1]);
    if (M === "PUT") { if (!addr(id)) return err(404, "address not found"); const n = cleanName(B.name); if (!n) return err(400, "name must be 1-200 characters"); st.aliases[id] = { name: n, at: Date.now() }; commit();
      return ok({ address_id: id, name: n, original_name: addr(id)!.name, updated_at: TS(Date.now()) }); }
    if (M === "DELETE") { if (!st.aliases[id]) return err(404, "no alias"); delete st.aliases[id]; commit(); return { status: 204 }; }
  }
  if (p === "/api/addresses/categories") return ok(Object.entries(st.categories).map(([id, c]) => categoryJson(Number(id), c)).sort((a, b) => a.address_id - b.address_id));
  if ((m = p.match(/^\/api\/addresses\/(\d+)\/category$/))) {
    const id = Number(m[1]);
    if (M === "PUT") { const k = String(B.category ?? "").trim() as Kind; if (!KINDS.includes(k)) return err(400, "category must be home, supercharger or other");
      if (!addr(id)) return err(404, "address not found"); st.categories[id] = { category: k, at: Date.now() }; commit(); return ok(categoryJson(id, st.categories[id])); }
    if (M === "DELETE") { if (!st.categories[id]) return err(404, "no category"); delete st.categories[id]; commit(); return { status: 204 }; }
  }
  if (p === "/api/journeys" && M === "GET") return journeyList(q);
  if (p === "/api/journeys" && M === "POST") {
    const n = cleanName(B.name); if (!n) return err(400, "name must be 1-200 characters");
    const note = cleanNote(B.note, 2000); if (note === false) return err(400, "note too long");
    const ids = checkDrives(B.drive_ids, null); if (!Array.isArray(ids)) return ids;
    const id = st.nextJ++; st.journeys.push({ id, name: n, note, drive_ids: ids, cover: null, cover_at: null }); commit();
    return journeyDetail(id);
  }
  if (p === "/api/journeys/suggestions") return suggestions(q);
  if (p === "/api/journeys/suggestions/dismiss" && M === "POST") { const ids = [...new Set((Array.isArray(B.drive_ids) ? B.drive_ids : []).map(Number))].filter(i => driveById(i) && !st.dismissed.includes(i));
    if (!Array.isArray(B.drive_ids) || !B.drive_ids.length || B.drive_ids.length > 1000) return err(400, "drive_ids must contain 1-1000 drives"); st.dismissed.push(...ids); commit(); return ok({ dismissed: ids.length }); }
  if (p === "/api/journeys/suggestions/dismissed" && M === "DELETE") { const n = st.dismissed.length; st.dismissed = []; commit(); return ok({ restored: n }); }
  if ((m = p.match(/^\/api\/journeys\/(\d+)$/))) {
    const id = Number(m[1]), j = st.journeys.find(x => x.id === id);
    if (M === "GET") return journeyDetail(id);
    if (!j) return err(404, "journey not found");
    if (M === "PATCH") {
      // name: absent or null = unchanged (COALESCE in the API); note: absent = unchanged, null or "" = clear
      const n = B.name == null ? null : cleanName(B.name); if (B.name != null && !n) return err(400, "name must be 1-200 characters");
      const note = "note" in B ? cleanNote(B.note, 2000) : undefined; if (note === false) return err(400, "note too long");
      if (n) j.name = n; if (note !== undefined) j.note = note; commit(); return journeyDetail(id); }
    if (M === "DELETE") { st.journeys = st.journeys.filter(x => x.id !== id); commit(); return { status: 204 }; }
  }
  if ((m = p.match(/^\/api\/journeys\/(\d+)\/drives$/)) && M === "PUT") {
    const id = Number(m[1]), j = st.journeys.find(x => x.id === id); if (!j) return err(404, "journey not found");
    const ids = checkDrives(B.drive_ids, id); if (!Array.isArray(ids)) return ids; j.drive_ids = ids; commit(); return journeyDetail(id);
  }
  if ((m = p.match(/^\/api\/journeys\/(\d+)\/path$/))) return journeyPath(Number(m[1]));
  if ((m = p.match(/^\/api\/journeys\/(\d+)\/weather$/))) return weather(Number(m[1]));
  if ((m = p.match(/^\/api\/journeys\/(\d+)\/speed-bands$/))) return speedBands(Number(m[1]));
  if ((m = p.match(/^\/api\/journeys\/(\d+)\/cover$/))) {
    const j = st.journeys.find(x => x.id === Number(m![1])); if (!j) return err(404, "journey not found");
    if (M === "GET") return ok({ image: j.cover, updated_at: j.cover_at ? TS(j.cover_at) : null });
    if (M === "PUT") { const img = String(B.image ?? ""); if (!/^data:image\/(jpeg|png|webp);base64,/.test(img)) return err(400, "image must be a JPEG/PNG/WebP data URL");
      if (img.length > 1_500_000) return err(413, "image too large (max ~1 MB)"); j.cover = img; j.cover_at = Date.now(); commit(); return { status: 204 }; }
    if (M === "DELETE") { j.cover = null; j.cover_at = null; commit(); return { status: 204 }; }
  }
  if (p.startsWith("/api/auth/")) return auth(M, p, q, B);
  return err(404, "not found");
}

// ---------------- device auth (api/src/auth.rs), in memory only: a reload starts over ----------------
interface DDevice { id: number; name: string; scope: "full" | "read"; created_via: "owner_key" | "pairing"; created_at: string; expires_at: string | null;
  last_used_at: string | null; last_ip: string | null; user_agent: string | null; current: boolean }
let devs: DDevice[] | null = null;
const DEMO_DEVICE = 1;
function demoDevices(): DDevice[] {
  if (devs) return devs;
  const now = Date.now(), d = 864e5;
  return devs = [
    { id: DEMO_DEVICE, name: "Demo phone", scope: "full", created_via: "owner_key", created_at: TS(now - 40 * d), expires_at: null, last_used_at: TS(now), last_ip: "192.0.2.10", user_agent: "Demo", current: true },
    { id: 2, name: "Mac · Safari", scope: "full", created_via: "pairing", created_at: TS(now - 25 * d), expires_at: null, last_used_at: TS(now - 3 * 3600e3), last_ip: "192.0.2.24", user_agent: "Demo", current: false },
    { id: 3, name: "iPad · Safari", scope: "read", created_via: "pairing", created_at: TS(now - 9 * d), expires_at: TS(now + 21 * d), last_used_at: TS(now - 2 * d), last_ip: "198.51.100.7", user_agent: "Demo", current: false },
    // api_level 26: an AI assistant connected through MCP OAuth (a read-only device named "<client> (MCP)")
    ...(DEMO_API_LEVEL >= 26 ? [{ id: 4, name: "Claude (MCP)", scope: "read" as const, created_via: "pairing" as const, created_at: TS(now - 3 * d), expires_at: TS(now + 87 * d), last_used_at: TS(now - 5 * 3600e3), last_ip: "203.0.113.50", user_agent: "Demo", current: false }] : []),
  ];
}
const devName = (v: unknown) => { const n = String(v ?? "").replace(/[\u0000-\u001f\u007f]/g, "").trim(); return n && [...n].length <= 60 ? n : null; };
function auth(M: string, p: string, q: URLSearchParams, B: Record<string, unknown>): Res {
  const list = demoDevices();
  const bad = (status: number, code: string, error: string): Res => ({ status, body: { error, code } });
  const find = (id: string) => list.find(d => id === "current" ? d.current : d.id === Number(id));
  if (p === "/api/auth/me" && M === "GET") return ok({ kind: "device", device: find("current") ?? null, device_auth: true, owner_key_mode: "full" });
  if (p === "/api/auth/devices" && M === "GET") return ok([...list].sort((a, b) => b.created_at.localeCompare(a.created_at)));
  if (p === "/api/auth/devices" && M === "POST") return bad(403, "owner_key_required", "the server token is required to create a device");
  if (p === "/api/auth/devices" && M === "DELETE") {
    if (q.get("except") !== "current") return bad(400, "bad_request", "use ?except=current");
    const n = list.filter(d => !d.current).length; devs = list.filter(d => d.current); return ok({ revoked: n });
  }
  let m: RegExpMatchArray | null;
  if ((m = p.match(/^\/api\/auth\/devices\/(current|\d+)$/))) {
    const d = find(m[1]); if (!d) return bad(404, "not_found", "device not found");
    if (M === "PATCH") { const n = devName(B.name); if (!n) return bad(400, "invalid_name", "name must be 1-60 characters"); d.name = n; return ok(d); }
    if (M === "DELETE") { devs = list.filter(x => x !== d); return { status: 204 }; }
  }
  if (p === "/api/auth/pairings" && M === "POST") {
    const scope = B.scope === "read" ? "read" : B.scope === "full" || B.scope == null ? "full" : null;
    if (!scope) return bad(400, "invalid_scope", "scope must be \"full\" or \"read\"");
    return { status: 201, body: { code: "7KQ2-M9XD", expires_at: TS(Date.now() + 600e3) } };
  }
  if (p === "/api/auth/pair" && M === "POST") {
    // only the demo code works (Settings › Connect AI assistant redeems it for a read-only token); kept in memory only
    if (String(B.code ?? "").toUpperCase() !== "7KQ2-M9XD") return bad(400, "invalid_code", "invalid or expired pairing code");
    const n = devName(B.name); if (!n) return bad(400, "invalid_name", "name must be 1-60 characters");
    const now = Date.now();
    const dev: DDevice = { id: Math.max(0, ...list.map(x => x.id)) + 1, name: n, scope: "read", created_via: "pairing", created_at: TS(now), expires_at: null,
      last_used_at: null, last_ip: null, user_agent: "Demo", current: false };
    devs = [...list, dev];
    return { status: 201, body: { token: "dlt_DEMO-not-a-real-token-0000000000000000000", device: dev } };
  }
  return err(404, "not found");
}
