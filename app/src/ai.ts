// SPDX-License-Identifier: AGPL-3.0-or-later
// Settings › Connect AI assistant (drivelens-api 0.20.0+, api_level 26): the server's MCP URL, a read-only connection
// code for OAuth clients (claude.ai custom connectors, Claude Desktop / mobile) and a read-only token for clients that
// take a header (Claude Code, other MCP clients), and the switch that turns the server's MCP endpoint on or off.
// Shown only to sessions that may manage devices.
import { t } from "./i18n";
import { ic } from "./icons";
import { api, loadSettings } from "./api";
import { canWrite } from "./auth";
import { lacks, serverInfo, setServerMcp } from "./version";
import { createPairing, pairWithCode } from "./auth";
import { manageable } from "./devices";

const esc = (s: unknown) => String(s ?? "").replace(/[&<>"']/g, c => `&#${c.charCodeAt(0)};`);
export const mcpUrl = () => loadSettings().apiUrl.replace(/\/+$/, "") + "/mcp";

async function copy(text: string, btn: HTMLElement) {
  const was = btn.innerHTML;
  try { await navigator.clipboard.writeText(text); btn.innerHTML = `${ic("check")}${esc(t("ai.copied"))}`; }
  catch { btn.textContent = t("ai.copyFail"); }
  setTimeout(() => { if (btn.isConnected) btn.innerHTML = was; }, 1600);
}

const ttlSelect = () => `<label>${t("ai.ttl")}<select id="ai-ttl">
  <option value="30">${t("dev.ttlDays", { n: 30 })}</option><option value="90" selected>${t("dev.ttlDays", { n: 90 })}</option>
  <option value="365">${t("dev.ttlDays", { n: 365 })}</option><option value="0">${t("dev.ttlNone")}</option></select></label>`;

/** One sheet for both flows: "code" (OAuth: the code is typed on the server's authorize page) or "token" (header). */
function aiSheet(kind: "code" | "token", onDone: () => void) {
  const dlg = document.createElement("div");
  dlg.className = "modal";
  const url = mcpUrl();
  dlg.innerHTML = `<div class="sheet pair-sheet ai-sheet"><h3>${t(kind === "code" ? "ai.codeTitle" : "ai.tokenTitle")}</h3>
    <div id="ai-pick"><p class="muted small">${t(kind === "code" ? "ai.codeIntro" : "ai.tokenIntro")}</p>${ttlSelect()}
      <button id="ai-go" class="primary">${t(kind === "code" ? "ai.codeIssue" : "ai.tokenIssue")}</button></div>
    <div id="ai-show" hidden></div>
    <div id="ai-msg" aria-live="polite"></div>
    <div class="btns"><button id="cancel" class="ghost">${t("common.close")}</button></div></div>`;
  document.body.appendChild(dlg);
  const $ = <T extends HTMLElement>(s: string) => dlg.querySelector(s) as T;
  let timer = 0;
  const close = () => { clearInterval(timer); dlg.remove(); };
  dlg.onclick = e => { if (e.target === dlg) close(); };
  $("#cancel").onclick = close;
  $("#ai-go").onclick = async () => {
    const go = $<HTMLButtonElement>("#ai-go");
    go.disabled = true; $("#ai-msg").innerHTML = "";
    const ttl = Number($<HTMLSelectElement>("#ai-ttl").value) || null;
    try {
      const p = await createPairing("read", ttl);
      if (!dlg.isConnected) return;
      $("#ai-pick").hidden = true; $("#ai-show").hidden = false;
      if (kind === "code") {
        $("#ai-show").innerHTML = `<div class="pair-code" id="ai-code" aria-live="polite">${esc(p.code)}</div><div class="pair-left" id="ai-left"></div>
          <ol class="pair-steps small"><li>${t("ai.codeStep1", { url: `<code>${esc(url)}</code>` })}</li><li>${t("ai.codeStep2")}</li><li>${t("ai.codeStep3")}</li></ol>
          <p class="muted tiny">${t("ai.codeNote")}</p>`;
        const end = Date.now() + Math.min(Math.max(Date.parse(p.expires_at) - Date.now(), 0) || 600e3, 600e3);
        const tick = () => {
          const left = Math.max(0, Math.round((end - Date.now()) / 1000));
          $("#ai-left").textContent = left ? t("dev.left", { t: `${Math.floor(left / 60)}:${String(left % 60).padStart(2, "0")}` }) : t("dev.expired");
          if (!left) { clearInterval(timer); $("#ai-code").classList.add("expired"); }
        };
        tick(); timer = window.setInterval(tick, 1000);
      } else {
        // redeem the code right away: this browser gets the token once and shows it; nothing is stored here
        const r = await pairWithCode(loadSettings().apiUrl, p.code, t("ai.tokenDevice"));
        if (!dlg.isConnected) return;
        const cmd = `claude mcp add --transport http drivelens ${url} --header "Authorization: Bearer ${r.token}"`;
        $("#ai-show").innerHTML = `<p class="small">${t("ai.tokenOnce")}</p>
          <label>${t("ai.token")}<textarea id="ai-token" class="ai-mono" rows="2" readonly>${esc(r.token)}</textarea></label>
          <button type="button" class="ghost small" id="ai-copy-token">${ic("copy")}${t("ai.copy")}</button>
          <label>${t("ai.cmd")}<textarea id="ai-cmd" class="ai-mono" rows="5" readonly>${esc(cmd)}</textarea></label>
          <button type="button" class="ghost small" id="ai-copy-cmd">${ic("copy")}${t("ai.copy")}</button>
          <p class="muted tiny">${t("ai.tokenNote", { name: esc(r.device.name) })}</p>`;
        $("#ai-copy-token").onclick = () => void copy(r.token, $("#ai-copy-token"));
        $("#ai-copy-cmd").onclick = () => void copy(cmd, $("#ai-copy-cmd"));
        onDone();
      }
    } catch (e) {
      go.disabled = false;
      $("#ai-msg").innerHTML = `<div class="error">${esc((e as Error).message)}</div>`;
    }
  };
}

interface McpSetting { enabled: boolean; locked: boolean }
interface SettingsResp { available: boolean; mcp?: McpSetting }

const sw = (on: boolean, disabled: boolean) =>
  `<span class="nt-switch${on ? " on" : ""}"><input type="checkbox" role="switch" id="ai-on"${on ? " checked" : ""}${disabled ? " disabled" : ""}><i aria-hidden="true"></i></span>`;

/** Settings › Connect AI assistant. Hidden for read-only devices, servers without device auth and servers older than level 26.
 *  The switch is stored on the server (PUT /api/settings `{mcp: {enabled}}`) and takes effect at once. */
export function mountAiConnect(slot: HTMLElement, onDevicesChanged: () => void) {
  void manageable().then(async me => {
    if (!slot.isConnected || !me || lacks("mcp")) { slot.innerHTML = ""; return; }
    let r: SettingsResp | null = null;
    try { r = await api<SettingsResp>("/api/settings"); } catch { /* fall back to /health */ }
    if (!slot.isConnected) return;
    let state: McpSetting = r?.mcp ?? { enabled: serverInfo().mcp === true, locked: false };
    const canSwitch = !!r?.available && canWrite() && !state.locked;
    const render = (msg = "") => {
      const on = state.enabled;
      const note = state.locked ? t("ai.locked") : !r?.available ? t("ai.noStore") : !canWrite() ? t("ai.readOnly") : "";
      slot.innerHTML = `<div class="section-title"><span>${t("ai.title")}</span></div>
      <div class="card ai-card nt-card${on ? " on" : ""}">
        <label class="nt-row${canSwitch ? "" : " dis"}" for="ai-on"><span class="nt-ico" aria-hidden="true">${ic("spark")}</span>
          <span class="nt-txt"><b>${t("ai.switch")}</b><small class="muted">${t("ai.switchSub")}</small></span>${sw(on, !canSwitch)}</label>
        <p class="small">${t("ai.intro")}</p>
        ${on ? `<div class="ai-url"><code id="ai-url">${esc(mcpUrl())}</code>
            <button type="button" class="ghost small" id="ai-copy-url" aria-label="${esc(t("ai.copyUrl"))}">${ic("copy")}${t("ai.copy")}</button></div>
          <p class="muted tiny">${t("ai.privacy")}</p>
          <div class="dev-actions"><button type="button" id="ai-code" class="primary small">${t("ai.codeIssue")}</button>
            <button type="button" id="ai-token" class="ghost small">${t("ai.tokenBtn")}</button></div>
          <p class="muted tiny">${t("ai.manage")}</p>`
        : `<p class="muted small">${t("ai.off")}</p>`}
        ${note ? `<p class="muted tiny">${esc(note)}</p>` : ""}
        <p class="muted tiny" id="ai-msg" aria-live="polite">${esc(msg)}</p>
      </div>`;
      const box = slot.querySelector<HTMLInputElement>("#ai-on")!;
      box.onchange = async () => {
        const want = box.checked;
        box.disabled = true; box.closest(".nt-switch")?.classList.toggle("on", want);
        slot.querySelector<HTMLElement>("#ai-msg")!.textContent = t("rp.saving");
        try {
          const res = await api<SettingsResp>("/api/settings", "PUT", { mcp: { enabled: want } });
          if (res.mcp) state = res.mcp;
          setServerMcp(state.enabled);
          if (slot.isConnected) render();
        } catch (e) {
          if (slot.isConnected) render((e as Error).message);
        }
      };
      if (!on) return;
      slot.querySelector<HTMLElement>("#ai-copy-url")!.onclick = e => void copy(mcpUrl(), e.currentTarget as HTMLElement);
      slot.querySelector<HTMLElement>("#ai-code")!.onclick = () => aiSheet("code", onDevicesChanged);
      slot.querySelector<HTMLElement>("#ai-token")!.onclick = () => aiSheet("token", onDevicesChanged);
    };
    render();
  });
}
