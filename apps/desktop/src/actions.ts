import { invoke } from "@tauri-apps/api/core";
import { save } from "@tauri-apps/plugin-dialog";

/** One selectable action inside a tab. */
export interface ActionDef {
  id: string;
  label: string;
  /** Short hint shown under the label. */
  hint?: string;
  /** Parameter form fields, rendered in order. */
  fields: FieldDef[];
  /** Whether the action writes a new PDF that becomes the current document. */
  producesPdf: boolean;
  /** Whether the action needs a second file (merge, compare). */
  needsFiles?: "one" | "many";
  /** Whether the action has no input PDF (text → PDF, images → PDF). */
  noInput?: boolean;
}

export interface FieldDef {
  key: string;
  label: string;
  type?: "text" | "number" | "pages" | "color" | "checkbox" | "select" | "textarea" | "password";
  default?: string | boolean;
  options?: { value: string; label: string }[];
  placeholder?: string;
}

export interface OperationOutcome {
  outputPath: string;
  isPdf: boolean;
  summary: Record<string, unknown>;
}

export const TABS: { id: TabId; label: string; groups: { title: string; actions: ActionDef[] }[] }[] = [
  {
    id: "start",
    label: "开始",
    groups: [
      {
        title: "视图",
        actions: [],
      },
      {
        title: "文档",
        actions: [
          {
            id: "doc.bookmark_add",
            label: "添加书签",
            hint: "跳转到指定页",
            producesPdf: true,
            fields: [
              { key: "title", label: "标题", type: "text" },
              { key: "page", label: "页码", type: "number", default: "1" },
            ],
          },
          {
            id: "doc.bookmarks_clear",
            label: "清空书签",
            producesPdf: true,
            fields: [],
          },
          {
            id: "doc.attach",
            label: "附加文件",
            hint: "嵌入一个附件",
            producesPdf: true,
            fields: [{ key: "file", label: "文件路径", type: "text" }],
          },
          {
            id: "doc.optimize",
            label: "压缩优化",
            hint: "压缩流、清理未用对象",
            producesPdf: true,
            fields: [
              { key: "compressStreams", label: "压缩内容流", type: "checkbox", default: true },
              { key: "pruneUnused", label: "清理未用对象", type: "checkbox", default: true },
              { key: "objectStreams", label: "使用对象流", type: "checkbox", default: true },
            ],
          },
          {
            id: "doc.compare",
            label: "文档对比",
            hint: "和另一份 PDF 比较",
            producesPdf: false,
            needsFiles: "one",
            fields: [],
          },
        ],
      },
    ],
  },
  {
    id: "annot",
    label: "批注",
    groups: [
      {
        title: "文本标记",
        actions: [
          {
            id: "annot.markup",
            label: "高亮/下划线/删除线",
            producesPdf: true,
            fields: [
              {
                key: "subtype",
                label: "类型",
                type: "select",
                default: "Highlight",
                options: [
                  { value: "Highlight", label: "高亮" },
                  { value: "Underline", label: "下划线" },
                  { value: "StrikeOut", label: "删除线" },
                  { value: "Squiggly", label: "波浪线" },
                ],
              },
              { key: "page", label: "页码", type: "number", default: "1" },
              { key: "rect", label: "矩形 [llx, lly, urx, ury]", type: "text", placeholder: "画布拖拽生成，或手动输入" },
              { key: "color", label: "颜色", type: "color", default: "#ffff00" },
              { key: "width", label: "宽（磅）", type: "number", default: "240" },
              { key: "height", label: "高（磅）", type: "number", default: "16" },
              { key: "text", label: "备注", type: "text" },
            ],
          },
          {
            id: "annot.note",
            label: "便签",
            producesPdf: true,
            fields: [
              { key: "page", label: "页码", type: "number", default: "1" },
              { key: "rect", label: "矩形 [llx, lly, urx, ury]", type: "text", placeholder: "画布拖拽生成，或手动输入" },
              { key: "text", label: "内容", type: "textarea" },
              { key: "author", label: "作者", type: "text" },
            ],
          },
        ],
      },
      {
        title: "形状与墨迹",
        actions: [
          {
            id: "annot.shape",
            label: "形状/线条",
            producesPdf: true,
            fields: [
              {
                key: "subtype",
                label: "形状",
                type: "select",
                default: "square",
                options: [
                  { value: "square", label: "矩形" },
                  { value: "circle", label: "椭圆" },
                  { value: "line", label: "直线" },
                ],
              },
              { key: "page", label: "页码", type: "number", default: "1" },
              { key: "rect", label: "矩形 [llx, lly, urx, ury]", type: "text", placeholder: "画布拖拽生成，或手动输入" },
              { key: "color", label: "边框色", type: "color", default: "#ff0000" },
              { key: "fill", label: "填充色（留空不填）", type: "color", default: "" },
              { key: "width", label: "宽（磅）", type: "number", default: "200" },
              { key: "height", label: "高（磅）", type: "number", default: "120" },
              { key: "border", label: "线宽", type: "number", default: "1.5" },
              { key: "text", label: "备注", type: "text" },
            ],
          },
          {
            id: "annot.ink",
            label: "墨迹",
            hint: "以页面中心为起点的折线",
            producesPdf: true,
            fields: [
              { key: "page", label: "页码", type: "number", default: "1" },
              { key: "color", label: "颜色", type: "color", default: "#000000" },
              { key: "length", label: "长度（磅）", type: "number", default: "160" },
            ],
          },
        ],
      },
      {
        title: "密文",
        actions: [
          {
            id: "annot.redact",
            label: "标记密文",
            hint: "先标记，再应用",
            producesPdf: true,
            fields: [
              { key: "page", label: "页码", type: "number", default: "1" },
              { key: "rect", label: "矩形 [llx, lly, urx, ury]", type: "text", placeholder: "画布拖拽生成，或手动输入" },
              { key: "width", label: "宽（磅）", type: "number", default: "240" },
              { key: "height", label: "高（磅）", type: "number", default: "24" },
              { key: "text", label: "备注", type: "text" },
            ],
          },
          {
            id: "annot.apply_redactions",
            label: "应用全部密文",
            producesPdf: true,
            fields: [{ key: "removeContent", label: "同时删除底层文字（真删）", type: "checkbox", default: false }],
          },
        ],
      },
      {
        title: "管理",
        actions: [
          {
            id: "annot.list",
            label: "列出批注",
            producesPdf: false,
            fields: [{ key: "pages", label: "页范围", type: "pages", placeholder: "留空 = 全部" }],
          },
          {
            id: "annot.clear",
            label: "清除批注",
            producesPdf: true,
            fields: [{ key: "pages", label: "页范围", type: "pages", placeholder: "留空 = 全部" }],
          },
        ],
      },
    ],
  },
  {
    id: "edit",
    label: "编辑",
    groups: [
      {
        title: "文本",
        actions: [
          {
            id: "edit.replace_text",
            label: "查找替换",
            hint: "重写页面内容流中的文字",
            producesPdf: true,
            fields: [
              { key: "find", label: "查找", type: "text" },
              { key: "replace", label: "替换为", type: "text", placeholder: "留空 = 删除匹配文字" },
              { key: "caseSensitive", label: "区分大小写", type: "checkbox", default: true },
              { key: "pages", label: "页范围", type: "pages", placeholder: "留空 = 全部" },
            ],
          },
          {
            id: "edit.delete_region",
            label: "删除区域文字",
            hint: "画布可连续框选多个区域，一并真删",
            producesPdf: true,
            fields: [
              { key: "page", label: "页码", type: "number", default: "1" },
              { key: "rect", label: "矩形 [llx, lly, urx, ury]", type: "text", placeholder: "手动输入单个矩形（无已画区域时生效）" },
            ],
          },
        ],
      },
      {
        title: "图形与图片",
        actions: [
          {
            id: "edit.move_paths",
            label: "平移矢量图形",
            hint: "画布框选区域，区域内路径按 dx/dy 平移",
            producesPdf: true,
            fields: [
              { key: "page", label: "页码", type: "number", default: "1" },
              { key: "rect", label: "矩形 [llx, lly, urx, ury]", type: "text", placeholder: "画布拖拽生成，或手动输入" },
              { key: "dx", label: "水平位移 dx（磅）", type: "number", placeholder: "正右负左，如 10" },
              { key: "dy", label: "垂直位移 dy（磅）", type: "number", placeholder: "正上负下，如 -5" },
            ],
          },
          {
            id: "images.set_opacity",
            label: "图片透明度",
            hint: "先用「列出图片」查看图片名",
            producesPdf: true,
            fields: [
              { key: "page", label: "页码", type: "number", default: "1" },
              { key: "image", label: "图片名", type: "text", placeholder: "列图结果的 name，如 Im0" },
              { key: "opacity", label: "不透明度 0..1", type: "number", default: "0.5" },
            ],
          },
        ],
      },
    ],
  },
  {
    id: "pages",
    label: "页面",
    groups: [
      {
        title: "页面组织",
        actions: [
          {
            id: "pages.rotate",
            label: "旋转",
            producesPdf: true,
            fields: [
              {
                key: "angle",
                label: "角度",
                type: "select",
                default: "90",
                options: [
                  { value: "90", label: "顺时针 90°" },
                  { value: "180", label: "180°" },
                  { value: "270", label: "逆时针 90°" },
                ],
              },
              { key: "pages", label: "页范围", type: "pages", placeholder: "留空 = 全部" },
            ],
          },
          {
            id: "pages.delete",
            label: "删除",
            producesPdf: true,
            fields: [{ key: "pages", label: "页范围", type: "pages" }],
          },
          {
            id: "pages.extract",
            label: "提取",
            producesPdf: true,
            fields: [{ key: "pages", label: "页范围", type: "pages" }],
          },
          {
            id: "pages.reorder",
            label: "重排",
            hint: "按给定顺序输出页面",
            producesPdf: true,
            fields: [{ key: "order", label: "新顺序", type: "pages", placeholder: "如 3,1,2" }],
          },
          { id: "pages.reverse", label: "反转", producesPdf: true, fields: [] },
          {
            id: "pages.insert_blank",
            label: "插入空白页",
            producesPdf: true,
            fields: [
              { key: "after", label: "插在第几页之后（0 = 开头）", type: "number", default: "0" },
              { key: "width", label: "宽（磅）", type: "number", default: "595" },
              { key: "height", label: "高（磅）", type: "number", default: "842" },
            ],
          },
        ],
      },
      {
        title: "合并拆分",
        actions: [
          {
            id: "pages.merge",
            label: "合并",
            hint: "当前文件在前，追加所选文件",
            producesPdf: true,
            needsFiles: "many",
            fields: [{ key: "padOdd", label: "奇数页后补空白", type: "checkbox", default: false }],
          },
          {
            id: "pages.split",
            label: "拆分",
            hint: "输出多个文件到保存位置",
            producesPdf: false,
            fields: [
              {
                key: "mode",
                label: "方式",
                type: "select",
                default: "each",
                options: [
                  { value: "each", label: "每页一个文件" },
                  { value: "every", label: "每 N 页一个文件" },
                  { value: "bookmarks", label: "按顶层书签" },
                  { value: "ranges", label: "按页范围" },
                ],
              },
              { key: "every", label: "N", type: "number", default: "1" },
              { key: "ranges", label: "页范围", type: "pages", placeholder: "如 1-2,3-4" },
            ],
          },
        ],
      },
      {
        title: "装饰",
        actions: [
          {
            id: "decor.watermark",
            label: "水印",
            producesPdf: true,
            fields: [
              { key: "text", label: "文字", type: "text", default: "CONFIDENTIAL" },
              { key: "fontSize", label: "字号", type: "number", default: "48" },
              { key: "opacity", label: "不透明度", type: "number", default: "0.25" },
              { key: "angle", label: "角度", type: "number", default: "45" },
              { key: "color", label: "颜色", type: "color", default: "#808080" },
              { key: "pages", label: "页范围", type: "pages", placeholder: "留空 = 全部" },
            ],
          },
          {
            id: "decor.watermark_list",
            label: "查看水印",
            hint: "列出各页水印文字",
            producesPdf: false,
            fields: [{ key: "pages", label: "页范围", type: "pages", placeholder: "留空 = 全部" }],
          },
          {
            id: "decor.watermark_remove",
            label: "删除水印",
            hint: "按页范围移除已有水印",
            producesPdf: true,
            fields: [{ key: "pages", label: "页范围", type: "pages", placeholder: "留空 = 全部" }],
          },
          {
            id: "decor.watermark_update",
            label: "替换水印",
            hint: "改已有水印的文字/字号/角度/颜色",
            producesPdf: true,
            fields: [
              { key: "text", label: "文字", type: "text", default: "CONFIDENTIAL" },
              { key: "fontSize", label: "字号", type: "number", default: "48" },
              { key: "angle", label: "角度", type: "number", default: "45" },
              { key: "color", label: "颜色", type: "color", default: "#808080" },
              { key: "pages", label: "页范围", type: "pages", placeholder: "留空 = 全部" },
            ],
          },
          {
            id: "decor.header_footer",
            label: "页眉页脚",
            hint: "支持 {page} {total}",
            producesPdf: true,
            fields: [
              { key: "headerLeft", label: "页眉左", type: "text" },
              { key: "headerCenter", label: "页眉中", type: "text" },
              { key: "headerRight", label: "页眉右", type: "text" },
              { key: "footerLeft", label: "页脚左", type: "text" },
              { key: "footerCenter", label: "页脚中", type: "text", default: "{page} / {total}" },
              { key: "footerRight", label: "页脚右", type: "text" },
              { key: "fontSize", label: "字号", type: "number", default: "10" },
              { key: "pages", label: "页范围", type: "pages", placeholder: "留空 = 全部" },
            ],
          },
          {
            id: "decor.background",
            label: "背景色",
            producesPdf: true,
            fields: [
              { key: "color", label: "颜色", type: "color", default: "#ffffd9" },
              { key: "pages", label: "页范围", type: "pages", placeholder: "留空 = 全部" },
            ],
          },
        ],
      },
    ],
  },
  {
    id: "form",
    label: "表单",
    groups: [
      {
        title: "AcroForm",
        actions: [
          { id: "form.list", label: "列出字段", producesPdf: false, fields: [] },
          {
            id: "form.fill",
            label: "填写",
            hint: "每行 字段名=值",
            producesPdf: true,
            fields: [{ key: "values", label: "字段值", type: "textarea", placeholder: "name=张三\nemail=a@b.c" }],
          },
          { id: "form.flatten", label: "扁平化", producesPdf: true, fields: [] },
        ],
      },
    ],
  },
  {
    id: "security",
    label: "安全",
    groups: [
      {
        title: "加密",
        actions: [
          {
            id: "security.encrypt",
            label: "密码加密",
            producesPdf: true,
            fields: [
              { key: "userPassword", label: "打开密码", type: "password" },
              { key: "ownerPassword", label: "权限密码", type: "password" },
              {
                key: "algorithm",
                label: "算法",
                type: "select",
                default: "aes256",
                options: [
                  { value: "aes256", label: "AES-256" },
                  { value: "aes128", label: "AES-128" },
                  { value: "rc4", label: "RC4-128" },
                ],
              },
              { key: "allowPrint", label: "允许打印", type: "checkbox", default: true },
              { key: "allowCopy", label: "允许复制", type: "checkbox", default: true },
              { key: "allowModify", label: "允许修改", type: "checkbox", default: false },
              { key: "allowAnnotate", label: "允许批注", type: "checkbox", default: false },
              { key: "allowFill", label: "允许填表", type: "checkbox", default: true },
              { key: "allowAssemble", label: "允许组装", type: "checkbox", default: false },
            ],
          },
          { id: "security.decrypt", label: "解除加密", hint: "用左侧密码打开后保存明文", producesPdf: true, fields: [] },
        ],
      },
      {
        title: "净化",
        actions: [
          {
            id: "security.sanitize",
            label: "清除隐藏信息",
            producesPdf: true,
            fields: [
              { key: "removeMetadata", label: "清除元数据", type: "checkbox", default: true },
              { key: "removeJavascript", label: "清除 JavaScript", type: "checkbox", default: true },
              { key: "removeEmbeddedFiles", label: "清除附件", type: "checkbox", default: true },
              { key: "removeThumbnails", label: "清除缩略图", type: "checkbox", default: true },
              { key: "removeAnnotations", label: "清除批注", type: "checkbox", default: false },
              { key: "removeOutlines", label: "清除书签", type: "checkbox", default: false },
            ],
          },
        ],
      },
    ],
  },
  {
    id: "convert",
    label: "转换",
    groups: [
      {
        title: "导出",
        actions: [
          {
            id: "convert.to_text",
            label: "转为文本",
            producesPdf: false,
            fields: [{ key: "pages", label: "页范围", type: "pages", placeholder: "留空 = 全部" }],
          },
          {
            id: "convert.to_images",
            label: "转为图片",
            hint: "每页一个 PNG",
            producesPdf: false,
            fields: [
              { key: "pages", label: "页范围", type: "pages", placeholder: "留空 = 全部" },
              { key: "scale", label: "缩放（2 ≈ 144 DPI）", type: "number", default: "2" },
            ],
          },
        ],
      },
      {
        title: "生成",
        actions: [
          {
            id: "convert.text_to_pdf",
            label: "文本转 PDF",
            producesPdf: true,
            noInput: true,
            fields: [
              { key: "text", label: "内容", type: "textarea" },
              { key: "title", label: "标题", type: "text" },
              { key: "fontSize", label: "字号", type: "number", default: "11" },
            ],
          },
          {
            id: "convert.images_to_pdf",
            label: "图片转 PDF",
            producesPdf: true,
            noInput: true,
            needsFiles: "many",
            fields: [
              {
                key: "preset",
                label: "页面",
                type: "select",
                default: "fit",
                options: [
                  { value: "fit", label: "贴合图片" },
                  { value: "a4", label: "A4" },
                  { value: "letter", label: "Letter" },
                ],
              },
            ],
          },
        ],
      },
      {
        title: "查看",
        actions: [
          { id: "doc.images_list", label: "列出图片", producesPdf: false, fields: [{ key: "pages", label: "页范围", type: "pages", placeholder: "留空 = 全部" }] },
          { id: "doc.attachments_list", label: "列出附件", producesPdf: false, fields: [] },
          { id: "doc.bookmarks_list", label: "列出书签", producesPdf: false, fields: [] },
        ],
      },
    ],
  },
];

export type TabId = "start" | "annot" | "edit" | "pages" | "form" | "security" | "convert";

export function findAction(id: string): ActionDef | undefined {
  for (const tab of TABS) {
    for (const group of tab.groups) {
      const hit = group.actions.find((a) => a.id === id);
      if (hit) {
        return hit;
      }
    }
  }
  return undefined;
}

/** Builds the default form values for an action. */
export function defaultsFor(action: ActionDef): Record<string, string | boolean> {
  const out: Record<string, string | boolean> = {};
  for (const f of action.fields) {
    if (f.default !== undefined) {
      out[f.key] = f.default;
    } else if (f.type === "checkbox") {
      out[f.key] = false;
    } else {
      out[f.key] = "";
    }
  }
  return out;
}

/** Parses a "llx, lly, urx, ury" string (or 4-number array) into the numeric array the Rust `rect_param` expects; null when absent/invalid. */
export function rectToArray(raw: string | boolean | undefined): [number, number, number, number] | null {
  if (typeof raw !== "string") {
    return null;
  }
  const trimmed = raw.trim().replace(/^\[/, "").replace(/\]$/, "");
  if (!trimmed) {
    return null;
  }
  const nums = trimmed.split(/[\s,;]+/).map(Number);
  if (nums.length !== 4 || nums.some((n) => !Number.isFinite(n))) {
    return null;
  }
  return [nums[0], nums[1], nums[2], nums[3]];
}

/** One canvas-drawn deletion region, in the shape the Rust `edit.delete_region` expects. */
export interface RegionInput {
  page: number;
  rect: [number, number, number, number];
}

/** A {@link RegionInput} the backend can safely consume (integer page >= 1, four finite rect numbers). */
export function isValidRegion(region: RegionInput | null | undefined): region is RegionInput {
  return (
    region !== null &&
    region !== undefined &&
    Number.isInteger(region.page) &&
    region.page >= 1 &&
    Array.isArray(region.rect) &&
    region.rect.length === 4 &&
    region.rect.every((n) => Number.isFinite(n))
  );
}

/**
 * Converts form values into the JSON params the Rust side expects.
 * `extraRegions` carries canvas-drawn regions; when non-empty it becomes the `regions` array for
 * `edit.delete_region`, otherwise the action falls back to the manual single-rect form input.
 */
export function paramsFrom(action: ActionDef, values: Record<string, string | boolean>, extraRegions?: (RegionInput | null | undefined)[]): Record<string, unknown> {
  const params: Record<string, unknown> = {};
  for (const f of action.fields) {
    const raw = values[f.key];
    if (f.type === "checkbox") {
      params[f.key] = Boolean(raw);
    } else if (raw !== undefined && raw !== "") {
      params[f.key] = raw;
    }
  }
  // 表单里 rect 是 "llx,lly,urx,ury" 字符串；后端 rect_param 只接受数字数组，这里转成 JSON 数组
  if ("rect" in params) {
    const rect = rectToArray(values.rect);
    if (rect) {
      params.rect = rect;
    } else {
      delete params.rect;
    }
  }
  if (action.id === "annot.ink") {
    const length = Number(values.length) || 160;
    const half = length / 2;
    params.strokes = [
      [
        [-half, 0],
        [-half / 2, half / 3],
        [0, -half / 4],
        [half / 2, half / 3],
        [half, 0],
      ],
    ];
    params.width = Number(values.width) || 2;
  }
  if (action.id === "annot.shape") {
    if (rectToArray(values.rect)) {
      // rect 已确定盒子；后端把 "width" 同时当描边宽度（border_width）读，
      // 此时改传线宽，否则盒宽（默认 200 磅）会被当成描边宽度；"border" 后端不读，删掉
      params.width = Number(values.border) || 1.5;
      delete params.border;
    } else {
      params.width = values.width;
      params.border = values.border;
    }
  }
  if (action.id === "form.fill" && typeof values.values === "string") {
    const map: Record<string, string> = {};
    for (const line of values.values.split("\n")) {
      const idx = line.indexOf("=");
      if (idx > 0) {
        map[line.slice(0, idx).trim()] = line.slice(idx + 1).trim();
      }
    }
    params.values = map;
  }
  if (action.id === "edit.delete_region") {
    // 库接口吃 regions 数组。画布多区域优先；没有已画区域时回退单矩形（page + rect 表单输入，向后兼容）
    const regions = (extraRegions ?? []).filter(isValidRegion);
    if (regions.length > 0) {
      params.regions = regions.map((r) => ({ page: r.page, rect: r.rect }));
    } else {
      const rect = rectToArray(values.rect);
      if (rect) {
        params.regions = [{ page: Number(values.page) || 1, rect }];
      }
    }
    delete params.rect;
    delete params.page;
  }
  if (action.id === "edit.move_paths") {
    // dx/dy 转数字传后端；留空时不带键，由后端默认值兜底（全 0 由后端报错提示）
    const dx = typeof values.dx === "string" && values.dx.trim() !== "" ? Number(values.dx) : NaN;
    const dy = typeof values.dy === "string" && values.dy.trim() !== "" ? Number(values.dy) : NaN;
    if (Number.isFinite(dx)) {
      params.dx = dx;
    }
    if (Number.isFinite(dy)) {
      params.dy = dy;
    }
  }
  if (action.id === "images.set_opacity") {
    const opacity = Number(values.opacity);
    if (typeof values.opacity === "string" && values.opacity.trim() !== "" && Number.isFinite(opacity)) {
      params.opacity = opacity;
    }
  }
  if (action.id === "pages.split" && values.mode !== "ranges") {
    delete params.ranges;
  }
  if (action.id === "pages.split" && values.mode !== "every") {
    delete params.every;
  }
  return params;
}

export async function runOperation(input: {
  operation: string;
  inputPath: string | null;
  password: string;
  outputPath: string;
  params: Record<string, unknown>;
}): Promise<OperationOutcome> {
  const result = await invoke<OperationOutcome>("run_operation", {
    operation: input.operation,
    input: input.inputPath,
    password: input.password || null,
    output: input.outputPath,
    params: input.params,
  });
  return result;
}

export async function pickSavePath(defaultName: string, extension: "pdf" | "txt" | "png"): Promise<string | null> {
  const chosen = await save({
    defaultPath: defaultName,
    filters: [{ name: extension.toUpperCase(), extensions: [extension] }],
  });
  return typeof chosen === "string" ? chosen : null;
}
