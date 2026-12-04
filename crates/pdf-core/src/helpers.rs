use std::collections::BTreeMap;
use std::fs::File;
use std::io::BufWriter;
use std::path::Path;

use lopdf::content::{Content, Operation};
use lopdf::{Dictionary, Document, LoadOptions, Object, ObjectId, Stream, StringFormat, dictionary};

use crate::error::{PdfError, Result};
use crate::types::{BookmarkItem, PageBox};

/// Decode a PDF text string (UTF-16BE with BOM or PDFDocEncoding/UTF-8 fallback).
pub fn decode_pdf_string(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xFE, 0xFF]) {
        let units: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    if bytes.starts_with(&[0xFF, 0xFE]) {
        let units: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    String::from_utf8(bytes.to_vec())
        .unwrap_or_else(|_| bytes.iter().map(|&b| b as char).collect())
}

/// Encode a Rust string as PDF literal string bytes (ASCII directly, non-ASCII as UTF-16BE with BOM).
pub fn encode_pdf_text(text: &str) -> Object {
    if text.is_ascii() {
        Object::string_literal(text.as_bytes().to_vec())
    } else {
        let mut bytes = vec![0xFE, 0xFF];
        for unit in text.encode_utf16() {
            bytes.extend_from_slice(&unit.to_be_bytes());
        }
        Object::String(bytes, StringFormat::Literal)
    }
}

/// Load a PDF document from disk, optionally decrypting with `password` if encrypted.
/// Lets callers save a document without naming the underlying PDF library type.
///
/// The desktop crate uses this so it does not have to depend on `lopdf` directly.
pub trait SaveDocument {
    fn save_to(&mut self, path: &Path) -> Result<()>;
    fn page_count(&self) -> u32;
    /// `[width, height]` of a 1-based page in points, or `None` if the page does not exist.
    fn page_size(&self, page: u32) -> Result<Option<[f32; 2]>>;
}

impl SaveDocument for Document {
    fn save_to(&mut self, path: &Path) -> Result<()> {
        save_document(self, path)
    }

    fn page_count(&self) -> u32 {
        self.get_pages().len() as u32
    }

    fn page_size(&self, page: u32) -> Result<Option<[f32; 2]>> {
        let Some(&page_id) = self.get_pages().get(&page) else {
            return Ok(None);
        };
        let mb = page_media_box(self, page_id);
        Ok(Some([(mb.urx - mb.llx) as f32, (mb.ury - mb.lly) as f32]))
    }
}

pub fn load_document(path: &Path, password: Option<&str>) -> Result<Document> {
    if let Some(pw) = password {
        return Ok(Document::load_with_password(path, pw)?);
    }
    let doc = Document::load(path)?;
    if doc.is_encrypted() {
        return Err(PdfError::EncryptedDocument);
    }
    Ok(doc)
}

/// Load a PDF document from memory bytes, optionally decrypting with `password` if encrypted.
pub fn load_document_mem(bytes: &[u8], password: Option<&str>) -> Result<Document> {
    if let Some(pw) = password {
        return Ok(Document::load_mem_with_options(
            bytes,
            LoadOptions::with_password(pw),
        )?);
    }
    let doc = Document::load_mem(bytes)?;
    if doc.is_encrypted() {
        return Err(PdfError::EncryptedDocument);
    }
    Ok(doc)
}

/// Save a PDF document to disk using standard or default save behavior.
pub fn save_document(doc: &mut Document, path: &Path) -> Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let mut file = BufWriter::new(File::create(path)?);
    doc.save_to(&mut file)?;
    Ok(())
}

/// Serialize a PDF document into memory bytes.
pub fn document_to_bytes(doc: &mut Document) -> Result<Vec<u8>> {
    let mut buf = Vec::new();
    doc.save_to(&mut buf)?;
    Ok(buf)
}

/// Resolve 1-based page number to its `ObjectId`.
pub fn resolve_page_id(doc: &Document, page_number: u32) -> Result<ObjectId> {
    if page_number == 0 {
        return Err(PdfError::InvalidPageNumber(page_number));
    }
    let pages = doc.get_pages();
    pages.get(&page_number).copied().ok_or(PdfError::PageOutOfBounds {
        page: page_number,
        total: pages.len() as u32,
    })
}

/// Extract numeric `[llx, lly, urx, ury]` from an array object.
pub fn object_to_f32_rect(obj: &Object) -> Option<[f32; 4]> {
    let arr = obj.as_array().ok()?;
    if arr.len() < 4 {
        return None;
    }
    Some([
        obj_as_f32(&arr[0])?,
        obj_as_f32(&arr[1])?,
        obj_as_f32(&arr[2])?,
        obj_as_f32(&arr[3])?,
    ])
}

pub fn obj_as_f32(obj: &Object) -> Option<f32> {
    match obj {
        Object::Integer(v) => Some(*v as f32),
        Object::Real(v) => Some(*v),
        _ => None,
    }
}

/// Read effective MediaBox (checking page and inherited `/Pages` ancestors), falling back to A4.
pub fn page_media_box(doc: &Document, page_id: ObjectId) -> PageBox {
    let mut current = Some(page_id);
    let mut depth = 0;
    while let Some(id) = current {
        if depth > 64 {
            break;
        }
        depth += 1;
        let Ok(dict) = doc.get_dictionary(id) else {
            break;
        };
        if let Ok(mb) = dict.get_deref(b"MediaBox", doc)
            && let Some(r) = object_to_f32_rect(mb)
        {
            return PageBox {
                llx: r[0].round() as i64,
                lly: r[1].round() as i64,
                urx: r[2].round() as i64,
                ury: r[3].round() as i64,
            };
        }
        current = dict.get(b"Parent").and_then(Object::as_reference).ok();
    }
    PageBox::a4()
}

pub fn page_rotation(doc: &Document, page_id: ObjectId) -> i64 {
    let mut current = Some(page_id);
    let mut depth = 0;
    while let Some(id) = current {
        if depth > 64 {
            break;
        }
        depth += 1;
        let Ok(dict) = doc.get_dictionary(id) else {
            break;
        };
        if let Ok(rot) = dict.get(b"Rotate").and_then(Object::as_i64) {
            return rot.rem_euclid(360);
        }
        current = dict.get(b"Parent").and_then(Object::as_reference).ok();
    }
    0
}

/// Ensure page `/Resources/Font/<alias>` exists (Helvetica Type1) and return the alias bytes.
pub fn ensure_helvetica_font(doc: &mut Document, page_id: ObjectId, alias: &[u8]) -> Result<()> {
    let font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    });

    let resources_ref = doc
        .get_dictionary(page_id)
        .and_then(|p| p.get(b"Resources"))
        .and_then(Object::as_reference)
        .ok();

    if let Some(res_id) = resources_ref {
        let res_dict = doc.get_dictionary_mut(res_id)?;
        set_font_in_resources(res_dict, alias, font_id)?;
        return Ok(());
    }

    let _ = doc.get_or_create_resources(page_id)?;
    let page_dict = doc.get_dictionary_mut(page_id)?;
    if let Ok(Object::Dictionary(res_dict)) = page_dict.get_mut(b"Resources") {
        set_font_in_resources(res_dict, alias, font_id)?;
    }
    Ok(())
}

fn set_font_in_resources(res_dict: &mut Dictionary, alias: &[u8], font_id: ObjectId) -> Result<()> {
    if !res_dict.has(b"Font") {
        res_dict.set("Font", Dictionary::new());
    }
    if let Ok(Object::Dictionary(font_map)) = res_dict.get_mut(b"Font") {
        font_map.set(alias.to_vec(), Object::Reference(font_id));
    }
    Ok(())
}

/// Append (or prepend) content operations to a page, preserving existing graphics state with `q ... Q`.
pub fn append_page_operations(
    doc: &mut Document,
    page_id: ObjectId,
    ops: Vec<Operation>,
    prepend: bool,
) -> Result<()> {
    let existing = doc.get_page_content(page_id);
    let mut new_ops = Vec::new();
    let encoded_new = Content { operations: ops }.encode()?;

    if prepend {
        new_ops.extend_from_slice(b"q\n");
        new_ops.extend_from_slice(&encoded_new);
        new_ops.extend_from_slice(b"\nQ\n");
        if !existing.is_empty() {
            new_ops.extend_from_slice(b"q\n");
            new_ops.extend_from_slice(&existing);
            new_ops.extend_from_slice(b"\nQ\n");
        }
    } else {
        if !existing.is_empty() {
            new_ops.extend_from_slice(b"q\n");
            new_ops.extend_from_slice(&existing);
            new_ops.extend_from_slice(b"\nQ\n");
        }
        new_ops.extend_from_slice(b"q\n");
        new_ops.extend_from_slice(&encoded_new);
        new_ops.extend_from_slice(b"\nQ\n");
    }

    let stream = Stream::new(dictionary! {}, new_ops);
    let stream_id = doc.add_object(stream);
    if let Ok(page_dict) = doc.get_dictionary_mut(page_id) {
        page_dict.set("Contents", Object::Reference(stream_id));
    }
    Ok(())
}

/// Escape ASCII characters for PDF literal string in text drawing (`Tj`), falling back safely for non-ASCII.
pub fn pdf_winansi_or_ascii(s: &str) -> Vec<u8> {
    s.chars()
        .map(|c| {
            if c.is_ascii() && !c.is_control() {
                c as u8
            } else {
                b'?'
            }
        })
        .collect()
}

/// Read the PDF outline tree cleanly without failing on URI or non-GoTo items.
pub fn read_outline_tree(doc: &Document) -> Vec<BookmarkItem> {
    let page_map: BTreeMap<ObjectId, u32> = doc
        .get_pages()
        .into_iter()
        .map(|(num, id)| (id, num))
        .collect();

    let Ok(catalog) = doc.catalog() else {
        return Vec::new();
    };
    let Ok(outlines_dict) = doc.get_dict_in_dict(catalog, b"Outlines") else {
        return Vec::new();
    };
    let Ok(first_id) = outlines_dict.get(b"First").and_then(Object::as_reference) else {
        return Vec::new();
    };
    read_outline_siblings(doc, first_id, &page_map, 0)
}

fn read_outline_siblings(
    doc: &Document,
    start_id: ObjectId,
    page_map: &BTreeMap<ObjectId, u32>,
    depth: usize,
) -> Vec<BookmarkItem> {
    if depth >= 32 {
        return Vec::new();
    }
    let mut items = Vec::new();
    let mut current = Some(start_id);
    let mut guard = 0usize;

    while let Some(node_id) = current {
        if guard > 10_000 {
            break;
        }
        guard += 1;
        let Ok(node) = doc.get_dictionary(node_id) else {
            break;
        };

        let title = node
            .get_deref(b"Title", doc)
            .ok()
            .and_then(|o| o.as_str().ok())
            .map(decode_pdf_string)
            .unwrap_or_default();

        let (page, uri) = resolve_outline_target(doc, node, page_map);

        let children = node
            .get(b"First")
            .and_then(Object::as_reference)
            .ok()
            .map(|cid| read_outline_siblings(doc, cid, page_map, depth + 1))
            .unwrap_or_default();

        items.push(BookmarkItem {
            title,
            page,
            uri,
            children,
        });

        current = node.get(b"Next").and_then(Object::as_reference).ok();
    }
    items
}

fn resolve_outline_target(
    doc: &Document,
    node: &Dictionary,
    page_map: &BTreeMap<ObjectId, u32>,
) -> (Option<u32>, Option<String>) {
    if let Ok(dest) = node.get_deref(b"Dest", doc)
        && let Some(page) = dest_object_to_page(dest, page_map)
    {
        return (Some(page), None);
    }
    if let Ok(action) = doc.get_dict_in_dict(node, b"A") {
        if let Ok(uri_obj) = action.get_deref(b"URI", doc)
            && let Ok(bytes) = uri_obj.as_str()
        {
            return (None, Some(decode_pdf_string(bytes)));
        }
        if let Ok(d_obj) = action.get_deref(b"D", doc)
            && let Some(page) = dest_object_to_page(d_obj, page_map)
        {
            return (Some(page), None);
        }
    }
    (None, None)
}

fn dest_object_to_page(dest: &Object, page_map: &BTreeMap<ObjectId, u32>) -> Option<u32> {
    let arr = dest.as_array().ok()?;
    let page_ref = arr.first()?.as_reference().ok()?;
    page_map.get(&page_ref).copied()
}

/// Build a valid multi-page synthetic PDF in memory (for tests and helper utilities).
pub fn create_sample_pdf(page_texts: &[&str], title: Option<&str>) -> Document {
    let mut doc = Document::with_version("1.5");
    let pages_id = doc.new_object_id();
    let font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    });
    let resources_id = doc.add_object(dictionary! {
        "Font" => dictionary! {
            "F1" => font_id,
        },
    });

    let mut kids = Vec::with_capacity(page_texts.len());
    for text in page_texts {
        let content = Content {
            operations: vec![
                Operation::new("BT", vec![]),
                Operation::new("Tf", vec![Object::Name(b"F1".to_vec()), 12.into()]),
                Operation::new("Td", vec![72.into(), 720.into()]),
                Operation::new("Tj", vec![Object::string_literal(pdf_winansi_or_ascii(text))]),
                Operation::new("ET", vec![]),
            ],
        };
        let content_id = doc.add_object(Stream::new(dictionary! {}, content.encode().unwrap()));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "Contents" => content_id,
            "Resources" => resources_id,
            "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
        });
        kids.push(page_id.into());
    }

    let pages = dictionary! {
        "Type" => "Pages",
        "Count" => kids.len() as i64,
        "Kids" => kids,
    };
    doc.objects.insert(pages_id, Object::Dictionary(pages));

    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);

    if let Some(t) = title {
        let info_id = doc.add_object(dictionary! {
            "Title" => encode_pdf_text(t),
            "Producer" => Object::string_literal("pdftool"),
        });
        doc.trailer.set("Info", info_id);
    }

    doc
}
