//! Conversions between PDF and other formats: text extraction to a file, text to PDF, and page rendering.

use std::path::Path;

use lopdf::content::{Content, Operation};
use lopdf::{Document, Object, Stream, dictionary};

use crate::error::{PdfError, Result};
use crate::fonts::{self, CjkFont};
use crate::helpers::{encode_pdf_text, load_document, page_media_box, pdf_winansi_or_ascii};
use crate::inspect::extract_text_by_pages;
use crate::types::PageSelection;

/// Writes the extracted text of the selected pages to `output`, one page per block separated by a form feed.
pub fn pdf_to_text_file(
    input: &Path,
    password: Option<&str>,
    selection: &PageSelection,
    output: &Path,
) -> Result<usize> {
    let doc = load_document(input, password)?;
    let pages = extract_text_by_pages(&doc, selection)?;
    let mut out = String::new();
    for (idx, page) in pages.iter().enumerate() {
        if idx > 0 {
            out.push('\x0C');
            out.push('\n');
        }
        out.push_str(&page.text);
    }
    std::fs::write(output, out)
        .map_err(|err| PdfError::InvalidInput(format!("cannot write text file: {err}")))?;
    Ok(pages.len())
}

/// Settings for [`text_to_pdf`].
#[derive(Debug, Clone)]
pub struct TextToPdfSpec {
    /// Font size in points.
    pub font_size: f32,
    /// Line height in points.
    pub line_height: f32,
    /// Page size `[width, height]` in points. Defaults to A4.
    pub page_size: [f32; 2],
    /// Margin in points on every side.
    pub margin: f32,
    pub title: Option<String>,
}

impl Default for TextToPdfSpec {
    fn default() -> Self {
        Self {
            font_size: 11.0,
            line_height: 16.0,
            page_size: [595.0, 842.0],
            margin: 56.0,
            title: None,
        }
    }
}

/// Builds a PDF from plain text. Non-WinAnsi characters are replaced so the built-in Helvetica font can
/// render every glyph. Returns the document and the number of pages produced.
pub fn text_to_pdf(text: &str, spec: &TextToPdfSpec) -> Result<(Document, usize)> {
    if spec.font_size <= 0.0 || spec.line_height <= 0.0 {
        return Err(PdfError::InvalidInput(
            "font size and line height must be positive".to_string(),
        ));
    }
    let [page_w, page_h] = spec.page_size;
    let usable_w = page_w - 2.0 * spec.margin;
    let usable_h = page_h - 2.0 * spec.margin;
    if usable_w <= 0.0 || usable_h <= 0.0 {
        return Err(PdfError::InvalidInput(
            "margin leaves no room on the page".to_string(),
        ));
    }
    // Helvetica average advance is roughly 0.5 em, CJK ideographs are full-width; wrap conservatively.
    let width_em = |ch: char| if (ch as u32) > 0x2E7F { 1.0 } else { 0.5 };
    let mut wrapped: Vec<String> = Vec::new();
    for paragraph in text.lines() {
        let trimmed: String = paragraph.chars().filter(|c| *c != '\r').collect();
        if trimmed.is_empty() {
            wrapped.push(String::new());
            continue;
        }
        let mut current = String::new();
        let mut current_width = 0.0f32;
        for word in trimmed.split(' ') {
            let word_width: f32 = word.chars().map(width_em).sum();
            let space_width = if current.is_empty() { 0.0 } else { width_em(' ') };
            if current_width + space_width + word_width > usable_w / spec.font_size && !current.is_empty() {
                wrapped.push(std::mem::take(&mut current));
                current_width = 0.0;
            }
            if !current.is_empty() {
                current.push(' ');
                current_width += space_width;
            }
            current.push_str(word);
            current_width += word_width;
        }
        wrapped.push(current);
    }

    let lines = wrapped;
    let lines_per_page = ((usable_h / spec.line_height) as usize).max(1);

    let mut pages: Vec<Vec<String>> = Vec::new();
    let mut current: Vec<String> = Vec::new();
    for line in lines {
        if current.len() == lines_per_page {
            pages.push(std::mem::take(&mut current));
        }
        current.push(line);
    }
    if !current.is_empty() || pages.is_empty() {
        pages.push(current);
    }

    let mut doc = Document::with_version("1.5");
    let pages_id = doc.new_object_id();
    let needs_cjk = fonts::text_needs_cjk(text);
    let cjk: Option<CjkFont> = if needs_cjk {
        let Some((path, face)) = fonts::find_cjk_font() else {
            return Err(PdfError::InvalidInput(
                "text contains CJK characters but no system CJK font was found".to_string(),
            ));
        };
        Some(fonts::prepare_cjk_subset(&path, face, &[text])?)
    } else {
        None
    };
    let font_id = if let Some(font) = &cjk {
        fonts::build_cjk_font_objects(&mut doc, font)?
    } else {
        doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica",
            "Encoding" => "WinAnsiEncoding",
        })
    };
    let resources_id = doc.add_object(dictionary! {
        "Font" => dictionary! { "F1" => font_id },
    });

    let mut kids = Vec::with_capacity(pages.len());
    for page_lines in &pages {
        let mut ops = vec![
            Operation::new("BT", vec![]),
            Operation::new("Tf", vec![Object::Name(b"F1".to_vec()), spec.font_size.into()]),
            Operation::new("TL", vec![spec.line_height.into()]),
            Operation::new("Td", vec![spec.margin.into(), (page_h - spec.margin - spec.font_size).into()]),
        ];
        for (idx, line) in page_lines.iter().enumerate() {
            if idx > 0 {
                ops.push(Operation::new("T*", vec![]));
            }
            if !line.is_empty() {
                let encoded = match &cjk {
                    Some(font) => fonts::encode_cid_text(line, font),
                    None => pdf_winansi_or_ascii(line),
                };
                ops.push(Operation::new("Tj", vec![Object::string_literal(encoded)]));
            }
        }
        ops.push(Operation::new("ET", vec![]));
        let content = Content { operations: ops };
        let content_id = doc.add_object(Stream::new(dictionary! {}, content.encode()?));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "Contents" => content_id,
            "Resources" => resources_id,
            "MediaBox" => vec![0.0.into(), 0.0.into(), page_w.into(), page_h.into()],
        });
        kids.push(Object::Reference(page_id));
    }

    let pages_dict = dictionary! {
        "Type" => "Pages",
        "Kids" => kids,
        "Count" => pages.len() as i64,
    };
    doc.objects.insert(pages_id, Object::Dictionary(pages_dict));
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    if let Some(title) = &spec.title {
        let info_id = doc.add_object(dictionary! {
            "Title" => encode_pdf_text(title),
        });
        doc.trailer.set("Info", Object::Reference(info_id));
    }
    doc.trailer.set("Root", Object::Reference(catalog_id));
    if cjk.is_some() {
        // The shared resources object is referenced by every page; register the CID font once.
        if let Ok(Object::Dictionary(res)) = doc.get_object_mut(resources_id) {
            if let Ok(Object::Dictionary(font_map)) = res.get_mut(b"Font") {
                font_map.set(b"F1".to_vec(), Object::Reference(font_id));
            }
        }
    }
    let page_count = pages.len();
    Ok((doc, page_count))
}

/// Output format for rendered pages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageFormat {
    Png,
}

/// Render settings for [`pdf_to_images`].
#[derive(Debug, Clone)]
pub struct RenderSpec {
    /// Scale factor applied to page dimensions. `2.0` approximates 144 DPI.
    pub scale: f32,
    pub format: ImageFormat,
}

impl Default for RenderSpec {
    fn default() -> Self {
        Self {
            scale: 2.0,
            format: ImageFormat::Png,
        }
    }
}

/// Renders the selected pages to image files named `{prefix}-{page}.{ext}` in `output_dir`.
///
/// Rendering uses the pure-Rust `hayro` engine on the raw bytes. Encrypted files must be decrypted first;
/// pass the decrypted bytes.
pub fn pdf_bytes_to_images(
    pdf_bytes: &[u8],
    selection: &PageSelection,
    output_dir: &Path,
    prefix: &str,
    spec: &RenderSpec,
) -> Result<Vec<std::path::PathBuf>> {
    use hayro::hayro_interpret::InterpreterSettings;
    use hayro::hayro_syntax::Pdf;
    use hayro::vello_cpu::color::palette::css::WHITE;
    use hayro::{PixmapSettings, RenderCache, RenderSettings, render};

    let pdf = Pdf::new(pdf_bytes.to_vec()).map_err(|_| {
        PdfError::InvalidInput("renderer could not parse the PDF".to_string())
    })?;
    let all_pages = pdf.pages();
    let total = all_pages.len() as u32;
    let wanted = selection.resolve(total)?;
    std::fs::create_dir_all(output_dir)
        .map_err(|err| PdfError::InvalidInput(format!("cannot create output directory: {err}")))?;

    let cache = RenderCache::new();
    let interpreter = InterpreterSettings::default();
    let render_settings = RenderSettings::default();
    let pixmap_settings = PixmapSettings {
        x_scale: spec.scale,
        y_scale: spec.scale,
        bg_color: WHITE,
    };
    let mut written = Vec::new();
    for page_number in wanted {
        let page = all_pages
            .get((page_number - 1) as usize)
            .ok_or(PdfError::PageOutOfBounds { page: page_number, total })?;
        let pixmap = render(
            page,
            &cache,
            &interpreter,
            &render_settings,
            &pixmap_settings,
        );
        let ext = match spec.format {
            ImageFormat::Png => "png",
        };
        let path = output_dir.join(format!("{prefix}-{page_number}.{ext}"));
        let png = pixmap
            .into_png()
            .map_err(|err| PdfError::InvalidInput(format!("PNG encoding failed: {err}")))?;
        std::fs::write(&path, png)
            .map_err(|err| PdfError::InvalidInput(format!("cannot write image: {err}")))?;
        written.push(path);
    }
    Ok(written)
}

/// Renders selected pages of a file. Encrypted files are decrypted in memory before rendering.
pub fn pdf_to_images(
    input: &Path,
    password: Option<&str>,
    selection: &PageSelection,
    output_dir: &Path,
    prefix: &str,
    spec: &RenderSpec,
) -> Result<Vec<std::path::PathBuf>> {
    use crate::helpers::document_to_bytes;
    use crate::security::decrypt_mem;

    let raw = std::fs::read(input)
        .map_err(|err| PdfError::InvalidInput(format!("cannot read {input:?}: {err}")))?;
    let head = String::from_utf8_lossy(&raw[..raw.len().min(1024)]);
    let encrypted_marker = head.contains("/Encrypt");
    let bytes = if encrypted_marker {
        let secret = password.unwrap_or("");
        let mut doc = decrypt_mem(&raw, secret)?;
        document_to_bytes(&mut doc)?
    } else {
        raw
    };
    pdf_bytes_to_images(&bytes, selection, output_dir, prefix, spec)
}

/// Returns the media box of a page in points. Helper for callers that need page dimensions without loading
/// lopdf directly.
pub fn page_size_of(input: &Path, password: Option<&str>, page_number: u32) -> Result<[f32; 4]> {
    let doc = load_document(input, password)?;
    let page_id = doc
        .get_pages()
        .get(&page_number)
        .copied()
        .ok_or(PdfError::PageOutOfBounds {
            page: page_number,
            total: doc.get_pages().len() as u32,
        })?;
    let box_ = page_media_box(&doc, page_id);
    Ok([
        box_.llx as f32,
        box_.lly as f32,
        box_.urx as f32,
        box_.ury as f32,
    ])
}
