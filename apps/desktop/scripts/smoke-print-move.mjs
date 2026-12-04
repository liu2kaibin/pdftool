// CDP smoke for issue #16: print button + print DOM, move_paths / image opacity wiring.
// Uses Node 24 built-in WebSocket. Run: node scripts/smoke-print-move.mjs <ws-url> <pdf-path>
import { existsSync, rmSync } from "node:fs";

const wsUrl = process.argv[2];
const pdfPath = process.argv[3];
const outPdf = process.argv[4] ?? "/tmp/pdftool-smoke-output";
if (!wsUrl || !pdfPath) throw new Error("usage: node smoke-print-move.mjs <ws-url> <pdf-path> [out-pdf]");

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
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

await send("Page.enable");
await send("Runtime.enable");

// open the demo pdf through the boot param
await send("Page.navigate", { url: `http://tauri.localhost/?open=${encodeURIComponent(pdfPath)}` });
await sleep(4000);

// 1. print button present and enabled with an open doc
const printBtn = await evalJs(`(() => { const b=[...document.querySelectorAll("button")].find(x=>x.title==="用系统打印对话框打印整个文档"); return b? {disabled:b.disabled}:null })()`);
check("toolbar 打印 button present", !!printBtn, JSON.stringify(printBtn));
check("打印 enabled with open doc", printBtn && printBtn.disabled === false);

// 2. patch window.print (avoid native dialog), click, assert call + print DOM structure.
// The container is removed 300ms after print() returns, so inspect inside that window.
await evalJs(`window.__printCalled = 0; window.print = () => { window.__printCalled += 1; };`);
await evalJs(`[...document.querySelectorAll("button")].find(x=>x.title==="用系统打印对话框打印整个文档")?.click()`);
let printCalled = 0;
for (let i = 0; i < 50 && printCalled === 0; i++) {
  await sleep(100);
  printCalled = (await evalJs(`window.__printCalled`)) ?? 0;
}
const printState = await evalJs(`(() => { const pages=[...document.querySelectorAll(".print-root .print-page")]; return { called: window.__printCalled, pageImgCount: pages.length, alts: pages.map(i=>i.alt) } })()`);
check("window.print() invoked by button", printCalled >= 1, JSON.stringify(printState));
check("print DOM: one img per page", printState.pageImgCount === 2, `imgs=${printState.pageImgCount}`);
await sleep(700);
const cleaned = await evalJs(`({ rootGone: !document.querySelector(".print-root"), appBack: !!document.querySelector(".app") })`);
check("print container removed after print", cleaned.rootGone === true && cleaned.appBack === true, JSON.stringify(cleaned));

// 3. print layout ground truth: mount a .print-root with two page imgs, then Page.printToPDF —
// one sheet per image must come out (2 pages). getComputedStyle can't show fragmentation or the
// real page box on screen, so printToPDF is the check that matters.
await evalJs(`(() => { const px="data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg=="; const root=document.createElement("div"); root.className="print-root"; for (let i=0;i<2;i++){const img=document.createElement("img"); img.className="print-page"; img.src=px; root.appendChild(img);} document.body.appendChild(root); return true })()`);
const pdf = await send("Page.printToPDF", { printBackground: true, marginTop: 0, marginBottom: 0, marginLeft: 0, marginRight: 0 });
await evalJs(`document.querySelector(".print-root")?.remove()`);
const pdfPages = pdf && pdf.data ? Buffer.from(pdf.data, "base64").toString("latin1").match(/\/Type \/Page[^s]/g)?.length ?? 0 : -1;
check("printToPDF: one sheet per page image", pdfPages === 2, `pages=${pdfPages}`);

// 4. 编辑 tab → 平移矢量图形: action present, drag overlay armed, fields rendered
await evalJs(`[...document.querySelectorAll('[role="tab"]')].find(b=>b.textContent==="编辑")?.click()`);
await sleep(300);
await evalJs(`[...document.querySelectorAll(".action")].find(b=>b.textContent.includes("平移矢量图形"))?.click()`);
await sleep(300);
const moveUi = await evalJs(`(() => { const overlay=document.querySelector(".canvas-overlay"); const labels=[...document.querySelectorAll(".inspector .field span")].map(s=>s.textContent); return { drag: !!overlay && overlay.className.includes("drag"), hasDx: labels.some(t=>t&&t.includes("dx")), hasDy: labels.some(t=>t&&t.includes("dy")), rect: labels.some(t=>t&&t.includes("矩形")) } })()`);
check("平移矢量图形 action selectable", moveUi.hasDx && moveUi.hasDy && moveUi.rect, JSON.stringify(moveUi));
check("move_paths arms canvas drag (RECT_DRAG_ACTIONS)", moveUi.drag === true, JSON.stringify(moveUi));

// 5. images.set_opacity action present with 图片名 + 不透明度 fields
await evalJs(`[...document.querySelectorAll(".action")].find(b=>b.textContent.includes("图片透明度"))?.click()`);
await sleep(300);
const opUi = await evalJs(`(() => { const hint=document.querySelector(".panel-hint"); const labels=[...document.querySelectorAll(".inspector .field span")].map(s=>s.textContent); return { hint: hint?.textContent ?? null, hasName: labels.some(t=>t&&t.includes("图片名")), hasOpacity: labels.some(t=>t&&t.includes("不透明度")) } })()`);
check("图片透明度 action with fields + hint", opUi.hasName && opUi.hasOpacity && (opUi.hint ?? "").includes("列出图片"), JSON.stringify(opUi));

// 6. invoke edit.move_paths over IPC on a doc without paths: ok + report structure
if (existsSync(outPdf)) rmSync(outPdf);
const moveRes = await evalJs(`window.__TAURI_INTERNALS__.invoke("run_operation",{operation:"edit.move_paths",input:${JSON.stringify(pdfPath)},password:null,output:${JSON.stringify(outPdf)},params:{page:1,rect:[0,0,595,842],dx:10,dy:-5}})`);
await sleep(300);
check("edit.move_paths invoke ok with report shape", moveRes && moveRes.isPdf === true && typeof moveRes.summary?.removedTextOps === "number" && typeof moveRes.summary?.pagesChanged === "number" && existsSync(outPdf), JSON.stringify(moveRes?.summary));
if (existsSync(outPdf)) rmSync(outPdf);

// 7. invoke images.set_opacity: ok path (stub) + bad page error path
const opOk = await evalJs(`window.__TAURI_INTERNALS__.invoke("run_operation",{operation:"images.set_opacity",input:${JSON.stringify(pdfPath)},password:null,output:${JSON.stringify(outPdf)},params:{page:1,image:"Im0",opacity:0.5}})`);
check("images.set_opacity invoke ok (stub)", opOk && opOk.isPdf === true && opOk.summary?.page === 1 && opOk.summary?.opacity === 0.5, JSON.stringify(opOk?.summary));
const opBad = await evalJs(`window.__TAURI_INTERNALS__.invoke("run_operation",{operation:"images.set_opacity",input:${JSON.stringify(pdfPath)},password:null,output:${JSON.stringify(outPdf)},params:{page:99,image:"Im0",opacity:0.5}}).then(v=>({ok:true,v})).catch(e=>({ok:false,e:String(e)}))`);
check("images.set_opacity bad page errors", opBad && opBad.ok === false && String(opBad.e).includes("page must be between"), JSON.stringify(opBad));

const failed = results.filter(([, ok]) => !ok);
console.log(`\n${results.length - failed.length}/${results.length} checks passed`);
process.exit(failed.length ? 1 : 0);
