use std::collections::BTreeMap;

use lopdf::content::{Content, Operation};
use lopdf::{Dictionary, Document, Object, ObjectId, Stream, dictionary};

use crate::error::{PdfError, Result};
use crate::fonts;
use crate::helpers::{
    append_page_operations, decode_pdf_string, encode_pdf_text, ensure_helvetica_font,
    object_to_f32_rect, pdf_winansi_or_ascii, resolve_page_id,
};
use crate::types::{AnnotationInfo, FormFieldInfo, PageSelection};

pub fn list_form_fields(doc: &Document) -> Vec<FormFieldInfo> {
    let mut fields = Vec::new();
    let Ok(catalog) = doc.catalog() else {
        return fields;
    };
    let Ok(acroform) = doc.get_dict_in_dict(catalog, b"AcroForm") else {
        return fields;
    };
    let Ok(Object::Array(root_fields)) = acroform.get_deref(b"Fields", doc) else {
        return fields;
    };
    for item in root_fields {
        if let Ok(id) = item.as_reference() {
            collect_form_field(doc, id, "", None, &mut fields, 0);
        }
    }
    fields
}

fn collect_form_field(
    doc: &Document,
    field_id: ObjectId,
    prefix: &str,
    inherited_ft: Option<&[u8]>,
    out: &mut Vec<FormFieldInfo>,
    depth: usize,
) {
    if depth > 32 {
        return;
    }
    let Ok(dict) = doc.get_dictionary(field_id) else {
        return;
    };

    let partial = dict
        .get_deref(b"T", doc)
        .ok()
        .and_then(|o| o.as_str().ok())
        .map(decode_pdf_string)
        .unwrap_or_default();

    let full_name = match (prefix.is_empty(), partial.is_empty()) {
        (true, _) => partial,
        (false, true) => prefix.to_string(),
        (false, false) => format!("{prefix}.{partial}"),
    };

    let ft = dict
        .get(b"FT")
        .ok()
        .and_then(|o| o.as_name().ok())
        .or(inherited_ft);

    if let Ok(Object::Array(kids)) = dict.get_deref(b"Kids", doc) {
        let has_field_kids = kids.iter().any(|k| {
            k.as_reference()
                .ok()
                .and_then(|id| doc.get_dictionary(id).ok())
                .map(|d| d.has(b"T") || d.has(b"Kids"))
                .unwrap_or(false)
        });
        if has_field_kids {
            for kid in kids {
                if let Ok(kid_id) = kid.as_reference() {
                    collect_form_field(doc, kid_id, &full_name, ft, out, depth + 1);
                }
            }
            return;
        }
    }

    let field_type = ft
        .map(|n| String::from_utf8_lossy(n).to_string())
        .unwrap_or_else(|| "Unknown".to_string());
    let value = dict
        .get_deref(b"V", doc)
        .ok()
        .and_then(value_obj_to_string);
    let default_value = dict
        .get_deref(b"DV", doc)
        .ok()
        .and_then(value_obj_to_string);
    let flags = dict.get(b"Ff").ok().and_then(|o| o.as_i64().ok()).unwrap_or(0);
    let read_only = (flags & 1) != 0;
    let required = (flags & 2) != 0;

    let options = dict
        .get_deref(b"Opt", doc)
        .ok()
        .and_then(|o| o.as_array().ok())
        .map(|arr| {
            arr.iter()
                .filter_map(|item| match item {
                    Object::String(b, _) => Some(decode_pdf_string(b)),
                    Object::Array(pair) => pair.first().and_then(|p| p.as_str().ok()).map(decode_pdf_string),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default();

    out.push(FormFieldInfo {
        name: full_name,
        field_type,
        value,
        default_value,
        read_only,
        required,
        options,
    });
}

fn value_obj_to_string(obj: &Object) -> Option<String> {
    match obj {
        Object::String(b, _) => Some(decode_pdf_string(b)),
        Object::Name(n) => Some(String::from_utf8_lossy(n).to_string()),
        Object::Integer(i) => Some(i.to_string()),
        Object::Real(f) => Some(f.to_string()),
        Object::Array(arr) => {
            let parts: Vec<String> = arr.iter().filter_map(value_obj_to_string).collect();
            Some(parts.join(", "))
        }
        _ => None,
    }
}

pub fn fill_form_fields(
    doc: &mut Document,
    values: &BTreeMap<String, String>,
) -> Result<usize> {
    let mut updated = 0usize;
    let acroform_id = doc
        .catalog()
        .and_then(|c| c.get(b"AcroForm"))
        .and_then(Object::as_reference)
        .ok();
    let Some(af_id) = acroform_id else {
        return Ok(0);
    };

    let root_ids: Vec<ObjectId> = doc
        .get_dictionary(af_id)
        .and_then(|af| af.get_deref(b"Fields", doc))
        .and_then(Object::as_array)
        .map(|arr| arr.iter().filter_map(|o| o.as_reference().ok()).collect())
        .unwrap_or_default();

    for fid in root_ids {
        updated += fill_field_recursive(doc, fid, "", values, 0)?;
    }

    if let Ok(af_dict) = doc.get_dictionary_mut(af_id) {
        af_dict.set("NeedAppearances", Object::Boolean(true));
    }
    Ok(updated)
}

fn fill_field_recursive(
    doc: &mut Document,
    field_id: ObjectId,
    prefix: &str,
    values: &BTreeMap<String, String>,
    depth: usize,
) -> Result<usize> {
    if depth > 32 {
        return Ok(0);
    }
    let (full_name, child_ids, is_button) = {
        let Ok(dict) = doc.get_dictionary(field_id) else {
            return Ok(0);
        };
        let partial = dict
            .get_deref(b"T", doc)
            .ok()
            .and_then(|o| o.as_str().ok())
            .map(decode_pdf_string)
            .unwrap_or_default();
        let full_name = match (prefix.is_empty(), partial.is_empty()) {
            (true, _) => partial,
            (false, true) => prefix.to_string(),
            (false, false) => format!("{prefix}.{partial}"),
        };
        let kids: Vec<ObjectId> = dict
            .get_deref(b"Kids", doc)
            .ok()
            .and_then(|o| o.as_array().ok())
            .map(|a| a.iter().filter_map(|o| o.as_reference().ok()).collect())
            .unwrap_or_default();
        let is_btn = dict.get(b"FT").ok().and_then(|o| o.as_name().ok()) == Some(b"Btn");
        (full_name, kids, is_btn)
    };

    if let Some(new_val) = values.get(&full_name) {
        if let Ok(dict) = doc.get_dictionary_mut(field_id) {
            let val_obj = if is_button {
                Object::Name(new_val.as_bytes().to_vec())
            } else {
                encode_pdf_text(new_val)
            };
            dict.set("V", val_obj.clone());
            if is_button {
                dict.set("AS", val_obj);
            }
            dict.remove(b"AP");
        }
        return Ok(1);
    }

    let mut count = 0;
    for kid_id in child_ids {
        count += fill_field_recursive(doc, kid_id, &full_name, values, depth + 1)?;
    }
    Ok(count)
}

/// Flatten AcroForm widget values into static page content and remove interactive form objects.
pub fn flatten_form_fields(doc: &mut Document) -> Result<usize> {
    let page_ids: Vec<ObjectId> = doc.get_pages().values().copied().collect();
    let mut flattened = 0usize;

    for pid in page_ids {
        let mut ops = Vec::new();
        let mut widget_ids = Vec::new();

        if let Ok(annots) = doc.get_page_annotations(pid) {
            for dict in annots {
                let is_widget = dict.get(b"Subtype").ok().and_then(|o| o.as_name().ok()) == Some(b"Widget");
                if !is_widget {
                    continue;
                }
                let val_str = dict
                    .get_deref(b"V", doc)
                    .ok()
                    .and_then(value_obj_to_string)
                    .or_else(|| {
                        dict.get(b"Parent")
                            .and_then(Object::as_reference)
                            .ok()
                            .and_then(|p| doc.get_dictionary(p).ok())
                            .and_then(|pd| pd.get_deref(b"V", doc).ok())
                            .and_then(value_obj_to_string)
                    });
                if let Some(text) = val_str
                    && let Ok(rect_obj) = dict.get_deref(b"Rect", doc)
                    && let Some(rect) = object_to_f32_rect(rect_obj)
                {
                    ops.push(Operation::new("BT", vec![]));
                    ops.push(Operation::new(
                        "Tf",
                        vec![Object::Name(b"F_FORM".to_vec()), 10.into()],
                    ));
                    ops.push(Operation::new(
                        "Tm",
                        vec![
                            1.into(),
                            0.into(),
                            0.into(),
                            1.into(),
                            (rect[0] + 2.0).into(),
                            (rect[1] + 4.0).into(),
                        ],
                    ));
                    ops.push(Operation::new(
                        "Tj",
                        vec![Object::string_literal(pdf_winansi_or_ascii(&text))],
                    ));
                    ops.push(Operation::new("ET", vec![]));
                    flattened += 1;
                }
            }
        }

        if let Ok(Object::Reference(arr_id)) = doc.get_dictionary(pid).and_then(|p| p.get(b"Annots")) {
            if let Ok(arr) = doc.get_object(*arr_id).and_then(Object::as_array) {
                for item in arr {
                    if let Ok(aid) = item.as_reference()
                        && let Ok(d) = doc.get_dictionary(aid)
                        && d.get(b"Subtype").ok().and_then(|o| o.as_name().ok()) == Some(b"Widget")
                    {
                        widget_ids.push(aid);
                    }
                }
            }
        } else if let Ok(Object::Array(arr)) = doc.get_dictionary(pid).and_then(|p| p.get(b"Annots")) {
            for item in arr {
                if let Ok(aid) = item.as_reference()
                    && let Ok(d) = doc.get_dictionary(aid)
                    && d.get(b"Subtype").ok().and_then(|o| o.as_name().ok()) == Some(b"Widget")
                {
                    widget_ids.push(aid);
                }
            }
        }

        if !ops.is_empty() {
            ensure_helvetica_font(doc, pid, b"F_FORM")?;
            append_page_operations(doc, pid, ops, false)?;
        }
        for wid in widget_ids {
            let _ = doc.remove_annot(&wid);
        }
    }

    if let Ok(cat) = doc.catalog_mut() {
        cat.remove(b"AcroForm");
    }
    doc.prune_objects();
    Ok(flattened)
}

pub fn list_annotations(doc: &Document, selection: &PageSelection) -> Result<Vec<AnnotationInfo>> {
    let page_map = doc.get_pages();
    let total = page_map.len() as u32;
    let selected = selection.resolve(total)?;
    let mut out = Vec::new();

    for p in selected {
        let Some(&page_id) = page_map.get(&p) else {
            continue;
        };
        let Ok(annots_obj) = doc.get_dictionary(page_id).and_then(|d| d.get(b"Annots")) else {
            continue;
        };
        let items: Vec<(Option<ObjectId>, &Dictionary)> = match annots_obj {
            Object::Reference(arr_id) => doc
                .get_object(*arr_id)
                .and_then(Object::as_array)
                .map(|arr| resolve_annot_dicts(doc, arr))
                .unwrap_or_default(),
            Object::Array(arr) => resolve_annot_dicts(doc, arr),
            _ => Vec::new(),
        };

        for (oid, dict) in items {
            let subtype = dict
                .get(b"Subtype")
                .ok()
                .and_then(|o| o.as_name().ok())
                .map(|n| String::from_utf8_lossy(n).to_string())
                .unwrap_or_else(|| "Unknown".to_string());
            let contents = dict
                .get_deref(b"Contents", doc)
                .ok()
                .and_then(|o| o.as_str().ok())
                .map(decode_pdf_string);
            let author = dict
                .get_deref(b"T", doc)
                .ok()
                .and_then(|o| o.as_str().ok())
                .map(decode_pdf_string);
            let rect = dict
                .get_deref(b"Rect", doc)
                .ok()
                .and_then(object_to_f32_rect);

            out.push(AnnotationInfo {
                page: p,
                object_id: oid,
                subtype,
                contents,
                author,
                rect,
            });
        }
    }
    Ok(out)
}

fn resolve_annot_dicts<'a>(
    doc: &'a Document,
    arr: &'a [Object],
) -> Vec<(Option<ObjectId>, &'a Dictionary)> {
    arr.iter()
        .filter_map(|item| match item {
            Object::Reference(id) => doc.get_dictionary(*id).ok().map(|d| (Some(*id), d)),
            Object::Dictionary(d) => Some((None, d)),
            _ => None,
        })
        .collect()
}

/// Default font size (pt) for text painted into a note appearance stream.
const NOTE_AP_FONT_SIZE: f32 = 12.0;
/// Baseline advance between note appearance lines, as a multiple of the font size.
const NOTE_AP_LINE_SPACING: f32 = 1.25;
/// Gap between the appearance BBox edge and the painted text.
const NOTE_AP_PADDING: f32 = 2.0;
/// Font resource alias inside the appearance stream's own `/Resources`.
const NOTE_AP_FONT_ALIAS: &[u8] = b"F1";

pub fn add_text_note_annotation(
    doc: &mut Document,
    page_number: u32,
    rect: [f32; 4],
    contents: &str,
    author: Option<&str>,
) -> Result<ObjectId> {
    let page_id = resolve_page_id(doc, page_number)?;
    let mut annot = dictionary! {
        "Type" => "Annot",
        "Subtype" => "Text",
        "Rect" => vec![rect[0].into(), rect[1].into(), rect[2].into(), rect[3].into()],
        "Contents" => encode_pdf_text(contents),
        "Name" => "Comment",
        "C" => vec![1.0_f32.into(), 0.9_f32.into(), 0.3_f32.into()],
    };
    if let Some(a) = author {
        annot.set("T", encode_pdf_text(a));
    }
    if !contents.is_empty() {
        annot.set("AP", build_note_appearance(doc, rect, contents)?);
    }
    let annot_id = doc.add_object(annot);

    attach_annot_to_page(doc, page_id, annot_id)?;
    Ok(annot_id)
}

/// Splits note contents into paintable lines, tolerating CRLF endings.
fn note_appearance_lines(contents: &str) -> Vec<&str> {
    contents
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .collect()
}

/// Builds the `/AP << /N <FormXObject> >>` entry for a text note so viewers that never render
/// note popups still show the contents inside the note rectangle.
///
/// The font lives in the appearance stream's own `/Resources/Font`: appearance streams resolve
/// resources locally, not from the page. Text with CJK characters embeds a fresh font subset
/// covering exactly the note text; plain WinAnsi text reuses standard Helvetica. Lines are laid
/// out from the bottom-left of the box upward, one `BT..ET` group per line (so `/Td` never
/// accumulates across lines); lines past the box height are dropped and overlong lines are
/// clipped by the BBox at render time.
fn build_note_appearance(doc: &mut Document, rect: [f32; 4], contents: &str) -> Result<Dictionary> {
    let [llx, lly, urx, ury] = rect;
    let width = (urx - llx).max(1.0);
    let height = (ury - lly).max(1.0);

    let lines = note_appearance_lines(contents);
    let (font_id, line_bytes): (ObjectId, Vec<Vec<u8>>) = if fonts::text_needs_cjk(contents) {
        let Some((path, face_index)) = fonts::find_cjk_font() else {
            return Err(PdfError::InvalidInput(
                "note text contains CJK characters but no system CJK font was found \
                 (looked for simhei.ttf, msyh.ttc, simsun.ttc)"
                    .to_string(),
            ));
        };
        let prepared = fonts::prepare_cjk_subset(&path, face_index, &[contents])?;
        let font_id = fonts::build_cjk_font_objects(doc, &prepared)?;
        let line_bytes = lines
            .into_iter()
            .map(|line| fonts::encode_cid_text(line, &prepared))
            .collect();
        (font_id, line_bytes)
    } else {
        let font_id = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica",
            "Encoding" => "WinAnsiEncoding",
        });
        let line_bytes = lines.into_iter().map(pdf_winansi_or_ascii).collect();
        (font_id, line_bytes)
    };

    let line_height = NOTE_AP_FONT_SIZE * NOTE_AP_LINE_SPACING;
    let mut ops = vec![
        Operation::new("q", vec![]),
        Operation::new("rg", vec![0.0.into(), 0.0.into(), 0.0.into()]),
    ];
    let mut baseline = NOTE_AP_PADDING + NOTE_AP_FONT_SIZE * 0.2;
    for bytes in line_bytes {
        if baseline > height - NOTE_AP_PADDING {
            break;
        }
        ops.push(Operation::new("BT", vec![]));
        ops.push(Operation::new(
            "Tf",
            vec![
                Object::Name(NOTE_AP_FONT_ALIAS.to_vec()),
                NOTE_AP_FONT_SIZE.into(),
            ],
        ));
        ops.push(Operation::new("Td", vec![NOTE_AP_PADDING.into(), baseline.into()]));
        ops.push(Operation::new("Tj", vec![Object::string_literal(bytes)]));
        ops.push(Operation::new("ET", vec![]));
        baseline += line_height;
    }
    ops.push(Operation::new("Q", vec![]));
    let content = Content { operations: ops }.encode()?;

    let mut font_map = Dictionary::new();
    font_map.set(NOTE_AP_FONT_ALIAS.to_vec(), Object::Reference(font_id));
    let resources = dictionary! {
        "ProcSet" => vec![Object::Name(b"PDF".to_vec()), Object::Name(b"Text".to_vec())],
        "Font" => font_map,
    };
    let ap_id = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.0.into(), 0.0.into(), width.into(), height.into()],
            "Resources" => resources,
        },
        content,
    ));

    Ok(dictionary! { "N" => Object::Reference(ap_id) })
}

pub fn add_highlight_annotation(
    doc: &mut Document,
    page_number: u32,
    rect: [f32; 4],
    color_rgb: [f32; 3],
    contents: Option<&str>,
) -> Result<ObjectId> {
    let page_id = resolve_page_id(doc, page_number)?;
    let [llx, lly, urx, ury] = rect;
    let quad_points = vec![
        llx.into(),
        ury.into(),
        urx.into(),
        ury.into(),
        llx.into(),
        lly.into(),
        urx.into(),
        lly.into(),
    ];
    let mut annot = dictionary! {
        "Type" => "Annot",
        "Subtype" => "Highlight",
        "Rect" => vec![llx.into(), lly.into(), urx.into(), ury.into()],
        "QuadPoints" => quad_points,
        "C" => vec![color_rgb[0].into(), color_rgb[1].into(), color_rgb[2].into()],
    };
    if let Some(c) = contents {
        annot.set("Contents", encode_pdf_text(c));
    }
    let annot_id = doc.add_object(annot);
    attach_annot_to_page(doc, page_id, annot_id)?;
    Ok(annot_id)
}

fn attach_annot_to_page(doc: &mut Document, page_id: ObjectId, annot_id: ObjectId) -> Result<()> {
    let existing_ref = doc
        .get_dictionary(page_id)?
        .get(b"Annots")
        .and_then(Object::as_reference)
        .ok();

    if let Some(arr_id) = existing_ref {
        if let Ok(Object::Array(arr)) = doc.get_object_mut(arr_id) {
            arr.push(Object::Reference(annot_id));
            return Ok(());
        }
    }

    let page_dict = doc.get_dictionary_mut(page_id)?;
    if let Ok(Object::Array(arr)) = page_dict.get_mut(b"Annots") {
        arr.push(Object::Reference(annot_id));
    } else {
        page_dict.set("Annots", Object::Array(vec![Object::Reference(annot_id)]));
    }
    Ok(())
}

/// Adds a markup annotation with one of the standard text-markup subtypes.
///
/// `subtype` must be one of `Highlight`, `Underline`, `StrikeOut`, or `Squiggly`.
pub fn add_markup_annotation(
    doc: &mut Document,
    page_number: u32,
    rect: [f32; 4],
    subtype: &str,
    color_rgb: [f32; 3],
    contents: Option<&str>,
) -> Result<ObjectId> {
    let known = matches!(subtype, "Highlight" | "Underline" | "StrikeOut" | "Squiggly");
    if !known {
        return Err(PdfError::InvalidInput(format!(
            "unsupported markup subtype: {subtype}"
        )));
    }
    let page_id = resolve_page_id(doc, page_number)?;
    let [llx, lly, urx, ury] = rect;
    let quad_points = vec![
        llx.into(),
        ury.into(),
        urx.into(),
        ury.into(),
        llx.into(),
        lly.into(),
        urx.into(),
        lly.into(),
    ];
    let mut annot = dictionary! {
        "Type" => "Annot",
        "Subtype" => Object::Name(subtype.as_bytes().to_vec()),
        "Rect" => vec![llx.into(), lly.into(), urx.into(), ury.into()],
        "QuadPoints" => quad_points,
        "C" => vec![color_rgb[0].into(), color_rgb[1].into(), color_rgb[2].into()],
    };
    if let Some(c) = contents {
        annot.set("Contents", encode_pdf_text(c));
    }
    let annot_id = doc.add_object(annot);
    attach_annot_to_page(doc, page_id, annot_id)?;
    Ok(annot_id)
}

/// A geometric annotation: `Square`, `Circle`, `Line`, `Polygon`, or `PolyLine`.
#[derive(Debug, Clone)]
pub struct ShapeAnnotation {
    pub subtype: ShapeSubtype,
    pub page_number: u32,
    /// Bounding box `[llx, lly, urx, ury]` in page space.
    pub rect: [f32; 4],
    /// Line endpoints for `Line`; vertices for `Polygon` / `PolyLine`.
    pub points: Vec<[f32; 2]>,
    pub stroke_rgb: [f32; 3],
    pub fill_rgb: Option<[f32; 3]>,
    pub border_width: f32,
    pub contents: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShapeSubtype {
    Square,
    Circle,
    Line,
    Polygon,
    PolyLine,
}

impl ShapeSubtype {
    fn pdf_name(self) -> &'static str {
        match self {
            ShapeSubtype::Square => "Square",
            ShapeSubtype::Circle => "Circle",
            ShapeSubtype::Line => "Line",
            ShapeSubtype::Polygon => "Polygon",
            ShapeSubtype::PolyLine => "PolyLine",
        }
    }
}

fn rect_object([llx, lly, urx, ury]: [f32; 4]) -> Object {
    Object::Array(vec![llx.into(), lly.into(), urx.into(), ury.into()])
}

fn color_object([r, g, b]: [f32; 3]) -> Object {
    Object::Array(vec![r.into(), g.into(), b.into()])
}

/// Adds a shape annotation. The appearance stream is generated by the viewer, not stored.
pub fn add_shape_annotation(doc: &mut Document, shape: &ShapeAnnotation) -> Result<ObjectId> {
    let page_id = resolve_page_id(doc, shape.page_number)?;
    if matches!(shape.subtype, ShapeSubtype::Polygon | ShapeSubtype::PolyLine) && shape.points.len() < 3 {
        return Err(PdfError::InvalidInput(
            "polygon and polyline annotations need at least three points".to_string(),
        ));
    }
    let mut annot = dictionary! {
        "Type" => "Annot",
        "Subtype" => shape.subtype.pdf_name(),
        "Rect" => rect_object(shape.rect),
        "C" => color_object(shape.stroke_rgb),
    };    if let Some(fill) = shape.fill_rgb {
        annot.set("IC", color_object(fill));
    }
    annot.set(
        "BS",
        dictionary! {
            "Type" => "Border",
            "W" => shape.border_width,
            "S" => "S",
        },
    );
    match shape.subtype {
        ShapeSubtype::Line => {
            let line = if shape.points.len() == 2 {
                shape.points.clone()
            } else {
                vec![[shape.rect[0], shape.rect[1]], [shape.rect[2], shape.rect[3]]]
            };
            annot.set(
                "L",
                Object::Array(vec![
                    Object::Array(vec![line[0][0].into(), line[0][1].into()]),
                    Object::Array(vec![line[1][0].into(), line[1][1].into()]),
                ]),
            );
        }
        ShapeSubtype::Polygon | ShapeSubtype::PolyLine => {
            let vertices: Vec<Object> = shape
                .points
                .iter()
                .flat_map(|[x, y]| vec![Object::from(*x), Object::from(*y)])
                .collect();
            annot.set("Vertices", Object::Array(vertices));
        }
        ShapeSubtype::Square | ShapeSubtype::Circle => {}
    }
    if let Some(text) = &shape.contents {
        annot.set("Contents", encode_pdf_text(text));
    }
    let annot_id = doc.add_object(annot);
    attach_annot_to_page(doc, page_id, annot_id)?;
    Ok(annot_id)
}

/// Adds an `Ink` annotation from one or more strokes. Each stroke is a list of points.
pub fn add_ink_annotation(
    doc: &mut Document,
    page_number: u32,
    strokes: &[Vec<[f32; 2]>],
    color_rgb: [f32; 3],
    border_width: f32,
    contents: Option<&str>,
) -> Result<ObjectId> {
    if strokes.is_empty() || strokes.iter().all(Vec::is_empty) {
        return Err(PdfError::InvalidInput(
            "ink annotation needs at least one stroke with points".to_string(),
        ));
    }
    let page_id = resolve_page_id(doc, page_number)?;
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    let ink_list: Vec<Object> = strokes
        .iter()
        .map(|stroke| {
            Object::Array(
                stroke
                    .iter()
                    .flat_map(|[x, y]| {
                        min_x = min_x.min(*x);
                        min_y = min_y.min(*y);
                        max_x = max_x.max(*x);
                        max_y = max_y.max(*y);
                        [Object::from(*x), Object::from(*y)]
                    })
                    .collect(),
            )
        })
        .collect();
    let mut annot = dictionary! {
        "Type" => "Annot",
        "Subtype" => "Ink",
        "Rect" => rect_object([min_x, min_y, max_x, max_y]),
        "InkList" => Object::Array(ink_list),
        "C" => color_object(color_rgb),
    };
    annot.set(
        "BS",
        dictionary! {
            "Type" => "Border",
            "W" => border_width,
            "S" => "S",
        },
    );
    if let Some(text) = contents {
        annot.set("Contents", encode_pdf_text(text));
    }
    let annot_id = doc.add_object(annot);
    attach_annot_to_page(doc, page_id, annot_id)?;
    Ok(annot_id)
}

/// Marks a rectangle as a redaction. Content under it is not touched until `apply_redactions` runs.
pub fn add_redaction_annotation(
    doc: &mut Document,
    page_number: u32,
    rect: [f32; 4],
    contents: Option<&str>,
) -> Result<ObjectId> {
    let page_id = resolve_page_id(doc, page_number)?;
    let mut annot = dictionary! {
        "Type" => "Annot",
        "Subtype" => "Redact",
        "Rect" => rect_object(rect),
    };
    if let Some(text) = contents {
        annot.set("Contents", encode_pdf_text(text));
    }
    let annot_id = doc.add_object(annot);
    attach_annot_to_page(doc, page_id, annot_id)?;
    Ok(annot_id)
}

/// Applies every `Redact` annotation: draws an opaque black box over its rectangle and removes the annotation.
///
/// The box is drawn on top of the page content. The text or image bytes underneath stay in the file; a viewer
/// hides them visually, but they can still be extracted. If the data must be destroyed, remove it with a
/// content edit before applying.
pub fn apply_redactions(doc: &mut Document) -> Result<usize> {
    let page_map = doc.get_pages();
    let mut applied = 0usize;
    for (_page_number, page_id) in page_map {
        let redactions: Vec<(ObjectId, [f32; 4])> = {
            let Ok(page_dict) = doc.get_dictionary(page_id) else {
                continue;
            };
            let Ok(annots) = page_dict.get(b"Annots").and_then(Object::as_array) else {
                continue;
            };
            annots
                .iter()
                .filter_map(|entry| {
                    let id = entry.as_reference().ok()?;
                    let dict = doc.get_dictionary(id).ok()?;
                    let subtype = dict.get(b"Subtype").ok()?.as_name().ok()?;
                    if subtype != b"Redact" {
                        return None;
                    }
                    let rect = object_to_f32_rect(dict.get(b"Rect").ok()?)?;
                    Some((id, rect))
                })
                .collect()
        };
        if redactions.is_empty() {
            continue;
        }
        for (_id, [llx, lly, urx, ury]) in &redactions {
            let ops = vec![
                Operation::new("q", vec![]),
                Operation::new("rg", vec![0.0.into(), 0.0.into(), 0.0.into()]),
                Operation::new("re", vec![(*llx).into(), (*lly).into(), (urx - llx).into(), (ury - lly).into()]),
                Operation::new("f", vec![]),
                Operation::new("Q", vec![]),
            ];
            append_page_operations(doc, page_id, ops, false)?;
            applied += 1;
        }
        let redaction_ids: Vec<ObjectId> = redactions.iter().map(|(id, _)| *id).collect();
        if let Ok(page_dict) = doc.get_dictionary_mut(page_id) {
            if let Ok(Object::Array(arr)) = page_dict.get_mut(b"Annots") {
                arr.retain(|entry| entry.as_reference().map(|id| !redaction_ids.contains(&id)).unwrap_or(true));
            }
        }
    }
    doc.prune_objects();
    Ok(applied)
}

pub fn remove_annotations(doc: &mut Document, selection: &PageSelection) -> Result<usize> {
    let page_map = doc.get_pages();
    let total = page_map.len() as u32;
    let selected = selection.resolve(total)?;
    let mut removed = 0;

    for p in selected {
        if let Some(&pid) = page_map.get(&p)
            && let Ok(page_dict) = doc.get_dictionary_mut(pid)
            && let Some(val) = page_dict.remove(b"Annots")
        {
            match val {
                Object::Array(arr) => removed += arr.len(),
                Object::Reference(arr_id) => {
                    if let Ok(arr) = doc.get_object(arr_id).and_then(Object::as_array) {
                        removed += arr.len();
                    }
                    doc.objects.remove(&arr_id);
                }
                _ => {}
            }
        }
    }
    doc.prune_objects();
    Ok(removed)
}
