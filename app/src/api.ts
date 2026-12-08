// SPDX-License-Identifier: AGPL-3.0-or-later
import { t, currentLang } from "./i18n";
import { isDemo, DEMO_URL, DEMO_TOKEN } from "./demo";
export type Theme = "auto" | "light" | "dark";
export type LabelLang = "ja" | "zh" | "en" | "local";
export interface Settings { apiUrl: string; token: string; uiLang?: "auto" | "zh" | "en" | "ja"; theme?: Theme; labelLang?: LabelLang; currency?: string; journeyGap?: number; speedColor?: boolean; /** Upper km/h of the speed-color scale (integer 30–250, default 120). */ speedColorMax?: number;
  /** Tire-pressure warning (api_level ≥ 16). Default on; threshold in bar (1.5–4.0, step 0.1, default 2.5). */
  tpmsWarn?: boolean; tpmsWarnBar?: number;
  suggestionsOff?: boolean; suggestionsCollapsed?: boolean; dismissedDrives?: number[];
  /** Device auth (server 0.14.0+): "device" = token is a per-device dlt_ token; absent = owner key (unknown). */
  tokenKind?: "owner" | "device"; deviceId?: number;
  /** Scope of this device's token, cached so read-only devices never flash edit controls before /api/auth/me answers. */
  deviceScope?: "full" | "read" }
const KEY = "drivelens-settings";
function stored(): Settings {
  try { return { apiUrl: "", token: "", ...JSON.parse(localStorage.getItem(KEY) || "{}") }; }
  catch { return { apiUrl: "", token: "" }; }
}
/** In demo mode the API points at the local demo server; the real URL/token stay stored untouched. */
export function loadSettings(): Settings {
  const s = stored();
  return isDemo() ? { ...s, apiUrl: DEMO_URL, token: DEMO_TOKEN } : s;
}
/** The server configured by the user (ignores demo mode). */
export const realServer = () => { const s = stored(); return { apiUrl: s.apiUrl, token: s.token, tokenKind: s.tokenKind, deviceId: s.deviceId, deviceScope: s.deviceScope }; };
export function saveSettings(s: Settings) {
  // never persist the demo endpoint over the real configuration
  const v = isDemo() ? { ...s, ...realServer() } : s;
  localStorage.setItem(KEY, JSON.stringify(v));
}
/** Fired when the server rejects this device's own token (revoked from another device / expired). */
export const SIGNED_OUT_EVENT = "drivelens-signed-out";

export interface Car { id: number; name: string | null; model: string | null; marketing_name: string | null; vin: string | null }
export interface Charge {
  id: number; car_id: number; start_date: string; end_date: string; address: string | null; geofence: string | null; address_id: number | null; alias: string | null;
  latitude: number | null; longitude: number | null; charge_energy_added: number | null; charge_energy_used: number | null;
  cost: number | null; currency?: string | null; cost_source?: "manual" | "teslamate" | null; cost_note?: string | null;
  teslamate_cost?: number | null; default_currency?: string | null;
  start_battery_level: number | null; end_battery_level: number | null; duration_min: number | null;
  outside_temp_avg: number | null;
  /** charge detail only (api_level 22): category pinned for this place (null = automatic) and the session's effective type */
  category?: ChargeKind | null; charge_kind?: ChargeKind | null;
}
export type ChargeKind = "home" | "supercharger" | "other";
export const CHARGE_KINDS: ChargeKind[] = ["home", "supercharger", "other"];
export interface ChargePoint { date: string; battery_level: number | null; charger_power: number | null; charge_energy_added: number | null;
  power_kw?: number | null; power_source?: string | null }
export interface Drive {
  id: number; car_id: number; start_date: string; end_date: string; start_address: string | null; end_address: string | null;
  start_address_id: number | null; end_address_id: number | null; start_alias: string | null; end_alias: string | null;
  distance_km: number | null; duration_min: number | null; speed_max: number | null; start_battery_level: number | null;
  end_battery_level: number | null; energy_kwh: number | null; efficiency_wh_km: number | null; outside_temp_avg: number | null;
  start_lat?: number | null; start_lng?: number | null; end_lat?: number | null; end_lng?: number | null;
  journey_id?: number | null; journey_name?: string | null;
  /** api_level 25: a repositioning (re-park at the same place), folded into this drive */
  reposition_of?: number | null;
  /** api_level 25: repositionings folded into this drive, oldest first */
  repositions?: number[] | null;
}
export interface PathPoint { date: string; lat: number; lng: number; speed: number | null; elevation: number | null; battery_level: number | null }

export async function api<T>(path: string, method = "GET", body?: unknown): Promise<T> {
  const s = loadSettings();
  if (!s.apiUrl) throw new Error(t("api.noUrl"));
  const headers: Record<string, string> = { Authorization: `Bearer ${s.token}` };
  if (body !== undefined) headers["Content-Type"] = "application/json";
  let res: Response;
  try {
    res = await fetch(s.apiUrl.replace(/\/+$/, "") + path,
      { method, headers, body: body === undefined ? undefined : JSON.stringify(body) });
  } catch (e) {
    if ((e as Error).name === "AbortError") throw e;
    // browsers report CORS / DNS / TLS / offline all as a bare TypeError ("Failed to fetch")
    throw new Error(!navigator.onLine ? t("api.offline") : "__TAURI_INTERNALS__" in window ? t("api.network") : t("api.networkWeb"));
  }
  if (res.status === 401) {
    const text = await res.text().catch(() => "");
    // a non-JSON 401 comes from a login gate in front of the API (its session expired), not from drivelens-api
    if (isLoginGate(res, text)) throw new Error(t("api.gate"));
    // a device token is never "mistyped": drivelens-api's own 401 means it was revoked or expired → sign this device out
    // (only if that token is still the saved one: a request that raced a server switch / re-pairing must not sign out the new one).
    // Only the API's JSON 401 counts: a 401 page from a proxy in front of it (or any 5xx / network error) keeps the connection.
    if (s.tokenKind === "device" && !isDemo() && loadSettings().token === s.token && isAuthRejection(text)) {
      window.dispatchEvent(new Event(SIGNED_OUT_EVENT)); throw new Error(t("api.signedOut"));
    }
    throw new Error(t("api.401"));
  }
  if (res.status === 429) throw new Error(t("api.429"));
  if (!res.ok) {
    let detail = "";
    let code = "";
    try { const j = await res.json(); detail = j.error ?? ""; code = j.code ?? ""; } catch { /* not json */ }
    if (res.status === 403 && code === "read_only") throw new Error(t("api.readOnly"));
    if (res.status === 403 && code === "owner_key_pair_only") throw new Error(t("api.ownerKeyPairOnly"));
    if (res.status === 503 && /charge_costs/.test(detail))
      throw new Error(t("api.noCosts"));
    if (res.status === 503 && /v0\.7\.0|cover_image|weather_hourly/.test(detail))
      throw new Error(t("api.noCover"));
    if (res.status === 503 && /journey/.test(detail))
      throw new Error(t("api.noJourneys"));
    const err = new Error(t("api.failed", { s: res.status, d: detail ? t("api.detail", { d: detail }) : "" })) as Error & { status?: number };
    err.status = res.status;
    // 404 on a known route = server older than the app; 502/503 = server restarting (update)
    if ([404, 502, 503].includes(res.status)) window.dispatchEvent(new Event("drivelens-server-error"));
    throw err;
  }
  if (res.status === 204) return undefined as T;
  if (res.redirected) {                  // a same-origin gate that redirects to its own login page answers 200 HTML
    const text = await res.text();
    if (isLoginGate(res, text)) throw new Error(t("api.gate"));
    return JSON.parse(text) as T;
  }
  return res.json() as Promise<T>;
}

/** drivelens-api answers a rejected token with 401 {"error":"unauthorized"} (api/src/auth.rs `fail`). */
function isAuthRejection(text: string): boolean {
  try { return (JSON.parse(text) as { error?: unknown })?.error === "unauthorized"; } catch { return false; }
}

/**
 * A login gate (Cloudflare Access, oauth2-proxy, …) answered instead of drivelens-api. The API answers JSON on every
 * route (`{"error": …}` for errors) and never redirects, so only a non-JSON body counts: a non-JSON 401/403, or a
 * non-JSON page reached through a redirect. The API's own JSON errors are never taken for a gate.
 */
export function isLoginGate(res: Response, text: string): boolean {
  if (/json/i.test(res.headers.get("content-type") ?? "")) return false;
  try { JSON.parse(text); return false; } catch { /* not json */ }
  return res.status === 401 || res.status === 403 || res.redirected;
}

export const setAlias = (addressId: number, name: string) => api(`/api/addresses/${addressId}/alias`, "PUT", { name });
export const resetAlias = (addressId: number) => api(`/api/addresses/${addressId}/alias`, "DELETE");
export const setCategory = (addressId: number, category: ChargeKind) => api(`/api/addresses/${addressId}/category`, "PUT", { category });
export const resetCategory = (addressId: number) => api(`/api/addresses/${addressId}/category`, "DELETE");

export const setCost = (chargeId: number, amount: number, currency: string, note: string | null) =>
  api(`/api/charges/${chargeId}/cost`, "PUT", { amount, currency, note });
export const resetCost = (chargeId: number) => api(`/api/charges/${chargeId}/cost`, "DELETE");

export const CURRENCIES = ["JPY", "CNY", "USD", "EUR", "HKD", "TWD", "KRW", "GBP", "AUD", "CAD", "SGD", "CHF"];
const REGION_CUR: Record<string, string> = { JP: "JPY", CN: "CNY", US: "USD", HK: "HKD", TW: "TWD", KR: "KRW", GB: "GBP", AU: "AUD", CA: "CAD", SG: "SGD", CH: "CHF",
  DE: "EUR", FR: "EUR", IT: "EUR", ES: "EUR", NL: "EUR", BE: "EUR", AT: "EUR", IE: "EUR", FI: "EUR", PT: "EUR", GR: "EUR" };
const LANG_CUR: Record<string, string> = { ja: "JPY", zh: "CNY", ko: "KRW", de: "EUR", fr: "EUR", it: "EUR", es: "EUR", nl: "EUR" };
/** Default currency from the device locale (zh-TW → TWD, en-GB → GBP, ja → JPY …), USD when unknown. */
export function localeCurrency(lang = navigator.language || "en-US"): string {
  const [l, r] = lang.split(/[-_]/);
  const region = (r || "").toUpperCase();
  return REGION_CUR[region] || (l === "zh" && /hant/i.test(lang) ? "TWD" : LANG_CUR[l.toLowerCase()]) || "USD";
}
/** Map labels follow the app language unless set explicitly in Settings. */
export const defaultLabelLang = (): LabelLang => currentLang();
export const defaultCurrency = () => loadSettings().currency || localeCurrency();
const ZERO_DEC = new Set(["JPY", "KRW", "TWD"]);
const SYM: Record<string, string> = { JPY: "¥", CNY: "CN¥", USD: "$", EUR: "€", GBP: "£", KRW: "₩", HKD: "HK$", TWD: "NT$", AUD: "A$", CAD: "C$", SGD: "S$" };
/** ¥1,234 for JPY (no decimals); 2 decimals for most other currencies. */
/** unit=true: per-kWh price, one extra decimal for zero-decimal currencies (¥36.4/kWh). */
export function fmtMoney(v: number | null | undefined, cur?: string | null, unit = false): string {
  if (v == null) return "—";
  const c = (cur || defaultCurrency()).toUpperCase();
  const d = ZERO_DEC.has(c) ? (unit ? 1 : 0) : 2;
  const num = v.toLocaleString("en-US", { minimumFractionDigits: d, maximumFractionDigits: d });
  return SYM[c] ? SYM[c] + num : `${num} ${c}`;
}
