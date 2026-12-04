//! Generates the `demo_out` fixtures used by the desktop integration tests.
//!
//! The desktop test-suite (`apps/desktop/src-tauri/src/lib.rs`) reads a few sample PDFs from the
//! repository's `demo_out/` directory. That directory is not committed (binary fixtures change
//! with every run), so regenerate it locally with:
//!
//! ```text
//! cargo run -p pdf-cli --example make_fixtures -- demo_out
//! ```
//!
//! The generator is deterministic: same pdf-core version, same files (including XObject object
//! ids, which the opacity wiring test asserts against).

use std::path::{Path, PathBuf};

use pdf_core::helpers::SaveDocument;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let out_dir = args.get(1).map(PathBuf::from).unwrap_or_else(|| PathBuf::from("demo_out"));
    std::fs::create_dir_all(&out_dir).expect("create output dir");

    make_slides(&out_dir);
    make_watermark_sample(&out_dir);
    make_header_footer_sample(&out_dir);

    println!("fixtures written to {}", out_dir.display());
}

/// `01_slides.pdf`: two image-only pages (used by open/inspect/opacity tests).
fn make_slides(out_dir: &Path) {
    let tmp = std::env::temp_dir().join(format!("pdftool-fixtures-{}", std::process::id()));
    std::fs::create_dir_all(&tmp).unwrap();

    let mut paths: Vec<PathBuf> = Vec::new();
    for (name, rgb) in [("slide-a.png", [190_u8, 60, 50]), ("slide-b.png", [40, 90, 200])] {
        let p = tmp.join(name);
        image::RgbImage::from_pixel(480, 320, image::Rgb(rgb)).save(&p).unwrap();
        paths.push(p);
    }
    let refs: Vec<&Path> = paths.iter().map(|p| p.as_path()).collect();
    let mut doc = pdf_core::images::images_to_pdf(&refs, pdf_core::types::ImagePagePreset::A4)
        .expect("images_to_pdf");
    pdf_core::helpers::SaveDocument::save_to(&mut doc, &out_dir.join("01_slides.pdf")).expect("save 01_slides");
    for p in paths {
        let _ = std::fs::remove_file(p);
    }
    let _ = std::fs::remove_dir(&tmp);
}

/// `05_wm.pdf`: two pages, one extractable text line each, plus a text watermark.
/// The desktop tests replace/delete the text line and list/remove the watermark.
fn make_watermark_sample(out_dir: &Path) {
    let mut doc = pdf_core::helpers::create_sample_pdf(
        &["SAMPLE-WM DEMO", "SAMPLE-WM DEMO"],
        Some("Watermark sample"),
    );
    pdf_core::overlay::apply_watermark(
        &mut doc,
        &pdf_core::types::WatermarkSpec {
            text: "CONFIDENTIAL".to_string(),
            ..Default::default()
        },
    )
    .expect("watermark");
    pdf_core::helpers::SaveDocument::save_to(&mut doc, &out_dir.join("05_wm.pdf")).expect("save 05_wm");
}

/// `06_hf.pdf`: text pages with header/footer lines (used by the path-move wiring test).
fn make_header_footer_sample(out_dir: &Path) {
    let mut doc = pdf_core::helpers::create_sample_pdf(
        &["Header footer sample, page one body line.", "Header footer sample, page two body line."],
        Some("Header footer sample"),
    );
    pdf_core::overlay::apply_header_footer(
        &mut doc,
        &pdf_core::types::HeaderFooterSpec {
            header_left: Some("Spec-Demo".to_string()),
            footer_center: Some("{page} / {total}".to_string()),
            ..Default::default()
        },
    )
    .expect("header/footer");
    pdf_core::helpers::SaveDocument::save_to(&mut doc, &out_dir.join("06_hf.pdf")).expect("save 06_hf");
}
