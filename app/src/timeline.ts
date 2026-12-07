// SPDX-License-Identifier: AGPL-3.0-or-later
// Day timeline (api_level ≥ 23): what the car did on one local day — driving, charging, awake, asleep, offline.
// Data: GET /api/cars/:id/timeline?date=YYYY-MM-DD&tz=
import { api } from "./api";
import { ic } from "./icons";
import { featureText, lacks, serverReady } from "./version";
import { t, fmtNum, fmtTime, fmtDur, locale, type Key } from "./i18n";

export type TlKind = "drive" | "charge" | "online" | "asleep" | "offline" | "unknown";
export type TlSeg = {
  kind: TlKind; start: string; end: string; minutes: number;
  drive_id?: number; charge_id?: number; ongoing?: boolean;
  distance_km?: number | null; start_address?: string | null; end_address?: string | null;
  address?: string | null; energy_kwh?: number | null; start_soc?: number | null; end_soc?: number | null;
};
export type Timeline = {
  date: string; timezone: string; from: string; to: string; until: string;
  summary: { minutes: Record<TlKind, number>; wakeups: number; drives: number; charges: number };
  segments: TlSeg[];
};
export interface TimelineNav { drive: (id: number) => void; charge: (id: number) => void }

/** Order of the legend and the totals. */
const KINDS: TlKind[] = ["drive", "charge", "online", "asleep", "offline", "unknown"];
const LABEL: Record<TlKind, Key> = { drive: "tl.drive", charge: "tl.charge", online: "tl.online", asleep: "tl.asleep", offline: "tl.offline", unknown: "tl.unknown" };
const esc = (s: unknown) => String(s ?? "—").replace(/[&<>"']/g, c => `&#${c.charCodeAt(0)};`);
const pad = (v: number) => String(v).padStart(2, "0");
const isoDay = (d: Date) => `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}`;
/** Local calendar date of a YYYY-MM-DD key (noon, so DST never moves it to another day). */
const dayDate = (day: string) => new Date(Number(day.slice(0, 4)), Number(day.slice(5, 7)) - 1, Number(day.slice(8, 10)), 12);
const shiftDay = (day: string, by: number) => { const d = dayDate(day); d.setDate(d.getDate() + by); return isoDay(d); };
export const todayKey = () => isoDay(new Date());
export const validDay = (s: string | null | undefined): s is string => !!s && /^\d{4}-(0[1-9]|1[0-2])-(0[1-9]|[12]\d|3[01])$/.test(s) && isoDay(dayDate(s)) === s;
const chev = (d: string) => `<svg viewBox="0 0 24 24" width="18" height="18" aria-hidden="true"><path d="${d}" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round" stroke-linejoin="round"/></svg>`;

/** 2026/12/7周一 · Mon, 12/7/2026 · 2026/12/7(月) */
const dayLabel = (day: string) => new Intl.DateTimeFormat(locale(), { year: "numeric", month: "numeric", day: "numeric", weekday: "short" }).format(dayDate(day));

function dateSwitcher(day: string) {
  const today = todayKey();
  const sub = day === today ? t("tl.today") : day === shiftDay(today, -1) ? t("tl.yesterday") : "";
  return `<div class="msw"><div class="msw-pill" role="group" aria-label="${esc(dayLabel(day))}">
      <button class="msw-arrow" data-day="${shiftDay(day, -1)}" aria-label="${t("tl.prevDay")}" title="${t("tl.prevDay")}">${chev("m14.5 6-6 6 6 6")}</button>
      <b class="msw-label">${esc(dayLabel(day))}</b>
      <button class="msw-arrow" data-day="${shiftDay(day, 1)}" ${day >= today ? "disabled" : ""} aria-label="${t("tl.nextDay")}" title="${t("tl.nextDay")}">${chev("m9.5 6 6 6-6 6")}</button>
    </div>${sub ? `<div class="muted msw-sub">${sub}</div>` : ""}</div>`;
}

/** 24-hour bar: one block per segment, positioned by time within the day (DST days are 23 or 25 hours long). */
function barHTML(tl: Timeline) {
  const t0 = Date.parse(tl.from), t1 = Date.parse(tl.to), span = t1 - t0;
  if (!(span > 0)) return "";
  const pct = (ms: number) => Math.max(0, Math.min(100, (ms - t0) / span * 100));
  const blocks = tl.segments.map(s => {
    const a = pct(Date.parse(s.start)), b = pct(Date.parse(s.end));
    return `<i class="tl-${s.kind}" style="left:${a.toFixed(3)}%;width:${Math.max(0.25, b - a).toFixed(3)}%" title="${esc(`${t(LABEL[s.kind])} ${fmtTime(s.start)}–${fmtTime(s.end)}`)}"></i>`;
  }).join("");
  const ticks = [0, 6, 12, 18, 24].map(h => `<span style="left:${h / 24 * 100}%">${h}</span>`).join("");
  return `<div class="tl-bar" role="img" aria-label="${t("tl.barAria")}">${blocks}</div><div class="tl-ticks">${ticks}</div>`;
}

function totalsHTML(tl: Timeline) {
  const m = tl.summary.minutes;
  const cells = KINDS.filter(k => k !== "unknown" || m.unknown > 0).map(k =>
    `<div><small><i class="tl-dot tl-${k}"></i>${t(LABEL[k])}</small><b>${m[k] ? esc(fmtDur(m[k])) : "—"}</b></div>`).join("");
  return `<div class="ov tl-totals">${cells}
    <div><small>${ic("spark")}${t("tl.wakeups")}</small><b>${fmtNum(tl.summary.wakeups)}<i>${t("tl.times")}</i></b></div></div>`;
}

function segDetail(s: TlSeg) {
  const soc = s.start_soc != null && s.end_soc != null ? `<span>${ic("battery")} ${s.start_soc}% → ${s.end_soc}%</span>` : "";
  if (s.kind === "drive") return `<div class="row"><b>${esc(s.start_address)} → ${esc(s.end_address)}</b></div>
    <div class="stats"><span>${ic("ruler")} ${fmtNum(s.distance_km ?? null, 1)} km</span>${soc}</div>`;
  if (s.kind === "charge") return `<div class="row"><b>${esc(s.address)}</b></div>
    <div class="stats"><span>${ic("bolt")} +${fmtNum(s.energy_kwh ?? null, 2)} kWh</span>${soc}</div>`;
  return "";
}

function listHTML(tl: Timeline) {
  if (!tl.segments.length) return `<div class="empty"><span>${t("tl.future")}</span></div>`;
  const last = tl.segments.length - 1;
  // states shorter than a minute stay on the bar but would only clutter the list
  return tl.segments.map((s, i) => s.minutes < 1 && i !== last && (s.kind !== "drive" && s.kind !== "charge") ? "" : (() => {
    const link = s.kind === "drive" && s.drive_id != null ? ` data-drive="${s.drive_id}"` : s.kind === "charge" && s.charge_id != null ? ` data-charge="${s.charge_id}"` : "";
    const isNow = i === last && tl.until !== tl.to;
    const end = isNow ? t("tl.now") : fmtTime(s.end);
    return `<div class="tl-item${link ? " card" : ""}"${link}>
      <div class="tl-time">${fmtTime(s.start)}<br><span class="muted">${esc(end)}</span></div>
      <div class="tl-body"><div class="row"><span class="tl-kind"><i class="tl-dot tl-${s.kind}"></i>${t(LABEL[s.kind])}${s.ongoing ? ` · ${t("tl.ongoing")}` : ""}</span><span class="muted">${esc(fmtDur(s.minutes))}</span></div>
        ${segDetail(s)}</div></div>`;
  })()).join("");
}

/** The day on screen, so coming back from a drive or charge shows the same day. */
let lastDay: string | null = null;
export const timelineDay = () => lastDay;

export async function showTimeline(view: HTMLElement, carId: number, back: () => void, nav: TimelineNav, day: string | null = null) {
  const today = todayKey();
  day = validDay(day) ? day : today;
  if (day > today) day = today;
  lastDay = day;
  view.innerHTML = `<button class="back" data-title="${t("tl.pageTitle")}">${t("common.back")}</button>
    <div id="tl-body">${dateSwitcher(day)}<div class="pane muted" style="text-align:center">${t("common.loading")}</div></div>`;
  (view.querySelector(".back") as HTMLElement).onclick = back;
  const body = view.querySelector<HTMLElement>("#tl-body")!;
  const bindDays = () => body.querySelectorAll<HTMLElement>(".msw-arrow[data-day]").forEach(el => {
    el.onclick = () => { if (!(el as HTMLButtonElement).disabled) void showTimeline(view, carId, back, nav, el.dataset.day!); };
  });
  bindDays();
  await serverReady();
  if (lacks("timeline")) {
    body.innerHTML = `<div class="error card-error">${ic("alert")} ${esc(featureText("timeline"))}</div><div class="muted">${t("tl.needServer")}</div>`;
    return;
  }
  const tz = Intl.DateTimeFormat().resolvedOptions().timeZone || "UTC";
  let tl: Timeline;
  try {
    tl = await api<Timeline>(`/api/cars/${carId}/timeline?date=${day}&tz=${encodeURIComponent(tz)}`);
  } catch (e) {
    if (lastDay !== day) return;   // another day was picked meanwhile
    body.innerHTML = `${dateSwitcher(day)}<div class="error card-error">${ic("alert")} ${esc(t("tl.err", { e: (e as Error).message || "" }))}
      <button class="retry">${t("common.retry")}</button></div>`;
    bindDays();
    (body.querySelector(".retry") as HTMLElement).onclick = () => showTimeline(view, carId, back, nav, day);
    return;
  }
  if (lastDay !== day || !document.body.contains(body)) return;
  body.innerHTML = `${dateSwitcher(day)}
    <div class="pane tl-pane">
      ${barHTML(tl)}
      <div class="tl-legend">${KINDS.filter(k => k !== "unknown" || tl.summary.minutes.unknown > 0).map(k => `<span><i class="tl-dot tl-${k}"></i>${t(LABEL[k])}</span>`).join("")}</div>
    </div>
    ${totalsHTML(tl)}
    <div class="muted small-note tl-hint">${t("tl.hint")}</div>
    <div class="section-title" style="margin-top:16px"><span>${t("tl.list")}</span></div>
    <div class="tl-list">${listHTML(tl)}</div>`;
  bindDays();
  body.querySelectorAll<HTMLElement>("[data-drive]").forEach(el => el.onclick = () => nav.drive(Number(el.dataset.drive)));
  body.querySelectorAll<HTMLElement>("[data-charge]").forEach(el => el.onclick = () => nav.charge(Number(el.dataset.charge)));
}
