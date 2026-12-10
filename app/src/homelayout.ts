// SPDX-License-Identifier: AGPL-3.0-or-later
// Home layout: the order of the Home cards below the vehicle card, chosen in Settings and kept on this device only.
import { t } from "./i18n";
import { skey } from "./demo";
import { ic } from "./icons";
import { lacks, type Feature } from "./version";

/** Movable Home sections (the vehicle card stays on top). Ids are the `sec-<id>` element suffixes; the order is the default. */
export const HOME_MODULES = ["map", "month", "battery", "vampire", "cc", "temp", "places", "drive", "charge", "totals"] as const;
export type HomeModule = typeof HOME_MODULES[number];
/** Server feature a card needs; a card the server lacks is not listed in Settings (its place in the order is kept). */
const NEEDS: Partial<Record<HomeModule, Feature>> = { battery: "insights", vampire: "vampire", cc: "chargingCost", temp: "temperature", places: "places" };
const LABEL: Record<HomeModule, () => string> = {
  map: () => t("home.modMap"), month: () => t("home.modMonth"), battery: () => t("bat.title"), vampire: () => t("vamp.title"),
  cc: () => t("cc.title"), temp: () => t("temp.title"), places: () => t("pl.title"), drive: () => t("home.lastDrive"),
  charge: () => t("home.lastCharge"), totals: () => t("home.totals"),
};
export const moduleLabel = (m: HomeModule) => LABEL[m]();

/** Device-local, not a server cache (so not under `drivelens-home-`, which a server switch clears); demo mode has its own key. */
const KEY = () => skey("drivelens-layout-home");
/** `hidden` is reserved for hiding cards later; it is kept but not used yet. */
interface Stored { order?: string[]; hidden?: string[] }

function read(): Stored {
  try { const v = JSON.parse(localStorage.getItem(KEY()) || "{}"); return v && typeof v === "object" ? v : {}; } catch { return {}; }
}
const isModule = (s: unknown): s is HomeModule => typeof s === "string" && (HOME_MODULES as readonly string[]).includes(s);

/** Stored order, cleaned: unknown ids and duplicates dropped; a card missing from it (e.g. added in a later version)
 *  goes right after the card that precedes it in the default order, or first when none does. */
export function homeOrder(): HomeModule[] {
  const raw = read().order;
  const out: HomeModule[] = [];
  if (Array.isArray(raw)) for (const s of raw) if (isModule(s) && !out.includes(s)) out.push(s);
  HOME_MODULES.forEach((m, i) => {
    if (out.includes(m)) return;
    const prev = HOME_MODULES.slice(0, i).reverse().find(p => out.includes(p));
    out.splice(prev ? out.indexOf(prev) + 1 : 0, 0, m);
  });
  return out;
}
export const isDefaultOrder = () => homeOrder().every((m, i) => m === HOME_MODULES[i]);
function saveOrder(order: HomeModule[] | null) {
  const s = read();
  if (order) s.order = order; else delete s.order;
  try {
    if (Object.keys(s).length) localStorage.setItem(KEY(), JSON.stringify(s)); else localStorage.removeItem(KEY());
  } catch { /* storage full / unavailable: the order lasts until reload */ }
}

/** Settings › Home layout: one row per card with up / down buttons, plus "Restore default order". */
export function mountHomeLayout(slot: HTMLElement) {
  const render = (focus?: { id: HomeModule; dir: "up" | "down" }) => {
    const order = homeOrder();
    const shown = order.filter(m => !(NEEDS[m] && lacks(NEEDS[m]!)));
    slot.innerHTML = `<div class="section-title"><span>${t("set.homeLayout")}</span></div>
      <div class="card set-group hl-card">
        <p class="muted">${t("set.homeLayoutHint")}</p>
        <ol class="hl-list">
          <li class="hl-row hl-fixed"><span class="hl-name">${t("set.homeLayoutHero")}</span><span class="muted small">${t("set.homeLayoutFixed")}</span></li>
          ${shown.map((m, i) => `<li class="hl-row" data-mod="${m}"><span class="hl-name">${moduleLabel(m)}</span>
            <span class="hl-btns">
              <button class="icon-btn hl-btn" data-dir="up" aria-label="${t("set.moveUp", { n: moduleLabel(m) })}" ${i === 0 ? "disabled" : ""}>${ic("arrowUp")}</button>
              <button class="icon-btn hl-btn" data-dir="down" aria-label="${t("set.moveDown", { n: moduleLabel(m) })}" ${i === shown.length - 1 ? "disabled" : ""}>${ic("arrowDown")}</button>
            </span></li>`).join("")}
        </ol>
        <p><button class="ghost small" id="hl-reset" ${isDefaultOrder() ? "disabled" : ""}>${t("set.homeLayoutReset")}</button></p>
      </div>`;
    slot.querySelectorAll<HTMLButtonElement>(".hl-btn").forEach(b => b.onclick = () => {
      const id = b.closest<HTMLElement>("[data-mod]")!.dataset.mod as HomeModule, dir = b.dataset.dir as "up" | "down";
      // swap with the nearest listed neighbour; cards the server lacks keep their slots
      const j = shown.indexOf(id), other = shown[dir === "up" ? j - 1 : j + 1];
      if (!other) return;
      const a = order.indexOf(id), c = order.indexOf(other);
      [order[a], order[c]] = [order[c], order[a]];
      saveOrder(order);
      render({ id, dir });
    });
    (slot.querySelector("#hl-reset") as HTMLButtonElement).onclick = () => { saveOrder(null); render(); };
    if (focus) {
      // keep the keyboard / screen-reader focus on the moved card; at an edge, on its other button
      const row = slot.querySelector<HTMLElement>(`[data-mod="${focus.id}"]`);
      const btn = row?.querySelector<HTMLButtonElement>(`[data-dir="${focus.dir}"]`);
      (btn && !btn.disabled ? btn : row?.querySelector<HTMLButtonElement>(`[data-dir="${focus.dir === "up" ? "down" : "up"}"]`))?.focus();
    }
  };
  render();
}
