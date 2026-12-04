use std::io::Write;
use std::path::Path;

use flate2::write::ZlibEncoder;
use flate2::Compression;
use lopdf::content::{Content, Operation};
use lopdf::{Document, Object, ObjectId, Stream, dictionary, xobject};
use serde::{Deserialize, Serialize};

use crate::error::{PdfError, Result};
use crate::helpers::resolve_page_id;
use crate::types::{ImagePagePreset, PageBox};

pub fn images_to_pdf(image_paths: &[&Path], preset: ImagePagePreset) -> Result<Document> {
    if image_paths.is_empty() {
        return Err(PdfError::EmptyInputList);
    }

    let mut doc = Document::with_version("1.5");
    let pages_id = doc.new_object_id();
    let mut kids = Vec::with_capacity(image_paths.len());

    for (idx, path) in image_paths.iter().enumerate() {
        let img_stream = xobject::image(path)?;
        let img_w = img_stream
            .dict
            .get(b"Width")
            .and_then(Object::as_i64)
            .unwrap_or(595)
            .max(1) as f32;
        let img_h = img_stream
            .dict
            .get(b"Height")
            .and_then(Object::as_i64)
            .unwrap_or(842)
            .max(1) as f32;

        let page_box = match preset {
            ImagePagePreset::FitImage => PageBox {
                llx: 0,
                lly: 0,
                urx: img_w.round() as i64,
                ury: img_h.round() as i64,
            },
            ImagePagePreset::A4 => PageBox::a4(),
            ImagePagePreset::Letter => PageBox::letter(),
        };

        let page_w = page_box.width();
        let page_h = page_box.height();
        let scale = (page_w / img_w).min(page_h / img_h);
        let draw_w = img_w * scale;
        let draw_h = img_h * scale;
        let dx = (page_w - draw_w) * 0.5;
        let dy = (page_h - draw_h) * 0.5;

        let img_id = doc.add_object(img_stream);
        let img_name = format!("Im{}", idx + 1);
        let content = Content {
            operations: vec![
                Operation::new("q", vec![]),
                Operation::new(
                    "cm",
                    vec![
                        draw_w.into(),
                        0.into(),
                        0.into(),
                        draw_h.into(),
                        dx.into(),
                        dy.into(),
                    ],
                ),
                Operation::new("Do", vec![Object::Name(img_name.as_bytes().to_vec())]),
                Operation::new("Q", vec![]),
            ],
        };
        let content_id = doc.add_object(Stream::new(dictionary! {}, content.encode()?));
        let res_id = doc.add_object(dictionary! {
            "XObject" => dictionary! {
                img_name => img_id,
            },
        });

        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "Contents" => content_id,
            "Resources" => res_id,
            "MediaBox" => vec![
                page_box.llx.into(),
                page_box.lly.into(),
                page_box.urx.into(),
                page_box.ury.into(),
            ],
        });
        kids.push(Object::Reference(page_id));
    }

    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Count" => kids.len() as i64,
            "Kids" => kids,
        }),
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", Object::Reference(catalog_id));
    Ok(doc)
}

/// How to locate the image to replace on a page.
///
/// The usual workflow is "list then replace": call [`crate::inspect::list_images`] first and
/// use either the returned XObject resource [`ImageSelector::Name`] or its
/// [`ImageSelector::ObjectId`] (i.e. `ImageInfo::object_id`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageSelector {
    /// Match the `/Resources /XObject` entry whose key equals `name` exactly
    /// (PDF names are case-sensitive and written without the leading `/`).
    Name(String),
    /// Match the entry whose value references this object id, as reported by
    /// `list_images` (`ImageInfo::object_id`). If several names on the page point
    /// to the same object, the first match in dictionary order is replaced.
    ObjectId((u32, u16)),
}

/// What [`replace_image`] did, for logging and JSON output.
///
/// `old_bytes`/`new_bytes` are the encoded stream lengths as stored in the file
/// (compressed bytes for FlateDecode, original file bytes for DCTDecode), matching
/// `ImageInfo::byte_len`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReplaceImageReport {
    /// 1-based page the image was replaced on.
    pub page: u32,
    /// XObject resource name that still refers to the image (kept unchanged).
    pub name: String,
    /// Object id of the previous image stream, if it was an indirect object.
    pub old_object_id: Option<(u32, u16)>,
    /// Object id of the newly added image stream.
    pub new_object_id: (u32, u16),
    pub old_width: i64,
    pub old_height: i64,
    pub new_width: i64,
    pub new_height: i64,
    pub old_bytes: usize,
    pub new_bytes: usize,
    /// `/Filter` of the new stream: `"DCTDecode"` (JPEG embedded as-is) or `"FlateDecode"`.
    pub filter: String,
    /// `/ColorSpace` of the new stream: `"DeviceRGB"` or `"DeviceGray"`.
    pub color_space: String,
    /// Whether the old image object was deleted (it had no remaining references).
    pub old_object_removed: bool,
}

/// Replace one embedded image on `page_number` (1-based) in place.
///
/// The XObject resource name and the location of the reference are kept: the resource
/// entry is re-pointed to a newly added image stream, so content streams that draw the
/// image (`/ImN Do`) keep working unchanged and no references dangle. If the old image
/// object is no longer referenced anywhere in the document, it is deleted to save size.
///
/// Embedding rules:
/// - JPEG files (RGB or grayscale) are embedded byte-for-byte with `/Filter /DCTDecode`;
/// - everything else (PNG, BMP, WebP, TIFF, CMYK JPEG, ...) is decoded to RGB8 and
///   embedded as `/Filter /FlateDecode`, `/ColorSpace /DeviceRGB`, `/BitsPerComponent 8`.
///
/// Resources inherited from an ancestor page-tree node are supported; when used, the
/// replacement happens in the shared ancestor resources.
pub fn replace_image(
    doc: &mut Document,
    page_number: u32,
    selector: &ImageSelector,
    image_path: &Path,
) -> Result<ReplaceImageReport> {
    let page_id = resolve_page_id(doc, page_number)?;
    let (loc, entries) = list_page_images(doc, page_id)?;

    let matched = match selector {
        ImageSelector::Name(name) => {
            let available: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
            entries.iter().find(|e| &e.name == name).ok_or_else(|| {
                PdfError::InvalidInput(format!(
                    "no image XObject named '{name}' on page {page_number}; available: {available:?}"
                ))
            })?
        }
        ImageSelector::ObjectId(object_id) => entries
            .iter()
            .find(|e| e.object_id.as_ref() == Some(object_id))
            .ok_or_else(|| {
                PdfError::InvalidInput(format!(
                    "image object {object_id:?} not found among the images of page {page_number}"
                ))
            })?,
    };

    let embedded = build_image_stream(image_path)?;
    let new_id = doc.add_object(embedded.stream);
    repoint_xobject(doc, &loc, matched.name.as_bytes(), Object::Reference(new_id))?;

    // Drop the old image object once nothing in the document references it anymore.
    let mut old_object_removed = false;
    if let Some(old_id) = matched.object_id
        && old_id != new_id
        && !is_referenced_anywhere(doc, old_id)
    {
        doc.objects.remove(&old_id);
        old_object_removed = true;
    }

    Ok(ReplaceImageReport {
        page: page_number,
        name: matched.name.clone(),
        old_object_id: matched.object_id,
        new_object_id: new_id,
        old_width: matched.width,
        old_height: matched.height,
        new_width: embedded.width,
        new_height: embedded.height,
        old_bytes: matched.byte_len,
        new_bytes: embedded.byte_len,
        filter: embedded.filter.to_string(),
        color_space: embedded.color_space.to_string(),
        old_object_removed,
    })
}

/// One embedded image found under a page's `/Resources /XObject` dictionary.
#[derive(Debug, Clone)]
pub(crate) struct PageImageEntry {
    /// Key in the `/XObject` dictionary (without leading `/`).
    pub name: String,
    /// Object id when the XObject is an indirect reference; `None` for streams stored
    /// inline in the resource dictionary (rare).
    pub object_id: Option<ObjectId>,
    pub width: i64,
    pub height: i64,
    pub color_space: Option<String>,
    pub bits_per_component: Option<i64>,
    pub filters: Vec<String>,
    /// Encoded stream length as stored in the file.
    pub byte_len: usize,
}

/// Where the page's `/XObject` name-to-image dictionary physically lives.
#[derive(Debug, Clone, Copy)]
pub(crate) enum XObjectMapLoc {
    /// `/XObject` is the indirect dictionary object with this id.
    Object(ObjectId),
    /// `/XObject` is stored inline inside the indirect `/Resources` object `id`.
    InResourcesObject(ObjectId),
    /// `/Resources` is stored inline inside the page-tree dictionary `owner`
    /// and `/XObject` is inline inside that (both direct dictionaries).
    Inline { owner: ObjectId },
}

/// List the Image XObjects of a page together with their resource names, and report
/// where the `/XObject` dictionary lives (needed to re-point entries in place).
/// Walks up the page tree for inherited `/Resources`.
pub(crate) fn list_page_images(
    doc: &Document,
    page_id: ObjectId,
) -> Result<(XObjectMapLoc, Vec<PageImageEntry>)> {
    let loc = locate_xobject_map(doc, page_id)?;
    let map = read_xobject_map(doc, &loc)?;
    let mut entries = Vec::new();
    for (raw_name, value) in map.iter() {
        let name = String::from_utf8_lossy(raw_name).into_owned();
        let (object_id, stream) = match value {
            Object::Reference(id) => match doc.get_object(*id).and_then(Object::as_stream) {
                Ok(stream) => (Some(*id), stream),
                Err(_) => continue,
            },
            Object::Stream(stream) => (None, stream),
            _ => continue,
        };
        let is_image = stream
            .dict
            .get(b"Subtype")
            .and_then(Object::as_name)
            .is_ok_and(|n| n == b"Image");
        if !is_image {
            continue;
        }
        let color_space = stream.dict.get(b"ColorSpace").ok().and_then(|cs| match cs {
            Object::Name(n) => Some(String::from_utf8_lossy(n).into_owned()),
            Object::Array(items) => items
                .first()
                .and_then(|o| o.as_name().ok())
                .map(|n| String::from_utf8_lossy(n).into_owned()),
            _ => None,
        });
        let mut filters = Vec::new();
        if let Ok(filter) = stream.dict.get(b"Filter") {
            match filter {
                Object::Name(n) => filters.push(String::from_utf8_lossy(n).into_owned()),
                Object::Array(items) => {
                    for item in items {
                        if let Ok(n) = item.as_name() {
                            filters.push(String::from_utf8_lossy(n).into_owned());
                        }
                    }
                }
                _ => {}
            }
        }
        entries.push(PageImageEntry {
            name,
            object_id,
            width: stream.dict.get(b"Width").and_then(Object::as_i64).unwrap_or(0),
            height: stream.dict.get(b"Height").and_then(Object::as_i64).unwrap_or(0),
            color_space,
            bits_per_component: stream.dict.get(b"BitsPerComponent").and_then(Object::as_i64).ok(),
            filters,
            byte_len: stream.content.len(),
        });
    }
    Ok((loc, entries))
}

fn locate_xobject_map(doc: &Document, page_id: ObjectId) -> Result<XObjectMapLoc> {
    let mut node_id = page_id;
    for _ in 0..64 {
        let node = doc.get_dictionary(node_id)?;
        let resources = match node.get(b"Resources") {
            Ok(value) => value,
            Err(_) => match node.get(b"Parent").and_then(Object::as_reference) {
                Ok(parent_id) => {
                    node_id = parent_id;
                    continue;
                }
                Err(_) => {
                    return Err(PdfError::InvalidInput(format!(
                        "page tree node {node_id:?} has no /Resources dictionary and no /Parent to inherit from"
                    )));
                }
            },
        };
        return match resources {
            Object::Reference(res_id) => {
                let res = doc.get_dictionary(*res_id)?;
                classify_xobject_map(
                    res,
                    XObjectMapLoc::InResourcesObject(*res_id),
                    format!("/Resources object {res_id:?}"),
                )
            }
            Object::Dictionary(res) => classify_xobject_map(
                res,
                XObjectMapLoc::Inline { owner: node_id },
                format!("page {node_id:?} inline /Resources"),
            ),
            other => Err(PdfError::InvalidInput(format!(
                "page tree node {node_id:?} has an invalid /Resources entry: {other:?}"
            ))),
        };
    }
    Err(PdfError::InvalidInput(
        "page tree /Resources lookup exceeded 64 levels (/Parent cycle?)".to_string(),
    ))
}

fn classify_xobject_map(
    resources: &lopdf::Dictionary,
    inline_loc: XObjectMapLoc,
    context: String,
) -> Result<XObjectMapLoc> {
    match resources.get(b"XObject") {
        Ok(Object::Reference(xobj_id)) => Ok(XObjectMapLoc::Object(*xobj_id)),
        Ok(Object::Dictionary(_)) => Ok(inline_loc),
        Ok(other) => Err(PdfError::InvalidInput(format!(
            "{context}: /XObject is neither a dictionary nor a reference ({other:?})"
        ))),
        // A resources dictionary without /XObject is perfectly legal (text-only pages): treat it
        // as an empty XObject set so callers report "no images found" instead of a hard error.
        Err(_) => Ok(inline_loc),
    }
}

fn read_xobject_map<'a>(doc: &'a Document, loc: &XObjectMapLoc) -> Result<&'a lopdf::Dictionary> {
    match loc {
        XObjectMapLoc::Object(id) => Ok(doc.get_dictionary(*id)?),
        XObjectMapLoc::InResourcesObject(id) => {
            Ok(doc.get_dictionary(*id)?.get(b"XObject")?.as_dict()?)
        }
        XObjectMapLoc::Inline { owner } => Ok(doc
            .get_dictionary(*owner)?
            .get(b"Resources")?
            .as_dict()?
            .get(b"XObject")?
            .as_dict()?),
    }
}

/// Point the named entry of the page's `/XObject` dictionary at `new_value`.
fn repoint_xobject(
    doc: &mut Document,
    loc: &XObjectMapLoc,
    name: &[u8],
    new_value: Object,
) -> Result<()> {
    match loc {
        XObjectMapLoc::Object(id) => {
            doc.get_dictionary_mut(*id)?.set(name, new_value);
            Ok(())
        }
        XObjectMapLoc::InResourcesObject(id) => {
            let resources = doc.get_dictionary_mut(*id)?;
            match resources.get_mut(b"XObject")? {
                Object::Dictionary(map) => {
                    map.set(name, new_value);
                    Ok(())
                }
                _ => Err(PdfError::InvalidInput(format!(
                    "/Resources object {id:?}: /XObject is no longer a dictionary"
                ))),
            }
        }
        XObjectMapLoc::Inline { owner } => {
            let owner_dict = doc.get_dictionary_mut(*owner)?;
            match owner_dict.get_mut(b"Resources")? {
                Object::Dictionary(resources) => match resources.get_mut(b"XObject")? {
                    Object::Dictionary(map) => {
                        map.set(name, new_value);
                        Ok(())
                    }
                    _ => Err(PdfError::InvalidInput(format!(
                        "page tree node {owner:?}: /XObject is no longer a dictionary"
                    ))),
                },
                _ => Err(PdfError::InvalidInput(format!(
                    "page tree node {owner:?}: /Resources is no longer a dictionary"
                ))),
            }
        }
    }
}

struct EmbeddedImage {
    stream: Stream,
    width: i64,
    height: i64,
    color_space: &'static str,
    filter: &'static str,
    byte_len: usize,
}

/// Build the replacement Image XObject stream from an image file.
///
/// JPEG files with RGB or grayscale content are embedded byte-for-byte (`/DCTDecode`),
/// everything else is decoded to RGB8 and zlib-compressed (`/FlateDecode`).
fn build_image_stream(image_path: &Path) -> Result<EmbeddedImage> {
    let bytes = std::fs::read(image_path)?;
    let format = image::guess_format(&bytes)?;
    let ((width, height), color_type) = probe_image_metadata(&bytes)?;
    if width == 0 || height == 0 {
        return Err(PdfError::InvalidInput(format!(
            "{}: image has zero width or height",
            image_path.display()
        )));
    }

    if format == image::ImageFormat::Jpeg
        && matches!(color_type, image::ColorType::Rgb8 | image::ColorType::L8)
    {
        // JPEG data can go into the PDF untouched; the JFIF stream carries the pixels.
        let (color_space, filter) = (
            if color_type == image::ColorType::L8 { "DeviceGray" } else { "DeviceRGB" },
            "DCTDecode",
        );
        let dict = dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => width as i64,
            "Height" => height as i64,
            "ColorSpace" => color_space,
            "BitsPerComponent" => 8i64,
            "Filter" => filter,
        };
        let byte_len = bytes.len();
        return Ok(EmbeddedImage {
            stream: Stream::new(dict, bytes),
            width: width as i64,
            height: height as i64,
            color_space,
            filter,
            byte_len,
        });
    }

    // Generic path: decode and embed raw RGB8 rows with FlateDecode.
    let raw = image::load_from_memory(&bytes)?.to_rgb8().into_raw();
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(&raw)?;
    let compressed = encoder.finish()?;
    let (color_space, filter) = ("DeviceRGB", "FlateDecode");
    let dict = dictionary! {
        "Type" => "XObject",
        "Subtype" => "Image",
        "Width" => width as i64,
        "Height" => height as i64,
        "ColorSpace" => color_space,
        "BitsPerComponent" => 8i64,
        "Filter" => filter,
    };
    let byte_len = compressed.len();
    Ok(EmbeddedImage {
        stream: Stream::new(dict, compressed),
        width: width as i64,
        height: height as i64,
        color_space,
        filter,
        byte_len,
    })
}

/// Read dimensions and color type without a full pixel decode.
fn probe_image_metadata(bytes: &[u8]) -> Result<((u32, u32), image::ColorType)> {
    use image::{ImageDecoder, ImageReader};

    let reader = ImageReader::new(std::io::Cursor::new(bytes));
    let decoder = reader.with_guessed_format()?.into_decoder()?;
    Ok((decoder.dimensions(), decoder.color_type()))
}

/// True when no object in the document (including the trailer) references `target`.
fn is_referenced_anywhere(doc: &Document, target: ObjectId) -> bool {
    let object_hits = doc.objects.values().any(|obj| object_references(obj, target, 0));
    let trailer_hits = doc.trailer.iter().any(|(_, obj)| object_references(obj, target, 0));
    object_hits || trailer_hits
}

fn object_references(object: &Object, target: ObjectId, depth: usize) -> bool {
    if depth > 64 {
        return false;
    }
    match object {
        Object::Reference(id) => *id == target,
        Object::Array(items) => items.iter().any(|o| object_references(o, target, depth + 1)),
        Object::Dictionary(dict) => dict.iter().any(|(_, o)| object_references(o, target, depth + 1)),
        Object::Stream(stream) => {
            stream.dict.iter().any(|(_, o)| object_references(o, target, depth + 1))
        }
        _ => false,
    }
}

/// Sets the rendering opacity of one embedded image on a page.
///
/// The image is located with the same rules as [`replace_image`]: match by XObject resource name
/// or object id, with inherited resources supported. `opacity` is clamped to `0.0..=1.0`
/// (1.0 = fully opaque); non-finite values are rejected. Returns an error when the page or image
/// does not exist or the image has unusable dimensions.
///
/// Implementation: a uniform gray soft mask (`/SMask`: FlateDecode `/DeviceGray`, one byte per
/// pixel, every byte `(255 * opacity).round()`) is attached to the image XObject, so the whole
/// image blends with the page below at a single alpha. A previously attached `/SMask` is
/// replaced — for images that carried real transparency this is destructive. Calling again with
/// the same effective opacity is a no-op (the existing uniform mask is detected and kept), so
/// repeated calls are idempotent.
pub fn set_image_opacity(
    doc: &mut Document,
    page: u32,
    selector: &ImageSelector,
    opacity: f32,
) -> Result<()> {
    if !opacity.is_finite() {
        return Err(PdfError::InvalidInput("opacity must be a finite number".to_string()));
    }
    let opacity = opacity.clamp(0.0, 1.0);
    let page_id = resolve_page_id(doc, page)?;
    let (loc, entries) = list_page_images(doc, page_id)?;

    let matched = match selector {
        ImageSelector::Name(name) => {
            let available: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
            entries.iter().find(|e| &e.name == name).ok_or_else(|| {
                PdfError::InvalidInput(format!(
                    "no image XObject named '{name}' on page {page}; available: {available:?}"
                ))
            })?
        }
        ImageSelector::ObjectId(object_id) => entries
            .iter()
            .find(|e| e.object_id.as_ref() == Some(object_id))
            .ok_or_else(|| {
                PdfError::InvalidInput(format!(
                    "image object {object_id:?} not found among the images of page {page}"
                ))
            })?,
    };

    if matched.width <= 0 || matched.height <= 0 {
        return Err(PdfError::InvalidInput(format!(
            "image '{}' on page {page} has unusable dimensions {}x{}",
            matched.name, matched.width, matched.height
        )));
    }
    let pixels = matched.width as u64 * matched.height as u64;
    if pixels > 256 * 1024 * 1024 {
        return Err(PdfError::InvalidInput(format!(
            "image '{}' on page {page} is too large for a uniform soft mask ({}x{} pixels)",
            matched.name, matched.width, matched.height
        )));
    }
    let value = (255.0 * opacity).round() as u8;

    // Idempotence: an existing soft mask that already encodes exactly this uniform value means
    // the call is a byte-identical no-op.
    if let Some(mask_id) = image_smask_reference(doc, &loc, &matched.name)
        && uniform_mask_value(doc, mask_id) == Some(value)
    {
        return Ok(());
    }
    let had_mask = image_smask_reference(doc, &loc, &matched.name).is_some();

    let mask_id = doc.add_object(uniform_smask_stream(matched.width, matched.height, value));
    set_image_smask(doc, &loc, matched.name.as_bytes(), mask_id)?;
    if had_mask {
        // The replaced mask object is unreachable now; keep it out of the saved file.
        doc.prune_objects();
    }
    Ok(())
}

/// The object id of the image's current `/SMask`, if it is an indirect reference.
fn image_smask_reference(doc: &Document, loc: &XObjectMapLoc, name: &str) -> Option<ObjectId> {
    let map = read_xobject_map(doc, loc).ok()?;
    let entry = map.get(name.as_bytes()).ok()?;
    let stream_id = entry.as_reference().ok()?;
    let stream = doc.get_object(stream_id).ok()?.as_stream().ok()?;
    stream.dict.get(b"SMask").ok()?.as_reference().ok()
}

/// The single byte value of an existing uniform gray mask, if it is one. Anything the reader
/// cannot interpret as a plain FlateDecode gray image counts as non-uniform (`None`).
fn uniform_mask_value(doc: &Document, mask_id: ObjectId) -> Option<u8> {
    let stream = match doc.get_object(mask_id).ok()?.as_stream() {
        Ok(stream) => stream,
        Err(_) => return None,
    };
    let only_flate = match stream.dict.get(b"Filter") {
        Ok(Object::Name(n)) => n == b"FlateDecode",
        Ok(Object::Array(items)) => {
            items.len() == 1 && items[0].as_name().map(|n| n == b"FlateDecode").unwrap_or(false)
        }
        _ => return None,
    };
    if !only_flate {
        return None;
    }
    let Ok(raw) = stream.decompressed_content() else {
        return None;
    };
    if raw.is_empty() {
        return None;
    }
    let first = raw[0];
    raw.iter().all(|byte| *byte == first).then_some(first)
}

/// Builds the uniform soft-mask image: one gray byte per pixel at `value`, Flate-compressed.
fn uniform_smask_stream(width: i64, height: i64, value: u8) -> Stream {
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    let row = vec![value; width as usize];
    for _ in 0..height {
        let _ = encoder.write_all(&row);
    }
    let compressed = encoder.finish().unwrap_or_default();
    Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => width,
            "Height" => height,
            "ColorSpace" => "DeviceGray",
            "BitsPerComponent" => 8i64,
            "Filter" => "FlateDecode",
        },
        compressed,
    )
}

/// Points the named image entry's `/SMask` at `mask_id`. Handles both indirect image streams and
/// streams stored inline in the resource dictionary.
fn set_image_smask(doc: &mut Document, loc: &XObjectMapLoc, name: &[u8], mask_id: ObjectId) -> Result<()> {
    let smask_value = Object::Reference(mask_id);
    // Resolve an indirect image stream first so the mutation goes through get_object_mut.
    let indirect = (|| {
        let map = read_xobject_map(doc, loc).ok()?;
        let entry = map.get(name).ok()?;
        entry.as_reference().ok()
    })();
    if let Some(stream_id) = indirect {
        let stream = doc.get_object_mut(stream_id)?.as_stream_mut()?;
        stream.dict.set("SMask", smask_value);
        return Ok(());
    }
    // Inline stream: navigate to the entry through the map location and mutate in place.
    let result = match loc {
        XObjectMapLoc::Object(id) => {
            let entry = doc.get_object_mut(*id)?.as_dict_mut()?.get_mut(name)?;
            stream_smask_mut(entry, mask_id)
        }
        XObjectMapLoc::InResourcesObject(id) => {
            let entry = doc
                .get_object_mut(*id)?
                .as_dict_mut()?
                .get_mut(b"XObject")?
                .as_dict_mut()?
                .get_mut(name)?;
            stream_smask_mut(entry, mask_id)
        }
        XObjectMapLoc::Inline { owner } => {
            let entry = doc
                .get_object_mut(*owner)?
                .as_dict_mut()?
                .get_mut(b"Resources")?
                .as_dict_mut()?
                .get_mut(b"XObject")?
                .as_dict_mut()?
                .get_mut(name)?;
            stream_smask_mut(entry, mask_id)
        }
    };
    result.map_err(|err| PdfError::InvalidInput(format!("cannot attach /SMask to image '{}': {err}", String::from_utf8_lossy(name))))
}

fn stream_smask_mut(entry: &mut Object, mask_id: ObjectId) -> std::result::Result<(), String> {
    match entry {
        Object::Stream(stream) => {
            stream.dict.set("SMask", Object::Reference(mask_id));
            Ok(())
        }
        _ => Err(format!("XObject entry is not a stream: {:?}", entry.enum_variant())),
    }
}
