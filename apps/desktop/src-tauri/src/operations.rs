//! Operation dispatch for the desktop window.
//!
//! Every operation reads a PDF, applies one library function, and writes a new PDF. The original file is
//! never modified. Results are reported as JSON so the frontend can show counts without knowing the
//! library types.

use std::path::{Path, PathBuf};

use pdf_core::PageNumber;
use pdf_core::PageSelection as Sel;
use pdf_core::compare::compare_documents;
use pdf_core::edit::{RegionEdit, apply_redactions_deep, delete_text_in_regions, move_paths_in_regions};
use pdf_core::convert::{RenderSpec, TextToPdfSpec, pdf_to_images, pdf_to_text_file, text_to_pdf};
use pdf_core::forms_annots::{
    ShapeAnnotation, ShapeSubtype, add_highlight_annotation, add_ink_annotation, add_markup_annotation,
    add_redaction_annotation, add_shape_annotation, add_text_note_annotation, apply_redactions,
    fill_form_fields, flatten_form_fields, list_annotations, list_form_fields, remove_annotations,
};
use pdf_core::helpers::load_document;
use pdf_core::images::{ImageSelector, images_to_pdf, set_image_opacity};
use pdf_core::inspect::{add_attachment, add_bookmark, list_attachments, list_bookmarks, list_images, remove_bookmarks, replace_text_on_pages};
use pdf_core::merge_split::{merge_documents, split_document};
use pdf_core::optimize::optimize_document;
use pdf_core::overlay::{apply_background, apply_header_footer, apply_watermark};
use pdf_core::pages::{delete_pages, extract_pages, insert_blank_page, reorder_pages, reverse_pages, rotate_pages};
use pdf_core::security::{encrypt_document, sanitize_document};
use pdf_core::types::{
    EncryptAlgorithm, EncryptSpec, HeaderFooterSpec, ImagePagePreset, MergeOptions, OptimizeOptions, PageBox,
    PageRange, PermissionFlags, RotationAngle, SanitizeOptions, SplitStrategy, WatermarkSpec,
};
use serde_json::{Value, json};

fn err(context: &str) -> impl Fn(pdf_core::PdfError) -> String + '_ {
    move |e| format!("{context}: {e}")
}

fn parse_selection(value: Option<&Value>, total: u32) -> Result<Sel, String> {
    match value {
        None | Some(Value::Null) => Ok(Sel::All),
        Some(Value::String(s)) if s == "all" || s.is_empty() => Ok(Sel::All),
        Some(Value::String(s)) if s == "odd" => Ok(Sel::Odd),
        Some(Value::String(s)) if s == "even" => Ok(Sel::Even),
        Some(Value::String(s)) => {
            let ranges = s
                .split(',')
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .map(|part| {
                    let (a, b) = part.split_once('-').unwrap_or((part, part));
                    let start: u32 = a.trim().parse().map_err(|_| format!("bad page range: {part}"))?;
                    let end: u32 = b.trim().parse().map_err(|_| format!("bad page range: {part}"))?;
                    PageRange::new(PageNumber::new(start).map_err(|e| e.to_string())?, PageNumber::new(end).map_err(|e| e.to_string())?)
                        .map_err(|e| e.to_string())
                })
                .collect::<Result<Vec<_>, String>>()?;
            Ok(Sel::Ranges(ranges))
        }
        _ => Err("pages must be a string like \"1-3,5\"".into()),
    }
    .and_then(|sel| {
        sel.resolve(total).map_err(|e| e.to_string())?;
        Ok(sel)
    })
}

fn str_opt(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string)
}

fn f32_opt(value: &Value, key: &str, default: f32) -> Result<f32, String> {
    match value.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(Value::Number(n)) => Ok(n.as_f64().unwrap_or(default as f64) as f32),
        Some(Value::String(s)) if !s.is_empty() => s.trim().parse::<f32>().map_err(|_| format!("{key} must be a number")),
        Some(Value::String(_)) => Ok(default),
        _ => Err(format!("{key} must be a number")),
    }
}

fn u32_opt(value: &Value, key: &str, default: u32) -> Result<u32, String> {
    match value.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(Value::Number(n)) => Ok(n.as_u64().unwrap_or(default as u64) as u32),
        Some(Value::String(s)) if !s.is_empty() => s.trim().parse::<u32>().map_err(|_| format!("{key} must be a whole number")),
        Some(Value::String(_)) => Ok(default),
        _ => Err(format!("{key} must be a whole number")),
    }
}

fn bool_opt(value: &Value, key: &str, default: bool) -> bool {
    match value.get(key) {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => matches!(s.as_str(), "true" | "1" | "yes" | "on"),
        _ => default,
    }
}

fn rgb(value: &Value, key: &str, default: [f32; 3]) -> Result<[f32; 3], String> {
    let Some(raw) = str_opt(value, key) else {
        return Ok(default);
    };
    let raw = raw.trim().trim_start_matches('#');
    if raw.len() != 6 || !raw.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(format!("{key} must be a hex color like #ff0000"));
    }
    let channel = |i: usize| u8::from_str_radix(&raw[i * 2..i * 2 + 2], 16).map_err(|e| e.to_string());
    Ok([
        channel(0)? as f32 / 255.0,
        channel(1)? as f32 / 255.0,
        channel(2)? as f32 / 255.0,
    ])
}

/// Result of an operation: the written file plus a summary the UI can render.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OperationResult {
    pub output_path: String,
    /// Whether `output_path` is a PDF the window can switch to.
    pub is_pdf: bool,
    pub summary: Value,
}

fn write_doc<D: pdf_core::helpers::SaveDocument>(mut doc: D, out: &Path) -> Result<(), String> {
    if let Some(parent) = out.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("cannot create output folder: {e}"))?;
    }
    doc.save_to(out).map_err(err("write output"))
}

/// Runs one operation. `input` is the source PDF for operations that need one; `output` is the target.
pub fn run(operation: &str, input: Option<&Path>, password: Option<&str>, output: &Path, params: &Value) -> Result<OperationResult, String> {
    let load = |p: &Path| load_document(p, password).map_err(err("open input"));
    let op: &str = operation;

    // ---- 页面组织 ----
    if op == "pages.rotate" {
        let mut doc = load(input.ok_or("input required")?)?;
        let total = doc.get_pages().len() as u32;
        let sel = parse_selection(params.get("pages"), total)?;
        let angle = i32::try_from(u32_opt(params, "angle", 90)?).map_err(|_| "angle too large")?;
        let rot = RotationAngle::from_degrees(angle).map_err(|e| e.to_string())?;
        let n = rotate_pages(&mut doc, rot, &sel, bool_opt(params, "absolute", false)).map_err(err("rotate"))?;
        write_doc(doc, output)?;
        return Ok(OperationResult { output_path: output.display().to_string(), is_pdf: true, summary: json!({"rotated": n}) });
    }
    if op == "pages.delete" {
        let mut doc = load(input.ok_or("input required")?)?;
        let total = doc.get_pages().len() as u32;
        let sel = parse_selection(params.get("pages"), total)?;
        let n = delete_pages(&mut doc, &sel).map_err(err("delete"))?;
        write_doc(doc, output)?;
        return Ok(OperationResult { output_path: output.display().to_string(), is_pdf: true, summary: json!({"deleted": n}) });
    }
    if op == "pages.extract" {
        let doc = load(input.ok_or("input required")?)?;
        let total = doc.get_pages().len() as u32;
        let sel = parse_selection(params.get("pages"), total)?;
        let out_doc = extract_pages(&doc, &sel).map_err(err("extract"))?;
        write_doc(out_doc, output)?;
        return Ok(OperationResult { output_path: output.display().to_string(), is_pdf: true, summary: json!({"extracted": sel.resolve(total).map_err(|e| e.to_string())?.len()}) });
    }
    if op == "pages.reverse" {
        let doc = load(input.ok_or("input required")?)?;
        let out_doc = reverse_pages(&doc).map_err(err("reverse"))?;
        write_doc(out_doc, output)?;
        return Ok(OperationResult { output_path: output.display().to_string(), is_pdf: true, summary: json!({"reversed": true}) });
    }
    if op == "pages.reorder" {
        let doc = load(input.ok_or("input required")?)?;
        let order = parse_selection(params.get("order"), doc.get_pages().len() as u32)?;
        let out_doc = reorder_pages(&doc, &order).map_err(err("reorder"))?;
        write_doc(out_doc, output)?;
        return Ok(OperationResult { output_path: output.display().to_string(), is_pdf: true, summary: json!({"reordered": true}) });
    }
    if op == "pages.insert_blank" {
        let mut doc = load(input.ok_or("input required")?)?;
        let total = doc.get_pages().len() as u32;
        let after = u32_opt(params, "after", total)?;
        if after > total {
            return Err(format!("after must be between 0 and {total}"));
        }
        let w = f32_opt(params, "width", 595.0)?;
        let h = f32_opt(params, "height", 842.0)?;
        insert_blank_page(&mut doc, if after == 0 { None } else { Some(after) }, PageBox { llx: 0, lly: 0, urx: w as i64, ury: h as i64 }).map_err(err("insert blank"))?;
        write_doc(doc, output)?;
        return Ok(OperationResult { output_path: output.display().to_string(), is_pdf: true, summary: json!({"inserted_at": after + 1}) });
    }
    if op == "pages.merge" {
        let files: Vec<String> = params
            .get("files")
            .and_then(Value::as_array)
            .ok_or("files must be a list of paths")?
            .iter()
            .map(|v| v.as_str().map(str::to_string).ok_or("files must be strings"))
            .collect::<Result<_, _>>()?;
        if files.is_empty() {
            return Err("files is empty".into());
        }
        let mut docs = Vec::with_capacity(files.len());
        for f in &files {
            docs.push(load(Path::new(f))?);
        }
        let options = MergeOptions { pad_odd_pages: bool_opt(params, "padOdd", false), ..Default::default() };
        let merged = merge_documents(&docs, &options).map_err(err("merge"))?;
        write_doc(merged, output)?;
        return Ok(OperationResult { output_path: output.display().to_string(), is_pdf: true, summary: json!({"merged": files.len()}) });
    }
    if op == "pages.split" {
        let doc = load(input.ok_or("input required")?)?;
        let total = doc.get_pages().len() as u32;
        let strategy = match params.get("mode").and_then(Value::as_str).unwrap_or("each") {
            "each" => SplitStrategy::EachPage,
            "every" => {
                let n = u32_opt(params, "every", 1)?.max(1);
                SplitStrategy::EveryNPages(std::num::NonZeroU32::new(n).ok_or("every must be >= 1")?)
            }
            "bookmarks" => SplitStrategy::TopLevelBookmarks,
            "ranges" => SplitStrategy::Ranges(vec![parse_selection(params.get("ranges"), total)?]),
            other => return Err(format!("unknown split mode: {other}")),
        };
        let parts = split_document(&doc, &strategy).map_err(err("split"))?;
        if let Some(parent) = output.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("cannot create output folder: {e}"))?;
        }
        let stem = output.file_stem().and_then(|s| s.to_str()).unwrap_or("part");
        let mut written = Vec::new();
        for (name, part) in &parts {
            let path = output.with_file_name(format!("{stem}-{name}"));
            write_doc(part.clone(), &path)?;
            written.push(path.display().to_string());
        }
        return Ok(OperationResult { output_path: output.display().to_string(), is_pdf: false, summary: json!({"parts": written}) });
    }

    // ---- 批注 ----
    if op == "annot.note" {
        let mut doc = load(input.ok_or("input required")?)?;
        let page = u32_opt(params, "page", 1)?;
        let rect = rect_param(params, page_box(&doc, page)?, page)?;
        let text = str_opt(params, "text").ok_or("text is required")?;
        let author = str_opt(params, "author");
        add_text_note_annotation(&mut doc, page, rect, &text, author.as_deref()).map_err(err("note"))?;
        write_doc(doc, output)?;
        return Ok(OperationResult { output_path: output.display().to_string(), is_pdf: true, summary: json!({"added": 1, "page": page}) });
    }
    if op == "annot.markup" {
        let mut doc = load(input.ok_or("input required")?)?;
        let page = u32_opt(params, "page", 1)?;
        let rect = rect_param(params, page_box(&doc, page)?, page)?;
        let subtype = params.get("subtype").and_then(Value::as_str).unwrap_or("Highlight");
        let color = rgb(params, "color", [1.0, 1.0, 0.0])?;
        let text = str_opt(params, "text");
        add_markup_annotation(&mut doc, page, rect, subtype, color, text.as_deref()).map_err(err("markup"))?;
        write_doc(doc, output)?;
        return Ok(OperationResult { output_path: output.display().to_string(), is_pdf: true, summary: json!({"added": 1, "page": page, "subtype": subtype}) });
    }
    if op == "annot.highlight" {
        let mut doc = load(input.ok_or("input required")?)?;
        let page = u32_opt(params, "page", 1)?;
        let rect = rect_param(params, page_box(&doc, page)?, page)?;
        let color = rgb(params, "color", [1.0, 1.0, 0.0])?;
        let text = str_opt(params, "text");
        add_highlight_annotation(&mut doc, page, rect, color, text.as_deref()).map_err(err("highlight"))?;
        write_doc(doc, output)?;
        return Ok(OperationResult { output_path: output.display().to_string(), is_pdf: true, summary: json!({"added": 1, "page": page}) });
    }
    if op == "annot.shape" {
        let mut doc = load(input.ok_or("input required")?)?;
        let page = u32_opt(params, "page", 1)?;
        let rect = rect_param(params, page_box(&doc, page)?, page)?;
        let subtype = match params.get("subtype").and_then(Value::as_str).unwrap_or("square") {
            "square" | "rect" => ShapeSubtype::Square,
            "circle" | "ellipse" => ShapeSubtype::Circle,
            "line" | "arrow" => ShapeSubtype::Line,
            "polygon" => ShapeSubtype::Polygon,
            "polyline" => ShapeSubtype::PolyLine,
            other => return Err(format!("unknown shape subtype: {other}")),
        };
        let points = params
            .get("points")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .map(|p| {
                        let xy = p.as_array().ok_or("points must be [[x,y],...]")?;
                        let x = xy.first().and_then(Value::as_f64).ok_or("point x")? as f32;
                        let y = xy.get(1).and_then(Value::as_f64).ok_or("point y")? as f32;
                        Ok([x, y])
                    })
                    .collect::<Result<Vec<[f32; 2]>, String>>()
            })
            .transpose()?
            .unwrap_or_default();
        let stroke = rgb(params, "color", [1.0, 0.0, 0.0])?;
        let fill = match str_opt(params, "fill") {
            Some(_) => Some(rgb(params, "fill", [1.0, 1.0, 0.0])?),
            None => None,
        };
        let shape = ShapeAnnotation {
            subtype,
            page_number: page,
            rect,
            points,
            stroke_rgb: stroke,
            fill_rgb: fill,
            border_width: f32_opt(params, "width", 1.5)?,
            contents: str_opt(params, "text"),
        };
        add_shape_annotation(&mut doc, &shape).map_err(err("shape"))?;
        write_doc(doc, output)?;
        return Ok(OperationResult { output_path: output.display().to_string(), is_pdf: true, summary: json!({"added": 1, "page": page}) });
    }
    if op == "annot.ink" {
        let mut doc = load(input.ok_or("input required")?)?;
        let page = u32_opt(params, "page", 1)?;
        let strokes: Vec<Vec<[f32; 2]>> = params
            .get("strokes")
            .and_then(Value::as_array)
            .ok_or("strokes must be a list of strokes")?
            .iter()
            .map(|stroke| {
                stroke
                    .as_array()
                    .ok_or("each stroke must be a list of points")?
                    .iter()
                    .map(|p| {
                        let xy = p.as_array().ok_or("point must be [x,y]")?;
                        Ok([xy.first().and_then(Value::as_f64).ok_or("x")? as f32, xy.get(1).and_then(Value::as_f64).ok_or("y")? as f32])
                    })
                    .collect::<Result<Vec<[f32; 2]>, String>>()
            })
            .collect::<Result<_, String>>()?;
        let color = rgb(params, "color", [0.0, 0.0, 0.0])?;
        add_ink_annotation(&mut doc, page, &strokes, color, f32_opt(params, "width", 1.5)?, str_opt(params, "text").as_deref()).map_err(err("ink"))?;
        write_doc(doc, output)?;
        return Ok(OperationResult { output_path: output.display().to_string(), is_pdf: true, summary: json!({"added": 1, "page": page, "strokes": strokes.len()}) });
    }
    if op == "annot.redact" {
        let mut doc = load(input.ok_or("input required")?)?;
        let page = u32_opt(params, "page", 1)?;
        let rect = rect_param(params, page_box(&doc, page)?, page)?;
        add_redaction_annotation(&mut doc, page, rect, str_opt(params, "text").as_deref()).map_err(err("redact"))?;
        write_doc(doc, output)?;
        return Ok(OperationResult { output_path: output.display().to_string(), is_pdf: true, summary: json!({"marked": 1, "page": page, "note": "标记已加，尚未应用。运行 annot.apply_redactions 涂黑。"}) });
    }
    if op == "annot.apply_redactions" {
        let mut doc = load(input.ok_or("input required")?)?;
        let deep = bool_opt(params, "removeContent", false);
        let (n, note) = if deep {
            let n = apply_redactions_deep(&mut doc).map_err(err("apply redactions"))?;
            (n, "已涂黑并删除矩形下的底层文字（真删）。")
        } else {
            let n = apply_redactions(&mut doc).map_err(err("apply redactions"))?;
            (n, "黑框盖住了内容，但底层文字仍在文件里。需要彻底删除请勾选「同时删除底层文字（真删）」。")
        };
        write_doc(doc, output)?;
        return Ok(OperationResult { output_path: output.display().to_string(), is_pdf: true, summary: json!({"applied": n, "removeContent": deep, "note": note}) });
    }
    if op == "annot.clear" {
        let mut doc = load(input.ok_or("input required")?)?;
        let total = doc.get_pages().len() as u32;
        let sel = parse_selection(params.get("pages"), total)?;
        let n = remove_annotations(&mut doc, &sel).map_err(err("clear annotations"))?;
        write_doc(doc, output)?;
        return Ok(OperationResult { output_path: output.display().to_string(), is_pdf: true, summary: json!({"removed": n}) });
    }
    if op == "annot.list" {
        let doc = load(input.ok_or("input required")?)?;
        let total = doc.get_pages().len() as u32;
        let sel = parse_selection(params.get("pages"), total)?;
        let items = list_annotations(&doc, &sel).map_err(err("list"))?;
        let serialized = serde_json::to_value(&items).map_err(|e| e.to_string())?;
        return Ok(OperationResult { output_path: String::new(), is_pdf: false, summary: json!({"annotations": serialized}) });
    }

    // ---- 编辑 ----
    if op == "edit.replace_text" {
        let mut doc = load(input.ok_or("input required")?)?;
        let total = doc.get_pages().len() as u32;
        let sel = parse_selection(params.get("pages"), total)?;
        let find = str_opt(params, "find").ok_or("find is required")?;
        // 替换允许为空字符串：留空表示删除匹配文字
        let replacement = params.get("replace").and_then(Value::as_str).unwrap_or_default();
        let case_sensitive = bool_opt(params, "caseSensitive", true);
        let n = replace_text_on_pages(&mut doc, &find, &replacement, &sel).map_err(err("replace text"))?;
        write_doc(doc, output)?;
        let mut summary = json!({"replaced": n});
        if !case_sensitive {
            // 库层（lopdf 内容流替换）目前只支持大小写精确匹配，没有忽略大小写的开关
            summary["note"] = json!("当前引擎按大小写精确匹配执行；忽略大小写暂不支持");
        }
        return Ok(OperationResult { output_path: output.display().to_string(), is_pdf: true, summary });
    }
    if op == "edit.delete_region" {
        let mut doc = load(input.ok_or("input required")?)?;
        let regions = parse_regions(params)?;
        let report = delete_text_in_regions(&mut doc, &regions).map_err(err("delete region"))?;
        write_doc(doc, output)?;
        let serialized = serde_json::to_value(&report).map_err(|e| e.to_string())?;
        return Ok(OperationResult { output_path: output.display().to_string(), is_pdf: true, summary: serialized });
    }

    if op == "edit.move_paths" {
        let mut doc = load(input.ok_or("input required")?)?;
        let regions = parse_regions(params)?;
        let dx = f32_opt(params, "dx", 0.0)?;
        let dy = f32_opt(params, "dy", 0.0)?;
        if dx == 0.0 && dy == 0.0 {
            return Err("dx and dy must not both be zero".into());
        }
        let report = move_paths_in_regions(&mut doc, &regions, dx, dy).map_err(err("move paths"))?;
        write_doc(doc, output)?;
        let serialized = serde_json::to_value(&report).map_err(|e| e.to_string())?;
        return Ok(OperationResult { output_path: output.display().to_string(), is_pdf: true, summary: serialized });
    }
    if op == "images.set_opacity" {
        let mut doc = load(input.ok_or("input required")?)?;
        let total = doc.get_pages().len() as u32;
        let page = u32_opt(params, "page", 1)?;
        if page == 0 || page > total {
            return Err(format!("page must be between 1 and {total}"));
        }
        let selector = parse_image_selector(params)?;
        let opacity = f32_opt(params, "opacity", 1.0)?;
        if !(0.0..=1.0).contains(&opacity) {
            return Err("opacity must be between 0 and 1".into());
        }
        // 库层 set_image_opacity 在 issue #15 合入前是 no-op stub；接线层的页码/选元/透明度校验在此先行生效。
        set_image_opacity(&mut doc, page, &selector, opacity).map_err(err("set image opacity"))?;
        write_doc(doc, output)?;
        return Ok(OperationResult {
            output_path: output.display().to_string(),
            is_pdf: true,
            summary: json!({"page": page, "opacity": opacity}),
        });
    }

    // ---- 装饰 ----
    if op == "decor.watermark" {
        let mut doc = load(input.ok_or("input required")?)?;
        let total = doc.get_pages().len() as u32;
        let sel = parse_selection(params.get("pages"), total)?;
        let spec = WatermarkSpec {
            text: str_opt(params, "text").unwrap_or_else(|| WatermarkSpec::default().text),
            font_size: f32_opt(params, "fontSize", 48.0)?,
            opacity: f32_opt(params, "opacity", 0.25)?,
            angle_deg: f32_opt(params, "angle", 45.0)?,
            color_rgb: rgb(params, "color", [0.5, 0.5, 0.5])?,
            pages: sel,
        };
        let n = apply_watermark(&mut doc, &spec).map_err(err("watermark"))?;
        write_doc(doc, output)?;
        return Ok(OperationResult { output_path: output.display().to_string(), is_pdf: true, summary: json!({"pages": n}) });
    }
    if op == "decor.header_footer" {
        let mut doc = load(input.ok_or("input required")?)?;
        let total = doc.get_pages().len() as u32;
        let sel = parse_selection(params.get("pages"), total)?;
        let spec = HeaderFooterSpec {
            header_left: str_opt(params, "headerLeft"),
            header_center: str_opt(params, "headerCenter"),
            header_right: str_opt(params, "headerRight"),
            footer_left: str_opt(params, "footerLeft"),
            footer_center: str_opt(params, "footerCenter").or_else(|| Some("{page} / {total}".into())),
            footer_right: str_opt(params, "footerRight"),
            font_size: f32_opt(params, "fontSize", 10.0)?,
            margin: f32_opt(params, "margin", 28.0)?,
            color_rgb: rgb(params, "color", [0.2, 0.2, 0.2])?,
            pages: sel,
        };
        let n = apply_header_footer(&mut doc, &spec).map_err(err("header/footer"))?;
        write_doc(doc, output)?;
        return Ok(OperationResult { output_path: output.display().to_string(), is_pdf: true, summary: json!({"pages": n}) });
    }
    if op == "decor.background" {
        let mut doc = load(input.ok_or("input required")?)?;
        let total = doc.get_pages().len() as u32;
        let sel = parse_selection(params.get("pages"), total)?;
        let color = rgb(params, "color", [1.0, 1.0, 0.85])?;
        let n = apply_background(&mut doc, color, &sel).map_err(err("background"))?;
        write_doc(doc, output)?;
        return Ok(OperationResult { output_path: output.display().to_string(), is_pdf: true, summary: json!({"pages": n}) });
    }

    // ---- 水印管理（list 只读，remove/update 另存新文件）----
    if op == "decor.watermark_list" {
        let doc = load(input.ok_or("input required")?)?;
        let total = doc.get_pages().len() as u32;
        let sel = parse_selection(params.get("pages"), total)?;
        let items = pdf_core::overlay::list_watermarks(&doc, &sel).map_err(err("list watermarks"))?;
        let serialized = serde_json::to_value(&items).map_err(|e| e.to_string())?;
        return Ok(OperationResult { output_path: String::new(), is_pdf: false, summary: json!({"watermarks": serialized}) });
    }
    if op == "decor.watermark_remove" {
        let mut doc = load(input.ok_or("input required")?)?;
        let total = doc.get_pages().len() as u32;
        let sel = parse_selection(params.get("pages"), total)?;
        let n = pdf_core::overlay::remove_watermarks(&mut doc, &sel).map_err(err("remove watermarks"))?;
        write_doc(doc, output)?;
        return Ok(OperationResult { output_path: output.display().to_string(), is_pdf: true, summary: json!({"removed": n}) });
    }
    if op == "decor.watermark_update" {
        let mut doc = load(input.ok_or("input required")?)?;
        let total = doc.get_pages().len() as u32;
        let sel = parse_selection(params.get("pages"), total)?;
        let spec = WatermarkSpec {
            // 字段复用 decor.watermark：未传时沿用同一个默认值，保证 update 有可用的替换目标
            text: str_opt(params, "text").unwrap_or_else(|| WatermarkSpec::default().text),
            font_size: f32_opt(params, "fontSize", 48.0)?,
            opacity: f32_opt(params, "opacity", WatermarkSpec::default().opacity)?,
            angle_deg: f32_opt(params, "angle", 45.0)?,
            color_rgb: rgb(params, "color", [0.5, 0.5, 0.5])?,
            pages: sel.clone(),
        };
        let n = pdf_core::overlay::update_watermark(&mut doc, &sel, &spec).map_err(err("update watermarks"))?;
        write_doc(doc, output)?;
        return Ok(OperationResult { output_path: output.display().to_string(), is_pdf: true, summary: json!({"updated": n}) });
    }
    // ---- 表单 ----
    if op == "form.list" {
        let doc = load(input.ok_or("input required")?)?;
        let fields = list_form_fields(&doc);
        let serialized = serde_json::to_value(&fields).map_err(|e| e.to_string())?;
        return Ok(OperationResult { output_path: String::new(), is_pdf: false, summary: json!({"fields": serialized}) });
    }
    if op == "form.fill" {
        let mut doc = load(input.ok_or("input required")?)?;
        let values: std::collections::BTreeMap<String, String> = params
            .get("values")
            .and_then(Value::as_object)
            .ok_or("values must be an object of field name to value")?
            .iter()
            .map(|(k, v)| Ok((k.clone(), v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string()))))
            .collect::<Result<_, String>>()?;
        let n = fill_form_fields(&mut doc, &values).map_err(err("fill"))?;
        write_doc(doc, output)?;
        return Ok(OperationResult { output_path: output.display().to_string(), is_pdf: true, summary: json!({"filled": n}) });
    }
    if op == "form.flatten" {
        let mut doc = load(input.ok_or("input required")?)?;
        let n = flatten_form_fields(&mut doc).map_err(err("flatten"))?;
        write_doc(doc, output)?;
        return Ok(OperationResult { output_path: output.display().to_string(), is_pdf: true, summary: json!({"flattened": n}) });
    }

    // ---- 安全 ----
    if op == "security.encrypt" {
        let mut doc = load(input.ok_or("input required")?)?;
        let algorithm = match params.get("algorithm").and_then(Value::as_str).unwrap_or("aes256") {
            "rc4" | "rc4-128" => EncryptAlgorithm::Rc4_128,
            "aes128" => EncryptAlgorithm::Aes128,
            "aes256" => EncryptAlgorithm::Aes256,
            other => return Err(format!("unknown algorithm: {other}")),
        };
        let permissions = PermissionFlags {
            printable: bool_opt(params, "allowPrint", true),
            printable_high_quality: bool_opt(params, "allowPrint", true),
            modifiable: bool_opt(params, "allowModify", false),
            copyable: bool_opt(params, "allowCopy", true),
            annotable: bool_opt(params, "allowAnnotate", false),
            fillable: bool_opt(params, "allowFill", true),
            copyable_accessibility: true,
            assemblable: bool_opt(params, "allowAssemble", false),
        };
        let spec = EncryptSpec {
            user_password: str_opt(params, "userPassword").unwrap_or_default(),
            owner_password: str_opt(params, "ownerPassword").unwrap_or_default(),
            algorithm,
            permissions,
            encrypt_metadata: bool_opt(params, "encryptMetadata", true),
        };
        encrypt_document(&mut doc, &spec).map_err(err("encrypt"))?;
        write_doc(doc, output)?;
        return Ok(OperationResult { output_path: output.display().to_string(), is_pdf: true, summary: json!({"encrypted": true, "algorithm": format!("{algorithm:?}")}) });
    }
    if op == "security.decrypt" {
        let doc = pdf_core::security::decrypt_file(input.ok_or("input required")?, password.unwrap_or("")).map_err(err("decrypt"))?;
        write_doc(doc, output)?;
        return Ok(OperationResult { output_path: output.display().to_string(), is_pdf: true, summary: json!({"encrypted": false}) });
    }
    if op == "security.sanitize" {
        let mut doc = load(input.ok_or("input required")?)?;
        let opts = SanitizeOptions {
            metadata: bool_opt(params, "removeMetadata", true),
            annotations: bool_opt(params, "removeAnnotations", false),
            javascript: bool_opt(params, "removeJavascript", true),
            embedded_files: bool_opt(params, "removeEmbeddedFiles", true),
            outlines: bool_opt(params, "removeOutlines", false),
            thumbnails: bool_opt(params, "removeThumbnails", true),
        };
        let report = sanitize_document(&mut doc, opts).map_err(err("sanitize"))?;
        write_doc(doc, output)?;
        let serialized = serde_json::to_value(&report).map_err(|e| e.to_string())?;
        return Ok(OperationResult { output_path: output.display().to_string(), is_pdf: true, summary: serialized });
    }

    // ---- 文档 ----
    if op == "doc.bookmark_add" {
        let mut doc = load(input.ok_or("input required")?)?;
        let page = u32_opt(params, "page", 1)?;
        let title = str_opt(params, "title").ok_or("title is required")?;
        add_bookmark(&mut doc, &title, page).map_err(err("bookmark"))?;
        write_doc(doc, output)?;
        return Ok(OperationResult { output_path: output.display().to_string(), is_pdf: true, summary: json!({"added": title, "page": page}) });
    }
    if op == "doc.bookmarks_clear" {
        let mut doc = load(input.ok_or("input required")?)?;
        remove_bookmarks(&mut doc).map_err(err("bookmarks"))?;
        write_doc(doc, output)?;
        return Ok(OperationResult { output_path: output.display().to_string(), is_pdf: true, summary: json!({"removed": true}) });
    }
    if op == "doc.attach" {
        let mut doc = load(input.ok_or("input required")?)?;
        let file = PathBuf::from(str_opt(params, "file").ok_or("file is required")?);
        let bytes = std::fs::read(&file).map_err(|e| format!("cannot read attachment: {e}"))?;
        let name = file.file_name().and_then(|s| s.to_str()).unwrap_or("attachment").to_string();
        add_attachment(&mut doc, &name, &bytes).map_err(err("attach"))?;
        write_doc(doc, output)?;
        return Ok(OperationResult { output_path: output.display().to_string(), is_pdf: true, summary: json!({"attached": name}) });
    }
    if op == "doc.optimize" {
        let mut doc = load(input.ok_or("input required")?)?;
        let opts = OptimizeOptions {
            compress_streams: bool_opt(params, "compressStreams", true),
            prune_unused: bool_opt(params, "pruneUnused", true),
            delete_zero_streams: bool_opt(params, "deleteZeroStreams", true),
            renumber: bool_opt(params, "renumber", true),
            use_object_streams: bool_opt(params, "objectStreams", true),
            use_xref_streams: bool_opt(params, "xrefStreams", true),
            linearize: bool_opt(params, "linearize", false),
        };
        if let Some(parent) = output.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("cannot create output folder: {e}"))?;
        }
        let mut file = std::fs::File::create(output).map_err(|e| format!("cannot create output: {e}"))?;
        let report = optimize_document(&mut doc, opts, &mut file).map_err(err("optimize"))?;
        let serialized = serde_json::to_value(&report).map_err(|e| e.to_string())?;
        return Ok(OperationResult { output_path: output.display().to_string(), is_pdf: true, summary: serialized });
    }
    if op == "doc.compare" {
        let left = load(input.ok_or("input required")?)?;
        let right_path = str_opt(params, "other").ok_or("other is required")?;
        let right = load(Path::new(&right_path))?;
        let report = compare_documents(&left, &right).map_err(err("compare"))?;
        let serialized = serde_json::to_value(&report).map_err(|e| e.to_string())?;
        return Ok(OperationResult { output_path: String::new(), is_pdf: false, summary: serialized });
    }
    if op == "doc.images_list" {
        let doc = load(input.ok_or("input required")?)?;
        let total = doc.get_pages().len() as u32;
        let sel = parse_selection(params.get("pages"), total)?;
        let items = list_images(&doc, &sel).map_err(err("list images"))?;
        let serialized = serde_json::to_value(&items).map_err(|e| e.to_string())?;
        return Ok(OperationResult { output_path: String::new(), is_pdf: false, summary: json!({"images": serialized}) });
    }
    if op == "doc.attachments_list" {
        let doc = load(input.ok_or("input required")?)?;
        let items = list_attachments(&doc);
        let serialized = serde_json::to_value(&items).map_err(|e| e.to_string())?;
        return Ok(OperationResult { output_path: String::new(), is_pdf: false, summary: json!({"attachments": serialized}) });
    }
    if op == "doc.bookmarks_list" {
        let doc = load(input.ok_or("input required")?)?;
        let items = list_bookmarks(&doc);
        let serialized = serde_json::to_value(&items).map_err(|e| e.to_string())?;
        return Ok(OperationResult { output_path: String::new(), is_pdf: false, summary: json!({"bookmarks": serialized}) });
    }

    // ---- 转换 ----
    if op == "convert.to_text" {
        let input = input.ok_or("input required")?;
        let doc = load(input)?;
        let total = doc.get_pages().len() as u32;
        drop(doc);
        let sel = parse_selection(params.get("pages"), total)?;
        let n = pdf_to_text_file(input, password, &sel, output).map_err(err("to text"))?;
        return Ok(OperationResult { output_path: output.display().to_string(), is_pdf: false, summary: json!({"pages": n}) });
    }
    if op == "convert.to_images" {
        let input = input.ok_or("input required")?;
        let doc = load(input)?;
        let total = doc.get_pages().len() as u32;
        drop(doc);
        let sel = parse_selection(params.get("pages"), total)?;
        let scale = f32_opt(params, "scale", 2.0)?;
        let prefix = output.file_stem().and_then(|s| s.to_str()).unwrap_or("page").to_string();
        let dir = if output.is_dir() || output.extension().is_none() { output.to_path_buf() } else { output.parent().unwrap_or(Path::new(".")).to_path_buf() };
        let written = pdf_to_images(input, password, &sel, &dir, &prefix, &RenderSpec { scale, format: pdf_core::convert::ImageFormat::Png }).map_err(err("to images"))?;
        let names: Vec<String> = written.iter().map(|p| p.display().to_string()).collect();
        return Ok(OperationResult { output_path: dir.display().to_string(), is_pdf: false, summary: json!({"images": names}) });
    }
    if op == "convert.text_to_pdf" {
        let text = str_opt(params, "text").ok_or("text is required")?;
        let spec = TextToPdfSpec {
            font_size: f32_opt(params, "fontSize", 11.0)?,
            line_height: f32_opt(params, "lineHeight", 16.0)?,
            page_size: [f32_opt(params, "pageWidth", 595.0)?, f32_opt(params, "pageHeight", 842.0)?],
            margin: f32_opt(params, "margin", 56.0)?,
            title: str_opt(params, "title"),
        };
        let (doc, pages) = text_to_pdf(&text, &spec).map_err(err("text to pdf"))?;
        write_doc(doc, output)?;
        return Ok(OperationResult { output_path: output.display().to_string(), is_pdf: true, summary: json!({"pages": pages}) });
    }
    if op == "convert.images_to_pdf" {
        let files: Vec<String> = params
            .get("files")
            .and_then(Value::as_array)
            .ok_or("files must be a list of paths")?
            .iter()
            .map(|v| v.as_str().map(str::to_string).ok_or("files must be strings"))
            .collect::<Result<_, _>>()?;
        let preset = match params.get("preset").and_then(Value::as_str).unwrap_or("fit") {
            "fit" => ImagePagePreset::FitImage,
            "a4" => ImagePagePreset::A4,
            "letter" => ImagePagePreset::Letter,
            other => return Err(format!("unknown preset: {other}")),
        };
        let refs: Vec<&Path> = files.iter().map(Path::new).collect();
        let doc = images_to_pdf(&refs, preset).map_err(err("images to pdf"))?;
        write_doc(doc, output)?;
        return Ok(OperationResult { output_path: output.display().to_string(), is_pdf: true, summary: json!({"pages": files.len()}) });
    }

    Err(format!("unknown operation: {op}"))
}

/// Returns `[width, height]` of a page in points.
fn page_box<D: pdf_core::helpers::SaveDocument>(doc: &D, page: u32) -> Result<Option<[f32; 2]>, String> {
    doc.page_size(page).map_err(|e| e.to_string())
}

/// Reads `rect` as `[llx, lly, urx, ury]`, or centers a box of `width`×`height` on the page when omitted.
fn rect_param(params: &Value, page_size: Option<[f32; 2]>, page: u32) -> Result<[f32; 4], String> {
    if let Some(arr) = params.get("rect").and_then(Value::as_array) {
        let nums: Vec<f32> = arr.iter().filter_map(Value::as_f64).map(|n| n as f32).collect();
        if nums.len() == 4 {
            return Ok([nums[0], nums[1], nums[2], nums[3]]);
        }
        return Err("rect must be [llx, lly, urx, ury]".into());
    }
    let [pw, ph] = page_size.ok_or(format!("page {page} does not exist"))?;
    let w = f32_opt(params, "width", 240.0)?;
    let h = f32_opt(params, "height", 24.0)?;
    let (cx, cy) = (pw / 2.0, ph / 2.0);
    Ok([cx - w / 2.0, cy - h / 2.0, cx + w / 2.0, cy + h / 2.0])
}

/// Reads a rect as `[llx, lly, urx, ury]` numbers (array form only).
fn rect_array(value: Option<&Value>) -> Result<[f32; 4], String> {
    let arr = value.ok_or("rect must be [llx, lly, urx, ury]")?.as_array().ok_or("rect must be [llx, lly, urx, ury]")?;
    let nums: Vec<f32> = arr.iter().filter_map(Value::as_f64).map(|n| n as f32).collect();
    if nums.len() != 4 {
        return Err("rect must be [llx, lly, urx, ury]".into());
    }
    Ok([nums[0], nums[1], nums[2], nums[3]])
}

/// Builds the library `ImageSelector` for `images.set_opacity`: `image` / `imageName` (the XObject
/// resource name reported by 列图/doc.images_list) wins; `objectId: [对象号, 代数]` is the fallback.
fn parse_image_selector(params: &Value) -> Result<ImageSelector, String> {
    if let Some(name) = str_opt(params, "image").or_else(|| str_opt(params, "imageName")) {
        return Ok(ImageSelector::Name(name));
    }
    if let Some(arr) = params.get("objectId").and_then(Value::as_array) {
        if arr.len() != 2 {
            return Err("objectId must be [object number, generation]".into());
        }
        let part = |i: usize| -> Result<u32, String> {
            arr[i]
                .as_u64()
                .map(|n| n as u32)
                .ok_or_else(|| "objectId must be [object number, generation]".to_string())
        };
        let (object_number, generation) = (part(0)?, part(1)?);
        if object_number == 0 {
            return Err("objectId object number must be >= 1".into());
        }
        let generation = u16::try_from(generation).map_err(|_| "objectId generation must fit u16".to_string())?;
        return Ok(ImageSelector::ObjectId((object_number, generation)));
    }
    Err("image (name) or objectId is required".into())
}

/// Reads the region list for `edit.delete_region` / `edit.move_paths`: either
/// `regions: [{page, rect}, ...]` or a single top-level `page` (default 1) plus `rect`.
fn parse_regions(params: &Value) -> Result<Vec<RegionEdit>, String> {
    if let Some(items) = params.get("regions").and_then(Value::as_array) {
        let regions = items
            .iter()
            .map(|item| {
                let page = u32_opt(item, "page", 1)?;
                if page == 0 {
                    return Err("region page must be >= 1".to_string());
                }
                Ok(RegionEdit { page, rect: rect_array(item.get("rect"))? })
            })
            .collect::<Result<Vec<_>, String>>()?;
        if regions.is_empty() {
            return Err("regions must not be empty".into());
        }
        return Ok(regions);
    }
    let page = u32_opt(params, "page", 1)?;
    if page == 0 {
        return Err("page must be >= 1".into());
    }
    Ok(vec![RegionEdit { page, rect: rect_array(params.get("rect"))? }])
}

