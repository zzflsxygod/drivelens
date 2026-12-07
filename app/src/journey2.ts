// SPDX-License-Identifier: AGPL-3.0-or-later
// Journeys phase 2 (api_level 11): cover image, share card, weather per drive, energy by speed band.
import { ic } from "./icons";
import { canNativeShare, canNativeSave, nativeShareImage, nativeSaveImage } from "./platform";
import { api, fmtMoney } from "./api";
import { downloadBlob } from "./export";
import type { DriveMap } from "./map";
import { t, currentLang, fmtDateTime } from "./i18n";

const esc = (s: unknown) => String(s ?? "—").replace(/[&<>"']/g, c => `&#${c.charCodeAt(0)};`);
const n = (v: number | null | undefined, d = 1) => v == null ? "—" : v.toFixed(d);

export interface DWeather { drive_id: number; temp_c: number | null; precip_mm: number | null; source: string | null }
export interface Band { key: string; label: string; distance_km: number; energy_kwh: number; wh_km: number | null; duration_min: number; share: number }

// ---------------- cover ----------------
export async function loadCover(id: number): Promise<string | null> {
  try { return (await api<{ image: string | null }>(`/api/journeys/${id}/cover`)).image; } catch { return null; }
}
/** Current map view as a JPEG data URL (≤ maxW px wide). Needs preserveDrawingBuffer (set in DriveMap). */
export async function mapSnapshot(m: DriveMap | null, maxW = 1080, q = 0.82): Promise<string | null> {
  if (!m) return null;
  const map = m.map;
  // wait until the style, the route sources and all tiles are fully rendered, then one more frame
  const ready = () => map.isStyleLoaded() && map.areTilesLoaded() && (!map.getSource("jroute") || map.isSourceLoaded("jroute"));
  for (let i = 0; i < 3 && !ready(); i++)
    await new Promise<void>(r => { const t = setTimeout(r, 4000); map.once("idle", () => { clearTimeout(t); r(); }); });
  await new Promise<void>(r => { const t = setTimeout(r, 1500); map.once("idle", () => { clearTimeout(t); r(); }); map.triggerRepaint(); });
  try {
    const src = map.getCanvas();
    const scale = Math.min(1, maxW / src.width);
    const c = document.createElement("canvas"); c.width = Math.round(src.width * scale); c.height = Math.round(src.height * scale);
    c.getContext("2d")!.drawImage(src, 0, 0, c.width, c.height);
    return c.toDataURL("image/jpeg", q);
  } catch { return null; }
}
/** Pick an image file → JPEG data URL (EXIF orientation applied, long edge ≤ maxEdge, ≤ ~maxBytes). */
export async function photoToCover(file: File, maxEdge = 1600, maxBytes = 500_000): Promise<string> {
  let bmp: ImageBitmap;
  try { bmp = await createImageBitmap(file, { imageOrientation: "from-image" }); }
  catch { throw new Error(t("j2.badImage")); }
  const sc = Math.min(1, maxEdge / Math.max(bmp.width, bmp.height));
  let w = Math.round(bmp.width * sc), h = Math.round(bmp.height * sc);
  const enc = (q: number) => { const c = document.createElement("canvas"); c.width = w; c.height = h;
    const g = c.getContext("2d")!; g.fillStyle = "#fff"; g.fillRect(0, 0, w, h); g.drawImage(bmp, 0, 0, w, h); return c.toDataURL("image/jpeg", q); };
  const bytes = (u: string) => Math.floor((u.length - u.indexOf(",") - 1) * 3 / 4);
  let q = 0.82, out = enc(q);
  while (bytes(out) > maxBytes && q > 0.5) { q -= 0.08; out = enc(q); }
  while (bytes(out) > maxBytes && w > 400) { w = Math.round(w * 0.8); h = Math.round(h * 0.8); out = enc(q); }
  bmp.close();
  return out;
}
export const saveCover = (id: number, image: string) => api(`/api/journeys/${id}/cover`, "PUT", { image });
export const resetCover = (id: number) => api(`/api/journeys/${id}/cover`, "DELETE");

// ---------------- weather ----------------
export async function loadWeather(id: number) {
  return api<{ drives: DWeather[]; partial: boolean }>(`/api/journeys/${id}/weather`);
}
export const weatherChip = (w: DWeather | undefined) => !w || w.temp_c == null ? "" :
  `<span class="wx">${w.precip_mm && w.precip_mm >= 0.1 ? ic("rain") : ic("sun")} ${n(w.temp_c, 0)}°C${w.precip_mm && w.precip_mm >= 0.1 ? ` · ${n(w.precip_mm, 1)} mm` : ""}</span>`;

/** Table: each drive's temperature / rain next to its efficiency, with a bar for Wh/km. */
export function weatherTable(drives: { id: number; start_date: string; distance_km: number | null; efficiency_wh_km: number | null }[], ws: DWeather[]) {
  const byId = new Map(ws.map(w => [w.drive_id, w]));
  const rows = drives.filter(d => (d.distance_km ?? 0) >= 1);
  if (!rows.length) return `<div class="muted small-note">${t("j2.noDrives")}</div>`;
  const max = Math.max(...rows.map(d => d.efficiency_wh_km ?? 0), 1);
  const temps = rows.map(d => byId.get(d.id)?.temp_c).filter((t): t is number => t != null);
  // simple read-out: efficiency in the colder vs warmer half
  let insight = "";
  if (temps.length >= 4) {
    const med = [...temps].sort((a, b) => a - b)[Math.floor(temps.length / 2)];
    const avg = (f: (t: number) => boolean) => { const a = rows.filter(d => { const t = byId.get(d.id)?.temp_c; return t != null && f(t); });
      const km = a.reduce((s, d) => s + (d.distance_km ?? 0), 0); return km ? a.reduce((s, d) => s + (d.efficiency_wh_km ?? 0) * (d.distance_km ?? 0), 0) / km : null; };
    const lo = avg(t => t < med), hi = avg(t => t >= med);
    if (lo != null && hi != null) insight = `<div class="muted small-note">${t("j2.wxInsight", { t: n(med, 0), lo: n(lo, 0), hi: n(hi, 0) })}</div>`;
  }
  return `<div class="wx-table">${rows.map(d => { const w = byId.get(d.id); const e = d.efficiency_wh_km;
    const rain = w?.precip_mm != null && w.precip_mm >= 0.1;
    return `<div class="wx-row"><span class="wx-t">${fmtDateTime(d.start_date)}</span>
      <span class="wx-w">${w?.temp_c != null ? `${rain ? ic("rain") : ic("sun")} ${n(w.temp_c, 0)}°C${rain ? ` ${n(w.precip_mm, 1)}mm` : ""}` : "—"}</span>
      <span class="wx-bar"><i style="width:${e != null && e > 0 ? Math.max(4, e / max * 100) : 0}%"></i></span><b>${n(e, 0)}</b></div>`; }).join("")}</div>${insight}
    <div class="muted small-note">${t("j2.wxNote")}</div>`;
}

// ---------------- speed bands ----------------
export async function loadBands(id: number) { return api<{ bands: Band[]; method: string }>(`/api/journeys/${id}/speed-bands`); }
const BAND_COLOR: Record<string, string> = { city: "var(--ch-2)", suburb: "var(--amber)", highway: "var(--green)" };
/** Localized from the band key (the server's Chinese label is only a fallback for unknown keys). */
const bandLabel = (b: Band) => b.key in BAND_COLOR ? t(`band.${b.key}` as "band.city") : b.label;
export function bandsHTML(r: { bands: Band[]; method: string }) {
  const tot = r.bands.reduce((a, b) => a + b.distance_km, 0);
  if (tot < 0.5) return `<div class="muted small-note">${t("j2.noTrack")}</div>`;
  const maxE = Math.max(...r.bands.map(b => b.wh_km ?? 0), 1);
  const share = `<div class="band-share">${r.bands.filter(b => b.share > 0).map(b => `<i style="width:${b.share}%;background:${BAND_COLOR[b.key]}" title="${bandLabel(b)} ${b.share}%"></i>`).join("")}</div>`;
  return share + r.bands.map(b => `<div class="band-row">
      <span class="band-l"><i style="background:${BAND_COLOR[b.key]}"></i>${bandLabel(b)}<small>${b.key === "city" ? "&lt;40" : b.key === "suburb" ? "40–80" : "&gt;80"} km/h</small></span>
      <span class="band-d">${n(b.distance_km, 0)} km<small>${n(b.share, 0)}% · ${n(b.energy_kwh, 1)} kWh</small></span>
      <span class="band-e"><span class="band-bar"><i style="width:${b.wh_km ? b.wh_km / maxE * 100 : 0}%;background:${BAND_COLOR[b.key]}"></i></span><b>${b.wh_km ?? "—"}</b><small>Wh/km</small></span>
    </div>`).join("") +
    `<div class="muted small-note">${t("j2.bandNote", { m: r.method === "power" ? t("j2.mPower") : r.method === "mixed" ? t("j2.mMixed") : t("j2.mDist") })}</div>`;
}

// ---------------- share card ----------------
export interface CardData { title: string; dateText: string; days: number; distance_km: number; energy_kwh: number; wh_km: number | null;
  costs: { currency: string | null; amount: number }[]; drives: number; charges: number; from: string; to: string;
  image: string | null; route: [number, number][] }

function loadImg(src: string) { return new Promise<HTMLImageElement>((ok, no) => { const i = new Image(); i.onload = () => ok(i); i.onerror = no; i.src = src; }); }

/** 1080×1350 PNG: map (cover / snapshot, or a drawn route), title, key numbers. */
export async function renderCard(d: CardData, dark: boolean): Promise<HTMLCanvasElement> {
  const W = 1080, H = 1350, MH = 760;
  const c = document.createElement("canvas"); c.width = W; c.height = H;
  const g = c.getContext("2d")!;
  const bg = dark ? "#0f1116" : "#ffffff", fg = dark ? "#eef0f4" : "#0b0e14", mu = dark ? "#8a92a2" : "#5a6272", red = dark ? "#ff5468" : "#c4122f";
  const accent = dark ? "#00e5ff" : "#006a9e", green = dark ? "#00e08f" : "#047857";
  g.fillStyle = bg; g.fillRect(0, 0, W, H);
  let drewImage = false;
  if (d.image) {
    try { const im = await loadImg(d.image); const s = Math.max(W / im.width, MH / im.height);
      g.save(); g.beginPath(); g.rect(0, 0, W, MH); g.clip();
      g.drawImage(im, (W - im.width * s) / 2, (MH - im.height * s) / 2, im.width * s, im.height * s); g.restore(); drewImage = true; } catch { /* fall back */ }
  }
  if (!drewImage) {
    g.fillStyle = dark ? "#161920" : "#eceef2"; g.fillRect(0, 0, W, MH);
    const pts = d.route; if (pts.length > 1) {
      const xs = pts.map(p => p[0]), ys = pts.map(p => p[1]);
      const [x0, x1, y0, y1] = [Math.min(...xs), Math.max(...xs), Math.min(...ys), Math.max(...ys)];
      const k = Math.cos((y0 + y1) / 2 * Math.PI / 180);
      const sc = Math.min((W - 160) / Math.max((x1 - x0) * k, 1e-6), (MH - 160) / Math.max(y1 - y0, 1e-6));
      const px = (p: [number, number]) => [W / 2 + (p[0] - (x0 + x1) / 2) * k * sc, MH / 2 - (p[1] - (y0 + y1) / 2) * sc];
      g.lineJoin = g.lineCap = "round";
      for (const [w, col] of [[16, dark ? "#07080acc" : "#ffffffcc"], [8, accent]] as [number, string][]) {
        g.strokeStyle = col; g.lineWidth = w; g.beginPath(); pts.forEach((p, i) => { const [x, y] = px(p); i ? g.lineTo(x, y) : g.moveTo(x, y); }); g.stroke();
      }
      for (const [p, col] of [[pts[0], green], [pts[pts.length - 1], red]] as [[number, number], string][]) {
        const [x, y] = px(p); g.fillStyle = "#fff"; g.beginPath(); g.arc(x, y, 16, 0, 7); g.fill(); g.fillStyle = col; g.beginPath(); g.arc(x, y, 10, 0, 7); g.fill();
      }
    }
  }
  const grd = g.createLinearGradient(0, MH - 140, 0, MH); grd.addColorStop(0, bg + "00"); grd.addColorStop(1, bg); g.fillStyle = grd; g.fillRect(0, MH - 140, W, 140);
  const fam = currentLang() === "ja" ? `"Hiragino Sans", "Yu Gothic UI", "Meiryo", "Noto Sans CJK JP", "PingFang SC", sans-serif` : `"PingFang SC", "Microsoft YaHei", "Yu Gothic UI", "Noto Sans CJK SC", sans-serif`;
  const font = (sz: number, w = 400) => `${w} ${sz}px -apple-system, ${fam}`;
  const fit = (str: string, max: number) => { let s = str; while (g.measureText(s).width > max && s.length > 1) s = s.slice(0, -2) + "…"; return s; };
  g.textBaseline = "alphabetic";
  g.fillStyle = fg; g.font = font(64, 700); g.fillText(fit(d.title, W - 120), 60, MH + 50);
  g.fillStyle = mu; g.font = font(32); g.fillText(fit(t("card.meta", { date: d.dateText, days: d.days, drives: d.drives }) + (d.charges ? t("card.metaCharges", { n: d.charges }) : ""), W - 120), 60, MH + 106);
  g.fillText(fit(`${d.from} → ${d.to}`, W - 120), 60, MH + 152);
  const cost = d.costs.length ? d.costs.map(m => fmtMoney(m.amount, m.currency)).join(" + ") : "—";
  const cells: [string, string, string][] = [[t("card.distance"), n(d.distance_km, 0), "km"], [t("card.used"), n(d.energy_kwh, 1), "kWh"], [t("card.eff"), n(d.wh_km, 0), "Wh/km"], [t("card.cost"), cost, ""]];
  const cw = (W - 120) / 4, top = MH + 210;
  cells.forEach(([k, v, u], i) => {
    const x = 60 + i * cw;
    g.fillStyle = mu; g.font = font(28); g.fillText(k, x, top + 30);
    g.fillStyle = fg; g.font = font(v.length > 7 ? 40 : 54, 700); g.fillText(fit(v, cw - 16), x, top + 96);
    if (u) { const vw = g.measureText(fit(v, cw - 16)).width; g.fillStyle = mu; g.font = font(26); g.fillText(u, x + Math.min(vw + 8, cw - 70), top + 96); }
  });
  g.save(); g.translate(72, H - 88); g.rotate(Math.PI / 4); g.fillStyle = accent; g.fillRect(-11, -11, 22, 22); g.restore();
  g.fillStyle = fg; g.font = font(34, 700); g.fillText("DriveLens", 100, H - 76);
  g.fillStyle = mu; g.font = font(24); g.textAlign = "right"; g.fillText(drewImage && !d.image?.startsWith("data:image/png") ? "© OpenFreeMap © OpenStreetMap" : "", W - 60, H - 78); g.textAlign = "left";
  return c;
}

export const canvasPng = (canvas: HTMLCanvasElement) =>
  new Promise<Blob>((ok, no) => canvas.toBlob(b => b ? ok(b) : no(new Error("toBlob failed")), "image/png"));
/** Android app: system share sheet; browsers: Web Share with files. */
export const canShareImage = () => canNativeShare() || typeof navigator.canShare === "function";

/** Save a PNG on the device; returns the status text. Android: MediaStore → Pictures/DriveLens (Android 10+, older
 *  versions fall back to the share sheet); browsers: download. */
export async function saveImage(png: Blob, fileName: string): Promise<string> {
  if (canNativeSave()) {
    const r = await nativeSaveImage(png, fileName);
    if (!r) return t("share.savedPictures", { f: fileName });
    if (r !== "unsupported") return t("share.fail", { e: r });
    const r2 = await nativeShareImage(png, fileName, t("share.title")); return r2 ? t("share.fail", { e: r2 }) : "";
  }
  downloadBlob(png, fileName); return t("share.saved", { f: fileName });
}
/** Share a PNG through the platform share sheet; returns the status text ("" on success or user cancel). */
export async function shareImage(png: Blob, fileName: string): Promise<string> {
  if (canNativeShare()) { const r = await nativeShareImage(png, fileName, t("share.title")); return r ? t("share.fail", { e: r }) : ""; }
  try { const f = new File([png], fileName, { type: "image/png" });
    if (!navigator.canShare({ files: [f] })) return t("share.noShare");
    await navigator.share({ files: [f], title: fileName }); return ""; }
  catch (e) { return (e as Error).name !== "AbortError" ? t("share.fail", { e: (e as Error).message }) : ""; }
}

/** Preview modal: 保存图片 (download) / 复制 (clipboard) / 分享 (Web Share when it supports files). */
export function shareDialog(canvas: HTMLCanvasElement, fileName: string) {
  const dlg = document.createElement("div"); dlg.className = "modal";
  const url = canvas.toDataURL("image/png");
  const native = canNativeShare();   // Android app: system share sheet + save to Pictures
  const canShare = canShareImage();
  const canCopy = !native && typeof ClipboardItem !== "undefined";
  dlg.innerHTML = `<div class="sheet share-sheet"><h3>${t("share.title")}</h3><img class="share-img" src="${url}" alt="${t("share.title")}">
    <div id="shmsg" class="muted"></div>
    <div class="btns"><button id="sh-close" class="ghost">${t("common.close")}</button>${canCopy ? `<button id="sh-copy" class="ghost">${t("share.copy")}</button>` : ""}
      ${canShare ? `<button id="sh-share" class="ghost">${t("share.share")}</button>` : ""}<button id="sh-save" class="primary small">${t("share.save")}</button></div></div>`;
  document.body.appendChild(dlg);
  const msg = (s: string) => { dlg.querySelector("#shmsg")!.textContent = s; };
  const blob = () => canvasPng(canvas);
  const close = () => dlg.remove();
  dlg.onclick = e => { if (e.target === dlg) close(); };
  (dlg.querySelector("#sh-close") as HTMLElement).onclick = close;
  (dlg.querySelector("#sh-save") as HTMLElement).onclick = async () => { const r = await saveImage(await blob(), fileName); if (r) msg(r); };
  const cp = dlg.querySelector<HTMLElement>("#sh-copy");
  if (cp) cp.onclick = async () => {
    try { await navigator.clipboard.write([new ClipboardItem({ "image/png": blob() })]); msg(t("share.copied")); }
    catch (e) { msg(t("share.copyFail", { e: (e as Error).message })); }
  };
  const sh = dlg.querySelector<HTMLElement>("#sh-share");
  if (sh) sh.onclick = async () => { const r = await shareImage(await blob(), fileName); if (r) msg(r); };
}
