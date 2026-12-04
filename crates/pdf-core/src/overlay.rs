use std::collections::BTreeMap;

use lopdf::content::{Content, Operation};
use lopdf::{Document, Object, dictionary};
use serde::{Deserialize, Serialize};

use crate::edit::rewrite_pages_with;
use crate::error::Result;
use crate::fonts::{self, CjkFont};
use crate::helpers::{
    append_page_operations, ensure_helvetica_font, page_media_box, pdf_winansi_or_ascii,
};
use crate::types::{HeaderFooterSpec, PageSelection, WatermarkSpec};

/// Rough per-character width in em units: CJK ideographs are full-width, the rest narrow.
fn char_width_em(ch: char) -> f32 {
    if (ch as u32) > 0x2E7F {
        1.0
    } else {
        0.55
    }
}

fn est_width(text: &str, font_size: f32) -> f32 {
    text.chars().map(char_width_em).sum::<f32>() * font_size
}

fn encode_text(text: &str, cjk: Option<&CjkFont>) -> Vec<u8> {
    match cjk {
        Some(font) => fonts::encode_cid_text(text, font),
        None => pdf_winansi_or_ascii(text),
    }
}

fn prepare_cjk_if_needed(doc: &mut Document, texts: &[&str]) -> Result<Option<(CjkFont, lopdf::ObjectId)>> {
    if !texts.iter().any(|t| fonts::text_needs_cjk(t)) {
        return Ok(None);
    }
    let Some((path, face)) = fonts::find_cjk_font() else {
        return Err(crate::error::PdfError::InvalidInput(
            "text contains CJK characters but no system CJK font was found (looked for simhei.ttf, msyh.ttc, simsun.ttc)"
                .to_string(),
        ));
    };
    let font = fonts::prepare_cjk_subset(&path, face, texts)?;
    let id = fonts::build_cjk_font_objects(doc, &font)?;
    Ok(Some((font, id)))
}

pub fn apply_watermark(doc: &mut Document, spec: &WatermarkSpec) -> Result<usize> {
    let page_map = doc.get_pages();
    let total = page_map.len() as u32;
    let selected = spec.pages.resolve(total)?;
    let mut updated = 0;

    let alpha = spec.opacity.clamp(0.02, 1.0);
    let rad = spec.angle_deg.to_radians();
    let cos = rad.cos();
    let sin = rad.sin();
    let est_width = est_width(&spec.text, spec.font_size);
    let cjk = prepare_cjk_if_needed(doc, &[&spec.text])?;

    for p in selected {
        let Some(&page_id) = page_map.get(&p) else {
            continue;
        };
        if let Some((_font, id)) = &cjk {
            fonts::attach_font_to_page(doc, page_id, b"F_WM", *id)?;
        } else {
            ensure_helvetica_font(doc, page_id, b"F_WM")?;
        }
        let gs_id = doc.add_object(dictionary! {
            "Type" => "ExtGState",
            "ca" => alpha,
            "CA" => alpha,
        });
        doc.add_graphics_state(page_id, b"GS_WM", gs_id)?;

        let mb = page_media_box(doc, page_id);
        let cx = (mb.llx + mb.urx) as f32 * 0.5;
        let cy = (mb.lly + mb.ury) as f32 * 0.5;
        let tx = cx - (est_width * 0.5) * cos + (spec.font_size * 0.35) * sin;
        let ty = cy - (est_width * 0.5) * sin - (spec.font_size * 0.35) * cos;

        let ops = vec![
            Operation::new("gs", vec![Object::Name(b"GS_WM".to_vec())]),
            Operation::new("BT", vec![]),
            Operation::new(
                "rg",
                vec![
                    spec.color_rgb[0].into(),
                    spec.color_rgb[1].into(),
                    spec.color_rgb[2].into(),
                ],
            ),
            Operation::new(
                "Tf",
                vec![
                    Object::Name(b"F_WM".to_vec()),
                    spec.font_size.into(),
                ],
            ),
            Operation::new(
                "Tm",
                vec![
                    cos.into(),
                    sin.into(),
                    (-sin).into(),
                    cos.into(),
                    tx.into(),
                    ty.into(),
                ],
            ),
            Operation::new("Tj", vec![Object::string_literal(encode_text(&spec.text, cjk.as_ref().map(|(f, _)| f)))]),
            Operation::new("ET", vec![]),
        ];
        append_page_operations(doc, page_id, ops, false)?;
        updated += 1;
    }

    Ok(updated)
}

pub fn apply_header_footer(doc: &mut Document, spec: &HeaderFooterSpec) -> Result<usize> {
    let page_map = doc.get_pages();
    let total = page_map.len() as u32;
    let selected = spec.pages.resolve(total)?;
    let mut updated = 0;

    // Expand templates first so the CJK subset covers every character that will be drawn.
    let mut expanded: Vec<(u32, Vec<String>)> = Vec::with_capacity(selected.len());
    for p in &selected {
        let Some(tmpls) = [&spec.header_left, &spec.header_center, &spec.header_right, &spec.footer_left, &spec.footer_center, &spec.footer_right]
            .iter()
            .map(|slot| {
                slot.as_ref().map(|tmpl| {
                    tmpl.replace("{page}", &p.to_string()).replace("{total}", &total.to_string())
                })
            })
            .collect::<Option<Vec<_>>>()
        else {
            expanded.push((*p, Vec::new()));
            continue;
        };
        expanded.push((*p, tmpls));
    }
    let all_texts: Vec<&str> = expanded.iter().flat_map(|(_, texts)| texts.iter().map(String::as_str)).collect();
    let cjk = prepare_cjk_if_needed(doc, &all_texts)?;

    for p in selected {
        let Some(&page_id) = page_map.get(&p) else {
            continue;
        };
        if let Some((_font, id)) = &cjk {
            fonts::attach_font_to_page(doc, page_id, b"F_HF", *id)?;
        } else {
            ensure_helvetica_font(doc, page_id, b"F_HF")?;
        }
        let mb = page_media_box(doc, page_id);
        let top_y = mb.ury as f32 - spec.margin;
        let bot_y = mb.lly as f32 + spec.margin;

        let mut ops = Vec::new();
        let slots: [(&Option<String>, f32, SlotAlign); 6] = [
            (&spec.header_left, top_y, SlotAlign::Left),
            (&spec.header_center, top_y, SlotAlign::Center),
            (&spec.header_right, top_y, SlotAlign::Right),
            (&spec.footer_left, bot_y, SlotAlign::Left),
            (&spec.footer_center, bot_y, SlotAlign::Center),
            (&spec.footer_right, bot_y, SlotAlign::Right),
        ];

        for (tmpl_opt, y, align) in slots {
            let Some(tmpl) = tmpl_opt else {
                continue;
            };
            let text = tmpl
                .replace("{page}", &p.to_string())
                .replace("{total}", &total.to_string());
            let est_w = est_width(&text, spec.font_size);
            let x = match align {
                SlotAlign::Left => mb.llx as f32 + spec.margin,
                SlotAlign::Center => ((mb.llx + mb.urx) as f32 - est_w) * 0.5,
                SlotAlign::Right => (mb.urx as f32 - spec.margin - est_w).max(mb.llx as f32),
            };
            ops.push(Operation::new("BT", vec![]));
            ops.push(Operation::new(
                "rg",
                vec![
                    spec.color_rgb[0].into(),
                    spec.color_rgb[1].into(),
                    spec.color_rgb[2].into(),
                ],
            ));
            ops.push(Operation::new(
                "Tf",
                vec![Object::Name(b"F_HF".to_vec()), spec.font_size.into()],
            ));
            ops.push(Operation::new("Tm", vec![1.into(), 0.into(), 0.into(), 1.into(), x.into(), y.into()]));
            ops.push(Operation::new("Tj", vec![Object::string_literal(encode_text(&text, cjk.as_ref().map(|(f, _)| f)))]));
            ops.push(Operation::new("ET", vec![]));
        }

        if !ops.is_empty() {
            append_page_operations(doc, page_id, ops, false)?;
            updated += 1;
        }
    }
    Ok(updated)
}

pub fn apply_background(
    doc: &mut Document,
    color_rgb: [f32; 3],
    selection: &crate::types::PageSelection,
) -> Result<usize> {
    let page_map = doc.get_pages();
    let total = page_map.len() as u32;
    let selected = selection.resolve(total)?;
    let mut updated = 0;

    for p in selected {
        let Some(&page_id) = page_map.get(&p) else {
            continue;
        };
        let mb = page_media_box(doc, page_id);
        let ops = vec![
            Operation::new(
                "rg",
                vec![
                    color_rgb[0].into(),
                    color_rgb[1].into(),
                    color_rgb[2].into(),
                ],
            ),
            Operation::new(
                "re",
                vec![
                    mb.llx.into(),
                    mb.lly.into(),
                    mb.width().into(),
                    mb.height().into(),
                ],
            ),
            Operation::new("f", vec![]),
        ];
        append_page_operations(doc, page_id, ops, true)?;
        updated += 1;
    }
    Ok(updated)
}

enum SlotAlign {
    Left,
    Center,
    Right,
}

// ============================= watermark management (#13) =============================

/// A pdftool-added watermark detected on one page.
///
/// Only decorations that pdftool itself applied are recognized: `apply_watermark` always attaches
/// a `GS_WM` ExtGState to the page's `/Resources /ExtGState` and draws
/// `q gs /GS_WM BT ... Tj ... ET Q`, which is the marker these functions look for. Watermarks
/// added by other tools (different ExtGState names, plain text without a graphics state, stamped
/// images) are **not** detected by [`list_watermarks`], [`remove_watermarks`], or
/// [`update_watermark`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WatermarkInfo {
    /// 1-based page number.
    pub page: u32,
    /// The watermark's text, decoded best-effort from the block's `Tj` operand (printable ASCII,
    /// which matches WinAnsi in that range). `None` when the bytes are not decodable — notably
    /// CJK watermarks, whose subset-font `Tj` operands are glyph-id bytes, not a decodable
    /// character encoding.
    pub text: Option<String>,
}

/// Resource alias `apply_watermark` uses for the watermark ExtGState.
const WATERMARK_GS_NAME: &[u8] = b"GS_WM";

fn is_watermark_gs(op: &Operation) -> bool {
    op.operator == "gs"
        && matches!(&op.operands.first(), Some(Object::Name(name)) if name.as_slice() == WATERMARK_GS_NAME)
}

/// Lists the pdftool-added watermarks on the selected pages, one entry per `gs /GS_WM` marker
/// found in the page content stream. Pages without the marker are not listed; see
/// [`WatermarkInfo`] for the recognition boundary (third-party watermarks are invisible here).
pub fn list_watermarks(doc: &Document, selection: &PageSelection) -> Result<Vec<WatermarkInfo>> {
    let page_map = doc.get_pages();
    let total = page_map.len() as u32;
    let selected = selection.resolve(total)?;
    let mut found = Vec::new();
    for page in selected {
        let Some(&page_id) = page_map.get(&page) else {
            continue;
        };
        let content_bytes = doc.get_page_content(page_id);
        // An unparsable stream simply lists no watermark rather than failing the whole scan.
        let Ok(content) = Content::decode(&content_bytes) else {
            continue;
        };
        for (index, op) in content.operations.iter().enumerate() {
            if is_watermark_gs(op) {
                let text = watermark_text_after_gs(&content.operations[index + 1..]);
                found.push(WatermarkInfo { page, text });
            }
        }
    }
    Ok(found)
}

/// Extracts the watermark text from the operations following one `gs /GS_WM` marker: the first
/// `Tj` inside the following `BT..ET` text object.
fn watermark_text_after_gs(ops: &[Operation]) -> Option<String> {
    let mut in_text_object = false;
    for op in ops {
        match op.operator.as_str() {
            "BT" => in_text_object = true,
            "ET" => break,
            "Tj" if in_text_object => {
                if let Some(Object::String(bytes, _)) = op.operands.first() {
                    return decode_watermark_text(bytes);
                }
            }
            _ => {}
        }
    }
    None
}

/// Best-effort WinAnsi decode of a watermark `Tj` operand.
///
/// pdftool writes non-CJK watermark text against a WinAnsi-encoded Helvetica, where the printable
/// ASCII range matches ASCII byte-for-byte. High bytes are ambiguous (WinAnsi extensions vs. CJK
/// subset glyph ids, which are essentially arbitrary pairs), so any byte outside `0x20..=0x7E`
/// aborts the decode and the watermark is reported with `text: None`.
fn decode_watermark_text(bytes: &[u8]) -> Option<String> {
    if bytes.is_empty() {
        return None;
    }
    bytes
        .iter()
        .map(|&byte| (0x20..=0x7E).contains(&byte).then_some(byte as char))
        .collect()
}

/// Removes every pdftool-added watermark on the selected pages.
///
/// For each detected block the `gs /GS_WM` operator and its following `BT..ET` text object are
/// dropped and the content stream is rewritten (reusing the region-edit machinery, so a page with
/// zero removed blocks keeps its original stream object and the file stays byte-identical). The
/// now-unused `F_WM` font and `GS_WM` ExtGState resources are deliberately left in place for
/// `optimize` to prune. Returns the number of watermark blocks removed. See [`WatermarkInfo`] for
/// the recognition boundary.
pub fn remove_watermarks(doc: &mut Document, selection: &PageSelection) -> Result<usize> {
    let page_map = doc.get_pages();
    let total = page_map.len() as u32;
    let selected = selection.resolve(total)?;
    let mut targets: BTreeMap<u32, Vec<[f64; 4]>> = BTreeMap::new();
    for page in selected {
        targets.insert(page, Vec::new());
    }
    let (removed, _pages_changed) = rewrite_pages_with(doc, &targets, |operations, _rects| {
        strip_watermark_blocks(operations)
    })?;
    Ok(removed)
}

/// Computes the `[start, end)` operation ranges to drop: each `gs /GS_WM` marker plus the
/// `BT..ET` text object that follows it. A marker with no text object after it (before the next
/// marker or the end of the stream) is treated as an orphan and only the marker itself is dropped,
/// never the remaining content.
fn watermark_drop_ranges(operations: &[Operation]) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    let mut index = 0usize;
    while index < operations.len() {
        if is_watermark_gs(&operations[index]) {
            let start = index;
            let mut end = index + 1;
            let mut saw_bt = false;
            while end < operations.len() {
                let name = operations[end].operator.as_str();
                if name == "BT" {
                    saw_bt = true;
                } else if name == "ET" && saw_bt {
                    end += 1;
                    break;
                } else if !saw_bt && is_watermark_gs(&operations[end]) {
                    break; // orphan marker; the next block starts here
                }
                end += 1;
            }
            ranges.push((start, end));
            index = end;
        } else {
            index += 1;
        }
    }
    ranges
}

fn strip_watermark_blocks(operations: Vec<Operation>) -> (Vec<Operation>, usize) {
    let ranges = watermark_drop_ranges(&operations);
    let removed = ranges.len();
    let kept = operations
        .into_iter()
        .enumerate()
        .filter(|(index, _)| !ranges.iter().any(|&(start, end)| *index >= start && *index < end))
        .map(|(_, op)| op)
        .collect();
    (kept, removed)
}

/// Replaces the pdftool-added watermarks on `selection`: removes the old blocks with
/// [`remove_watermarks`], then applies `new` with [`apply_watermark`]. Returns the number of pages
/// the new watermark was applied to. Watermarks pdftool did not add (no `GS_WM` marker) are
/// neither removed nor replaced.
pub fn update_watermark(doc: &mut Document, selection: &PageSelection, new: &WatermarkSpec) -> Result<usize> {
    remove_watermarks(doc, selection)?;
    apply_watermark(doc, new)
}
