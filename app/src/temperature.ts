// SPDX-License-Identifier: AGPL-3.0-or-later
// api_level 28: energy use by outside temperature (issue #120). Home card + page with Wh/km per 5 °C band,
// compared with the 15–25 °C reference band.
import { ic } from "./icons";
import { api } from "./api";
import { featureText, lacks, serverReady } from "./version";
import { t, fmtNum } from "./i18n";

const esc = (s: unknown) => String(s ?? "—").replace(/[&<>"']/g, c => `&#${c.charCodeAt(0)};`);
const n = (v: number | null | undefined, d = 0) => fmtNum(v, d);

export interface TempBand { min: number; max: number; drive_count: number; distance_km: number; energy_kwh: number;
  wh_km: number | null; inside_temp_avg: number | null; diff_pct: number | null; low_data: boolean }
export interface Temperature {
  months: number | null; from: string | null; min_distance_km: number; skipped: number;
  reference: { min: number; max: number; drive_count: number; distance_km: number; wh_km: number | null; low_data: boolean };
  bands: TempBand[];
  total: { drive_count: number; distance_km: number; energy_kwh: number; wh_km: number | null };
}

/** Months shown: 12 (default) or all history (0). Kept for the session only. */
let range: 12 | 0 = 12;

const deg = (v: number) => `${v < 0 ? "−" : ""}${Math.abs(v)}`;
const bandLabel = (b: { min: number; max: number }) => `${deg(b.min)}–${deg(b.max)} °C`;
const isRef = (b: TempBand, r: Temperature["reference"]) => b.min >= r.min && b.max <= r.max;
const pct = (v: number) => `${v > 0 ? "+" : v < 0 ? "−" : "±"}${n(Math.abs(v), 0)}%`;

/** The headline: the coldest band with enough data that differs from the reference; else the hottest one. */
export function headline(d: Temperature): string {
  const ref = d.reference;
  if (ref.wh_km == null) return t("temp.noRef", { r: bandLabel(ref) });
  const ok = d.bands.filter(b => !b.low_data && b.diff_pct != null && !isRef(b, ref));
  const cold = ok.filter(b => b.max <= ref.min);
  const hot = ok.filter(b => b.min >= ref.max);
  const pick = cold[0] ?? hot[hot.length - 1];
  if (!pick || pick.diff_pct == null) return t("temp.onlyRef", { r: bandLabel(ref) });
  const key = pick.diff_pct >= 0 ? "temp.more" : "temp.less";
  return t(key, { b: bandLabel(pick), p: n(Math.abs(pick.diff_pct), 0), r: bandLabel(ref) });
}

const color = (b: TempBand, r: Temperature["reference"]) => isRef(b, r) ? "var(--green)" : b.max <= r.min ? "var(--accent)" : "var(--warn)";

/** Wh/km bars, one per band; low-data bands are faded. `big` adds values and a reference line. */
function chart(d: Temperature, big: boolean) {
  const bands = d.bands.filter(b => b.wh_km != null);
  if (!bands.length) return `<div class="chart-empty">${t("temp.empty")}</div>`;
  const W = 392, H = big ? 180 : 120, L = 6, R = 6, T = big ? 20 : 14, B = 20, iw = W - L - R, ih = H - T - B;
  const vals = bands.map(b => Math.max(b.wh_km ?? 0, 0));
  // Bars start at a baseline below the lowest value so differences of a few percent stay visible (values are printed).
  const max = Math.max(...vals, d.reference.wh_km ?? 0, 1);
  const base = Math.floor(Math.min(...vals, d.reference.wh_km ?? Infinity) * 0.8 / 10) * 10;
  const y = (v: number) => T + ih - ih * Math.max(v - base, 0) / Math.max(max - base, 1);
  const bw = iw / bands.length;
  // each bar is labelled with its whole band ("5–10"), smaller when many bands share the width
  const fs = bands.length > 8 ? ` style="font-size:${bands.length > 10 ? 7 : 8.5}px"` : "";
  const bars = bands.map((b, i) => {
    const v = vals[i], h = T + ih - y(v), cx = L + i * bw + bw / 2, x = L + i * bw + bw * 0.18;
    return `<rect x="${x.toFixed(1)}" y="${(T + ih - h).toFixed(1)}" width="${(bw * 0.64).toFixed(1)}" height="${Math.max(h, 1).toFixed(1)}" rx="3"
        style="fill:${color(b, d.reference)}" opacity="${b.low_data ? 0.3 : 0.9}"/>
      <text x="${cx.toFixed(1)}" y="${H - 6}" text-anchor="middle" class="ct"${fs}>${deg(b.min)}–${deg(b.max)}</text>
      ${big && !b.low_data ? `<text x="${cx.toFixed(1)}" y="${(T + ih - h - 4).toFixed(1)}" text-anchor="middle" class="ct on">${n(b.wh_km, 0)}</text>` : ""}`;
  }).join("");
  const ref = d.reference.wh_km;
  const line = ref != null ? `<line x1="${L}" x2="${W - R}" y1="${y(ref).toFixed(1)}" y2="${y(ref).toFixed(1)}"
      stroke="var(--green)" stroke-dasharray="3 3" stroke-width="1" opacity="0.7"/>` : "";
  return `<svg viewBox="0 0 ${W} ${H}" width="100%" role="img" aria-label="${esc(t("temp.chartLabel"))}">${line}${bars}</svg>
    <div class="muted small-note" style="display:flex;justify-content:space-between"><span>${t("temp.axis")}</span>${big ? "<span>Wh/km</span>" : ""}</div>`;
}

export function temperatureCardHTML(d: Temperature) {
  return `<div class="section-title">${t("temp.title")} <a class="link" data-temp>${t("temp.open")}</a></div>
    <div class="card" data-temp>
      <div class="temp-head">${esc(headline(d))}</div>
      ${chart(d, false)}
      <div class="muted small-note">${t("temp.months", { n: d.months ?? 12 })} · ${t("temp.drives", { n: d.total.drive_count })}</div>
    </div>`;
}

export async function showTemperature(view: HTMLElement, carId: number, back: () => void) {
  view.innerHTML = `<button class="back" data-title="${t("temp.pageTitle")}">${t("common.back")}</button><div class="muted">${t("common.loading")}</div>`;
  (view.querySelector(".back") as HTMLElement).onclick = back;
  await serverReady();
  if (lacks("temperature")) {
    view.insertAdjacentHTML("beforeend", `<div class="error card-error">${ic("alert")} ${esc(featureText("temperature"))}</div><div class="muted">${t("temp.needServer")}</div>`);
    return;
  }
  let d: Temperature;
  try {
    d = await api<Temperature>(`/api/cars/${carId}/temperature?months=${range}`);
  } catch (e) {
    view.insertAdjacentHTML("beforeend", `<div class="error">${ic("alert")} ${esc(t("temp.err", { e: (e as Error).message }))}</div>`);
    return;
  }
  const r = d.reference;
  const rows = d.bands.map(b => `<tr class="${b.low_data ? "low" : ""}${isRef(b, r) ? " ref" : ""}">
      <td class="kind">${bandLabel(b)}</td><td class="num">${b.drive_count}</td><td class="num">${n(b.distance_km, 0)}</td>
      <td class="num">${n(b.wh_km, 0)}</td><td class="num">${b.diff_pct == null ? "—" : pct(b.diff_pct)}</td>
      <td class="num">${b.inside_temp_avg == null ? "—" : n(b.inside_temp_avg, 0)}</td></tr>`).join("");
  const body = d.total.drive_count === 0
    ? `<div class="empty"><span>${t("temp.empty")}</span></div>`
    : `<div class="temp-head" style="margin-top:12px">${esc(headline(d))}</div>
      <div class="ov cc-ov">
        <div><small>${t("temp.ref", { r: bandLabel(r) })}</small><b>${n(r.wh_km, 0)}<i>Wh/km</i></b></div>
        <div><small>${t("temp.avg")}</small><b>${n(d.total.wh_km, 0)}<i>Wh/km</i></b></div>
        <div><small>${t("temp.driven")}</small><b>${n(d.total.distance_km, 0)}<i>km</i></b></div>
        <div><small>${t("temp.drivesLabel")}</small><b>${d.total.drive_count}</b></div>
      </div>
      <div class="pane"><div class="pane-t">${t("temp.chartTitle")}</div>${chart(d, true)}</div>
      <div class="section-title" style="margin-top:16px"><span>${t("temp.table")}</span></div>
      <div class="card" style="padding:0;overflow:auto;cursor:default"><table class="cc-table temp-table">
        <thead><tr><th>°C</th><th>#</th><th>km</th><th>Wh/km</th><th>${t("temp.vsRef")}</th><th>${t("temp.cabin")}</th></tr></thead>
        <tbody>${rows}</tbody>
      </table></div>`;
  view.innerHTML = `<button class="back" data-title="${t("temp.pageTitle")}">${t("common.back")}</button>
    <div class="pane">
      <div class="seg-tabs" role="radiogroup" aria-label="${esc(t("temp.range"))}">
        <button data-range="12" role="radio" aria-checked="${range === 12}" class="${range === 12 ? "on" : ""}">${t("temp.months", { n: 12 })}</button>
        <button data-range="0" role="radio" aria-checked="${range === 0}" class="${range === 0 ? "on" : ""}">${t("temp.all")}</button>
      </div>
      ${body}
      <div class="muted small-note">${t("temp.hint", { km: n(d.min_distance_km, 0) })}${d.skipped ? ` ${t("temp.skipped", { n: d.skipped })}` : ""}</div>
    </div>`;
  (view.querySelector(".back") as HTMLElement).onclick = back;
  view.querySelectorAll<HTMLElement>("[data-range]").forEach(el => el.onclick = () => {
    const v = Number(el.dataset.range) === 0 ? 0 : 12;
    if (v === range) return;
    range = v; void showTemperature(view, carId, back);
  });
}
