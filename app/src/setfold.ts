// SPDX-License-Identifier: AGPL-3.0-or-later
// Settings: each section can be folded by tapping its title; the state is kept on this device only.
import { t } from "./i18n";
import { skey } from "./demo";
import { ic } from "./icons";

/** Sections start folded until opened once (owner decision 2026-12-10); the server section is not foldable. */
const DEFAULT_OPEN = false;
const KEY = () => skey("drivelens-settings-fold");
type FoldState = Record<string, boolean>;   // section key → open

function read(): FoldState {
  try { const v = JSON.parse(localStorage.getItem(KEY()) || "{}"); return v && typeof v === "object" ? v : {}; } catch { return {}; }
}
const isOpen = (k: string) => read()[k] ?? DEFAULT_OPEN;
function setOpen(k: string, open: boolean) {
  const s = read(); s[k] = open;
  try { localStorage.setItem(KEY(), JSON.stringify(s)); } catch { /* storage unavailable: lasts until the page is left */ }
}

/** Key of a foldable title: `data-fold` on titles written by the Settings screen, else the id of the slot that a module
 *  renders into (`notify-slot` → `notify`). Titles with neither (the server section) are not foldable. */
function keyOf(title: HTMLElement): string | null {
  if (title.dataset.fold) return title.dataset.fold;
  const p = title.parentElement;
  return p?.id.endsWith("-slot") ? p.id.slice(0, -5) : null;
}
/** What a title folds: inside a slot everything after it (the module owns the slot), else the next element. */
function targets(title: HTMLElement): Element[] {
  if (title.dataset.fold) return title.nextElementSibling ? [title.nextElementSibling] : [];
  const out: Element[] = [];
  for (let e = title.nextElementSibling; e; e = e.nextElementSibling) out.push(e);
  return out;
}

function apply(title: HTMLElement, k: string) {
  const open = isOpen(k);
  title.classList.toggle("folded", !open);
  title.setAttribute("aria-expanded", String(open));
  targets(title).forEach(e => e.classList.toggle("fold-hidden", !open));
}

function bind(root: HTMLElement) {
  root.querySelectorAll<HTMLElement>(".section-title").forEach(title => {
    const k = keyOf(title); if (!k) return;
    if (!title.dataset.foldBound) {
      title.dataset.foldBound = "1";
      title.classList.add("fold-title");
      title.setAttribute("role", "button"); title.tabIndex = 0;
      title.title = t("set.foldHint");
      title.insertAdjacentHTML("beforeend", `<span class="fold-chev" aria-hidden="true">${ic("chevDown")}</span>`);
      const toggle = () => { setOpen(k, !isOpen(k)); apply(title, k); };
      title.addEventListener("click", e => { if (!(e.target as Element).closest("a, button, input, select")) toggle(); });
      title.addEventListener("keydown", e => { if ((e.key === "Enter" || e.key === " ") && e.target === title) { e.preventDefault(); toggle(); } });
    }
    apply(title, k);
  });
}

/** Call once after the Settings screen is rendered. Modules fill their slots later and re-render them on changes,
 *  so new titles and contents are picked up as they appear; the observer stops when Settings is left. */
export function mountSettingsFold(root: HTMLElement) {
  bind(root);
  const marker = root.querySelector(".set-title");
  const obs = new MutationObserver(() => {
    if (!marker?.isConnected) { obs.disconnect(); return; }
    bind(root);
  });
  obs.observe(root, { childList: true, subtree: true });
}
