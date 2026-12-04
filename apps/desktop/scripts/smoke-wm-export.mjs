// CDP smoke for issue #14: export button, watermark list panel, dark polish.
// Uses Node 24 built-in WebSocket. Run: node scripts/smoke-wm-export.mjs
import { readFileSync, existsSync, rmSync } from "node:fs";

const wsUrl = process.argv[2];
const pdfPath = process.argv[3];
const pngOut = process.argv[4] ?? "/tmp/pdftool-smoke-output";
if (!wsUrl || !pdfPath) throw new Error("usage: node smoke-wm-export.mjs <ws-url> <pdf-path> [png-out]");

let msgId = 0;
const pending = new Map();
const ws = new WebSocket(wsUrl);
await new Promise((res, rej) => { ws.onopen = res; ws.onerror = rej; });
ws.onmessage = (ev) => {
  const msg = JSON.parse(ev.data);
  if (msg.id && pending.has(msg.id)) {
    const { resolve, reject } = pending.get(msg.id);
    pending.delete(msg.id);
    msg.error ? reject(new Error(JSON.stringify(msg.error))) : resolve(msg.result);
  }
};
function send(method, params = {}) {
  const id = ++msgId;
  return new Promise((resolve, reject) => {
    pending.set(id, { resolve, reject });
    ws.send(JSON.stringify({ id, method, params }));
  });
}
async function evalJs(expression) {
  const r = await send("Runtime.evaluate", { expression, awaitPromise: true, returnByValue: true });
  if (r.exceptionDetails) throw new Error("eval failed: " + JSON.stringify(r.exceptionDetails).slice(0, 500));
  return r.result.value;
}
const results = [];
const check = (name, ok, detail = "") => { results.push([name, ok, detail]); console.log(`${ok ? "PASS" : "FAIL"}  ${name}${detail ? "  — " + detail : ""}`); };

await send("Page.enable");
await send("Runtime.enable");

// open the demo pdf through the boot param
await send("Page.navigate", { url: `http://tauri.localhost/?open=${encodeURIComponent(pdfPath)}` });
await new Promise((r) => setTimeout(r, 4000));

// 1. export button exists and is enabled
const btn = await evalJs(`(() => { const b=[...document.querySelectorAll("button")].find(x=>x.title==="把当前页画布导出为 PNG"); return b? {disabled:b.disabled}:null })()`);
check("toolbar 导出本页 button present", !!btn, JSON.stringify(btn));
check("导出本页 enabled with open doc", btn && btn.disabled === false);

// 2. canvas toBlob produces a non-empty PNG (the data path the button uses)
const blobSize = await evalJs(`new Promise(r=>{const c=document.querySelector("canvas"); c.toBlob(b=>r(b?b.size:-1),"image/png")})`);
check("canvas.toBlob png non-empty", typeof blobSize === "number" && blobSize > 1000, `size=${blobSize}`);

// 3. save_canvas_png invoke over IPC with a JSON number array (Vec<u8>)
if (existsSync(pngOut)) rmSync(pngOut);
const written = await evalJs(`window.__TAURI_INTERNALS__.invoke("save_canvas_png",{path:${JSON.stringify(pngOut)},bytes:[137,80,78,71,13,10,26,10,1,2,3]})`);
await new Promise((r) => setTimeout(r, 500));
check("save_canvas_png invoke returns path", typeof written === "string" && written.length > 0, String(written));
check("saved png exists on disk", existsSync(pngOut));
if (existsSync(pngOut)) {
  const bytes = readFileSync(pngOut);
  check("saved bytes match (PNG magic + payload)", bytes.length === 11 && bytes[0] === 0x89 && bytes[1] === 0x50, `len=${bytes.length}`);
  rmSync(pngOut);
}

// 4. watermark list UI flow: 页面 tab → 查看水印 → 运行 → result panel renders (stub = 0 items)
await evalJs(`[...document.querySelectorAll('[role="tab"]')].find(b=>b.textContent==="页面")?.click()`);
await new Promise((r) => setTimeout(r, 300));
await evalJs(`[...document.querySelectorAll(".action")].find(b=>b.textContent.includes("查看水印"))?.click()`);
await new Promise((r) => setTimeout(r, 300));
await evalJs(`[...document.querySelectorAll('.inspector button[type="submit"]')].find(b=>b.textContent==="运行")?.click()`);
await new Promise((r) => setTimeout(r, 1500));
const panel = await evalJs(`(() => { const h=document.querySelector(".result-panel h2"); const e=document.querySelector(".result-empty"); return {h:h?.textContent??null, empty:e?.textContent??null} })()`);
check("watermark panel rendered", panel && (panel.h ?? "").startsWith("水印列表"), JSON.stringify(panel));
check("stub list shows 没有检测到水印", panel && panel.empty === "没有检测到水印", JSON.stringify(panel));

// 5. dark polish: chip vars + badge vars under emulated dark scheme
await send("Emulation.setEmulatedMedia", { features: [{ name: "prefers-color-scheme", value: "dark" }] });
await new Promise((r) => setTimeout(r, 300));
const dark = await evalJs(`(() => { const s=getComputedStyle(document.documentElement); return {chipBg:s.getPropertyValue("--chip-bg").trim(), chipBorder:s.getPropertyValue("--chip-border").trim(), successBg:s.getPropertyValue("--success-bg").trim(), warnBg:s.getPropertyValue("--warn-bg").trim(), warnText:s.getPropertyValue("--warn-text").trim()} })()`);
check("dark --chip-bg inset", dark.chipBg === "#1b1813", JSON.stringify(dark));
check("dark --chip-border brightened", dark.chipBorder === "#46402f");
check("dark badge bgs tuned", dark.successBg === "#263d24" && dark.warnBg === "#3e2e1a");
check("dark badge text tuned", dark.warnText === "#edb98a");

// chip visual: computed style of an injected .annot-row inside the live document (stub list has 0 rows)
const chipStyle = await evalJs(`(() => { const el=document.createElement("button"); el.className="annot-row"; document.body.appendChild(el); const s=getComputedStyle(el); const out={bg:s.backgroundColor, border:s.borderColor}; el.remove(); return out })()`);
check("chip element uses dark vars", chipStyle && chipStyle.bg === "rgb(27, 24, 19)", JSON.stringify(chipStyle));

// back to light: chip must stay raised (unchanged light behavior)
await send("Emulation.setEmulatedMedia", { features: [{ name: "prefers-color-scheme", value: "light" }] });
await new Promise((r) => setTimeout(r, 300));
const lightChip = await evalJs(`(() => { const el=document.createElement("button"); el.className="annot-row"; document.body.appendChild(el); const s=getComputedStyle(el).backgroundColor; el.remove(); return s })()`);
check("light chip unchanged (raised bg)", lightChip === "rgb(255, 253, 248)", String(lightChip));

const failed = results.filter(([, ok]) => !ok);
console.log(`\n${results.length - failed.length}/${results.length} checks passed`);
process.exit(failed.length ? 1 : 0);
