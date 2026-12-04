use std::collections::BTreeMap;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand, ValueEnum};
use pdf_core::compare::compare_documents;
use pdf_core::edit::{RegionEdit, SwapFont, TextStyle, PathStyle, apply_redactions_deep, move_paths_in_regions, replace_font_in_regions, style_paths_in_regions, style_text_in_regions};
use pdf_core::forms_annots::{
    add_highlight_annotation, add_text_note_annotation, apply_redactions, fill_form_fields,
    flatten_form_fields, list_annotations, list_form_fields, remove_annotations,
};
use pdf_core::helpers::{load_document, save_document};
use pdf_core::images::{ImageSelector, images_to_pdf, replace_image, set_image_opacity};
use pdf_core::inspect::{
    add_attachment, add_bookmark, extract_attachments, extract_images, extract_text_by_pages,
    inspect_document, list_attachments, list_bookmarks, list_images, remove_bookmarks,
    replace_text_on_pages, search_text,
};
use pdf_core::merge_split::{merge_documents, split_document};
use pdf_core::optimize::optimize_document;
use pdf_core::overlay::{
    apply_background, apply_header_footer, apply_watermark, list_watermarks, remove_watermarks,
    update_watermark,
};
use pdf_core::pages::{
    crop_pages, delete_pages, extract_pages, insert_blank_page, nup_combine, reorder_pages,
    resize_pages, reverse_pages, rotate_pages,
};
use pdf_core::security::{
    decrypt_file, encrypt_document, inspect_security_file, sanitize_document,
};
use pdf_core::{
    EncryptAlgorithm, EncryptSpec, HeaderFooterSpec, ImagePagePreset, MergeOptions,
    OptimizeOptions, PageBox, PageSelection, PdfError, PermissionFlags, Result, RotationAngle,
    SanitizeOptions, SplitStrategy, WatermarkSpec,
};
use serde::Serialize;

#[derive(Parser)]
#[command(name = "pdftool", version, about = "High-performance Rust PDF toolkit")]
struct Cli {
    #[arg(long, global = true, help = "Emit machine-readable JSON output")]
    json: bool,

    #[arg(long, global = true, help = "Password if the input PDF is encrypted")]
    password: Option<String>,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Inspect metadata, pages, security, bookmarks, attachments, and forms
    Inspect { input: PathBuf },

    /// Extract or search text across pages
    Text {
        input: PathBuf,
        #[arg(long, default_value = "all")]
        pages: String,
        #[arg(long)]
        search: Option<String>,
        #[arg(long)]
        case_sensitive: bool,
    },

    /// Replace matching text in page content streams
    ReplaceText {
        input: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
        #[arg(long)]
        find: String,
        #[arg(long)]
        replace: String,
        #[arg(long, default_value = "all")]
        pages: String,
    },

    /// Merge multiple PDFs into one document
    Merge {
        #[arg(required = true)]
        inputs: Vec<PathBuf>,
        #[arg(short, long)]
        output: PathBuf,
        #[arg(long)]
        no_bookmarks: bool,
        #[arg(long)]
        pad_odd: bool,
        #[arg(long)]
        title: Option<String>,
    },

    /// Split a PDF into multiple files
    Split {
        input: PathBuf,
        #[arg(short, long)]
        out_dir: PathBuf,
        #[arg(long, value_enum, default_value_t = SplitModeArg::Each)]
        mode: SplitModeArg,
        #[arg(long, default_value_t = 1)]
        every: u32,
        #[arg(long, value_delimiter = ';')]
        ranges: Vec<String>,
    },

    /// Organize pages (rotate, delete, extract, reorder, reverse, crop, resize, n-up)
    Pages {
        #[command(subcommand)]
        action: PageAction,
    },

    /// Manage text watermarks added by pdftool (add, list, remove, update)
    Watermark {
        #[command(subcommand)]
        action: WatermarkAction,
    },

    /// Add headers and footers with {page} and {total} placeholders
    HeaderFooter {
        input: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
        #[arg(long)]
        header_left: Option<String>,
        #[arg(long)]
        header_center: Option<String>,
        #[arg(long)]
        header_right: Option<String>,
        #[arg(long)]
        footer_left: Option<String>,
        #[arg(long)]
        footer_center: Option<String>,
        #[arg(long)]
        footer_right: Option<String>,
        #[arg(long, default_value_t = 10.0)]
        font_size: f32,
        #[arg(long, default_value_t = 28.0)]
        margin: f32,
        #[arg(long, default_value = "0.2,0.2,0.2")]
        color: String,
        #[arg(long, default_value = "all")]
        pages: String,
    },

    /// Add solid background color behind pages
    Background {
        input: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
        #[arg(long)]
        color: String,
        #[arg(long, default_value = "all")]
        pages: String,
    },

    /// Manage outlines / bookmarks
    Bookmarks {
        #[command(subcommand)]
        action: BookmarkAction,
    },

    /// Manage embedded file attachments
    Attachments {
        #[command(subcommand)]
        action: AttachmentAction,
    },

    /// Inspect, extract, or convert images to PDF
    Images {
        #[command(subcommand)]
        action: ImageAction,
    },

    /// Inspect, fill, import/export, or flatten AcroForm fields
    Forms {
        #[command(subcommand)]
        action: FormAction,
    },

    /// Inspect, add, or remove page annotations
    Annotations {
        #[command(subcommand)]
        action: AnnotationAction,
    },

    /// Restyle text or vector paths inside a page region
    Edit {
        #[command(subcommand)]
        action: EditAction,
    },

    /// Inspect, encrypt, or decrypt a PDF
    Security {
        #[command(subcommand)]
        action: SecurityAction,
    },

    /// Remove metadata, annotations, JavaScript, attachments, outlines, thumbnails
    Sanitize {
        input: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
        #[arg(long)]
        keep_metadata: bool,
        #[arg(long)]
        keep_annotations: bool,
        #[arg(long)]
        keep_js: bool,
        #[arg(long)]
        keep_attachments: bool,
        #[arg(long)]
        keep_outlines: bool,
        #[arg(long)]
        keep_thumbnails: bool,
    },

    /// Optimize and compress PDF streams, prune unused objects, renumber
    Optimize {
        input: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
        #[arg(long)]
        linearize: bool,
        #[arg(long)]
        no_obj_streams: bool,
    },

    /// Compare two PDFs (pages, text, metadata, security, bookmarks)
    Compare { left: PathBuf, right: PathBuf },
}

#[derive(Clone, Copy, ValueEnum)]
enum SplitModeArg {
    Each,
    Every,
    Ranges,
    Bookmarks,
}

#[derive(Clone, Copy, ValueEnum)]
enum PageSizeArg {
    A4,
    Letter,
}

impl PageSizeArg {
    fn to_box(self) -> PageBox {
        match self {
            Self::A4 => PageBox::a4(),
            Self::Letter => PageBox::letter(),
        }
    }
}

#[derive(Clone, Copy, ValueEnum)]
enum ImagePresetArg {
    Fit,
    A4,
    Letter,
}

impl ImagePresetArg {
    fn to_preset(self) -> ImagePagePreset {
        match self {
            Self::Fit => ImagePagePreset::FitImage,
            Self::A4 => ImagePagePreset::A4,
            Self::Letter => ImagePagePreset::Letter,
        }
    }
}

#[derive(Clone, Copy, ValueEnum)]
enum EncryptAlgoArg {
    Rc4,
    Aes128,
    Aes256,
}

#[derive(Subcommand)]
enum PageAction {
    Rotate {
        input: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
        #[arg(long, allow_hyphen_values = true)]
        angle: i32,
        #[arg(long, default_value = "all")]
        pages: String,
        #[arg(long)]
        absolute: bool,
    },
    Delete {
        input: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
        #[arg(long)]
        pages: String,
    },
    Extract {
        input: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
        #[arg(long)]
        pages: String,
    },
    Reorder {
        input: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
        #[arg(long)]
        order: String,
    },
    Reverse {
        input: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
    },
    InsertBlank {
        input: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
        #[arg(long)]
        after: Option<u32>,
        #[arg(long, value_enum, default_value_t = PageSizeArg::A4)]
        size: PageSizeArg,
    },
    Crop {
        input: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
        #[arg(long, help = "llx,lly,urx,ury")]
        r#box: String,
        #[arg(long, default_value = "all")]
        pages: String,
    },
    Resize {
        input: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
        #[arg(long, help = "a4, letter, or W,H")]
        size: String,
        #[arg(long, default_value = "all")]
        pages: String,
    },
    Nup {
        input: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
        #[arg(long, default_value_t = 2)]
        cols: u32,
        #[arg(long, default_value_t = 1)]
        rows: u32,
        #[arg(long, value_enum, default_value_t = PageSizeArg::A4)]
        sheet: PageSizeArg,
    },
}

#[derive(Subcommand)]
enum BookmarkAction {
    List { input: PathBuf },
    Add {
        input: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
        #[arg(long)]
        title: String,
        #[arg(long)]
        page: u32,
    },
    Clear {
        input: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
    },
}

#[derive(Subcommand)]
enum AttachmentAction {
    List { input: PathBuf },
    Add {
        input: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
        #[arg(long)]
        file: PathBuf,
    },
    Extract {
        input: PathBuf,
        #[arg(short, long)]
        out_dir: PathBuf,
    },
}

#[derive(Subcommand)]
enum ImageAction {
    List {
        input: PathBuf,
        #[arg(long, default_value = "all")]
        pages: String,
    },
    Extract {
        input: PathBuf,
        #[arg(short, long)]
        out_dir: PathBuf,
        #[arg(long, default_value = "all")]
        pages: String,
    },
    ToPdf {
        #[arg(required = true)]
        images: Vec<PathBuf>,
        #[arg(short, long)]
        output: PathBuf,
        #[arg(long, value_enum, default_value_t = ImagePresetArg::Fit)]
        preset: ImagePresetArg,
    },
    /// Replace an embedded page image in place (keeps the XObject resource name)
    Replace {
        input: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
        /// 1-based page containing the image
        #[arg(long)]
        page: u32,
        /// XObject resource name, as shown by "images list --json" (e.g. Im1)
        #[arg(long)]
        name: Option<String>,
        /// 0-based index into the "images list" entries for --page
        #[arg(long)]
        index: Option<usize>,
        /// Replacement image file (JPEG is embedded as-is, others are re-encoded)
        #[arg(long)]
        image: PathBuf,
    },
    /// Set a uniform opacity for an embedded image via a gray soft mask (/SMask)
    SetOpacity {
        input: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
        /// 1-based page containing the image
        #[arg(long)]
        page: u32,
        /// XObject resource name, as shown by "images list --json" (e.g. Im1)
        #[arg(long)]
        name: Option<String>,
        /// Object id of the image stream, as shown by "images list --json" (e.g. 12 or 12:0)
        #[arg(long)]
        object_id: Option<String>,
        /// Uniform opacity 0.0-1.0 (clamped; 1.0 = fully opaque)
        #[arg(long)]
        opacity: f32,
    },
}

#[derive(Subcommand)]
enum FormAction {
    List { input: PathBuf },
    Export {
        input: PathBuf,
        #[arg(short, long)]
        output: Option<PathBuf>,
    },
    Fill {
        input: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
        #[arg(long = "set", value_name = "KEY=VAL")]
        entries: Vec<String>,
        #[arg(long)]
        data_json: Option<PathBuf>,
    },
    Flatten {
        input: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
    },
}

#[derive(Subcommand)]
enum AnnotationAction {
    List {
        input: PathBuf,
        #[arg(long, default_value = "all")]
        pages: String,
    },
    AddNote {
        input: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
        #[arg(long)]
        page: u32,
        #[arg(long, default_value = "72,700,120,740")]
        rect: String,
        #[arg(long)]
        contents: String,
        #[arg(long)]
        author: Option<String>,
    },
    AddHighlight {
        input: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
        #[arg(long)]
        page: u32,
        #[arg(long)]
        rect: String,
        #[arg(long, default_value = "1.0,0.95,0.2")]
        color: String,
        #[arg(long)]
        contents: Option<String>,
    },
    Clear {
        input: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
        #[arg(long, default_value = "all")]
        pages: String,
    },
    /// Apply pending Redact annotations: paint an opaque box over each rectangle
    ApplyRedactions {
        input: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
        /// Also truly delete the text under each box from the content stream (not just paint over it)
        #[arg(long)]
        deep: bool,
    },
}

#[derive(Subcommand)]
enum EditAction {
    /// Restyle text inside a region: font size, fill color, fake bold
    TextStyle {
        input: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
        #[arg(long)]
        page: u32,
        /// Region as llx,lly,urx,ury in points
        #[arg(long)]
        rect: String,
        /// New font size (keeps the current font)
        #[arg(long)]
        font_size: Option<f32>,
        /// New fill color as r,g,b (components 0.0-1.0)
        #[arg(long)]
        color: Option<String>,
        /// Fake a bold weight with render mode 2 and a matching stroke color
        #[arg(long)]
        fake_bold: bool,
    },
    /// Restyle vector paths inside a region: stroke color, fill color, line width
    PathStyle {
        input: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
        #[arg(long)]
        page: u32,
        /// Region as llx,lly,urx,ury in points
        #[arg(long)]
        rect: String,
        /// New stroke color as r,g,b (components 0.0-1.0)
        #[arg(long)]
        stroke: Option<String>,
        /// New fill color as r,g,b (components 0.0-1.0)
        #[arg(long)]
        fill: Option<String>,
        /// New stroke line width in points
        #[arg(long)]
        width: Option<f32>,
    },
    /// Translate vector paths inside a region by a delta (dx, dy)
    MovePaths {
        input: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
        #[arg(long)]
        page: u32,
        /// Region as llx,lly,urx,ury in points
        #[arg(long)]
        rect: String,
        /// Horizontal shift in points (negative moves left)
        #[arg(long, allow_negative_numbers = true)]
        dx: f32,
        /// Vertical shift in points (negative moves down)
        #[arg(long, allow_negative_numbers = true)]
        dy: f32,
    },
    /// Swap the font of decodable text inside a region (Helvetica family or embedded CJK subset)
    FontSwap {
        input: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
        #[arg(long)]
        page: u32,
        /// Region as llx,lly,urx,ury in points
        #[arg(long)]
        rect: String,
        /// Target font: helvetica | helvetica-bold | helvetica-oblique | cjk
        #[arg(long)]
        font: String,
        /// New font size (keeps each operator's current size by default)
        #[arg(long)]
        font_size: Option<f32>,
    },
}

#[derive(Subcommand)]
enum WatermarkAction {
    /// Add a diagonal text watermark (marked with a GS_WM ExtGState so it can be managed later)
    Add {
        input: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
        #[arg(long)]
        text: String,
        #[arg(long, default_value_t = 48.0)]
        font_size: f32,
        #[arg(long, default_value_t = 0.25)]
        opacity: f32,
        #[arg(long, default_value_t = 45.0)]
        angle: f32,
        #[arg(long, default_value = "0.5,0.5,0.5")]
        color: String,
        #[arg(long, default_value = "all")]
        pages: String,
    },
    /// List watermarks pdftool itself added (third-party watermarks are not recognized)
    List {
        input: PathBuf,
        #[arg(long, default_value = "all")]
        pages: String,
    },
    /// Remove watermarks pdftool itself added (unused fonts/ExtGState stay until optimize)
    Remove {
        input: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
        #[arg(long, default_value = "all")]
        pages: String,
    },
    /// Replace watermarks pdftool itself added: remove the old blocks, then add the new text
    Update {
        input: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
        #[arg(long)]
        text: String,
        #[arg(long, default_value_t = 48.0)]
        font_size: f32,
        #[arg(long, default_value_t = 0.25)]
        opacity: f32,
        #[arg(long, default_value_t = 45.0)]
        angle: f32,
        #[arg(long, default_value = "0.5,0.5,0.5")]
        color: String,
        #[arg(long, default_value = "all")]
        pages: String,
    },
}

#[derive(Subcommand)]
enum SecurityAction {
    Inspect { input: PathBuf },
    Encrypt {
        input: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
        #[arg(long)]
        user_password: String,
        #[arg(long, default_value = "")]
        owner_password: String,
        #[arg(long, value_enum, default_value_t = EncryptAlgoArg::Aes256)]
        algorithm: EncryptAlgoArg,
        #[command(flatten)]
        perms: PermissionArgs,
    },
    Decrypt {
        input: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
        #[arg(long)]
        decrypt_password: Option<String>,
    },
}

#[derive(Args)]
struct PermissionArgs {
    #[arg(long)]
    read_only: bool,
    #[arg(long)]
    no_print: bool,
    #[arg(long)]
    no_copy: bool,
    #[arg(long)]
    no_modify: bool,
    #[arg(long)]
    no_annotate: bool,
}

#[derive(Serialize)]
struct ActionSummary {
    status: &'static str,
    message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    output: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    count: Option<usize>,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

fn emit<T: Serialize>(json_mode: bool, value: &T, human: impl FnOnce(&T) -> String) -> Result<()> {
    if json_mode {
        println!("{}", serde_json::to_string_pretty(value)?);
    } else {
        println!("{}", human(value));
    }
    Ok(())
}

fn run(cli: Cli) -> Result<()> {
    let pw = cli.password.as_deref();
    let json = cli.json;

    match cli.command {
        Commands::Inspect { input } => {
            let doc = load_document(&input, pw)?;
            let report = inspect_document(&doc);
            emit(json, &report, |r| {
                format!(
                    "PDF {} | pages: {} | objects: {} | encrypted: {} | bookmarks: {} | attachments: {} | form fields: {}",
                    r.pdf_version,
                    r.page_count,
                    r.object_count,
                    r.security.encrypted,
                    r.bookmark_count,
                    r.attachment_count,
                    r.form_field_count
                )
            })
        }
        Commands::Text {
            input,
            pages,
            search,
            case_sensitive,
        } => {
            let doc = load_document(&input, pw)?;
            let sel: PageSelection = pages.parse()?;
            if let Some(q) = search {
                let matches = search_text(&doc, &q, case_sensitive, &sel)?;
                emit(json, &matches, |ms| {
                    if ms.is_empty() {
                        "No matches found.".to_string()
                    } else {
                        ms.iter()
                            .map(|m| format!("p.{} L{}: {}", m.page, m.line, m.snippet))
                            .collect::<Vec<_>>()
                            .join("\n")
                    }
                })
            } else {
                let texts = extract_text_by_pages(&doc, &sel)?;
                emit(json, &texts, |ts| {
                    ts.iter()
                        .map(|t| format!("--- Page {} ---\n{}", t.page, t.text.trim_end()))
                        .collect::<Vec<_>>()
                        .join("\n")
                })
            }
        }
        Commands::ReplaceText {
            input,
            output,
            find,
            replace,
            pages,
        } => {
            let mut doc = load_document(&input, pw)?;
            let sel: PageSelection = pages.parse()?;
            let count = replace_text_on_pages(&mut doc, &find, &replace, &sel)?;
            save_document(&mut doc, &output)?;
            emit(
                json,
                &ActionSummary {
                    status: "ok",
                    message: format!("Replaced {count} occurrence(s)"),
                    output: Some(output.display().to_string()),
                    count: Some(count),
                },
                |s| s.message.clone(),
            )
        }
        Commands::Merge {
            inputs,
            output,
            no_bookmarks,
            pad_odd,
            title,
        } => {
            let mut docs = Vec::with_capacity(inputs.len());
            for p in &inputs {
                docs.push(load_document(p, pw)?);
            }
            let opts = MergeOptions {
                preserve_bookmarks: !no_bookmarks,
                pad_odd_pages: pad_odd,
                title,
            };
            let mut merged = merge_documents(&docs, &opts)?;
            let pages = merged.get_pages().len();
            save_document(&mut merged, &output)?;
            emit(
                json,
                &ActionSummary {
                    status: "ok",
                    message: format!("Merged {} file(s) into {pages} page(s)", inputs.len()),
                    output: Some(output.display().to_string()),
                    count: Some(pages),
                },
                |s| s.message.clone(),
            )
        }
        Commands::Split {
            input,
            out_dir,
            mode,
            every,
            ranges,
        } => {
            let doc = load_document(&input, pw)?;
            let strategy = match mode {
                SplitModeArg::Each => SplitStrategy::EachPage,
                SplitModeArg::Every => {
                    let n = NonZeroU32::new(every).ok_or_else(|| {
                        PdfError::InvalidInput("--every must be >= 1".to_string())
                    })?;
                    SplitStrategy::EveryNPages(n)
                }
                SplitModeArg::Ranges => {
                    let parsed: Result<Vec<PageSelection>> =
                        ranges.iter().map(|r| r.parse()).collect();
                    SplitStrategy::Ranges(parsed?)
                }
                SplitModeArg::Bookmarks => SplitStrategy::TopLevelBookmarks,
            };
            let parts = split_document(&doc, &strategy)?;
            std::fs::create_dir_all(&out_dir)?;
            let mut files = Vec::with_capacity(parts.len());
            for (name, mut part_doc) in parts {
                let target = out_dir.join(&name);
                save_document(&mut part_doc, &target)?;
                files.push(target.display().to_string());
            }
            emit(json, &files, |fs| {
                format!("Created {} file(s):\n{}", fs.len(), fs.join("\n"))
            })
        }
        Commands::Pages { action } => run_pages(action, pw, json),
        Commands::Watermark { action } => match action {
            WatermarkAction::Add {
                input,
                output,
                text,
                font_size,
                opacity,
                angle,
                color,
                pages,
            } => {
                let mut doc = load_document(&input, pw)?;
                let spec = WatermarkSpec {
                    text,
                    font_size,
                    opacity,
                    angle_deg: angle,
                    color_rgb: parse_rgb(&color)?,
                    pages: pages.parse()?,
                };
                let count = apply_watermark(&mut doc, &spec)?;
                save_document(&mut doc, &output)?;
                emit(
                    json,
                    &ActionSummary {
                        status: "ok",
                        message: format!("Applied watermark to {count} page(s)"),
                        output: Some(output.display().to_string()),
                        count: Some(count),
                    },
                    |s| s.message.clone(),
                )
            }
            WatermarkAction::List { input, pages } => {
                let doc = load_document(&input, pw)?;
                let sel: PageSelection = pages.parse()?;
                let watermarks = list_watermarks(&doc, &sel)?;
                emit(json, &watermarks, |list| {
                    if list.is_empty() {
                        "No pdftool watermarks found.".to_string()
                    } else {
                        list.iter()
                            .map(|w| format!("page {}: {}", w.page, w.text.as_deref().unwrap_or("<not decodable>")))
                            .collect::<Vec<_>>()
                            .join("\n")
                    }
                })
            }
            WatermarkAction::Remove { input, output, pages } => {
                let mut doc = load_document(&input, pw)?;
                let sel: PageSelection = pages.parse()?;
                let count = remove_watermarks(&mut doc, &sel)?;
                save_document(&mut doc, &output)?;
                emit(
                    json,
                    &ActionSummary {
                        status: "ok",
                        message: format!("Removed {count} watermark block(s)"),
                        output: Some(output.display().to_string()),
                        count: Some(count),
                    },
                    |s| s.message.clone(),
                )
            }
            WatermarkAction::Update {
                input,
                output,
                text,
                font_size,
                opacity,
                angle,
                color,
                pages,
            } => {
                let mut doc = load_document(&input, pw)?;
                let sel: PageSelection = pages.parse()?;
                let spec = WatermarkSpec {
                    text,
                    font_size,
                    opacity,
                    angle_deg: angle,
                    color_rgb: parse_rgb(&color)?,
                    pages: sel.clone(),
                };
                let count = update_watermark(&mut doc, &sel, &spec)?;
                save_document(&mut doc, &output)?;
                emit(
                    json,
                    &ActionSummary {
                        status: "ok",
                        message: format!("Updated watermark on {count} page(s)"),
                        output: Some(output.display().to_string()),
                        count: Some(count),
                    },
                    |s| s.message.clone(),
                )
            }
        },
        Commands::HeaderFooter {
            input,
            output,
            header_left,
            header_center,
            header_right,
            footer_left,
            footer_center,
            footer_right,
            font_size,
            margin,
            color,
            pages,
        } => {
            let mut doc = load_document(&input, pw)?;
            let spec = HeaderFooterSpec {
                header_left,
                header_center,
                header_right,
                footer_left,
                footer_center,
                footer_right,
                font_size,
                margin,
                color_rgb: parse_rgb(&color)?,
                pages: pages.parse()?,
            };
            let count = apply_header_footer(&mut doc, &spec)?;
            save_document(&mut doc, &output)?;
            emit(
                json,
                &ActionSummary {
                    status: "ok",
                    message: format!("Applied header/footer to {count} page(s)"),
                    output: Some(output.display().to_string()),
                    count: Some(count),
                },
                |s| s.message.clone(),
            )
        }
        Commands::Background {
            input,
            output,
            color,
            pages,
        } => {
            let mut doc = load_document(&input, pw)?;
            let rgb = parse_rgb(&color)?;
            let sel: PageSelection = pages.parse()?;
            let count = apply_background(&mut doc, rgb, &sel)?;
            save_document(&mut doc, &output)?;
            emit(
                json,
                &ActionSummary {
                    status: "ok",
                    message: format!("Applied background to {count} page(s)"),
                    output: Some(output.display().to_string()),
                    count: Some(count),
                },
                |s| s.message.clone(),
            )
        }
        Commands::Bookmarks { action } => match action {
            BookmarkAction::List { input } => {
                let doc = load_document(&input, pw)?;
                let bms = list_bookmarks(&doc);
                emit(json, &bms, |items| format!("{items:#?}"))
            }
            BookmarkAction::Add {
                input,
                output,
                title,
                page,
            } => {
                let mut doc = load_document(&input, pw)?;
                add_bookmark(&mut doc, &title, page)?;
                save_document(&mut doc, &output)?;
                emit(
                    json,
                    &ActionSummary {
                        status: "ok",
                        message: format!("Added bookmark '{title}' -> page {page}"),
                        output: Some(output.display().to_string()),
                        count: Some(1),
                    },
                    |s| s.message.clone(),
                )
            }
            BookmarkAction::Clear { input, output } => {
                let mut doc = load_document(&input, pw)?;
                remove_bookmarks(&mut doc)?;
                save_document(&mut doc, &output)?;
                emit(
                    json,
                    &ActionSummary {
                        status: "ok",
                        message: "Cleared bookmarks".to_string(),
                        output: Some(output.display().to_string()),
                        count: None,
                    },
                    |s| s.message.clone(),
                )
            }
        },
        Commands::Attachments { action } => match action {
            AttachmentAction::List { input } => {
                let doc = load_document(&input, pw)?;
                let list = list_attachments(&doc);
                emit(json, &list, |items| {
                    items
                        .iter()
                        .map(|a| format!("{} ({} bytes)", a.name, a.size_bytes))
                        .collect::<Vec<_>>()
                        .join("\n")
                })
            }
            AttachmentAction::Add {
                input,
                output,
                file,
            } => {
                let mut doc = load_document(&input, pw)?;
                let bytes = std::fs::read(&file)?;
                let name = file
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("attachment.bin");
                add_attachment(&mut doc, name, &bytes)?;
                save_document(&mut doc, &output)?;
                emit(
                    json,
                    &ActionSummary {
                        status: "ok",
                        message: format!("Attached '{name}' ({} bytes)", bytes.len()),
                        output: Some(output.display().to_string()),
                        count: Some(1),
                    },
                    |s| s.message.clone(),
                )
            }
            AttachmentAction::Extract { input, out_dir } => {
                let doc = load_document(&input, pw)?;
                let extracted = extract_attachments(&doc, &out_dir)?;
                emit(json, &extracted, |items| {
                    format!("Extracted {} attachment(s) to {}", items.len(), out_dir.display())
                })
            }
        },
        Commands::Images { action } => match action {
            ImageAction::List { input, pages } => {
                let doc = load_document(&input, pw)?;
                let sel: PageSelection = pages.parse()?;
                let list = list_images(&doc, &sel)?;
                emit(json, &list, |items| {
                    items
                        .iter()
                        .map(|i| {
                            format!(
                                "p.{} '{}' (obj {:?}): {}x{} ({:?}) {} bytes",
                                i.page, i.name, i.object_id, i.width, i.height, i.filters, i.byte_len
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("\n")
                })
            }
            ImageAction::Extract {
                input,
                out_dir,
                pages,
            } => {
                let doc = load_document(&input, pw)?;
                let sel: PageSelection = pages.parse()?;
                let exported = extract_images(&doc, &sel, &out_dir)?;
                emit(json, &exported, |items| {
                    format!("Exported {} image(s) to {}", items.len(), out_dir.display())
                })
            }
            ImageAction::ToPdf {
                images,
                output,
                preset,
            } => {
                let refs: Vec<&Path> = images.iter().map(|p| p.as_path()).collect();
                let mut doc = images_to_pdf(&refs, preset.to_preset())?;
                save_document(&mut doc, &output)?;
                emit(
                    json,
                    &ActionSummary {
                        status: "ok",
                        message: format!("Created PDF from {} image(s)", images.len()),
                        output: Some(output.display().to_string()),
                        count: Some(images.len()),
                    },
                    |s| s.message.clone(),
                )
            }
            ImageAction::Replace {
                input,
                output,
                page,
                name,
                index,
                image,
            } => {
                let mut doc = load_document(&input, pw)?;
                let selector = match (name, index) {
                    (Some(_), Some(_)) => {
                        return Err(PdfError::InvalidInput(
                            "use either --name or --index, not both".to_string(),
                        ));
                    }
                    (None, None) => {
                        return Err(PdfError::InvalidInput(
                            "one of --name or --index is required to select the image (see: images list)"
                                .to_string(),
                        ));
                    }
                    (Some(n), None) => ImageSelector::Name(n),
                    (None, Some(i)) => {
                        let sel: PageSelection = page.to_string().parse()?;
                        let infos = list_images(&doc, &sel)?;
                        let info = infos.get(i).ok_or_else(|| {
                            PdfError::InvalidInput(format!(
                                "--index {i} out of range: page {page} has {} image(s)",
                                infos.len()
                            ))
                        })?;
                        ImageSelector::ObjectId(info.object_id)
                    }
                };
                let report = replace_image(&mut doc, page, &selector, &image)?;
                save_document(&mut doc, &output)?;
                emit(json, &report, |r| {
                    format!(
                        "Replaced '{}' on page {}: {}x{} -> {}x{} ({}, {}, {} -> {} bytes){}",
                        r.name,
                        r.page,
                        r.old_width,
                        r.old_height,
                        r.new_width,
                        r.new_height,
                        r.filter,
                        r.color_space,
                        r.old_bytes,
                        r.new_bytes,
                        if r.old_object_removed {
                            "; old object pruned"
                        } else {
                            ""
                        }
                    )
                })
            }
            ImageAction::SetOpacity {
                input,
                output,
                page,
                name,
                object_id,
                opacity,
            } => {
                let mut doc = load_document(&input, pw)?;
                let selector = match (name, object_id) {
                    (Some(_), Some(_)) => {
                        return Err(PdfError::InvalidInput(
                            "use either --name or --object-id, not both".to_string(),
                        ));
                    }
                    (None, None) => {
                        return Err(PdfError::InvalidInput(
                            "one of --name or --object-id is required to select the image (see: images list)"
                                .to_string(),
                        ));
                    }
                    (Some(n), None) => ImageSelector::Name(n),
                    (None, Some(raw)) => ImageSelector::ObjectId(parse_object_id(&raw)?),
                };
                set_image_opacity(&mut doc, page, &selector, opacity)?;
                save_document(&mut doc, &output)?;
                emit(
                    json,
                    &ActionSummary {
                        status: "ok",
                        message: format!("Set opacity {opacity} on the selected image of page {page} (opacity is clamped to 0.0-1.0)"),
                        output: Some(output.display().to_string()),
                        count: None,
                    },
                    |s| s.message.clone(),
                )
            }
        },
        Commands::Forms { action } => match action {
            FormAction::List { input } => {
                let doc = load_document(&input, pw)?;
                let fields = list_form_fields(&doc);
                emit(json, &fields, |fs| {
                    fs.iter()
                        .map(|f| format!("{} [{}] = {:?}", f.name, f.field_type, f.value))
                        .collect::<Vec<_>>()
                        .join("\n")
                })
            }
            FormAction::Export { input, output } => {
                let doc = load_document(&input, pw)?;
                let fields = list_form_fields(&doc);
                let map: BTreeMap<String, String> = fields
                    .into_iter()
                    .map(|f| (f.name, f.value.unwrap_or_default()))
                    .collect();
                if let Some(out_path) = output {
                    std::fs::write(&out_path, serde_json::to_string_pretty(&map)?)?;
                }
                emit(json, &map, |m| serde_json::to_string_pretty(m).unwrap_or_default())
            }
            FormAction::Fill {
                input,
                output,
                entries,
                data_json,
            } => {
                let mut doc = load_document(&input, pw)?;
                let mut map = BTreeMap::new();
                if let Some(json_path) = data_json {
                    let raw = std::fs::read_to_string(json_path)?;
                    let loaded: BTreeMap<String, String> = serde_json::from_str(&raw)?;
                    map.extend(loaded);
                }
                for kv in entries {
                    let (k, v) = kv.split_once('=').ok_or_else(|| {
                        PdfError::InvalidInput(format!("expected KEY=VAL, got '{kv}'"))
                    })?;
                    map.insert(k.to_string(), v.to_string());
                }
                let updated = fill_form_fields(&mut doc, &map)?;
                save_document(&mut doc, &output)?;
                emit(
                    json,
                    &ActionSummary {
                        status: "ok",
                        message: format!("Updated {updated} form field(s)"),
                        output: Some(output.display().to_string()),
                        count: Some(updated),
                    },
                    |s| s.message.clone(),
                )
            }
            FormAction::Flatten { input, output } => {
                let mut doc = load_document(&input, pw)?;
                let count = flatten_form_fields(&mut doc)?;
                save_document(&mut doc, &output)?;
                emit(
                    json,
                    &ActionSummary {
                        status: "ok",
                        message: format!("Flattened {count} form widget(s)"),
                        output: Some(output.display().to_string()),
                        count: Some(count),
                    },
                    |s| s.message.clone(),
                )
            }
        },
        Commands::Annotations { action } => match action {
            AnnotationAction::List { input, pages } => {
                let doc = load_document(&input, pw)?;
                let sel: PageSelection = pages.parse()?;
                let annots = list_annotations(&doc, &sel)?;
                emit(json, &annots, |items| {
                    items
                        .iter()
                        .map(|a| format!("p.{} [{}] {:?}", a.page, a.subtype, a.contents))
                        .collect::<Vec<_>>()
                        .join("\n")
                })
            }
            AnnotationAction::AddNote {
                input,
                output,
                page,
                rect,
                contents,
                author,
            } => {
                let mut doc = load_document(&input, pw)?;
                let r = parse_rect(&rect)?;
                add_text_note_annotation(&mut doc, page, r, &contents, author.as_deref())?;
                save_document(&mut doc, &output)?;
                emit(
                    json,
                    &ActionSummary {
                        status: "ok",
                        message: format!("Added note annotation on page {page}"),
                        output: Some(output.display().to_string()),
                        count: Some(1),
                    },
                    |s| s.message.clone(),
                )
            }
            AnnotationAction::AddHighlight {
                input,
                output,
                page,
                rect,
                color,
                contents,
            } => {
                let mut doc = load_document(&input, pw)?;
                let r = parse_rect(&rect)?;
                let c = parse_rgb(&color)?;
                add_highlight_annotation(&mut doc, page, r, c, contents.as_deref())?;
                save_document(&mut doc, &output)?;
                emit(
                    json,
                    &ActionSummary {
                        status: "ok",
                        message: format!("Added highlight annotation on page {page}"),
                        output: Some(output.display().to_string()),
                        count: Some(1),
                    },
                    |s| s.message.clone(),
                )
            }
            AnnotationAction::Clear {
                input,
                output,
                pages,
            } => {
                let mut doc = load_document(&input, pw)?;
                let sel: PageSelection = pages.parse()?;
                let removed = remove_annotations(&mut doc, &sel)?;
                save_document(&mut doc, &output)?;
                emit(
                    json,
                    &ActionSummary {
                        status: "ok",
                        message: format!("Removed {removed} annotation(s)"),
                        output: Some(output.display().to_string()),
                        count: Some(removed),
                    },
                    |s| s.message.clone(),
                )
            }
            AnnotationAction::ApplyRedactions {
                input,
                output,
                deep,
            } => {
                let mut doc = load_document(&input, pw)?;
                let applied = if deep {
                    apply_redactions_deep(&mut doc)?
                } else {
                    apply_redactions(&mut doc)?
                };
                save_document(&mut doc, &output)?;
                let mode = if deep { " (deep: text deleted from content stream)" } else { " (shallow: text painted over)" };
                emit(
                    json,
                    &ActionSummary {
                        status: "ok",
                        message: format!("Applied {applied} redaction(s){mode}"),
                        output: Some(output.display().to_string()),
                        count: Some(applied),
                    },
                    |s| s.message.clone(),
                )
            }
        },
                Commands::Edit { action } => match action {
            EditAction::TextStyle {
                input,
                output,
                page,
                rect,
                font_size,
                color,
                fake_bold,
            } => {
                let mut doc = load_document(&input, pw)?;
                let style = TextStyle {
                    font_size,
                    color_rgb: color.as_deref().map(parse_rgb).transpose()?,
                    fake_bold: if fake_bold { Some(true) } else { None },
                };
                let report = style_text_in_regions(
                    &mut doc,
                    &[RegionEdit {
                        page,
                        rect: parse_rect(&rect)?,
                    }],
                    &style,
                )?;
                save_document(&mut doc, &output)?;
                emit(
                    json,
                    &ActionSummary {
                        status: "ok",
                        message: format!(
                            "Styled {} text op(s) across {} page(s)",
                            report.modified_ops, report.pages_changed
                        ),
                        output: Some(output.display().to_string()),
                        count: Some(report.modified_ops),
                    },
                    |s| s.message.clone(),
                )
            }
            EditAction::PathStyle {
                input,
                output,
                page,
                rect,
                stroke,
                fill,
                width,
            } => {
                let mut doc = load_document(&input, pw)?;
                let style = PathStyle {
                    stroke_rgb: stroke.as_deref().map(parse_rgb).transpose()?,
                    fill_rgb: fill.as_deref().map(parse_rgb).transpose()?,
                    stroke_width: width,
                };
                let report = style_paths_in_regions(
                    &mut doc,
                    &[RegionEdit {
                        page,
                        rect: parse_rect(&rect)?,
                    }],
                    &style,
                )?;
                save_document(&mut doc, &output)?;
                emit(
                    json,
                    &ActionSummary {
                        status: "ok",
                        message: format!(
                            "Styled {} path(s) across {} page(s)",
                            report.modified_ops, report.pages_changed
                        ),
                        output: Some(output.display().to_string()),
                        count: Some(report.modified_ops),
                    },
                    |s| s.message.clone(),
                )
            }
            EditAction::MovePaths {
                input,
                output,
                page,
                rect,
                dx,
                dy,
            } => {
                let mut doc = load_document(&input, pw)?;
                let report = move_paths_in_regions(
                    &mut doc,
                    &[RegionEdit {
                        page,
                        rect: parse_rect(&rect)?,
                    }],
                    dx,
                    dy,
                )?;
                save_document(&mut doc, &output)?;
                emit(
                    json,
                    &ActionSummary {
                        status: "ok",
                        message: format!(
                            "Moved {} path op(s) across {} page(s)",
                            report.removed_text_ops, report.pages_changed
                        ),
                        output: Some(output.display().to_string()),
                        count: Some(report.removed_text_ops),
                    },
                    |s| s.message.clone(),
                )
            }
            EditAction::FontSwap {
                input,
                output,
                page,
                rect,
                font,
                font_size,
            } => {
                let mut doc = load_document(&input, pw)?;
                let swap_font = SwapFont::parse(&font)?;
                let report = replace_font_in_regions(
                    &mut doc,
                    &[RegionEdit {
                        page,
                        rect: parse_rect(&rect)?,
                    }],
                    swap_font,
                    font_size,
                )?;
                save_document(&mut doc, &output)?;
                emit(
                    json,
                    &ActionSummary {
                        status: "ok",
                        message: format!(
                            "Swapped {} text op(s) ({} skipped as undecodable) across {} page(s)",
                            report.rewritten_ops, report.skipped_ops, report.pages_changed
                        ),
                        output: Some(output.display().to_string()),
                        count: Some(report.rewritten_ops),
                    },
                    |s| s.message.clone(),
                )
            }
        },
                Commands::Security { action } => match action {
            SecurityAction::Inspect { input } => {
                let report = inspect_security_file(&input)?;
                emit(json, &report, |r| {
                    format!(
                        "encrypted: {} | version: {:?} | revision: {:?} | filter: {:?}",
                        r.encrypted, r.version, r.revision, r.filter
                    )
                })
            }
            SecurityAction::Encrypt {
                input,
                output,
                user_password,
                owner_password,
                algorithm,
                perms,
            } => {
                let mut doc = load_document(&input, pw)?;
                let mut permissions = if perms.read_only {
                    PermissionFlags::read_only()
                } else {
                    PermissionFlags::all_allowed()
                };
                if perms.no_print {
                    permissions.printable = false;
                    permissions.printable_high_quality = false;
                }
                if perms.no_copy {
                    permissions.copyable = false;
                }
                if perms.no_modify {
                    permissions.modifiable = false;
                    permissions.assemblable = false;
                }
                if perms.no_annotate {
                    permissions.annotable = false;
                }
                let algo = match algorithm {
                    EncryptAlgoArg::Rc4 => EncryptAlgorithm::Rc4_128,
                    EncryptAlgoArg::Aes128 => EncryptAlgorithm::Aes128,
                    EncryptAlgoArg::Aes256 => EncryptAlgorithm::Aes256,
                };
                encrypt_document(
                    &mut doc,
                    &EncryptSpec {
                        user_password,
                        owner_password,
                        algorithm: algo,
                        permissions,
                        encrypt_metadata: true,
                    },
                )?;
                save_document(&mut doc, &output)?;
                emit(
                    json,
                    &ActionSummary {
                        status: "ok",
                        message: "Encrypted PDF successfully".to_string(),
                        output: Some(output.display().to_string()),
                        count: None,
                    },
                    |s| s.message.clone(),
                )
            }
            SecurityAction::Decrypt {
                input,
                output,
                decrypt_password,
            } => {
                let pass = decrypt_password
                    .as_deref()
                    .or(pw)
                    .ok_or(PdfError::EncryptedDocument)?;
                let mut doc = decrypt_file(&input, pass)?;
                save_document(&mut doc, &output)?;
                emit(
                    json,
                    &ActionSummary {
                        status: "ok",
                        message: "Decrypted PDF successfully".to_string(),
                        output: Some(output.display().to_string()),
                        count: None,
                    },
                    |s| s.message.clone(),
                )
            }
        },
        Commands::Sanitize {
            input,
            output,
            keep_metadata,
            keep_annotations,
            keep_js,
            keep_attachments,
            keep_outlines,
            keep_thumbnails,
        } => {
            let mut doc = load_document(&input, pw)?;
            let report = sanitize_document(
                &mut doc,
                SanitizeOptions {
                    metadata: !keep_metadata,
                    annotations: !keep_annotations,
                    javascript: !keep_js,
                    embedded_files: !keep_attachments,
                    outlines: !keep_outlines,
                    thumbnails: !keep_thumbnails,
                },
            )?;
            save_document(&mut doc, &output)?;
            emit(json, &report, |r| {
                format!(
                    "Sanitized: info_cleared={}, xmp_removed={}, annots={}, js={}, attachments={}, pruned={}",
                    r.info_cleared,
                    r.xmp_metadata_removed,
                    r.annotations_removed,
                    r.javascript_entries_removed,
                    r.embedded_files_removed,
                    r.pruned_objects
                )
            })
        }
        Commands::Optimize {
            input,
            output,
            linearize,
            no_obj_streams,
        } => {
            let mut doc = load_document(&input, pw)?;
            let mut buf = Vec::new();
            let report = optimize_document(
                &mut doc,
                OptimizeOptions {
                    linearize,
                    use_object_streams: !no_obj_streams,
                    ..Default::default()
                },
                &mut buf,
            )?;
            if let Some(parent) = output.parent()
                && !parent.as_os_str().is_empty()
            {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&output, &buf)?;
            emit(json, &report, |r| {
                format!(
                    "Optimized: {} -> {} bytes (pruned {} objects)",
                    r.bytes_before, r.bytes_after, r.pruned_objects
                )
            })
        }
        Commands::Compare { left, right } => {
            let ldoc = load_document(&left, pw)?;
            let rdoc = load_document(&right, pw)?;
            let report = compare_documents(&ldoc, &rdoc)?;
            emit(json, &report, |r| {
                format!(
                    "Pages: {} vs {} | metadata_changed={} | security_changed={} | differing_pages={}",
                    r.left_pages,
                    r.right_pages,
                    r.metadata_changed,
                    r.security_changed,
                    r.differing_pages.len()
                )
            })
        }
    }
}

fn run_pages(action: PageAction, pw: Option<&str>, json: bool) -> Result<()> {
    match action {
        PageAction::Rotate {
            input,
            output,
            angle,
            pages,
            absolute,
        } => {
            let mut doc = load_document(&input, pw)?;
            let rot = RotationAngle::from_degrees(angle)?;
            let sel: PageSelection = pages.parse()?;
            let count = rotate_pages(&mut doc, rot, &sel, absolute)?;
            save_document(&mut doc, &output)?;
            emit(
                json,
                &ActionSummary {
                    status: "ok",
                    message: format!("Rotated {count} page(s) by {} deg", rot.degrees()),
                    output: Some(output.display().to_string()),
                    count: Some(count),
                },
                |s| s.message.clone(),
            )
        }
        PageAction::Delete {
            input,
            output,
            pages,
        } => {
            let mut doc = load_document(&input, pw)?;
            let sel: PageSelection = pages.parse()?;
            let count = delete_pages(&mut doc, &sel)?;
            save_document(&mut doc, &output)?;
            emit(
                json,
                &ActionSummary {
                    status: "ok",
                    message: format!("Deleted {count} page(s)"),
                    output: Some(output.display().to_string()),
                    count: Some(count),
                },
                |s| s.message.clone(),
            )
        }
        PageAction::Extract {
            input,
            output,
            pages,
        } => {
            let doc = load_document(&input, pw)?;
            let sel: PageSelection = pages.parse()?;
            let mut out = extract_pages(&doc, &sel)?;
            let count = out.get_pages().len();
            save_document(&mut out, &output)?;
            emit(
                json,
                &ActionSummary {
                    status: "ok",
                    message: format!("Extracted {count} page(s)"),
                    output: Some(output.display().to_string()),
                    count: Some(count),
                },
                |s| s.message.clone(),
            )
        }
        PageAction::Reorder {
            input,
            output,
            order,
        } => {
            let doc = load_document(&input, pw)?;
            let sel: PageSelection = order.parse()?;
            let mut out = reorder_pages(&doc, &sel)?;
            let count = out.get_pages().len();
            save_document(&mut out, &output)?;
            emit(
                json,
                &ActionSummary {
                    status: "ok",
                    message: format!("Reordered into {count} page(s)"),
                    output: Some(output.display().to_string()),
                    count: Some(count),
                },
                |s| s.message.clone(),
            )
        }
        PageAction::Reverse { input, output } => {
            let doc = load_document(&input, pw)?;
            let mut out = reverse_pages(&doc)?;
            let count = out.get_pages().len();
            save_document(&mut out, &output)?;
            emit(
                json,
                &ActionSummary {
                    status: "ok",
                    message: format!("Reversed {count} page(s)"),
                    output: Some(output.display().to_string()),
                    count: Some(count),
                },
                |s| s.message.clone(),
            )
        }
        PageAction::InsertBlank {
            input,
            output,
            after,
            size,
        } => {
            let mut doc = load_document(&input, pw)?;
            let pos = insert_blank_page(&mut doc, after, size.to_box())?;
            save_document(&mut doc, &output)?;
            emit(
                json,
                &ActionSummary {
                    status: "ok",
                    message: format!("Inserted blank page at position {pos}"),
                    output: Some(output.display().to_string()),
                    count: Some(1),
                },
                |s| s.message.clone(),
            )
        }
        PageAction::Crop {
            input,
            output,
            r#box,
            pages,
        } => {
            let mut doc = load_document(&input, pw)?;
            let rect = parse_rect(&r#box)?;
            let crop_box = PageBox {
                llx: rect[0].round() as i64,
                lly: rect[1].round() as i64,
                urx: rect[2].round() as i64,
                ury: rect[3].round() as i64,
            };
            let sel: PageSelection = pages.parse()?;
            let count = crop_pages(&mut doc, crop_box, &sel)?;
            save_document(&mut doc, &output)?;
            emit(
                json,
                &ActionSummary {
                    status: "ok",
                    message: format!("Cropped {count} page(s)"),
                    output: Some(output.display().to_string()),
                    count: Some(count),
                },
                |s| s.message.clone(),
            )
        }
        PageAction::Resize {
            input,
            output,
            size,
            pages,
        } => {
            let mut doc = load_document(&input, pw)?;
            let target_box = parse_size_spec(&size)?;
            let sel: PageSelection = pages.parse()?;
            let count = resize_pages(&mut doc, target_box, &sel)?;
            save_document(&mut doc, &output)?;
            emit(
                json,
                &ActionSummary {
                    status: "ok",
                    message: format!("Resized {count} page(s)"),
                    output: Some(output.display().to_string()),
                    count: Some(count),
                },
                |s| s.message.clone(),
            )
        }
        PageAction::Nup {
            input,
            output,
            cols,
            rows,
            sheet,
        } => {
            let doc = load_document(&input, pw)?;
            let mut out = nup_combine(&doc, cols, rows, sheet.to_box())?;
            let count = out.get_pages().len();
            save_document(&mut out, &output)?;
            emit(
                json,
                &ActionSummary {
                    status: "ok",
                    message: format!("Combined into {count} {cols}x{rows} sheet(s)"),
                    output: Some(output.display().to_string()),
                    count: Some(count),
                },
                |s| s.message.clone(),
            )
        }
    }
}

fn parse_rgb(spec: &str) -> Result<[f32; 3]> {
    let parts: Vec<f32> = spec
        .split(',')
        .map(|s| s.trim().parse::<f32>())
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|_| PdfError::InvalidInput(format!("invalid RGB color '{spec}'")))?;
    if parts.len() != 3 {
        return Err(PdfError::InvalidInput(format!(
            "RGB color must have 3 comma-separated floats: '{spec}'"
        )));
    }
    Ok([
        parts[0].clamp(0.0, 1.0),
        parts[1].clamp(0.0, 1.0),
        parts[2].clamp(0.0, 1.0),
    ])
}

fn parse_rect(spec: &str) -> Result<[f32; 4]> {
    let parts: Vec<f32> = spec
        .split(',')
        .map(|s| s.trim().parse::<f32>())
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|_| PdfError::InvalidInput(format!("invalid rect '{spec}'")))?;
    if parts.len() != 4 {
        return Err(PdfError::InvalidInput(format!(
            "rect must be llx,lly,urx,ury: '{spec}'"
        )));
    }
    Ok([parts[0], parts[1], parts[2], parts[3]])
}

/// Parses an object id as `<obj>` or `<obj>:<gen>` (as shown by "images list --json").
fn parse_object_id(spec: &str) -> Result<(u32, u16)> {
    let (obj, generation) = match spec.split_once(':') {
        Some((obj, generation)) => (obj, generation),
        None => (spec, "0"),
    };
    let invalid = || {
        PdfError::InvalidInput(format!(
            "invalid object id '{spec}': expected <obj> or <obj>:<generation>"
        ))
    };
    let obj: u32 = obj.trim().parse().map_err(|_| invalid())?;
    let generation: u16 = generation.trim().parse().map_err(|_| invalid())?;
    Ok((obj, generation))
}

fn parse_size_spec(spec: &str) -> Result<PageBox> {
    if spec.eq_ignore_ascii_case("a4") {
        return Ok(PageBox::a4());
    }
    if spec.eq_ignore_ascii_case("letter") {
        return Ok(PageBox::letter());
    }
    let (w, h) = spec
        .split_once(',')
        .ok_or_else(|| PdfError::InvalidInput(format!("invalid page size '{spec}'")))?;
    let urx = w
        .trim()
        .parse::<i64>()
        .map_err(|_| PdfError::InvalidInput(format!("invalid width '{w}'")))?;
    let ury = h
        .trim()
        .parse::<i64>()
        .map_err(|_| PdfError::InvalidInput(format!("invalid height '{h}'")))?;
    if urx <= 0 || ury <= 0 {
        return Err(PdfError::InvalidInput(
            "page dimensions must be positive".to_string(),
        ));
    }
    Ok(PageBox {
        llx: 0,
        lly: 0,
        urx,
        ury,
    })
}
