use std::path::Path;

use lopdf::{Bookmark, Dictionary, Document, Object, Stream, dictionary};

use crate::error::{PdfError, Result};
use crate::forms_annots::list_form_fields;
use crate::helpers::{
    decode_pdf_string, encode_pdf_text, page_media_box, page_rotation, read_outline_tree,
    resolve_page_id,
};
use crate::images::list_page_images;
use crate::security::inspect_security;
use crate::types::{
    AttachmentInfo, BookmarkItem, DocumentMetadata, DocumentReport, ImageInfo, PageInfo,
    PageSelection, PageText, SearchMatch,
};

pub fn inspect_metadata(doc: &Document) -> DocumentMetadata {
    let Ok(info_obj) = doc.trailer.get(b"Info") else {
        return DocumentMetadata::default();
    };
    let info_dict = match info_obj {
        Object::Dictionary(d) => Some(d),
        Object::Reference(id) => doc.get_dictionary(*id).ok(),
        _ => None,
    };
    let Some(dict) = info_dict else {
        return DocumentMetadata::default();
    };
    let get_str = |key: &[u8]| -> Option<String> {
        dict.get_deref(key, doc)
            .ok()
            .and_then(|o| o.as_str().ok())
            .map(decode_pdf_string)
    };
    DocumentMetadata {
        title: get_str(b"Title"),
        author: get_str(b"Author"),
        subject: get_str(b"Subject"),
        keywords: get_str(b"Keywords"),
        creator: get_str(b"Creator"),
        producer: get_str(b"Producer"),
        creation_date: get_str(b"CreationDate"),
        mod_date: get_str(b"ModDate"),
    }
}

pub fn inspect_document(doc: &Document) -> DocumentReport {
    let page_map = doc.get_pages();
    let mut pages = Vec::with_capacity(page_map.len());
    for (&page_num, &page_id) in &page_map {
        let mb = page_media_box(doc, page_id);
        let font_count = doc.get_page_fonts(page_id).map(|f| f.len()).unwrap_or(0);
        let image_count = doc.get_page_images(page_id).map(|i| i.len()).unwrap_or(0);
        let annotation_count = doc
            .get_page_annotations(page_id)
            .map(|a| a.len())
            .unwrap_or(0);
        pages.push(PageInfo {
            page: page_num,
            width: mb.width(),
            height: mb.height(),
            rotation: page_rotation(doc, page_id),
            font_count,
            image_count,
            annotation_count,
        });
    }

    let bookmarks = read_outline_tree(doc);
    let bookmark_count = count_bookmarks(&bookmarks);
    let attachments = list_attachments(doc);
    let form_fields = list_form_fields(doc);
    let has_xfa = doc
        .catalog()
        .and_then(|cat| doc.get_dict_in_dict(cat, b"AcroForm"))
        .map(|af| af.has(b"XFA"))
        .unwrap_or(false);

    DocumentReport {
        pdf_version: doc.version.clone(),
        page_count: page_map.len() as u32,
        object_count: doc.objects.len(),
        metadata: inspect_metadata(doc),
        security: inspect_security(doc),
        bookmark_count,
        attachment_count: attachments.len(),
        form_field_count: form_fields.len(),
        has_xfa,
        pages,
    }
}

fn count_bookmarks(items: &[BookmarkItem]) -> usize {
    items
        .iter()
        .map(|item| 1 + count_bookmarks(&item.children))
        .sum()
}

pub fn extract_text_by_pages(doc: &Document, selection: &PageSelection) -> Result<Vec<PageText>> {
    let total = doc.get_pages().len() as u32;
    let page_nums = selection.resolve(total)?;
    let mut out = Vec::with_capacity(page_nums.len());
    for page in page_nums {
        let text = doc.extract_text(&[page]).unwrap_or_default();
        out.push(PageText { page, text });
    }
    Ok(out)
}

pub fn search_text(
    doc: &Document,
    query: &str,
    case_sensitive: bool,
    selection: &PageSelection,
) -> Result<Vec<SearchMatch>> {
    let pages = extract_text_by_pages(doc, selection)?;
    let needle = if case_sensitive {
        query.to_string()
    } else {
        query.to_lowercase()
    };

    let mut matches = Vec::new();
    for p in pages {
        for (idx, line) in p.text.lines().enumerate() {
            let haystack = if case_sensitive {
                line.to_string()
            } else {
                line.to_lowercase()
            };
            if haystack.contains(&needle) {
                matches.push(SearchMatch {
                    page: p.page,
                    line: idx + 1,
                    snippet: line.trim().to_string(),
                });
            }
        }
    }
    Ok(matches)
}

pub fn replace_text_on_pages(
    doc: &mut Document,
    search: &str,
    replacement: &str,
    selection: &PageSelection,
) -> Result<usize> {
    let total = doc.get_pages().len() as u32;
    let page_nums = selection.resolve(total)?;
    let mut count = 0;
    for p in page_nums {
        count += doc.replace_partial_text(p, search, replacement, Some("?"))?;
    }
    Ok(count)
}

pub fn list_bookmarks(doc: &Document) -> Vec<BookmarkItem> {
    read_outline_tree(doc)
}

pub fn add_bookmark(doc: &mut Document, title: &str, page_number: u32) -> Result<()> {
    let page_id = resolve_page_id(doc, page_number)?;
    if doc.bookmarks.is_empty() {
        let existing = read_outline_tree(doc);
        if !existing.is_empty() {
            seed_existing_bookmarks(doc, &existing, None);
        }
    }
    let bm = Bookmark::new(title.to_string(), [0.0, 0.0, 0.0], 0, page_id);
    doc.add_bookmark(bm, None);
    if let Some(outline_id) = doc.build_outline() {
        let catalog = doc.catalog_mut()?;
        catalog.set("Outlines", Object::Reference(outline_id));
    }
    Ok(())
}

fn seed_existing_bookmarks(doc: &mut Document, items: &[BookmarkItem], parent: Option<u32>) {
    for item in items {
        let Some(page_num) = item.page else {
            continue;
        };
        let Ok(page_id) = resolve_page_id(doc, page_num) else {
            continue;
        };
        let id = doc.add_bookmark(
            Bookmark::new(item.title.clone(), [0.0, 0.0, 0.0], 0, page_id),
            parent,
        );
        if !item.children.is_empty() {
            seed_existing_bookmarks(doc, &item.children, Some(id));
        }
    }
}

pub fn remove_bookmarks(doc: &mut Document) -> Result<()> {
    doc.delete_outlines()?;
    if let Ok(catalog) = doc.catalog_mut() {
        catalog.remove(b"Outlines");
    }
    Ok(())
}

pub fn list_attachments(doc: &Document) -> Vec<AttachmentInfo> {
    collect_embedded_files(doc)
        .into_iter()
        .map(|(name, mime_type, data, description)| AttachmentInfo {
            name,
            mime_type,
            size_bytes: data.len(),
            description,
        })
        .collect()
}

pub fn add_attachment(doc: &mut Document, file_name: &str, bytes: &[u8]) -> Result<()> {
    let ef_stream_id = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "EmbeddedFile",
            "Params" => dictionary! {
                "Size" => bytes.len() as i64,
            },
        },
        bytes.to_vec(),
    ));
    let filespec_id = doc.add_object(dictionary! {
        "Type" => "Filespec",
        "F" => Object::string_literal(file_name.as_bytes().to_vec()),
        "UF" => encode_pdf_text(file_name),
        "EF" => dictionary! {
            "F" => ef_stream_id,
            "UF" => ef_stream_id,
        },
    });

    let names_id = ensure_catalog_names_dict(doc)?;
    let ef_tree_id = ensure_embedded_files_tree(doc, names_id)?;
    let ef_tree = doc.get_dictionary_mut(ef_tree_id)?;
    if !ef_tree.has(b"Names") {
        ef_tree.set("Names", Object::Array(Vec::new()));
    }
    if let Ok(Object::Array(arr)) = ef_tree.get_mut(b"Names") {
        arr.push(encode_pdf_text(file_name));
        arr.push(Object::Reference(filespec_id));
    }
    Ok(())
}

pub fn extract_attachments(doc: &Document, output_dir: &Path) -> Result<Vec<AttachmentInfo>> {
    std::fs::create_dir_all(output_dir)?;
    let entries = collect_embedded_files(doc);
    let mut infos = Vec::with_capacity(entries.len());
    for (name, mime_type, data, description) in entries {
        let safe_name = Path::new(&name)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("attachment.bin");
        let target = output_dir.join(safe_name);
        std::fs::write(&target, &data)?;
        infos.push(AttachmentInfo {
            name: safe_name.to_string(),
            mime_type,
            size_bytes: data.len(),
            description,
        });
    }
    Ok(infos)
}

fn ensure_catalog_names_dict(doc: &mut Document) -> Result<lopdf::ObjectId> {
    let existing = doc
        .catalog()
        .and_then(|c| c.get(b"Names"))
        .and_then(Object::as_reference)
        .ok();
    if let Some(id) = existing {
        return Ok(id);
    }
    let id = doc.add_object(Dictionary::new());
    doc.catalog_mut()?.set("Names", Object::Reference(id));
    Ok(id)
}

fn ensure_embedded_files_tree(
    doc: &mut Document,
    names_id: lopdf::ObjectId,
) -> Result<lopdf::ObjectId> {
    let existing = doc
        .get_dictionary(names_id)
        .and_then(|d| d.get(b"EmbeddedFiles"))
        .and_then(Object::as_reference)
        .ok();
    if let Some(id) = existing {
        return Ok(id);
    }
    let id = doc.add_object(dictionary! {
        "Names" => Object::Array(Vec::new()),
    });
    doc.get_dictionary_mut(names_id)?
        .set("EmbeddedFiles", Object::Reference(id));
    Ok(id)
}

fn collect_embedded_files(doc: &Document) -> Vec<(String, Option<String>, Vec<u8>, Option<String>)> {
    let mut out = Vec::new();
    let Ok(catalog) = doc.catalog() else {
        return out;
    };
    let Ok(names) = doc.get_dict_in_dict(catalog, b"Names") else {
        return out;
    };
    let Ok(ef_tree) = doc.get_dict_in_dict(names, b"EmbeddedFiles") else {
        return out;
    };
    collect_name_tree(doc, ef_tree, &mut out, 0);
    out
}

fn collect_name_tree(
    doc: &Document,
    node: &Dictionary,
    out: &mut Vec<(String, Option<String>, Vec<u8>, Option<String>)>,
    depth: usize,
) {
    if depth > 32 {
        return;
    }
    if let Ok(Object::Array(names_arr)) = node.get_deref(b"Names", doc) {
        for pair in names_arr.chunks(2) {
            if pair.len() != 2 {
                continue;
            }
            let fallback_name = pair[0]
                .as_str()
                .map(decode_pdf_string)
                .unwrap_or_else(|_| "attachment".to_string());
            let filespec = match &pair[1] {
                Object::Reference(id) => doc.get_dictionary(*id).ok(),
                Object::Dictionary(d) => Some(d),
                _ => None,
            };
            if let Some(fs) = filespec {
                let name = fs
                    .get_deref(b"UF", doc)
                    .or_else(|_| fs.get_deref(b"F", doc))
                    .ok()
                    .and_then(|o| o.as_str().ok())
                    .map(decode_pdf_string)
                    .unwrap_or(fallback_name);
                let description = fs
                    .get_deref(b"Desc", doc)
                    .ok()
                    .and_then(|o| o.as_str().ok())
                    .map(decode_pdf_string);

                let stream_opt = fs
                    .get_dict_in_dict_compat(doc, b"EF")
                    .and_then(|ef| {
                        ef.get(b"UF")
                            .or_else(|_| ef.get(b"F"))
                            .ok()
                            .and_then(|o| o.as_reference().ok())
                            .and_then(|id| doc.get_object(id).ok())
                            .and_then(|o| o.as_stream().ok())
                    });

                if let Some(stream) = stream_opt {
                    let mime_type = stream
                        .dict
                        .get(b"Subtype")
                        .ok()
                        .and_then(|o| o.as_name().ok())
                        .map(|n| String::from_utf8_lossy(n).to_string());
                    let data = stream
                        .decompressed_content()
                        .unwrap_or_else(|_| stream.content.clone());
                    out.push((name, mime_type, data, description));
                }
            }
        }
    }
    if let Ok(Object::Array(kids)) = node.get_deref(b"Kids", doc) {
        for kid in kids {
            if let Ok(id) = kid.as_reference()
                && let Ok(kid_dict) = doc.get_dictionary(id)
            {
                collect_name_tree(doc, kid_dict, out, depth + 1);
            }
        }
    }
}

trait DictExt {
    fn get_dict_in_dict_compat<'a>(&'a self, doc: &'a Document, key: &[u8]) -> Option<&'a Dictionary>;
}

impl DictExt for Dictionary {
    fn get_dict_in_dict_compat<'a>(&'a self, doc: &'a Document, key: &[u8]) -> Option<&'a Dictionary> {
        doc.get_dict_in_dict(self, key).ok()
    }
}

pub fn list_images(doc: &Document, selection: &PageSelection) -> Result<Vec<ImageInfo>> {
    let page_map = doc.get_pages();
    let total = page_map.len() as u32;
    let selected = selection.resolve(total)?;
    let mut infos = Vec::new();
    for p in selected {
        let Some(&page_id) = page_map.get(&p) else {
            continue;
        };
        for entry in list_page_images(doc, page_id)?.1 {
            infos.push(ImageInfo {
                page: p,
                name: entry.name,
                object_id: entry.object_id.unwrap_or((0, 0)),
                width: entry.width,
                height: entry.height,
                color_space: entry.color_space,
                bits_per_component: entry.bits_per_component,
                filters: entry.filters,
                byte_len: entry.byte_len,
            });
        }
    }
    Ok(infos)
}

pub fn extract_images(
    doc: &Document,
    selection: &PageSelection,
    output_dir: &Path,
) -> Result<Vec<(ImageInfo, String)>> {
    std::fs::create_dir_all(output_dir)?;
    let page_map = doc.get_pages();
    let total = page_map.len() as u32;
    let selected = selection.resolve(total)?;
    let mut exported = Vec::new();
    for p in selected {
        let Some(&page_id) = page_map.get(&p) else {
            continue;
        };
        for (idx, entry) in list_page_images(doc, page_id)?.1.into_iter().enumerate() {
            let filters = entry.filters.clone();
            let ext = if filters.iter().any(|f| f == "DCTDecode") {
                "jpg"
            } else if filters.iter().any(|f| f == "JPXDecode") {
                "jp2"
            } else {
                "bin"
            };
            let Some(object_id) = entry.object_id else {
                return Err(PdfError::InvalidInput(format!(
                    "image '{}' on page {p} is stored inline in the resource dictionary and cannot be extracted",
                    entry.name
                )));
            };
            let bytes = doc
                .get_object(object_id)
                .and_then(|o| o.as_stream())
                .map(|s| s.content.clone())?;
            let file_name = format!("page-{p}-img-{}-{}.{}", idx + 1, object_id.0, ext);
            let out_path = output_dir.join(&file_name);
            std::fs::write(&out_path, &bytes)?;
            exported.push((
                ImageInfo {
                    page: p,
                    name: entry.name,
                    object_id: entry.object_id.unwrap_or((0, 0)),
                    width: entry.width,
                    height: entry.height,
                    color_space: entry.color_space,
                    bits_per_component: entry.bits_per_component,
                    filters,
                    byte_len: bytes.len(),
                },
                file_name,
            ));
        }
    }
    Ok(exported)
}
