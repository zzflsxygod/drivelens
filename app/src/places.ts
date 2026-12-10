// SPDX-License-Identifier: AGPL-3.0-or-later
// Frequent places (api_level ≥ 24): the places the car arrives at most often, how long it stays there and the
// charging sessions at each, plus a page per place with its drives and charges.
// Data: GET /api/cars/:id/places?days=&sort=&limit=, /api/drives?address_id=, /api/charges?address_id=
// api_level 25: one place can hold several addresses (same name or geofence, `address_ids`); its lists then use
// `address_ids=`, renaming renames every address, and re-parks fold under the drive they belong to.
// api_level 27 (issue #127): home is pinned above the ranking (`home`), and any place can be hidden from the list
// (`hidden`, PUT /api/places/hidden); hidden places sit in a collapsed section at the end.
import { api, setCategory, type Charge, type Drive } from "./api";
import { ic } from "./icons";
import { infiniteList } from "./infinite";
import { featureText, lacks, serverReady } from "./version";
import { canWrite } from "./auth";
import { bindRepos, countDrives, folded, reposChip } from "./repos";
import { t, fmtNum, fmtDur, fmtDateTime as fmtDate, monthLabel, ago } from "./i18n";

export type PlaceSort = "visits" | "stay" | "charges";
export interface PlaceStat {
  address_id: number;
  /** api_level 25: every address of the place (absent on older servers) */
  address_ids?: number[]; name: string | null; alias: string | null; geofence: string | null; city: string | null;
  lat: number | null; lng: number | null; arrivals: number; stay_min: number; avg_stay_min: number | null;
  charges: number; energy_kwh: number; first_visit: string | null; last_visit: string | null;
  /** api_level 27: hidden from the list / the home place (absent on older servers) */
  hidden?: boolean; home?: boolean;
}
/** `hidden` (api_level 27): hidden places in the period; `total` counts them only with include_hidden */
export interface PlacesResp { days: number | null; sort: PlaceSort; total: number; hidden?: number; places: PlaceStat[] }
export interface PlacesNav {
  place: (addressId: number) => void;
  drive: (id: number) => void;
  charge: (id: number) => void;
  /** rename dialog of main.ts; `done` repaints the page. Several ids: a merged place, renamed as a whole. */
  rename: (addressIds: number[], name: string, hasAlias: boolean, done: () => void) => void;
}

const esc = (s: unknown) => String(s ?? "—").replace(/[&<>"']/g, c => `&#${c.charCodeAt(0)};`);
const SORTS: PlaceSort[] = ["visits", "stay", "charges"];
/** Period choices: days (null = all history). */
const PERIODS: (number | null)[] = [30, 365, null];
const periodLabel = (d: number | null) => d == null ? t("pl.all") : d === 365 ? t("pl.year") : t("pl.days", { n: d });

/** Long stays read better in days: 3天4小时 / 3d 4h / 3日4時間; shorter ones as fmtDur. */
export function fmtStay(m: number | null | undefined) {
  if (m == null) return "—";
  if (m < 1440) return fmtDur(m);
  const h = Math.round(m / 60);
  return t("pl.dh", { d: Math.floor(h / 24), h: h % 24 });
}

/** Ranking value of a place for the chosen sort (bar length). */
const metric = (p: PlaceStat, s: PlaceSort) => s === "stay" ? p.stay_min : s === "charges" ? p.charges : p.arrivals;

function statsHTML(p: PlaceStat) {
  return `<div class="stats">
    <span>${ic("flag")} ${t("pl.arrivalsN", { n: fmtNum(p.arrivals) })}</span>
    <span>${ic("clock")} ${esc(fmtStay(p.stay_min))}</span>
    ${p.charges ? `<span>${ic("bolt")} ${t("pl.chargesN", { n: fmtNum(p.charges) })} · ${fmtNum(p.energy_kwh, 0)} kWh</span>` : ""}
  </div>`;
}

/** One row; `rank` null = not ranked (home, hidden): an icon instead of the number, and no bar. */
function rowHTML(p: PlaceStat, rank: number | null, max: number, sort: PlaceSort) {
  const w = max > 0 ? Math.max(2, metric(p, sort) / max * 100) : 0;
  const sub = [p.city && p.name && !p.name.includes(p.city) ? p.city : "", p.last_visit ? t("pl.lastVisit", { t: ago(p.last_visit) }) : ""].filter(Boolean).join(" · ");
  const mark = rank != null ? String(rank) : p.home ? `<span title="${esc(t("pl.home"))}">${ic("home")}</span>` : "·";
  return `<div class="card pl-item${p.hidden ? " pl-hidden" : ""}${p.home && !p.hidden ? " pl-home" : ""}" data-place="${p.address_id}">
    <div class="pl-rank">${mark}</div>
    <div class="pl-body">
      <div class="row"><b>${esc(p.name)}</b>${p.home ? `<span class="pl-dir">${t("pl.home")}</span>` : ""}</div>
      ${sub ? `<div class="muted pl-sub">${esc(sub)}</div>` : ""}
      ${rank != null ? `<div class="pl-bar" aria-hidden="true"><i style="width:${w.toFixed(1)}%"></i></div>` : ""}
      ${statsHTML(p)}
    </div></div>`;
}

/** Home card: the top three places of the last 90 days (home not ranked, api_level 27; hidden places are not sent). */
export function placesCardHTML(r: PlacesResp) {
  const top = r.places.filter(p => !p.home && !p.hidden).slice(0, 3);
  if (!top.length) return "";
  const max = Math.max(...top.map(p => p.arrivals));
  return `<div class="section-title">${t("pl.title")} <a class="link" data-places>${t("pl.open")}</a></div>
    <div class="card pl-card" data-places>
      ${top.map((p, i) => `<div class="pl-mini">
        <span class="pl-rank">${i + 1}</span>
        <div class="pl-body"><div class="row"><b>${esc(p.name)}</b><span class="muted">${t("pl.arrivalsN", { n: fmtNum(p.arrivals) })}</span></div>
          <div class="pl-bar" aria-hidden="true"><i style="width:${(max > 0 ? Math.max(2, p.arrivals / max * 100) : 0).toFixed(1)}%"></i></div></div>
      </div>`).join("")}
      <div class="muted small-note">${t("pl.cardNote", { n: 90 })}</div>
    </div>`;
}

function seg(id: string, items: { v: string; label: string; on: boolean }[]) {
  return `<div class="seg" id="${id}">${items.map(i => `<span data-v="${i.v}" class="${i.on ? "on" : ""}">${esc(i.label)}</span>`).join("")}</div>`;
}

/** The choices on screen, so coming back from a place shows the same list. */
let lastSort: PlaceSort = "visits";
let lastDays: number | null = 365;
let showHidden = false;

export async function showPlaces(view: HTMLElement, carId: number, back: () => void, nav: PlacesNav) {
  const sort = lastSort, days = lastDays;
  view.innerHTML = `<button class="back" data-title="${t("pl.pageTitle")}">${t("common.back")}</button>
    <div class="pl-tools">
      ${seg("pl-period", PERIODS.map(d => ({ v: String(d ?? "all"), label: periodLabel(d), on: d === days })))}
      ${seg("pl-sort", SORTS.map(s => ({ v: s, label: t(`pl.sort.${s}`), on: s === sort })))}
    </div>
    <div id="pl-body"><div class="pane muted" style="text-align:center">${t("common.loading")}</div></div>`;
  (view.querySelector(".back") as HTMLElement).onclick = back;
  view.querySelectorAll<HTMLElement>("#pl-period span").forEach(el => el.onclick = () => {
    const v = el.dataset.v === "all" ? null : Number(el.dataset.v);
    if (v !== lastDays) { lastDays = v; void showPlaces(view, carId, back, nav); }
  });
  view.querySelectorAll<HTMLElement>("#pl-sort span").forEach(el => el.onclick = () => {
    const v = el.dataset.v as PlaceSort;
    if (v !== lastSort) { lastSort = v; void showPlaces(view, carId, back, nav); }
  });
  const body = view.querySelector<HTMLElement>("#pl-body")!;
  await serverReady();
  if (lacks("places")) {
    body.innerHTML = `<div class="error card-error">${ic("alert")} ${esc(featureText("places"))}</div><div class="muted">${t("pl.needServer")}</div>`;
    return;
  }
  let r: PlacesResp;
  try {
    r = await api<PlacesResp>(`/api/cars/${carId}/places?sort=${sort}&limit=100${days != null ? `&days=${days}` : ""}${lacks("placeHide") ? "" : "&include_hidden=true"}`);
  } catch (e) {
    if (lastSort !== sort || lastDays !== days || !document.body.contains(body)) return;
    body.innerHTML = `<div class="error card-error">${ic("alert")} ${esc(t("pl.err", { e: (e as Error).message || "" }))}
      <button class="retry">${t("common.retry")}</button></div>`;
    (body.querySelector(".retry") as HTMLElement).onclick = () => showPlaces(view, carId, back, nav);
    return;
  }
  if (lastSort !== sort || lastDays !== days || !document.body.contains(body)) return;   // another choice was made meanwhile
  // home first (not ranked), then the ranking, then hidden places (collapsed); older servers send neither flag
  const visible = r.places.filter(p => !p.hidden), hidden = r.places.filter(p => p.hidden);
  const home = visible.filter(p => p.home), ranked = visible.filter(p => !p.home);
  const total = r.total - (lacks("placeHide") ? 0 : r.hidden ?? 0), shown = visible.length;
  const max = Math.max(0, ...ranked.map(p => metric(p, sort)));
  const hiddenHTML = hidden.length ? `<div class="pl-hidden-head muted small-note">${t("pl.hiddenN", { n: fmtNum(r.hidden ?? hidden.length) })}
      <a class="link" data-toggle-hidden>${t(showHidden ? "pl.hideHidden" : "pl.showHidden")}</a></div>
      ${showHidden ? hidden.map(p => rowHTML(p, null, max, sort)).join("") : ""}` : "";
  body.innerHTML = shown || hidden.length
    ? `${shown ? `<div class="muted small-note pl-count">${t(total > shown ? "pl.countTop" : "pl.count", { n: fmtNum(total), k: shown })}</div>` : `<div class="empty">${ic("pin")}<span>${t("pl.empty")}</span></div>`}
       ${home.map(p => rowHTML(p, null, max, sort)).join("")}
       ${ranked.map((p, i) => rowHTML(p, i + 1, max, sort)).join("")}
       ${hiddenHTML}
       <div class="muted small-note pl-hint">${t("pl.hint")}${canWrite() ? ` ${t("pl.hintRename")}` : ""}</div>`
    : `<div class="empty">${ic("pin")}<span>${t("pl.empty")}</span></div>`;
  body.querySelectorAll<HTMLElement>("[data-place]").forEach(el => el.onclick = () => nav.place(Number(el.dataset.place)));
  body.querySelector<HTMLElement>("[data-toggle-hidden]")?.addEventListener("click", () => { showHidden = !showHidden; void showPlaces(view, carId, back, nav); });
}

/** Which list the place page shows, kept for back navigation from a drive or charge. */
let lastTab: "drives" | "charges" = "drives";

export async function showPlace(view: HTMLElement, carId: number, addressId: number, back: () => void, nav: PlacesNav, restore = false) {
  if (!restore) lastTab = "drives";
  view.innerHTML = `<button class="back" data-title="${t("pl.pageTitle")}">${t("common.back")}</button>
    <div id="pl-head"><div class="pane muted" style="text-align:center">${t("common.loading")}</div></div>`;
  (view.querySelector(".back") as HTMLElement).onclick = back;
  const head = view.querySelector<HTMLElement>("#pl-head")!;
  await serverReady();
  if (lacks("places")) {
    head.innerHTML = `<div class="error card-error">${ic("alert")} ${esc(featureText("places"))}</div><div class="muted">${t("pl.needServer")}</div>`;
    return;
  }
  let p: PlaceStat | undefined;
  try {
    p = (await api<PlacesResp>(`/api/cars/${carId}/places?address_id=${addressId}`)).places[0];
  } catch (e) {
    if (!document.body.contains(head)) return;
    head.innerHTML = `<div class="error card-error">${ic("alert")} ${esc(t("pl.err", { e: (e as Error).message || "" }))}
      <button class="retry">${t("common.retry")}</button></div>`;
    (head.querySelector(".retry") as HTMLElement).onclick = () => showPlace(view, carId, addressId, back, nav, restore);
    return;
  }
  if (!document.body.contains(head)) return;
  if (!p) { head.innerHTML = `<div class="empty">${ic("pin")}<span>${t("pl.notFound")}</span></div>`; return; }
  const place = p;
  const again = () => showPlace(view, carId, addressId, back, nav, true);
  const name = canWrite()
    ? `<span class="place" data-addr="${place.address_id}">${esc(place.name)}<span class="pen">✎</span></span>` : esc(place.name);
  const since = place.first_visit ? t("pl.since", { m: monthLabel(place.first_visit.slice(0, 7)) }) : "";
  head.innerHTML = `<h2>${name}</h2>
    <div class="muted">${esc([place.alias && place.geofence !== place.alias ? place.geofence : null, place.city, since].filter(Boolean).join(" · ") || "")}${canWrite() ? `${place.city || since ? " · " : ""}${t("common.tapPlace")}` : ""}</div>
    <div class="grid">
      <div><small>${t("pl.sort.visits")}</small><b>${fmtNum(place.arrivals)}</b></div>
      <div><small>${t("pl.stayTotal")}</small><b>${esc(fmtStay(place.stay_min))}</b></div>
      <div><small>${t("pl.stayAvg")}</small><b>${esc(fmtStay(place.avg_stay_min))}</b></div>
      <div><small>${t("pl.sort.charges")}</small><b>${fmtNum(place.charges)}</b></div>
      <div><small>${t("pl.energy")}</small><b>${fmtNum(place.energy_kwh, 0)} kWh</b></div>
      <div><small>${t("pl.last")}</small><b>${place.last_visit ? esc(fmtDate(place.last_visit)) : "—"}</b></div>
    </div>
    ${placeActionsHTML(place)}
    <div class="seg-tabs" id="pl-tabs"><button data-tab="drives">${t("pl.drives")}</button><button data-tab="charges">${t("pl.charges")}</button></div>
    <div class="list-toolbar" style="display:none"><div></div><div class="tb-right" id="pl-tb"></div></div>
    <div id="pl-list"></div>`;
  const ids = place.address_ids?.length ? place.address_ids : [place.address_id];
  const idSet = new Set(ids);
  head.querySelector<HTMLElement>(".place")?.addEventListener("click", () => nav.rename(ids, place.name ?? "", !!place.alias, again));
  bindPlaceActions(head, place, ids, again);
  // a merged place: its lists cover every address (address_ids=); one address keeps the api_level 24 query
  const filter = ids.length > 1 ? `address_ids=${ids.join(",")}` : `address_id=${addressId}`;
  const byId = new Map<number, Drive>();
  const listEl = head.querySelector<HTMLElement>("#pl-list")!, tb = head.querySelector<HTMLElement>("#pl-tb")!;
  let leave = () => {};
  const monthHead = (m: string, n: number) => `<b>${monthLabel(m)}</b><span>${t("pl.monthCount", { n })}</span>`;
  const show = (tab: "drives" | "charges", keep: boolean) => {
    lastTab = tab;
    head.querySelectorAll<HTMLElement>("#pl-tabs button").forEach(b => b.classList.toggle("on", b.dataset.tab === tab));
    leave();
    if (tab === "drives") {
      const l = infiniteList<Drive>({
        container: listEl, toolbar: tb, key: `place-drives:${carId}:${addressId}`, path: `/api/drives?x=1&car_id=${carId}&${filter}`,
        paging: true, carId, monthsSupported: false, allowJump: false, restore: keep, dateOf: d => d.start_date, empty: t("pl.noDrives"),
        header: (m, _tot, loaded) => monthHead(m, countDrives(loaded)),
        card: d => { byId.set(d.id, d); return folded(d, true) ? "" : `<div class="card" data-drive="${d.id}">
          <div class="row"><b>${esc(d.start_address)} → ${esc(d.end_address)}</b>${d.end_address_id != null && idSet.has(d.end_address_id) ? `<span class="pl-dir">${t("pl.arrive")}</span>` : `<span class="pl-dir out">${t("pl.leave")}</span>`}</div>
          <div class="row muted">${fmtDate(d.start_date)} · ${fmtDur(d.duration_min)}</div>
          <div class="stats"><span>${ic("ruler")} ${fmtNum(d.distance_km, 1)} km</span><span>${ic("battery")} ${d.start_battery_level ?? "—"}% → ${d.end_battery_level ?? "—"}%</span></div>
          ${reposChip(d, true)}
        </div>`; },
        bind: root => { bindRepos(root, byId, id => { l.leave(); nav.drive(id); });
          root.querySelectorAll<HTMLElement>("[data-drive]").forEach(el => el.onclick = () => { l.leave(); nav.drive(Number(el.dataset.drive)); }); },
      });
      leave = () => l.leave();
    } else {
      const l = infiniteList<Charge>({
        container: listEl, toolbar: tb, key: `place-charges:${carId}:${addressId}`, path: `/api/charges?x=1&car_id=${carId}&${filter}`,
        paging: true, carId, monthsSupported: false, allowJump: false, restore: keep, dateOf: c => c.start_date, empty: t("pl.noCharges"),
        header: (m, _tot, loaded) => monthHead(m, loaded.length),
        card: c => `<div class="card" data-charge="${c.id}">
          <div class="row"><b>${fmtDate(c.start_date)}</b><span class="muted">${fmtDur(c.duration_min)}</span></div>
          <div class="stats"><span>${ic("bolt")} +${fmtNum(c.charge_energy_added, 2)} kWh</span><span>${ic("battery")} ${c.start_battery_level ?? "—"}% → ${c.end_battery_level ?? "—"}%</span></div>
        </div>`,
        bind: root => root.querySelectorAll<HTMLElement>("[data-charge]").forEach(el => el.onclick = () => { l.leave(); nav.charge(Number(el.dataset.charge)); }),
      });
      leave = () => l.leave();
    }
  };
  head.querySelectorAll<HTMLElement>("#pl-tabs button").forEach(b => b.onclick = () => { if (b.dataset.tab !== lastTab) show(b.dataset.tab as "drives" | "charges", false); });
  show(lastTab, restore);
}

/** api_level 27: the place's home / hidden state, and (full-access devices) the buttons that change it. */
function placeActionsHTML(p: PlaceStat) {
  if (lacks("placeHide") || p.home === undefined) return "";
  const state = [p.home ? `<span class="pl-dir">${ic("home")} ${t("pl.home")}</span>` : "", p.hidden ? `<span class="pl-dir out">${t("pl.isHidden")}</span>` : ""].filter(Boolean).join(" ");
  if (!canWrite()) return state ? `<div class="pl-state">${state}</div>` : "";
  return `${state ? `<div class="pl-state">${state}</div>` : ""}
    <div class="btn-row pl-actions">
      <button class="ghost" data-act="home">${ic("home")} ${t(p.home ? "pl.notHome" : "pl.setHome")}</button>
      <button class="ghost" data-act="hide">${t(p.hidden ? "pl.unhide" : "pl.hide")}</button>
    </div>
    <div class="muted small-note pl-act-note">${t("pl.homeNote")}</div>`;
}

function bindPlaceActions(root: HTMLElement, p: PlaceStat, ids: number[], done: () => void) {
  const note = root.querySelector<HTMLElement>(".pl-act-note");
  const run = async (btn: HTMLButtonElement, f: () => Promise<unknown>) => {
    root.querySelectorAll<HTMLButtonElement>(".pl-actions button").forEach(b => b.disabled = true);
    try { await f(); done(); }
    catch (e) {
      root.querySelectorAll<HTMLButtonElement>(".pl-actions button").forEach(b => b.disabled = false);
      if (note) { note.textContent = t("pl.actErr", { e: (e as Error).message || "" }); note.classList.add("error"); }
      btn.focus();
    }
  };
  root.querySelector<HTMLButtonElement>('[data-act="home"]')?.addEventListener("click", e =>
    // every address of the place gets the same charge category (home, or other for "not home")
    void run(e.currentTarget as HTMLButtonElement, async () => { for (const id of ids) await setCategory(id, p.home ? "other" : "home"); }));
  root.querySelector<HTMLButtonElement>('[data-act="hide"]')?.addEventListener("click", e =>
    void run(e.currentTarget as HTMLButtonElement, () => api("/api/places/hidden", "PUT", { address_ids: ids, hidden: !p.hidden })));
}
