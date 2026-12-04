//! CJK font embedding: pick a system font, subset it to the glyphs a string needs, and embed it as a
//! Type0/CIDFontType2 font with Identity-H encoding.
//!
//! Built-in Helvetica cannot render CJK text, so overlays and text-to-PDF switch to an embedded subset
//! whenever the text contains characters outside WinAnsi.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use lopdf::{Document, Object, Stream, dictionary};
use skrifa::{FontRef, MetadataProvider, instance::LocationRef, instance::Size};
use subsetter::GlyphRemapper;

use crate::error::{PdfError, Result};

/// A CJK font subset prepared for one piece (or set) of text.
pub struct CjkFont {
    /// Subsetted TrueType font bytes, ready to embed as `/FontFile2`.
    pub subset: Vec<u8>,
    /// Base font name recorded in the PDF (`/BaseFont` and `/FontName`).
    pub base_name: String,
    /// Text character → subset glyph id. Characters without a glyph in the source font are absent.
    pub char_to_gid: BTreeMap<char, u16>,
    pub units_per_em: u16,
    pub ascender: i32,
    pub descender: i32,
    pub bbox: [i32; 4],
}

/// Candidate CJK fonts on Windows, best first.
const FONT_CANDIDATES: &[&str] = &["simhei.ttf", "msyh.ttc", "simsun.ttc", "simkai.ttf"];

/// Finds a system CJK font. Returns the file and the face index inside it (for `.ttc` collections).
pub fn find_cjk_font() -> Option<(PathBuf, u32)> {
    let windir = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".to_string());
    for name in FONT_CANDIDATES {
        let path = Path::new(&windir).join("Fonts").join(name);
        if path.exists() {
            let index = if name.ends_with(".ttc") { 0 } else { 0 };
            return Some((path, index));
        }
    }
    None
}

fn utf16_pairs(ch: char) -> Vec<u16> {
    let mut buf = [0u16; 2];
    let encoded = ch.encode_utf16(&mut buf);
    encoded.to_vec()
}

/// Builds a subset of `font_path` covering every character in `texts`.
///
/// Characters without a glyph in the source font are skipped; callers should check `char_to_gid` before
/// encoding text if coverage matters.
pub fn prepare_cjk_subset(font_path: &Path, face_index: u32, texts: &[&str]) -> Result<CjkFont> {
    let raw = std::fs::read(font_path)
        .map_err(|err| PdfError::InvalidInput(format!("cannot read font {}: {err}", font_path.display())))?;
    let font = FontRef::from_index(&raw, face_index)
        .map_err(|err| PdfError::InvalidInput(format!("cannot parse font {}: {err}", font_path.display())))?;

    let charmap = font.charmap();
    let mut used: Vec<(char, u16)> = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for text in texts {
        for ch in text.chars() {
            if seen.insert(ch) {
                if let Some(gid) = charmap.map(ch).map(|g| g.to_u32() as u16) {
                    used.push((ch, gid));
                }
            }
        }
    }
    if used.is_empty() {
        return Err(PdfError::InvalidInput(
            "font has no glyph for any of the requested text".to_string(),
        ));
    }

    let mut remapper = GlyphRemapper::new();
    for (_ch, gid) in &used {
        remapper.remap(*gid);
    }
    let subset = subsetter::subset(&raw, face_index, &remapper)
        .map_err(|err| PdfError::InvalidInput(format!("font subsetting failed: {err:?}")))?;

    let metrics = font.metrics(Size::unscaled(), LocationRef::default());
    let char_to_gid = used
        .into_iter()
        .filter_map(|(ch, old_gid)| remapper.get(old_gid).map(|new_gid| (ch, new_gid)))
        .collect();

    let bbox = metrics
        .bounds
        .map(|b| [b.x_min as i32, b.y_min as i32, b.x_max as i32, b.y_max as i32])
        .unwrap_or([0, -200, 1000, 1000]);

    Ok(CjkFont {
        subset,
        base_name: base_name_of(font_path),
        char_to_gid,
        units_per_em: metrics.units_per_em,
        ascender: metrics.ascent.round() as i32,
        descender: metrics.descent.round() as i32,
        bbox,
    })
}

fn base_name_of(path: &Path) -> String {
    path.file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| "CjkFont".to_string())
}

/// Returns true when the text contains characters the built-in WinAnsi font cannot render.
pub fn text_needs_cjk(text: &str) -> bool {
    text.chars().any(|ch| ch as u32 > 0xFF)
}

/// Encodes text as CID two-byte glyph ids for Identity-H. Characters without a glyph become nothing.
pub fn encode_cid_text(text: &str, font: &CjkFont) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len() * 2);
    for ch in text.chars() {
        if let Some(gid) = font.char_to_gid.get(&ch) {
            out.extend_from_slice(&gid.to_be_bytes());
        }
    }
    out
}

/// Builds the Type0/CIDFontType2 object cluster for the subset and returns the Type0 font object id.
///
/// Call once per document, then attach the returned id to each page with `attach_font_to_page`.
pub fn build_cjk_font_objects(doc: &mut Document, font: &CjkFont) -> Result<lopdf::ObjectId> {
    let descriptor_id = doc.add_object(dictionary! {
        "Type" => "FontDescriptor",
        "FontName" => Object::Name(font.base_name.as_bytes().to_vec()),
        "Flags" => 4i64,
        "FontBBox" => font.bbox.iter().map(|v| Object::Integer(*v as i64)).collect::<Vec<_>>(),
        "ItalicAngle" => 0i64,
        "Ascent" => font.ascender as i64,
        "Descent" => font.descender as i64,
        "CapHeight" => (font.ascender * 7 / 10) as i64,
        "StemV" => 80i64,
    });

    let font_file_id = doc.add_object(Stream::new(
        dictionary! {
            "Length1" => font.subset.len() as i64,
        },
        font.subset.clone(),
    ));
    if let Ok(Object::Dictionary(desc)) = doc.get_object_mut(descriptor_id) {
        desc.set("FontFile2", Object::Reference(font_file_id));
    }

    let cid_font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "CIDFontType2",
        "BaseFont" => Object::Name(font.base_name.as_bytes().to_vec()),
        "CIDSystemInfo" => dictionary! {
            "Registry" => Object::Name(b"Adobe".to_vec()),
            "Ordering" => Object::Name(b"Identity".to_vec()),
            "Supplement" => 0i64,
        },
        "FontDescriptor" => Object::Reference(descriptor_id),
        "DW" => 1000i64,
        "CIDToGIDMap" => "Identity",
    });

    let to_unicode_id = doc.add_object(build_to_unicode(font));

    Ok(doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type0",
        "BaseFont" => Object::Name(font.base_name.as_bytes().to_vec()),
        "Encoding" => "Identity-H",
        "DescendantFonts" => vec![Object::Reference(cid_font_id)],
        "ToUnicode" => Object::Reference(to_unicode_id),
    }))
}

/// Registers an already-built font object in the page resources under `alias`.
pub fn attach_font_to_page(
    doc: &mut Document,
    page_id: lopdf::ObjectId,
    alias: &[u8],
    font_id: lopdf::ObjectId,
) -> Result<()> {
    let resources_ref = doc
        .get_dictionary(page_id)
        .and_then(|p| p.get(b"Resources").and_then(Object::as_reference))
        .ok();
    if let Some(res_id) = resources_ref {
        let res_dict = doc.get_dictionary_mut(res_id)?;
        if !res_dict.has(b"Font") {
            res_dict.set("Font", lopdf::Dictionary::new());
        }
        if let Ok(Object::Dictionary(font_map)) = res_dict.get_mut(b"Font") {
            font_map.set(alias.to_vec(), Object::Reference(font_id));
        }
        return Ok(());
    }

    // Inline (non-indirect) resources: put the font dictionary directly on the page.
    let page_dict = doc.get_dictionary_mut(page_id)?;
    let mut inline = match page_dict.get(b"Resources") {
        Ok(Object::Dictionary(existing)) => existing.clone(),
        _ => lopdf::Dictionary::new(),
    };
    if !inline.has(b"Font") {
        inline.set("Font", lopdf::Dictionary::new());
    }
    if let Ok(Object::Dictionary(font_map)) = inline.get_mut(b"Font") {
        font_map.set(alias.to_vec(), Object::Reference(font_id));
    }
    page_dict.set("Resources", inline);
    Ok(())
}

/// Builds a `/ToUnicode` CMap mapping subset glyph ids back to Unicode.
fn build_to_unicode(font: &CjkFont) -> Stream {
    let mut body = String::new();
    body.push_str("/CIDInit /ProcSet findresource begin\n");
    body.push_str("12 dict begin\nbegincmap\n");
    body.push_str("/CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n");
    body.push_str("/CMapName /Adobe-Identity-UCS def\n/CMapType 2 def\n");
    body.push_str("1 begincodespacerange\n<0000> <FFFF>\nendcodespacerange\n");
    let entries: Vec<(u16, Vec<u16>)> = font
        .char_to_gid
        .iter()
        .map(|(ch, gid)| (*gid, utf16_pairs(*ch)))
        .collect();
    for chunk in entries.chunks(100) {
        body.push_str(&format!("{} beginbfchar\n", chunk.len()));
        for (gid, units) in chunk {
            let target: String = units.iter().map(|u| format!("{u:04X}")).collect();
            body.push_str(&format!("<{gid:04X}> <{target}>\n"));
        }
        body.push_str("endbfchar\n");
    }
    body.push_str("endcmap\nCMapName currentdict /CMap defineresource pop\nend\nend\n");
    Stream::new(dictionary! {}, body.into_bytes())
}

/// Finds, subsets, and embeds a CJK font covering `texts`, registering it on `page_id` under `alias`.
///
/// Returns `true` when a CJK font was embedded, `false` when the text needs no CJK coverage.
pub fn ensure_cjk_font(
    doc: &mut Document,
    page_id: lopdf::ObjectId,
    alias: &[u8],
    texts: &[&str],
) -> Result<bool> {
    if !texts.iter().any(|t| text_needs_cjk(t)) {
        return Ok(false);
    }
    let Some((font_path, face_index)) = find_cjk_font() else {
        return Err(PdfError::InvalidInput(
            "text needs a CJK font but no system CJK font was found (looked for simhei.ttf, msyh.ttc, simsun.ttc)"
                .to_string(),
        ));
    };
    let prepared = prepare_cjk_subset(&font_path, face_index, texts)?;
    let font_id = build_cjk_font_objects(doc, &prepared)?;
    attach_font_to_page(doc, page_id, alias, font_id)?;
    Ok(true)
}
