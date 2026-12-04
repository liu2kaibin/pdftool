/**
 * 真机冒烟（issue #12）：多区域拖拽 + 暗色主题。
 * 前置：WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS="--remote-debugging-port=9225" ./target/debug/pdftool.exe
 * 运行：node scripts/smoke-multiregion-dark.mjs <pdf-path>
 * 步骤：?open= 自动打开 → 切到「编辑」→ 选「删除区域文字」→ 画布拖两框 → 断言 overlay/列表渲染
 *       → 移除一个 → 翻页清空 → Emulation.setEmulatedMedia 暗色 → 断言背景变量切换。
 */
import assert from "node:assert/strict";

const pdfPath = process.argv[2];
if (!pdfPath) {
  console.error("usage: node scripts/smoke-multiregion-dark.mjs <pdf-path>");
  process.exit(2);
}

const PORT = 9225;

async function getWsUrl() {
  for (let i = 0; i < 30; i++) {
    try {
      const res = await fetch(`http://127.0.0.1:${PORT}/json/list`);
      const targets = await res.json();
      const page = targets.find((t) => t.type === "page" && !/devtools/i.test(t.url));
      if (page) return page.webSocketDebuggerUrl;
    } catch {
      // app not up yet
    }
    await new Promise((r) => setTimeout(r, 1000));
  }
  throw new Error("no CDP page target on 9225");
}

const wsUrl = await getWsUrl();
const ws = new WebSocket(wsUrl);
await new Promise((resolve, reject) => {
  ws.onopen = resolve;
  ws.onerror = () => reject(new Error("ws error"));
});

let msgId = 0;
const pending = new Map();
ws.onmessage = (ev) => {
  const msg = JSON.parse(ev.data);
  if (msg.id && pending.has(msg.id)) {
    const { resolve, reject } = pending.get(msg.id);
    pending.delete(msg.id);
    if (msg.error) reject(new Error(msg.error.message));
    else resolve(msg.result);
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
  const r = await send("Runtime.evaluate", { expression, returnByValue: true, awaitPromise: true });
  if (r.exceptionDetails) {
    throw new Error("page exception: " + JSON.stringify(r.exceptionDetails.exception?.description ?? r.exceptionDetails.text));
  }
  return r.result.value;
}

function sleep(ms) {
  return new Promise((r) => setTimeout(r, ms));
}

await send("Runtime.enable");
await send("Page.enable");
await sleep(1500); // 等 app 前端就绪

// 1) 带 ?open= 重新导航，自动打开 PDF
const tauriOrigin = await evalJs("location.origin");
const navUrl = `${tauriOrigin}/?open=${encodeURIComponent(pdfPath)}`;
await send("Page.navigate", { url: navUrl });
await sleep(3000);

const opened = await evalJs(
  `(() => ({ file: document.querySelector(".toolbar strong")?.textContent ?? "", canvas: !!document.querySelector("canvas") }))()`
);
console.log("opened:", JSON.stringify(opened));
if (!opened.canvas || opened.file === "未打开文件") throw new Error("PDF did not open");

// 2) 切到「编辑」选项卡并选择「删除区域文字」
await evalJs(
  `(() => {
     const tab = [...document.querySelectorAll(".tab")].find((b) => b.textContent.includes("编辑"));
     tab.click();
     return true;
   })()`
);
await sleep(300);
await evalJs(
  `(() => {
     const action = [...document.querySelectorAll(".action")].find((b) => b.textContent.includes("删除区域文字"));
     action.click();
     return true;
   })()`
);
await sleep(300);

// 3) 画布拖两框（PointerEvent 序列）
async function drag(x0, y0, x1, y1) {
  await evalJs(
    `(() => {
       const overlay = document.querySelector(".canvas-overlay");
       const c = overlay.getBoundingClientRect();
       const opts = (x, y) => ({ bubbles: true, cancelable: true, pointerId: 1, pointerType: "mouse", button: 0, buttons: 1, clientX: c.left + x, clientY: c.top + y, isPrimary: true });
       overlay.dispatchEvent(new PointerEvent("pointerdown", opts(${x0}, ${y0})));
       overlay.dispatchEvent(new PointerEvent("pointermove", opts(${x1}, ${y1})));
       const up = opts(${x1}, ${y1});
       up.buttons = 0;
       overlay.dispatchEvent(new PointerEvent("pointerup", up));
       return true;
     })()`
  );
  await sleep(150);
}
await drag(100, 100, 200, 160);
await drag(120, 300, 320, 360);

const afterDraw = await evalJs(
  `(() => ({
     canvasBoxes: document.querySelectorAll(".rect-box.region").length,
     listRows: document.querySelectorAll(".regions-row").length,
     clearBtn: !!document.querySelector(".regions-clear"),
     firstCode: document.querySelector(".regions-row code")?.textContent ?? "",
   }))()`
);
console.log("afterDraw:", JSON.stringify(afterDraw));
assertEq(afterDraw.canvasBoxes, 2, "two region boxes on canvas");
assertEq(afterDraw.listRows, 2, "two rows in inspector list");
assert.ok(afterDraw.clearBtn, "clear-all button visible");
assert.ok(/\[\d+, \d+, \d+, \d+\]/.test(afterDraw.firstCode), "row shows rect coords: " + afterDraw.firstCode);

// 4) 移除第一个区域
await evalJs(`document.querySelector(".regions-row .regions-remove").click(); true`);
await sleep(150);
const afterRemove = await evalJs(
  `(() => ({ canvasBoxes: document.querySelectorAll(".rect-box.region").length, listRows: document.querySelectorAll(".regions-row").length }))()`
);
console.log("afterRemove:", JSON.stringify(afterRemove));
assertEq(afterRemove.canvasBoxes, 1, "one box left after remove");
assertEq(afterRemove.listRows, 1, "one row left after remove");

// 5) 翻页清空
await evalJs(
  `(() => { [...document.querySelectorAll(".toolbar button")].find((b) => b.textContent.includes("下一页")).click(); return true; })()`
);
await sleep(400);
const afterFlip = await evalJs("document.querySelectorAll('.rect-box.region').length");
console.log("afterFlip boxes:", afterFlip);
assertEq(afterFlip, 0, "regions cleared on page flip");

// 6) 暗色主题：先记录亮色背景，再模拟 prefers-color-scheme: dark
const lightBg = await evalJs("getComputedStyle(document.documentElement).backgroundColor");
await send("Emulation.setEmulatedMedia", { features: [{ name: "prefers-color-scheme", value: "dark" }] });
await sleep(300);
const darkBg = await evalJs("getComputedStyle(document.documentElement).backgroundColor");
const darkPanel = await evalJs("getComputedStyle(document.querySelector('.sidebar')).backgroundColor");
const canvasBg = await evalJs("getComputedStyle(document.querySelector('canvas')).backgroundColor");
console.log("light bg:", lightBg, "| dark bg:", darkBg, "| dark panel:", darkPanel, "| canvas:", canvasBg);
assert.notEqual(lightBg, darkBg, "dark media query must change app background");
assert.notEqual(darkPanel, "rgba(0, 0, 0, 0)", "sidebar must have a themed background");
assertEq(canvasBg, "rgb(255, 255, 255)", "canvas stays white in dark mode");

console.log("SMOKE PASS");
ws.close();
process.exit(0);

function assertEq(actual, expected, label) {
  assert.strictEqual(actual, expected, `${label}: got ${JSON.stringify(actual)}`);
}
