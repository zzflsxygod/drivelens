// SPDX-License-Identifier: AGPL-3.0-or-later
// Web / PWA glue (web build only): service worker (app shell cache), install prompt, theme-color, update toast.
// Tauri apps never register a service worker (__WEB_BUILD__ is false there, and isTauri() is checked again at runtime).
import { t } from "./i18n";
import { isTauri } from "./platform";
import { depth } from "./nav";

interface BIPEvent extends Event { prompt(): Promise<void>; userChoice: Promise<{ outcome: "accepted" | "dismissed" }> }
let deferred: BIPEvent | null = null;
const listeners: (() => void)[] = [];
export const onInstallChange = (f: () => void) => { listeners.push(f); };

export const isWeb = () => !isTauri();
export const isStandalone = () => matchMedia("(display-mode: standalone)").matches || (navigator as Navigator & { standalone?: boolean }).standalone === true;
/** iPhone / iPad Safari (iPadOS reports itself as a Mac with touch). No install prompt there: Share → Add to Home Screen. */
export const isIOS = () => /iPad|iPhone|iPod/.test(navigator.userAgent) || (navigator.platform === "MacIntel" && navigator.maxTouchPoints > 1);
/** "prompt": Chrome/Edge/Android offered an install prompt · "ios": manual steps · "" = installed or not installable. */
export function installMode(): "prompt" | "ios" | "" {
  if (!isWeb() || isStandalone()) return "";
  if (deferred) return "prompt";
  return isIOS() ? "ios" : "";
}
export async function promptInstall(): Promise<boolean> {
  const d = deferred; if (!d) return false;
  deferred = null;
  await d.prompt();
  const r = await d.userChoice.catch(() => ({ outcome: "dismissed" as const }));
  listeners.forEach(f => f());
  return r.outcome === "accepted";
}

const COLORS = { light: "#f3f4f7", dark: "#07080a" };
function syncThemeColor() {
  const c = document.documentElement.dataset.theme === "dark" ? COLORS.dark : COLORS.light;
  document.querySelectorAll<HTMLMetaElement>('meta[name="theme-color"]').forEach(m => { m.content = c; m.removeAttribute("media"); });
}

/** At most one toast: a second call updates the one that is showing (its button then runs the newer action). */
function toast(text: string, action: string, onAction: () => void) {
  const old = document.querySelector<HTMLElement>(".pwa-toast");
  if (old) { old.querySelector("span")!.textContent = text; const b = old.querySelector("button")!; b.textContent = action; b.onclick = onAction; return; }
  const el = document.createElement("div"); el.className = "pwa-toast"; el.setAttribute("role", "status");
  el.innerHTML = `<span></span><button type="button" class="primary small"></button>`;
  el.querySelector("span")!.textContent = text;
  const b = el.querySelector("button")!; b.textContent = action; b.onclick = onAction;
  document.body.appendChild(el);
  requestAnimationFrame(() => el.classList.add("in"));
}

/** True when reloading now loses nothing the user would miss: 首页 root with no sheet, menu or setup wizard open,
 *  no text field in use. Anything else keeps the current page and leaves the update to the toast. */
function idle(): boolean {
  if (document.body.classList.contains("setup-mode") || depth() > 0) return false;
  const a = document.activeElement as HTMLElement | null;
  return !(a && (a.isContentEditable || /^(INPUT|TEXTAREA|SELECT)$/.test(a.tagName)));
}

/** Installed PWAs and pinned tabs can stay open for days: look for a new version this often while visible. */
const CHECK_EVERY = 30 * 60_000;
/** Before the first tap or key press after start-up, a found update is applied at once (it looks like part of loading). */
const EARLY_MS = 10_000;

function registerSW() {
  if (!("serviceWorker" in navigator) || !window.isSecureContext) return;
  const sw = navigator.serviceWorker;
  window.addEventListener("load", async () => {
    try {
      // a page that had no controller yet (first visit) gets one when the first worker claims it: that is not an update
      const hadController = !!sw.controller;
      const t0 = Date.now();
      let touched = false;
      const touch = () => { touched = true; };
      addEventListener("pointerdown", touch, { once: true, capture: true });
      addEventListener("keydown", touch, { once: true, capture: true });

      const reg = await sw.register("/sw.js", { scope: "/", updateViaCache: "none" });
      let accepted = false;
      const apply = (w: ServiceWorker) => { accepted = true; w.postMessage("skipWaiting"); };
      /** A new worker is installed and waiting: take it now when that is harmless, otherwise offer the toast. */
      const offer = (w: ServiceWorker) => {
        if (!sw.controller) return;
        const early = !touched && Date.now() - t0 < EARLY_MS;
        if ((document.visibilityState === "hidden" || early) && idle()) { apply(w); return; }
        toast(t("pwa.update"), t("pwa.reload"), () => apply(w));
      };
      if (reg.waiting) offer(reg.waiting);
      reg.addEventListener("updatefound", () => {
        const w = reg.installing; if (!w) return;
        w.addEventListener("statechange", () => { if (w.state === "installed") offer(w); });
      });
      let reloading = false;
      sw.addEventListener("controllerchange", () => {
        if (reloading || !hadController) return;
        // this tab accepted the update, or another tab did and nothing is in progress here: reload into the new version.
        // Otherwise keep the page (its files stay cached until the next update) and offer the reload.
        if (accepted || idle() || document.visibilityState === "hidden") { reloading = true; location.reload(); }
        else toast(t("pwa.update"), t("pwa.reload"), () => { reloading = true; location.reload(); });
      });
      const check = () => { reg.update().catch(() => {}); };
      document.addEventListener("visibilitychange", () => {
        if (document.visibilityState === "visible") check();
        // leaving the app (switching away, locking the phone): the moment nobody sees a reload
        else if (reg.waiting && idle()) apply(reg.waiting);
      });
      addEventListener("online", check);
      setInterval(() => { if (document.visibilityState === "visible") check(); }, CHECK_EVERY);
    } catch (e) { console.warn("service worker", e); }
  });
}

export function initWeb() {
  if (!isWeb()) return;
  const root = document.documentElement;
  root.classList.add("web");
  if (isStandalone()) root.classList.add("standalone");
  if (isIOS()) root.classList.add("ios");
  window.addEventListener("beforeinstallprompt", e => { e.preventDefault(); deferred = e as BIPEvent; listeners.forEach(f => f()); });
  window.addEventListener("appinstalled", () => { deferred = null; listeners.forEach(f => f()); });
  if (__WEB_BUILD__) {
    syncThemeColor();
    new MutationObserver(syncThemeColor).observe(root, { attributes: true, attributeFilter: ["data-theme"] });
    registerSW();
  }
}
