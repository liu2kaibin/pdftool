import { invoke } from "@tauri-apps/api/core";
import { open } from "@tauri-apps/plugin-dialog";
import { useEffect, useRef, useState, type PointerEvent as ReactPointerEvent } from "react";
import { openPdf, renderPage, RENDER_SCALE, type PdfDocument } from "./pdf";
import { TABS, defaultsFor, findAction, isValidRegion, paramsFrom, pickSavePath, runOperation, type ActionDef, type RegionInput, type TabId } from "./actions";

interface PageInfo {
  page: number;
  width: number;
  height: number;
  rotation: number;
}

interface DocumentReport {
  pdfVersion: string;
  pageCount: number;
  objectCount: number;
  metadata: { title: string | null; author: string | null; creator: string | null; producer: string | null };
  security: { encrypted: boolean };
  bookmarkCount: number;
  attachmentCount: number;
  formFieldCount: number;
  hasXfa: boolean;
  pages: PageInfo[];
}

interface BookmarkItem {
  title: string;
  page: number | null;
  children: BookmarkItem[];
}

interface OpenedDocument {
  path: string;
  fileName: string;
  assetUrl: string | null;
  report: DocumentReport;
  bookmarks: BookmarkItem[];
  pagesText: { page: number; text: string }[];
}

interface OpenTab {
  path: string;
  password: string;
  fileName: string;
  report: DocumentReport;
  bookmarks: BookmarkItem[];
  pagesText: { page: number; text: string }[];
  doc: PdfDocument;
}

type FormValues = Record<string, string | boolean>;

/** Actions whose rect field can be filled by dragging a rectangle on the page canvas. */
const RECT_DRAG_ACTIONS = new Set(["annot.shape", "annot.markup", "annot.redact", "annot.note", "edit.delete_region", "edit.move_paths"]);

/** The one action that keeps a persistent list of canvas-drawn rectangles instead of a single box. */
const MULTI_REGION_ACTION = "edit.delete_region";

/** A point in CSS pixels relative to the page canvas. */
interface CanvasPoint {
  x: number;
  y: number;
}

/** A rectangle in CSS pixels relative to the page canvas (top-left origin). */
interface CanvasBox {
  x0: number;
  y0: number;
  x1: number;
  y1: number;
}

function normalizedBox(box: CanvasBox): CanvasBox {
  return {
    x0: Math.min(box.x0, box.x1),
    y0: Math.min(box.y0, box.y1),
    x1: Math.max(box.x0, box.x1),
    y1: Math.max(box.y0, box.y1),
  };
}

function fileNameOf(path: string): string {
  const parts = path.split(/[\\/]/);
  return parts[parts.length - 1] || path;
}

function stemOf(path: string): string {
  const name = fileNameOf(path);
  const idx = name.lastIndexOf(".");
  return idx > 0 ? name.slice(0, idx) : name;
}

function siblingOutput(path: string, suffix: string, ext: string): string {
  const dir = path.slice(0, Math.max(path.lastIndexOf("/"), path.lastIndexOf("\\")) + 1);
  return `${dir}${stemOf(path)}${suffix}.${ext}`;
}

function formatSummary(summary: Record<string, unknown>): string {
  const lines: string[] = [];
  for (const [key, value] of Object.entries(summary)) {
    if (Array.isArray(value)) {
      lines.push(`${key}: ${value.length} 项`);
      for (const item of value.slice(0, 8)) {
        lines.push(`  · ${typeof item === "string" ? item : JSON.stringify(item)}`);
      }
      if (value.length > 8) {
        lines.push(`  · … 还有 ${value.length - 8} 项`);
      }
    } else if (value !== null && typeof value === "object") {
      lines.push(`${key}:`);
      for (const [k, v] of Object.entries(value as Record<string, unknown>)) {
        lines.push(`  ${k} = ${typeof v === "string" ? v : JSON.stringify(v)}`);
      }
    } else {
      lines.push(`${key}: ${String(value)}`);
    }
  }
  return lines.join("\n");
}

/** One row of the annot.list result; shape mirrors the Rust `AnnotationInfo` (serde default keys). */
interface AnnotationItem {
  page: number;
  subtype: string;
  author: string | null;
  contents: string | null;
}

/** annot.list result kept in state so the inspector can render a clickable list. */
interface AnnotListState {
  path: string;
  items: AnnotationItem[];
}

/** One differing page of the doc.compare report. */
interface ComparePageDiff {
  page: number;
  leftChars: number;
  rightChars: number;
  textChanged: boolean;
  sizeChanged: boolean;
}

/** doc.compare result kept in state so the inspector can render a readable panel. */
interface CompareState {
  path: string;
  leftName: string;
  rightName: string;
  leftPages: number;
  rightPages: number;
  metadataChanged: boolean;
  securityChanged: boolean;
  bookmarksLeft: number;
  bookmarksRight: number;
  differingPages: ComparePageDiff[];
}

/** One row of the decor.watermark_list result; shape mirrors the Rust `WatermarkInfo`. */
interface WatermarkItem {
  page: number;
  text: string | null;
}

/** decor.watermark_list result kept in state so the inspector can render a page/text list. */
interface WatermarkListState {
  path: string;
  items: WatermarkItem[];
}

function asNumber(value: unknown, fallback = 0): number {
  return typeof value === "number" && Number.isFinite(value) ? value : fallback;
}

function asStringOrNull(value: unknown): string | null {
  return typeof value === "string" && value.length > 0 ? value : null;
}

/** List/compare summaries arrive in snake_case (serde default); accept camelCase too for safety. */
function fieldOf(obj: Record<string, unknown>, key: string): unknown {
  if (key in obj) {
    return obj[key];
  }
  const camel = key.replace(/_([a-z])/g, (_, c: string) => c.toUpperCase());
  return obj[camel];
}

function parseAnnotationItems(summary: Record<string, unknown>): AnnotationItem[] {
  const raw = fieldOf(summary, "annotations");
  if (!Array.isArray(raw)) {
    return [];
  }
  return raw.map((item) => {
    const row = (item ?? {}) as Record<string, unknown>;
    return {
      page: asNumber(fieldOf(row, "page"), 1),
      subtype: asStringOrNull(fieldOf(row, "subtype")) ?? "?",
      author: asStringOrNull(fieldOf(row, "author")),
      contents: asStringOrNull(fieldOf(row, "contents")),
    };
  });
}

function parseCompareReport(summary: Record<string, unknown>, path: string, leftName: string, rightName: string): CompareState {
  const rawDiffs = fieldOf(summary, "differing_pages");
  const diffs = Array.isArray(rawDiffs) ? (rawDiffs as Record<string, unknown>[]) : [];
  return {
    path,
    leftName,
    rightName,
    leftPages: asNumber(fieldOf(summary, "left_pages")),
    rightPages: asNumber(fieldOf(summary, "right_pages")),
    metadataChanged: fieldOf(summary, "metadata_changed") === true,
    securityChanged: fieldOf(summary, "security_changed") === true,
    bookmarksLeft: asNumber(fieldOf(summary, "bookmark_count_left")),
    bookmarksRight: asNumber(fieldOf(summary, "bookmark_count_right")),
    differingPages: diffs.map((d) => ({
      page: asNumber(fieldOf(d, "page")),
      leftChars: asNumber(fieldOf(d, "left_chars")),
      rightChars: asNumber(fieldOf(d, "right_chars")),
      textChanged: fieldOf(d, "text_changed") === true,
      sizeChanged: fieldOf(d, "size_changed") === true,
    })),
  };
}

function truncateText(text: string, max: number): string {
  return text.length > max ? `${text.slice(0, max)}…` : text;
}

function parseWatermarkItems(summary: Record<string, unknown>): WatermarkItem[] {
  const raw = fieldOf(summary, "watermarks");
  if (!Array.isArray(raw)) {
    return [];
  }
  return raw.map((item) => {
    const row = (item ?? {}) as Record<string, unknown>;
    return {
      page: asNumber(fieldOf(row, "page"), 1),
      text: asStringOrNull(fieldOf(row, "text")),
    };
  });
}

function Field({ def, value, onChange }: { def: ActionDef["fields"][number]; value: string | boolean; onChange: (v: string | boolean) => void }) {
  const id = `field-${def.key}`;
  if (def.type === "checkbox") {
    return (
      <label className="field field-check" htmlFor={id}>
        <input id={id} type="checkbox" checked={Boolean(value)} onChange={(e) => onChange(e.target.checked)} />
        <span>{def.label}</span>
      </label>
    );
  }
  if (def.type === "select") {
    return (
      <label className="field" htmlFor={id}>
        <span>{def.label}</span>
        <select id={id} value={String(value)} onChange={(e) => onChange(e.target.value)}>
          {def.options?.map((o) => (
            <option key={o.value} value={o.value}>
              {o.label}
            </option>
          ))}
        </select>
      </label>
    );
  }
  if (def.type === "textarea") {
    return (
      <label className="field field-wide" htmlFor={id}>
        <span>{def.label}</span>
        <textarea id={id} value={String(value)} placeholder={def.placeholder} rows={4} onChange={(e) => onChange(e.target.value)} />
      </label>
    );
  }
  return (
    <label className="field" htmlFor={id}>
      <span>{def.label}</span>
      <input
        id={id}
        type={def.type === "password" ? "password" : def.type === "number" ? "number" : def.type === "color" ? "color" : "text"}
        value={String(value)}
        placeholder={def.placeholder}
        onChange={(e) => onChange(e.target.value)}
      />
    </label>
  );
}

export function App() {
  const canvasRef = useRef<HTMLCanvasElement>(null);
  const [tabs, setTabs] = useState<OpenTab[]>([]);
  const [activePath, setActivePath] = useState<string | null>(null);
  const [page, setPage] = useState(1);
  const [password, setPassword] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [tab, setTab] = useState<TabId>("start");
  const [actionId, setActionId] = useState<string | null>(null);
  const [values, setValues] = useState<FormValues>({});
  const [extraFiles, setExtraFiles] = useState<string[]>([]);
  const [dragBox, setDragBox] = useState<CanvasBox | null>(null);
  const [pickedBox, setPickedBox] = useState<CanvasBox | null>(null);
  const [regionBoxes, setRegionBoxes] = useState<CanvasBox[]>([]);
  const [annotList, setAnnotList] = useState<AnnotListState | null>(null);
  const [compareResult, setCompareResult] = useState<CompareState | null>(null);
  const [watermarkList, setWatermarkList] = useState<WatermarkListState | null>(null);
  /** Print job in flight: one dataURL per page for the print-only container; null = no print view. */
  const [printPages, setPrintPages] = useState<string[] | null>(null);
  const dragStartRef = useRef<CanvasPoint | null>(null);
  const dragBoxRef = useRef<CanvasBox | null>(null);
  const printingRef = useRef(false);

  const active = tabs.find((t) => t.path === activePath) ?? null;
  const action = actionId ? findAction(actionId) ?? null : null;
  const dragEnabled = Boolean(active && action && RECT_DRAG_ACTIONS.has(action.id));
  const multiRegion = action?.id === MULTI_REGION_ACTION;

  useEffect(() => {
    const canvas = canvasRef.current;
    if (!active || !canvas) {
      return;
    }
    let cancelled = false;
    renderPage(active.doc, page, canvas).catch((err: unknown) => {
      if (!cancelled) {
        setError(err instanceof Error ? err.message : String(err));
      }
    });
    return () => {
      cancelled = true;
    };
  }, [active, page]);

  // 选框与页面/文档/动作绑定：翻页或切换后旧矩形不再有意义（多区域矩形是页面坐标，翻页同样清空）
  useEffect(() => {
    setDragBox(null);
    setPickedBox(null);
    setRegionBoxes([]);
    dragStartRef.current = null;
    dragBoxRef.current = null;
  }, [page, activePath, actionId]);

  useEffect(() => {
    const params = new URLSearchParams(window.location.search);
    const boot = params.get("open");
    if (!boot) {
      return;
    }
    void openFile(boot, params.get("password") ?? undefined);
    // Boot path is for local verification only; the dialog remains the user path.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  async function openFile(path: string, filePassword?: string) {
    setBusy(true);
    setError(null);
    const secret = filePassword ?? password;
    try {
      const opened = await invoke<OpenedDocument>("inspect_pdf", { path, password: secret || null });
      if (!opened.assetUrl) {
        throw new Error("没有可读的页面地址");
      }
      const doc = await openPdf(opened.assetUrl);
      // 同路径重新打开时释放旧文档，否则 PDF.js 文档对象会残留（tabs 为本次渲染快照，与 closeTab 同模式）
      const replaced = tabs.find((t) => t.path === opened.path) ?? null;
      setTabs((current) => {
        const next = current.filter((t) => t.path !== opened.path);
        return [
          ...next,
          { path: opened.path, password: secret, fileName: opened.fileName, report: opened.report, bookmarks: opened.bookmarks, pagesText: opened.pagesText, doc },
        ];
      });
      if (replaced) {
        try {
          await replaced.doc.destroy();
        } catch {
          // 同 closeTab：释放失败不阻断打开流程
        }
      }
      setActivePath(opened.path);
      setPage(1);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
    }
  }

  async function chooseFile() {
    const selected = await open({ multiple: false, filters: [{ name: "PDF", extensions: ["pdf"] }] });
    if (typeof selected === "string") {
      await openFile(selected, password);
    }
  }

  async function chooseExtraFiles(actionDef: ActionDef) {
    const filterName = actionDef.id === "convert.images_to_pdf" ? "图片" : "PDF";
    const extensions = actionDef.id === "convert.images_to_pdf" ? ["png", "jpg", "jpeg", "bmp", "webp", "tif", "tiff"] : ["pdf"];
    const selected = await open({ multiple: actionDef.needsFiles === "many", filters: [{ name: filterName, extensions }] });
    if (!selected) {
      return;
    }
    const list = Array.isArray(selected) ? selected : [selected];
    if (actionDef.needsFiles === "one") {
      setValues((v) => ({ ...v, other: list[0] }));
    } else {
      setExtraFiles(list);
    }
  }

  function selectAction(def: ActionDef) {
    setActionId(def.id);
    setValues(defaultsFor(def));
    setExtraFiles([]);
    setNotice(null);
  }

  /** Switches to an already-open tab. Page resets because the previous page number may not exist in the other document. */
  function activateTab(path: string) {
    if (path === activePath) {
      return;
    }
    setActivePath(path);
    setPage(1);
  }

  /**
   * Closes one tab: removes it from state, destroys the PDF.js document to free memory, and when the
   * closed tab was active activates its neighbor (right one first, else the last remaining tab).
   * Destroy failures never block closing; the worker-side resources are reclaimed by PDF.js.
   */
  async function closeTab(path: string) {
    const idx = tabs.findIndex((t) => t.path === path);
    if (idx === -1) {
      return;
    }
    const closing = tabs[idx];
    const next = tabs.filter((t) => t.path !== path);
    setTabs(next);
    if (annotList?.path === path) {
      setAnnotList(null);
    }
    if (compareResult?.path === path) {
      setCompareResult(null);
    }
    if (watermarkList?.path === path) {
      setWatermarkList(null);
    }
    if (activePath === path) {
      const neighbor = next[Math.min(idx, next.length - 1)] ?? null;
      setActivePath(neighbor ? neighbor.path : null);
      setPage(1);
    }
    try {
      await closing.doc.destroy();
    } catch {
      // destroy 失败仅意味着 worker 释放延后，标签已移除，不影响界面
    }
  }

  /** Canvas CSS px → PDF points [llx, lly, urx, ury] (origin bottom-left). */
  function boxToPdfRect(box: CanvasBox): [number, number, number, number] | null {
    const pageHeight = active?.report.pages[page - 1]?.height;
    if (!pageHeight) {
      return null;
    }
    // renderPage 固定以 RENDER_SCALE 渲染且 canvas 无 CSS 缩放（CSS 尺寸 = viewport 尺寸），
    // 故 PDF 点 = CSS 像素 / scale；canvas 顶边是页顶，y 轴需翻转（PDF 原点在左下角）
    const llx = Math.round(box.x0 / RENDER_SCALE);
    const urx = Math.round(box.x1 / RENDER_SCALE);
    const ury = Math.round(pageHeight - box.y0 / RENDER_SCALE);
    const lly = Math.round(pageHeight - box.y1 / RENDER_SCALE);
    return [llx, lly, urx, ury];
  }

  function rectLabelText(box: CanvasBox): string {
    const rect = boxToPdfRect(box);
    return rect ? `rect: [${rect.join(", ")}]` : "";
  }

  function pointerPoint(e: ReactPointerEvent<HTMLDivElement>): CanvasPoint {
    const canvas = canvasRef.current;
    if (!canvas) {
      return { x: 0, y: 0 };
    }
    const bounds = canvas.getBoundingClientRect();
    return {
      x: Math.min(Math.max(e.clientX - bounds.left, 0), bounds.width),
      y: Math.min(Math.max(e.clientY - bounds.top, 0), bounds.height),
    };
  }

  function onOverlayPointerDown(e: ReactPointerEvent<HTMLDivElement>) {
    if (!dragEnabled || e.button !== 0) {
      return;
    }
    const point = pointerPoint(e);
    dragStartRef.current = point;
    const box = { x0: point.x, y0: point.y, x1: point.x, y1: point.y };
    dragBoxRef.current = box;
    setDragBox(box);
    // 合成事件（自动化测试）的 pointerId 可能无效，捕获失败不影响后续逻辑
    try {
      e.currentTarget.setPointerCapture(e.pointerId);
    } catch {
      // ignore
    }
  }

  function onOverlayPointerMove(e: ReactPointerEvent<HTMLDivElement>) {
    const start = dragStartRef.current;
    if (!start) {
      return;
    }
    const point = pointerPoint(e);
    const box = normalizedBox({ x0: start.x, y0: start.y, x1: point.x, y1: point.y });
    dragBoxRef.current = box;
    setDragBox(box);
  }

  function onOverlayPointerUp() {
    const start = dragStartRef.current;
    const box = dragBoxRef.current;
    dragStartRef.current = null;
    dragBoxRef.current = null;
    setDragBox(null);
    if (!start || !box) {
      return;
    }
    // 单击（几乎没拖动）也给一个小矩形，方便放便签/密文
    const target =
      box.x1 - box.x0 < 4 && box.y1 - box.y0 < 4
        ? normalizedBox({ x0: start.x - 12, y0: start.y - 12, x1: start.x + 12, y1: start.y + 12 })
        : box;
    if (multiRegion) {
      // 删除区域文字：每次拖拽向列表追加一个矩形，画布上持久显示，可逐个移除
      setRegionBoxes((prev) => [...prev, target]);
      return;
    }
    const rect = boxToPdfRect(target);
    if (!rect) {
      return;
    }
    setPickedBox(target);
    const [llx, lly, urx, ury] = rect;
    // page 同步为拖拽所在页，避免画布在第 3 页而批注落在表单默认的第 1 页
    setValues((prev) => ({ ...prev, rect: `${llx},${lly},${urx},${ury}`, page: String(page) }));
  }

  /** Removes one canvas-drawn region by its list position. */
  function removeRegion(index: number) {
    setRegionBoxes((prev) => prev.filter((_, i) => i !== index));
  }

  /** Drops every canvas-drawn region (region rectangles are page-bound, so this also runs on page flips). */
  function clearRegions() {
    setRegionBoxes([]);
  }

  /**
   * Exports the currently rendered page canvas as a PNG: canvas.toBlob → save dialog (png) →
   * `save_canvas_png` invoke writes the bytes to disk. Only the single-page PNG crosses IPC;
   * the source PDF file itself is never sent.
   */
  async function exportCurrentPage() {
    const canvas = canvasRef.current;
    if (!active || !canvas) {
      setError("先打开一个 PDF");
      return;
    }
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      const blob = await new Promise<Blob | null>((resolve) => canvas.toBlob(resolve, "image/png"));
      if (!blob) {
        throw new Error("无法从画布生成 PNG");
      }
      // Uint8Array 经 JSON IPC 会变成 {"0":..} 对象，显式转普通数组才能对上 Rust 的 Vec<u8>
      const bytes = Array.from(new Uint8Array(await blob.arrayBuffer()));
      const target = await pickSavePath(`${stemOf(active.fileName)}-p${page}.png`, "png");
      if (!target) {
        return;
      }
      const written = await invoke<string>("save_canvas_png", { path: target, bytes });
      setNotice(`已导出第 ${page} 页到 ${fileNameOf(written)}`);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
    }
  }

  /**
   * 打印：把全部页各渲染到一个离屏 canvas，转 dataURL 塞进打印专用容器（每页一屏、@media print
   * 分页），随后由下方 effect 唤起 window.print() 并在打印结束后移除容器恢复正常视图。
   * 只走前端渲染管线，PDF 文件本身不出进程。
   */
  async function printDocument() {
    const doc = active?.doc;
    const total = report?.pageCount ?? 0;
    if (!doc || total === 0) {
      setError("先打开一个 PDF");
      return;
    }
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      const pages: string[] = [];
      for (let n = 1; n <= total; n++) {
        const canvas = document.createElement("canvas");
        await renderPage(doc, n, canvas);
        pages.push(canvas.toDataURL("image/png"));
      }
      setPrintPages(pages);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
    }
  }

  // 打印容器上屏（图片解码）后唤起系统打印对话框；window.print() 返回即对话框已关闭，
  // 稍作延迟再移除容器，给打印后台渲染慢的阅读器留余量，也让真机冒烟有时间断言 DOM。
  useEffect(() => {
    if (!printPages || printPages.length === 0 || printingRef.current) {
      return;
    }
    printingRef.current = true;
    const frame = window.requestAnimationFrame(() => {
      try {
        window.print();
      } finally {
        window.setTimeout(() => {
          printingRef.current = false;
          setPrintPages(null);
        }, 300);
      }
    });
    return () => window.cancelAnimationFrame(frame);
  }, [printPages]);

  /** Canvas-drawn regions converted to the backend shape; page-bound, so all carry the current page. */
  function regionsFromCanvas(): RegionInput[] {
    return regionBoxes
      .map((box) => {
        const rect = boxToPdfRect(box);
        return rect ? { page, rect } : null;
      })
      .filter(isValidRegion);
  }

  function onOverlayPointerCancel() {
    dragStartRef.current = null;
    dragBoxRef.current = null;
    setDragBox(null);
  }

  async function run() {
    if (!action) {
      return;
    }
    const inputPath = action.noInput ? null : active?.path ?? null;
    if (!action.noInput && !inputPath) {
      setError("先打开一个 PDF");
      return;
    }
    if (action.needsFiles === "many" && extraFiles.length === 0) {
      setError("先选择要合并或转换的文件");
      return;
    }
    // 删除区域文字：画布已画区域组装成 regions 数组交给 paramsFrom（列表为空时回退表单单矩形）
    const canvasRegions = action.id === MULTI_REGION_ACTION ? regionsFromCanvas() : undefined;
    const params = paramsFrom(action, values, canvasRegions);
    if (action.needsFiles === "many") {
      params.files = action.id === "pages.merge" ? [inputPath, ...extraFiles] : extraFiles;
    }
    if (action.needsFiles === "one" && typeof values.other === "string") {
      // doc.compare 的第二个文件不走字段表单，chooseExtraFiles 存在 values.other，这里补进 params
      params.other = values.other;
    }

    let outputPath: string | null;
    if (action.id === "convert.to_images") {
      const base = inputPath ? siblingOutput(inputPath, "", "") : "";
      outputPath = await pickSavePath(`${base || "page"}.png`, "png");
      if (outputPath) {
        outputPath = outputPath.replace(/\.[a-z0-9]+$/i, "");
      }
    } else if (action.producesPdf) {
      outputPath = await pickSavePath(inputPath ? siblingOutput(inputPath, `-${action.id.split(".")[1] ?? "out"}`, "pdf") : "document.pdf", "pdf");
    } else if (action.id === "convert.to_text") {
      outputPath = await pickSavePath(inputPath ? siblingOutput(inputPath, "", "txt") : "document.txt", "txt");
    } else if (action.id === "pages.split") {
      outputPath = await pickSavePath(inputPath ? siblingOutput(inputPath, "-part", "pdf") : "part.pdf", "pdf");
    } else {
      outputPath = "";
    }
    if (outputPath === null) {
      return;
    }

    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      const result = await runOperation({
        operation: action.id,
        inputPath,
        password: active?.password ?? password,
        outputPath,
        params,
      });
      const summary = formatSummary(result.summary);
      const typed = result.summary as Record<string, unknown>;
      if (result.isPdf && result.outputPath) {
        await openFile(result.outputPath, "");
        setNotice(`已另存为 ${fileNameOf(result.outputPath)}\n${summary}`);
      } else if (action.id === "annot.list") {
        const items = parseAnnotationItems(typed);
        setAnnotList({ path: active?.path ?? "", items });
        setNotice(`共 ${items.length} 条批注，详见右侧批注列表`);
      } else if (action.id === "doc.compare") {
        const other = typeof values.other === "string" ? values.other : "";
        const cmp = parseCompareReport(typed, active?.path ?? "", fileNameOf(inputPath ?? ""), fileNameOf(other));
        setCompareResult(cmp);
        setNotice(`对比完成：页数 ${cmp.leftPages} ↔ ${cmp.rightPages}，文字/尺寸变化页 ${cmp.differingPages.length} 个，详见右侧对比面板`);
      } else if (action.id === "decor.watermark_list") {
        const items = parseWatermarkItems(typed);
        setWatermarkList({ path: active?.path ?? "", items });
        setNotice(`共 ${items.length} 个水印，详见右侧水印列表`);
      } else if (Array.isArray(typed.images)) {
        setNotice(`已导出 ${(typed.images as string[]).length} 张图片\n${summary}`);
      } else {
        setNotice(summary || "完成");
      }
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
    }
  }

  const report = active?.report;
  const shownBox = dragBox ?? pickedBox;

  return (
    <>
      <div className="app">
      <header className="titlebar">
        <span className="brand">pdftool</span>
        <span className="titlebar-file">{active?.fileName ?? "未打开文件"}</span>
        <button type="button" onClick={() => void chooseFile()} disabled={busy}>
          打开 PDF
        </button>
        <input type="password" value={password} placeholder="密码，可空" onChange={(e) => setPassword(e.target.value)} aria-label="密码" />
      </header>

      <nav className="tabs" role="tablist">
        {TABS.map((t) => (
          <button key={t.id} type="button" role="tab" aria-selected={tab === t.id} className={tab === t.id ? "tab active" : "tab"} onClick={() => setTab(t.id)}>
            {t.label}
          </button>
        ))}
      </nav>

      <div className="body">
        <aside className="sidebar">
          {tabs.length > 0 && (
            <div className="file-list">
              {tabs.map((t) => (
                <button
                  key={t.path}
                  type="button"
                  className={t.path === activePath ? "active" : ""}
                  title={t.path}
                  onClick={() => activateTab(t.path)}
                >
                  <span className="file-name">{t.fileName}</span>
                  <span
                    className="file-close"
                    title="关闭"
                    aria-hidden="true"
                    onClick={(e) => {
                      e.stopPropagation();
                      void closeTab(t.path);
                    }}
                  >
                    ×
                  </span>
                </button>
              ))}
            </div>
          )}
          {TABS.find((t) => t.id === tab)?.groups.map((group) => (
            <section key={group.title} className="group">
              {group.actions.length > 0 && <h3>{group.title}</h3>}
              <div className="group-actions">
                {group.actions.map((def) => (
                  <button key={def.id} type="button" className={actionId === def.id ? "action active" : "action"} onClick={() => selectAction(def)} disabled={!def.noInput && !active}>
                    <span className="action-label">{def.label}</span>
                    {def.hint && <span className="action-hint">{def.hint}</span>}
                  </button>
                ))}
              </div>
            </section>
          ))}
          {error && <p className="error">{error}</p>}
          {notice && <pre className="notice">{notice}</pre>}
        </aside>

        <main className="stage">
          <div className="toolbar">
            <strong>{active?.fileName ?? "未打开文件"}</strong>
            <span className="toolbar-spacer" />
            <button type="button" disabled={!active || page <= 1} onClick={() => setPage((c) => c - 1)}>
              上一页
            </button>
            <span>{active ? `${page} / ${report?.pageCount ?? 0}` : "0 / 0"}</span>
            <button type="button" disabled={!active || !report || page >= report.pageCount} onClick={() => setPage((c) => c + 1)}>
              下一页
            </button>
            <button type="button" disabled={!active || busy} title="把当前页画布导出为 PNG" onClick={() => void exportCurrentPage()}>
              导出本页
            </button>
            <button type="button" disabled={!active || busy} title="用系统打印对话框打印整个文档" onClick={() => void printDocument()}>
              打印
            </button>
          </div>
          <div className="canvas-wrap">
            {active ? (
              <div className="canvas-stack">
                <canvas ref={canvasRef} />
                <div
                  className={dragEnabled ? "canvas-overlay drag" : "canvas-overlay"}
                  onPointerDown={onOverlayPointerDown}
                  onPointerMove={onOverlayPointerMove}
                  onPointerUp={onOverlayPointerUp}
                  onPointerCancel={onOverlayPointerCancel}
                />
                {shownBox && (
                  <div
                    className={dragBox ? "rect-box dragging" : "rect-box"}
                    style={{ left: shownBox.x0, top: shownBox.y0, width: shownBox.x1 - shownBox.x0, height: shownBox.y1 - shownBox.y0 }}
                  >
                    <span className="rect-label">{rectLabelText(shownBox)}</span>
                  </div>
                )}
                {multiRegion &&
                  regionBoxes.map((box, idx) => {
                    const rect = boxToPdfRect(box);
                    return (
                      <div
                        key={idx}
                        className="rect-box region"
                        style={{ left: box.x0, top: box.y0, width: box.x1 - box.x0, height: box.y1 - box.y0 }}
                        title={rect ? `区域 ${idx + 1} · rect: [${rect.join(", ")}]` : `区域 ${idx + 1}`}
                      >
                        <button
                          type="button"
                          className="region-remove"
                          title="移除该区域"
                          aria-label={`移除区域 ${idx + 1}`}
                          onClick={() => removeRegion(idx)}
                        >
                          ×
                        </button>
                      </div>
                    );
                  })}
              </div>
            ) : (
              <p className="empty">打开一个 PDF 查看页面</p>
            )}
          </div>
        </main>

        <aside className="inspector">
          {action && (
            <div className="panel">
              <h2>{action.label}</h2>
              {action.hint && <p className="panel-hint">{action.hint}</p>}
              <form
                onSubmit={(e) => {
                  e.preventDefault();
                  void run();
                }}
              >
                {action.fields.map((f) => (
                  <Field key={f.key} def={f} value={values[f.key] ?? ""} onChange={(v) => setValues((prev) => ({ ...prev, [f.key]: v }))} />
                ))}
                {multiRegion && (
                  <div className="field field-wide regions-block">
                    <span>已画区域（{regionBoxes.length}）</span>
                    {regionBoxes.length === 0 ? (
                      <p className="regions-empty">在左侧画布上连续拖拽框选，可画多个区域；翻页后自动清空</p>
                    ) : (
                      <>
                        <ul className="regions-list">
                          {regionBoxes.map((box, idx) => {
                            const rect = boxToPdfRect(box);
                            return (
                              <li key={idx} className="regions-row">
                                <span className="regions-index">{idx + 1}</span>
                                <code>{rect ? `[${rect.join(", ")}]` : ""}</code>
                                <button
                                  type="button"
                                  className="regions-remove"
                                  title="移除该区域"
                                  aria-label={`移除区域 ${idx + 1}`}
                                  onClick={() => removeRegion(idx)}
                                >
                                  ×
                                </button>
                              </li>
                            );
                          })}
                        </ul>
                        <button type="button" className="regions-clear" onClick={clearRegions}>
                          清空全部
                        </button>
                      </>
                    )}
                  </div>
                )}
                {action.needsFiles && (
                  <div className="field field-wide">
                    <span>{action.needsFiles === "one" ? "另一个文件" : `已选 ${extraFiles.length} 个文件`}</span>
                    <button type="button" onClick={() => void chooseExtraFiles(action)}>
                      选择{action.id === "convert.images_to_pdf" ? "图片" : "文件"}
                    </button>
                    {action.needsFiles === "one" && typeof values.other === "string" && <code>{values.other}</code>}
                  </div>
                )}
                <button type="submit" className="primary" disabled={busy || (!action.noInput && !active)}>
                  {busy ? "处理中…" : action.producesPdf ? "另存并打开" : "运行"}
                </button>
              </form>
            </div>
          )}
          {compareResult && compareResult.path === activePath && (
            <section className="result-panel">
              <header className="result-head">
                <h2>对比结果</h2>
                <button type="button" className="result-close" title="关闭" onClick={() => setCompareResult(null)}>
                  ×
                </button>
              </header>
              <p className="result-files">
                {compareResult.leftName} ↔ {compareResult.rightName}
              </p>
              <dl className="compare-grid">
                <dt>页数</dt>
                <dd>
                  {compareResult.leftPages} ↔ {compareResult.rightPages}
                </dd>
                <dt>元数据</dt>
                <dd>
                  <span className={compareResult.metadataChanged ? "badge changed" : "badge same"}>{compareResult.metadataChanged ? "有变化" : "相同"}</span>
                </dd>
                <dt>加密</dt>
                <dd>
                  <span className={compareResult.securityChanged ? "badge changed" : "badge same"}>{compareResult.securityChanged ? "有变化" : "相同"}</span>
                </dd>
                <dt>书签</dt>
                <dd>
                  {compareResult.bookmarksLeft} ↔ {compareResult.bookmarksRight}
                </dd>
              </dl>
              <h3 className="result-sub">文字/尺寸变化页（{compareResult.differingPages.length}）</h3>
              {compareResult.differingPages.length === 0 ? (
                <p className="result-empty">文字与页面尺寸完全一致</p>
              ) : (
                <div className="diff-list">
                  {compareResult.differingPages.map((d) => (
                    <button key={d.page} type="button" className="diff-chip" title="点击跳到该页" onClick={() => setPage(d.page)}>
                      <span className="diff-page">第 {d.page} 页</span>
                      <span className="diff-detail">
                        {d.textChanged ? `${d.leftChars} → ${d.rightChars} 字` : "尺寸/旋转变化"}
                        {d.textChanged && d.sizeChanged ? " · 尺寸变化" : ""}
                      </span>
                    </button>
                  ))}
                </div>
              )}
            </section>
          )}
          {annotList && annotList.path === activePath && (
            <section className="result-panel">
              <header className="result-head">
                <h2>批注列表（{annotList.items.length}）</h2>
                <button type="button" className="result-close" title="关闭" onClick={() => setAnnotList(null)}>
                  ×
                </button>
              </header>
              {annotList.items.length === 0 ? (
                <p className="result-empty">没有批注</p>
              ) : (
                <div className="annot-list">
                  {annotList.items.map((item, idx) => (
                    <button key={`${item.page}-${item.subtype}-${idx}`} type="button" className="annot-row" title="点击跳到该页" onClick={() => setPage(item.page)}>
                      <span className="annot-page">P{item.page}</span>
                      <span className="annot-body">
                        <span className="annot-meta">
                          {item.subtype}
                          {item.author ? ` · ${item.author}` : ""}
                        </span>
                        <span className="annot-contents">{item.contents ? truncateText(item.contents, 60) : "（无内容）"}</span>
                      </span>
                    </button>
                  ))}
                </div>
              )}
            </section>
          )}
          {watermarkList && watermarkList.path === activePath && (
            <section className="result-panel">
              <header className="result-head">
                <h2>水印列表（{watermarkList.items.length}）</h2>
                <button type="button" className="result-close" title="关闭" onClick={() => setWatermarkList(null)}>
                  ×
                </button>
              </header>
              {watermarkList.items.length === 0 ? (
                <p className="result-empty">没有检测到水印</p>
              ) : (
                <div className="annot-list">
                  {watermarkList.items.map((item, idx) => (
                    <button key={`wm-${item.page}-${idx}`} type="button" className="annot-row" title="点击跳到该页" onClick={() => setPage(item.page)}>
                      <span className="annot-page">P{item.page}</span>
                      <span className="annot-body">
                        <span className="annot-meta">水印</span>
                        <span className="annot-contents">{item.text ? truncateText(item.text, 60) : "（不可读）"}</span>
                      </span>
                    </button>
                  ))}
                </div>
              )}
            </section>
          )}
          {!action && report && (
            <>
              <h2>检查</h2>
              <dl>
                <dt>路径</dt>
                <dd>{active?.path}</dd>
                <dt>版本</dt>
                <dd>{report.pdfVersion}</dd>
                <dt>页数</dt>
                <dd>{report.pageCount}</dd>
                <dt>对象</dt>
                <dd>{report.objectCount}</dd>
                <dt>标题</dt>
                <dd>{report.metadata.title ?? "无"}</dd>
                <dt>作者</dt>
                <dd>{report.metadata.author ?? "无"}</dd>
                <dt>加密</dt>
                <dd>{report.security.encrypted ? "是" : "否"}</dd>
                <dt>书签</dt>
                <dd>{report.bookmarkCount}</dd>
                {active && active.bookmarks.length > 0 ? (
                  <dd className="bookmark-list">
                    {active.bookmarks.map((item) => (
                      <button key={`${item.title}-${item.page ?? 0}`} type="button" disabled={item.page == null} onClick={() => item.page != null && setPage(item.page)}>
                        {item.title}
                        {item.page != null ? ` · ${item.page}` : ""}
                      </button>
                    ))}
                  </dd>
                ) : null}
                <dt>附件</dt>
                <dd>{report.attachmentCount}</dd>
                <dt>表单</dt>
                <dd>{report.formFieldCount}</dd>
                <dt>XFA</dt>
                <dd>{report.hasXfa ? "有" : "无"}</dd>
                <dt>当前页</dt>
                <dd>{report.pages[page - 1] ? `${Math.round(report.pages[page - 1].width)} × ${Math.round(report.pages[page - 1].height)}，旋转 ${report.pages[page - 1].rotation}` : "无"}</dd>
                <dt>本页文字</dt>
                <dd className="page-text">{active?.pagesText.find((item) => item.page === page)?.text || "无"}</dd>
              </dl>
            </>
          )}
          {!action && !report && !compareResult && !annotList && !watermarkList && <p className="empty">打开文件后显示 inspect 结果</p>}
        </aside>
      </div>
      </div>
      {printPages && (
        <div className="print-root" aria-hidden="true">
          {printPages.map((src, idx) => (
            <img key={idx} className="print-page" src={src} alt={`第 ${idx + 1} 页`} />
          ))}
        </div>
      )}
    </>
  );
}
