// SPDX-License-Identifier: AGPL-3.0-or-later
// Re-parking (api_level ≥ 25): a short drive that leaves a place again soon after arriving and ends at the same place
// is a "repositioning". The server marks it (drive `reposition_of` / `repositions`); lists fold it under the drive it
// belongs to, and Settings › Re-park merging edits the shared thresholds (GET/PUT /api/settings).
import { api, type Drive } from "./api";
import { canWrite } from "./auth";
import { ic } from "./icons";
import { t, fmtNum, fmtDur, fmtDateTime as fmtDate } from "./i18n";
import { featureText, lacks, serverReady } from "./version";

export interface RepositionCfg { minutes: number; km: number }
interface SettingsResp { reposition: RepositionCfg; available: boolean; defaults?: { reposition: RepositionCfg } }

const esc = (s: unknown) => String(s ?? "—").replace(/[&<>"']/g, c => `&#${c.charCodeAt(0)};`);

/** A repositioning that the list folds under its drive (not while searching or selecting: the parent may be missing). */
export const folded = (d: Drive, fold: boolean) => fold && d.reposition_of != null;

/** Drives that count as drives (repositionings left out), as the server's drive counts. */
export const countDrives = (ds: Drive[]) => ds.filter(d => d.reposition_of == null).length;

/** "Includes 1 re-park" chip on a drive card; the folded drives open below it (see `bindRepos`). */
export function reposChip(d: Drive, fold: boolean) {
  const k = d.repositions?.length ?? 0;
  if (!fold || !k) return "";
  return `<button type="button" class="rp-chip" data-rp="${d.id}" aria-expanded="false">${ic("pin")}${t("rp.includes", { n: k })}<span class="rp-chev" aria-hidden="true">▾</span></button>
    <div class="rp-kids" data-rp-kids="${d.id}" hidden></div>`;
}

/** Badge on a repositioning shown on its own (search results, select mode, journey without its parent). */
export const reposBadge = (d: Drive) => d.reposition_of != null ? `<span class="pl-dir out rp-badge">${t("rp.badge")}</span>` : "";

function kidRow(d: Drive) {
  return `<div class="rp-kid" data-rp-drive="${d.id}">
    <span>${ic("route")} ${esc(fmtDate(d.start_date))}</span>
    <span class="muted">${fmtNum(d.distance_km, 1)} km · ${esc(fmtDur(d.duration_min))}</span></div>`;
}

/** Chip clicks: open / close the folded drives (from `known`, else fetched), a row opens that drive. */
export function bindRepos(root: HTMLElement, known: Map<number, Drive>, open: (id: number) => void) {
  root.querySelectorAll<HTMLElement>(".rp-chip[data-rp]").forEach(btn => {
    if (btn.dataset.bound) return;
    btn.dataset.bound = "1";
    btn.onclick = async e => {
      e.stopPropagation();
      const id = Number(btn.dataset.rp);
      const box = root.querySelector<HTMLElement>(`[data-rp-kids="${id}"]`);
      const parent = known.get(id);
      if (!box || !parent) return;
      const on = box.hidden === true;
      box.hidden = !on; btn.setAttribute("aria-expanded", String(on)); btn.classList.toggle("on", on);
      if (!on || box.dataset.done) return;
      box.innerHTML = `<div class="muted">${t("common.loading")}</div>`;
      const kids = await Promise.all((parent.repositions ?? []).map(k => known.get(k) ?? api<Drive>(`/api/drives/${k}`).catch(() => null)));
      box.dataset.done = "1";
      box.innerHTML = kids.filter((k): k is Drive => !!k).map(kidRow).join("") || `<div class="muted">—</div>`;
      box.onclick = ev => ev.stopPropagation();
      box.querySelectorAll<HTMLElement>("[data-rp-drive]").forEach(r => r.onclick = ev => { ev.stopPropagation(); open(Number(r.dataset.rpDrive)); });
    };
  });
}

// ---------------- Settings › Re-park merging ----------------
const clampMin = (v: number) => Math.min(60, Math.max(0, Math.round(v)));
const clampKm = (v: number) => Math.min(5, Math.max(0.1, Math.round(v * 10) / 10));

export async function mountRepositionSettings(el: HTMLElement) {
  await serverReady();
  if (!document.body.contains(el)) return;
  const head = `<div class="section-title"><span>${t("rp.title")}</span></div>`;
  if (lacks("reposition")) {
    el.innerHTML = `${head}<div class="card set-group"><p class="muted">${esc(featureText("reposition"))}</p></div>`;
    return;
  }
  el.innerHTML = `${head}<div class="card set-group"><div class="muted">${t("common.loading")}</div></div>`;
  let r: SettingsResp;
  try { r = await api<SettingsResp>("/api/settings"); }
  catch (e) {
    el.innerHTML = `${head}<div class="card set-group"><p class="error">${esc((e as Error).message)}</p></div>`;
    return;
  }
  if (!document.body.contains(el)) return;
  const rw = canWrite() && r.available;
  const dis = rw ? "" : " disabled";
  el.innerHTML = `${head}<div class="card set-group">
    <label>${t("rp.minutes")}<span class="unit-field"><input id="rp-min" type="number" inputmode="numeric" min="0" max="60" step="1" autocomplete="off" enterkeyhint="done" value="${r.reposition.minutes}"${dis}><span class="unit-suf" aria-hidden="true">${t("rp.minUnit")}</span></span></label>
    <label>${t("rp.km")}<span class="unit-field"><input id="rp-km" type="number" inputmode="decimal" min="0.1" max="5" step="0.1" autocomplete="off" enterkeyhint="done" value="${r.reposition.km}"${dis}><span class="unit-suf" aria-hidden="true">km</span></span></label>
    <p class="muted">${t("rp.hint")}</p>
    <p class="muted">${t("rp.scope")}</p>
    ${!canWrite() ? `<p class="muted">${t("rp.readOnly")}</p>` : !r.available ? `<p class="muted">${t("rp.unavailable")}</p>` : ""}
    <p class="muted" id="rp-msg" aria-live="polite"></p></div>`;
  if (!rw) return;
  const minIn = el.querySelector<HTMLInputElement>("#rp-min")!, kmIn = el.querySelector<HTMLInputElement>("#rp-km")!;
  const msg = el.querySelector<HTMLElement>("#rp-msg")!;
  let saved = r.reposition;
  const commit = async () => {
    const m = Number(minIn.value), k = Number(kmIn.value);
    const next = { minutes: Number.isFinite(m) && minIn.value.trim() !== "" ? clampMin(m) : saved.minutes,
                   km: Number.isFinite(k) && kmIn.value.trim() !== "" ? clampKm(k) : saved.km };
    minIn.value = String(next.minutes); kmIn.value = String(next.km);
    if (next.minutes === saved.minutes && next.km === saved.km) return;
    msg.textContent = t("rp.saving");
    try {
      const res = await api<SettingsResp>("/api/settings", "PUT", { reposition: next });
      saved = res.reposition; minIn.value = String(saved.minutes); kmIn.value = String(saved.km);
      msg.textContent = saved.minutes === 0 ? t("rp.savedOff") : t("rp.saved");
    } catch (e) {
      minIn.value = String(saved.minutes); kmIn.value = String(saved.km);
      msg.textContent = (e as Error).message;
    }
  };
  for (const inp of [minIn, kmIn]) {
    inp.onchange = () => void commit();
    inp.onkeydown = e => { if (e.key === "Enter" && !e.isComposing) { e.preventDefault(); inp.blur(); } };
  }
}
