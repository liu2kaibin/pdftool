use lopdf::content::{Content, Operation};
use lopdf::{Dictionary, Document, Object, ObjectId, Stream, dictionary, xobject};

use crate::error::{PdfError, Result};
use crate::helpers::{append_page_operations, page_media_box, page_rotation, resolve_page_id};
use crate::types::{PageBox, PageSelection, RotationAngle};

pub fn rotate_pages(
    doc: &mut Document,
    angle: RotationAngle,
    selection: &PageSelection,
    absolute: bool,
) -> Result<usize> {
    let page_map = doc.get_pages();
    let total = page_map.len() as u32;
    let selected = selection.resolve(total)?;
    let mut updated = 0;

    for p in selected {
        if let Some(&page_id) = page_map.get(&p) {
            let new_rot = if absolute {
                angle.degrees()
            } else {
                (page_rotation(doc, page_id) + angle.degrees()).rem_euclid(360)
            };
            if let Ok(page_dict) = doc.get_dictionary_mut(page_id) {
                page_dict.set("Rotate", Object::Integer(new_rot));
                updated += 1;
            }
        }
    }
    Ok(updated)
}

pub fn delete_pages(doc: &mut Document, selection: &PageSelection) -> Result<usize> {
    let total = doc.get_pages().len() as u32;
    let to_delete = selection.resolve(total)?;
    if to_delete.is_empty() {
        return Ok(0);
    }
    if to_delete.len() as u32 >= total {
        return Err(PdfError::InvalidInput(
            "cannot delete all pages from a PDF document".to_string(),
        ));
    }
    doc.delete_pages(&to_delete);
    Ok(to_delete.len())
}

pub fn extract_pages(doc: &Document, selection: &PageSelection) -> Result<Document> {
    let total = doc.get_pages().len() as u32;
    let keep = selection.resolve_ordered(total)?;
    if keep.is_empty() {
        return Err(PdfError::InvalidInput(
            "page selection matched zero pages".to_string(),
        ));
    }
    build_document_from_page_order(doc, &keep)
}

pub fn reorder_pages(doc: &Document, order: &PageSelection) -> Result<Document> {
    let total = doc.get_pages().len() as u32;
    let new_order = order.resolve_ordered(total)?;
    if new_order.is_empty() {
        return Err(PdfError::InvalidInput(
            "reorder selection matched zero pages".to_string(),
        ));
    }
    build_document_from_page_order(doc, &new_order)
}

pub fn reverse_pages(doc: &Document) -> Result<Document> {
    let total = doc.get_pages().len() as u32;
    if total == 0 {
        return Err(PdfError::InvalidInput("document has no pages".to_string()));
    }
    let order: Vec<u32> = (1..=total).rev().collect();
    build_document_from_page_order(doc, &order)
}

/// Clone `doc` keeping only the specified 1-based page order (supports duplicates & reordering).
pub(crate) fn build_document_from_page_order(doc: &Document, order: &[u32]) -> Result<Document> {
    let mut cloned = doc.clone();
    let page_map = cloned.get_pages();
    let total = page_map.len() as u32;

    let mut target_page_ids = Vec::with_capacity(order.len());
    for &p in order {
        let Some(&pid) = page_map.get(&p) else {
            return Err(PdfError::PageOutOfBounds { page: p, total });
        };
        target_page_ids.push(pid);
    }

    // Flatten the page tree to a single root /Pages node with the exact requested /Kids order.
    let pages_root_id = cloned
        .catalog()?
        .get(b"Pages")
        .and_then(Object::as_reference)?;

    let mut final_kids = Vec::with_capacity(target_page_ids.len());
    for pid in target_page_ids {
        // Materialize inherited MediaBox & Resources onto the page before detaching from sub-trees.
        let mb = page_media_box(&cloned, pid);
        let inherited_res = cloned
            .get_page_resources(pid)
            .ok()
            .and_then(|(opt_dict, _)| opt_dict.cloned());

        let need_new_copy = final_kids.contains(&Object::Reference(pid));
        let effective_pid = if need_new_copy {
            let mut page_copy = cloned.get_dictionary(pid)?.clone();
            page_copy.set("Parent", Object::Reference(pages_root_id));
            cloned.add_object(Object::Dictionary(page_copy))
        } else {
            pid
        };

        if let Ok(page_dict) = cloned.get_dictionary_mut(effective_pid) {
            page_dict.set("Parent", Object::Reference(pages_root_id));
            if !page_dict.has(b"MediaBox") {
                page_dict.set(
                    "MediaBox",
                    vec![
                        mb.llx.into(),
                        mb.lly.into(),
                        mb.urx.into(),
                        mb.ury.into(),
                    ],
                );
            }
            if !page_dict.has(b"Resources")
                && let Some(res) = inherited_res
            {
                page_dict.set("Resources", Object::Dictionary(res));
            }
        }
        final_kids.push(Object::Reference(effective_pid));
    }

    let pages_dict = cloned.get_dictionary_mut(pages_root_id)?;
    pages_dict.set("Count", Object::Integer(final_kids.len() as i64));
    pages_dict.set("Kids", Object::Array(final_kids));

    // Drop outlines on subset/reordered slices to avoid dangling page refs, then prune unreachable objects.
    let _ = cloned.delete_outlines();
    if let Ok(cat) = cloned.catalog_mut() {
        cat.remove(b"Outlines");
    }
    cloned.prune_objects();
    cloned.renumber_objects();
    Ok(cloned)
}

pub fn insert_blank_page(
    doc: &mut Document,
    after_page: Option<u32>,
    box_rect: PageBox,
) -> Result<u32> {
    let pages_root_id = doc
        .catalog()?
        .get(b"Pages")
        .and_then(Object::as_reference)?;
    let page_map = doc.get_pages();
    let total = page_map.len() as u32;

    if let Some(after) = after_page
        && after > total
    {
        return Err(PdfError::PageOutOfBounds { page: after, total });
    }

    let content_id = doc.add_object(Stream::new(dictionary! {}, Vec::new()));
    let new_page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_root_id,
        "Contents" => content_id,
        "Resources" => Dictionary::new(),
        "MediaBox" => vec![
            box_rect.llx.into(),
            box_rect.lly.into(),
            box_rect.urx.into(),
            box_rect.ury.into(),
        ],
    });

    // Rebuild flat Kids list at root /Pages so insertion at any index is deterministic.
    let mut ordered: Vec<ObjectId> = page_map.values().copied().collect();
    let insert_idx = after_page.unwrap_or(total) as usize;
    ordered.insert(insert_idx.min(ordered.len()), new_page_id);

    for &pid in &ordered {
        if let Ok(d) = doc.get_dictionary_mut(pid) {
            d.set("Parent", Object::Reference(pages_root_id));
        }
    }
    let count = ordered.len() as i64;
    let kids: Vec<Object> = ordered.into_iter().map(Object::Reference).collect();
    let root_pages = doc.get_dictionary_mut(pages_root_id)?;
    root_pages.set("Count", Object::Integer(count));
    root_pages.set("Kids", Object::Array(kids));
    Ok((insert_idx + 1) as u32)
}

pub fn crop_pages(
    doc: &mut Document,
    crop_box: PageBox,
    selection: &PageSelection,
) -> Result<usize> {
    let page_map = doc.get_pages();
    let total = page_map.len() as u32;
    let selected = selection.resolve(total)?;
    let mut updated = 0;

    for p in selected {
        if let Some(&page_id) = page_map.get(&p)
            && let Ok(page_dict) = doc.get_dictionary_mut(page_id)
        {
            page_dict.set(
                "CropBox",
                vec![
                    crop_box.llx.into(),
                    crop_box.lly.into(),
                    crop_box.urx.into(),
                    crop_box.ury.into(),
                ],
            );
            updated += 1;
        }
    }
    Ok(updated)
}

pub fn resize_pages(
    doc: &mut Document,
    target_box: PageBox,
    selection: &PageSelection,
) -> Result<usize> {
    let page_map = doc.get_pages();
    let total = page_map.len() as u32;
    let selected = selection.resolve(total)?;
    let mut updated = 0;

    for p in selected {
        if let Some(&page_id) = page_map.get(&p) {
            let current = page_media_box(doc, page_id);
            let cur_w = current.width().max(1.0);
            let cur_h = current.height().max(1.0);
            let sx = target_box.width() / cur_w;
            let sy = target_box.height() / cur_h;
            let scale = sx.min(sy);
            let dx = (target_box.width() - cur_w * scale) * 0.5 - (current.llx as f32) * scale;
            let dy = (target_box.height() - cur_h * scale) * 0.5 - (current.lly as f32) * scale;

            let existing_bytes = doc.get_page_content(page_id);
            let mut new_bytes = Vec::new();
            let cm = Operation::new(
                "cm",
                vec![
                    scale.into(),
                    0.into(),
                    0.into(),
                    scale.into(),
                    dx.into(),
                    dy.into(),
                ],
            );
            let encoded_cm = Content {
                operations: vec![Operation::new("q", vec![]), cm],
            }
            .encode()?;
            new_bytes.extend_from_slice(&encoded_cm);
            new_bytes.extend_from_slice(b"\n");
            new_bytes.extend_from_slice(&existing_bytes);
            new_bytes.extend_from_slice(b"\nQ\n");

            let stream_id = doc.add_object(Stream::new(dictionary! {}, new_bytes));
            let page_dict = doc.get_dictionary_mut(page_id)?;
            page_dict.set("Contents", Object::Reference(stream_id));
            page_dict.set(
                "MediaBox",
                vec![
                    target_box.llx.into(),
                    target_box.lly.into(),
                    target_box.urx.into(),
                    target_box.ury.into(),
                ],
            );
            page_dict.remove(b"CropBox");
            updated += 1;
        }
    }
    Ok(updated)
}

/// Combine `cols x rows` input pages onto each output sheet as Form XObjects (N-up printing).
pub fn nup_combine(
    doc: &Document,
    cols: u32,
    rows: u32,
    sheet_box: PageBox,
) -> Result<Document> {
    if cols == 0 || rows == 0 {
        return Err(PdfError::InvalidInput(
            "cols and rows must be at least 1".to_string(),
        ));
    }
    let mut src = doc.clone();
    let page_map = src.get_pages();
    let per_sheet = (cols * rows) as usize;
    let total_pages: Vec<u32> = page_map.keys().copied().collect();
    if total_pages.is_empty() {
        return Err(PdfError::InvalidInput("document has no pages".to_string()));
    }

    let mut out = Document::with_version(src.version.clone());
    let pages_id = out.new_object_id();
    let mut out_kids = Vec::new();

    let cell_w = sheet_box.width() / cols as f32;
    let cell_h = sheet_box.height() / rows as f32;

    // Copy all objects from src first so Form XObject resource references stay valid, then build new Pages root.
    src.renumber_objects_with(10);
    for (&id, obj) in &src.objects {
        out.objects.insert(id, obj.clone());
        if id.0 > out.max_id {
            out.max_id = id.0;
        }
    }
    let src_pages = src.get_pages();

    for chunk in total_pages.chunks(per_sheet) {
        let mut xobjects = Dictionary::new();
        let mut ops = Vec::new();

        for (slot, &pnum) in chunk.iter().enumerate() {
            let src_pid = resolve_page_id(&src, pnum)?;
            let actual_pid = *src_pages.get(&pnum).unwrap_or(&src_pid);
            let mb = page_media_box(&src, actual_pid);
            let content_bytes = src.get_page_content(actual_pid);

            let mut form_stream = xobject::form(
                vec![
                    mb.llx as f32,
                    mb.lly as f32,
                    mb.urx as f32,
                    mb.ury as f32,
                ],
                vec![1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
                content_bytes,
            );
            if let Ok((Some(res), _)) = src.get_page_resources(actual_pid) {
                form_stream.dict.set("Resources", Object::Dictionary(res.clone()));
            }
            let form_id = out.add_object(form_stream);
            let xname = format!("XP{pnum}");
            xobjects.set(xname.as_bytes().to_vec(), Object::Reference(form_id));

            let col = (slot as u32) % cols;
            let row = (slot as u32) / cols;
            let pw = mb.width().max(1.0);
            let ph = mb.height().max(1.0);
            let scale = (cell_w / pw).min(cell_h / ph);
            let tx = col as f32 * cell_w + (cell_w - pw * scale) * 0.5 - mb.llx as f32 * scale;
            let ty = (rows - 1 - row) as f32 * cell_h
                + (cell_h - ph * scale) * 0.5
                - mb.lly as f32 * scale;

            ops.push(Operation::new("q", vec![]));
            ops.push(Operation::new(
                "cm",
                vec![
                    scale.into(),
                    0.into(),
                    0.into(),
                    scale.into(),
                    tx.into(),
                    ty.into(),
                ],
            ));
            ops.push(Operation::new("Do", vec![Object::Name(xname.into_bytes())]));
            ops.push(Operation::new("Q", vec![]));
        }

        let content_id = out.add_object(Stream::new(dictionary! {}, Content { operations: ops }.encode()?));
        let res_id = out.add_object(dictionary! {
            "XObject" => xobjects,
        });
        let page_id = out.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "Contents" => content_id,
            "Resources" => res_id,
            "MediaBox" => vec![
                sheet_box.llx.into(),
                sheet_box.lly.into(),
                sheet_box.urx.into(),
                sheet_box.ury.into(),
            ],
        });
        out_kids.push(Object::Reference(page_id));
    }

    out.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Count" => out_kids.len() as i64,
            "Kids" => out_kids,
        }),
    );
    let catalog_id = out.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    out.trailer.set("Root", Object::Reference(catalog_id));
    out.prune_objects();
    out.renumber_objects();
    Ok(out)
}

#[allow(dead_code)]
fn _keep_helper_used(doc: &mut Document, page_id: ObjectId) -> Result<()> {
    append_page_operations(doc, page_id, Vec::new(), false)
}
