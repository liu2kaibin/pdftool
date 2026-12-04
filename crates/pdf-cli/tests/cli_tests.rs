use std::path::{Path, PathBuf};
use std::process::Command;

use lopdf::{Object, dictionary};
use pdf_core::helpers::{create_sample_pdf, save_document};

fn pdftool_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_pdftool"))
}

#[test]
fn cli_images_replace_updates_image_and_inspect_still_works() {
    let dir = temp_dir("e2e-img-replace");
    let first_png = dir.join("one.png");
    image::RgbImage::from_pixel(12, 12, image::Rgb([220, 40, 40])).save(&first_png).unwrap();
    let second_png = dir.join("two.png");
    image::RgbImage::from_pixel(28, 20, image::Rgb([40, 40, 220])).save(&second_png).unwrap();

    let src = dir.join("img.pdf");
    let mut img_doc =
        pdf_core::images::images_to_pdf(&[first_png.as_path()], pdf_core::ImagePagePreset::A4).unwrap();
    pdf_core::helpers::save_document(&mut img_doc, &src).unwrap();

    // List: the embedded image is visible with its XObject name.
    let list_out = Command::new(pdftool_bin())
        .args(["--json", "images", "list"])
        .arg(&src)
        .output()
        .unwrap();
    assert!(list_out.status.success(), "list failed: {}", String::from_utf8_lossy(&list_out.stderr));
    let listed: serde_json::Value = serde_json::from_slice(&list_out.stdout).unwrap();
    assert_eq!(listed[0]["name"], "Im1");
    assert_eq!(listed[0]["width"], 12);

    // Replace by name.
    let out_pdf = dir.join("replaced.pdf");
    let replace_out = Command::new(pdftool_bin())
        .args(["images", "replace", "--page", "1", "--name", "Im1", "--image"])
        .arg(&second_png)
        .args(["-o"])
        .arg(&out_pdf)
        .arg(&src)
        .output()
        .unwrap();
    assert!(
        replace_out.status.success(),
        "replace failed: {}",
        String::from_utf8_lossy(&replace_out.stderr)
    );

    // The new dimensions show up; inspect is clean afterwards.
    let list_out2 = Command::new(pdftool_bin())
        .args(["--json", "images", "list"])
        .arg(&out_pdf)
        .output()
        .unwrap();
    assert!(list_out2.status.success());
    let listed2: serde_json::Value = serde_json::from_slice(&list_out2.stdout).unwrap();
    assert_eq!(listed2[0]["name"], "Im1");
    assert_eq!(listed2[0]["width"], 28);
    assert_eq!(listed2[0]["height"], 20);
    assert_eq!(listed2[0]["filters"][0], "FlateDecode");

    let inspect_out = Command::new(pdftool_bin())
        .args(["--json", "inspect"])
        .arg(&out_pdf)
        .output()
        .unwrap();
    assert!(inspect_out.status.success(), "inspect failed: {}", String::from_utf8_lossy(&inspect_out.stderr));

    // Replace by --index resolves to the same object as list_images.
    let by_index = dir.join("replaced-index.pdf");
    let index_out = Command::new(pdftool_bin())
        .args(["images", "replace", "--page", "1", "--index", "0", "--image"])
        .arg(&first_png)
        .args(["-o"])
        .arg(&by_index)
        .arg(&out_pdf)
        .output()
        .unwrap();
    assert!(index_out.status.success(), "replace --index failed: {}", String::from_utf8_lossy(&index_out.stderr));
    let list_out3 = Command::new(pdftool_bin())
        .args(["--json", "images", "list"])
        .arg(&by_index)
        .output()
        .unwrap();
    let listed3: serde_json::Value = serde_json::from_slice(&list_out3.stdout).unwrap();
    assert_eq!(listed3[0]["width"], 12);

    // Bad selector names fail with a clear error.
    let bad = dir.join("bad.pdf");
    let bad_out = Command::new(pdftool_bin())
        .args(["images", "replace", "--page", "1", "--name", "Nope", "--image"])
        .arg(&first_png)
        .args(["-o"])
        .arg(&bad)
        .arg(&src)
        .output()
        .unwrap();
    assert!(!bad_out.status.success());
    assert!(String::from_utf8_lossy(&bad_out.stderr).contains("Nope"));
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("pdftool-cli-test-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn cli_watermark_management_list_remove_update_and_move_paths() {
    let dir = temp_dir("e2e-wm-mgmt");
    let src = dir.join("in.pdf");
    let mut doc = create_sample_pdf(&["One", "Two"], None);
    save_document(&mut doc, &src).unwrap();

    // Add, then list: both pages report the watermark text.
    let wm = dir.join("wm.pdf");
    let add_out = Command::new(pdftool_bin())
        .args(["--json", "watermark", "add", "--text", "DRAFT", "-o"])
        .arg(&wm)
        .arg(&src)
        .output()
        .unwrap();
    assert!(add_out.status.success(), "add failed: {}", String::from_utf8_lossy(&add_out.stderr));
    let listed = watermark_list(&wm);
    assert_eq!(listed.as_array().unwrap().len(), 2);
    assert_eq!(listed[0]["text"], "DRAFT");

    // Update swaps the text in place.
    let updated = dir.join("updated.pdf");
    let upd_out = Command::new(pdftool_bin())
        .args(["--json", "watermark", "update", "--text", "FINAL", "-o"])
        .arg(&updated)
        .arg(&wm)
        .output()
        .unwrap();
    assert!(upd_out.status.success(), "update failed: {}", String::from_utf8_lossy(&upd_out.stderr));
    let listed_after = watermark_list(&updated);
    assert_eq!(listed_after[0]["text"], "FINAL");

    // Remove clears every page.
    let removed = dir.join("removed.pdf");
    let rm_out = Command::new(pdftool_bin())
        .args(["--json", "watermark", "remove", "-o"])
        .arg(&removed)
        .arg(&updated)
        .output()
        .unwrap();
    assert!(rm_out.status.success(), "remove failed: {}", String::from_utf8_lossy(&rm_out.stderr));
    let summary: serde_json::Value = serde_json::from_slice(&rm_out.stdout).unwrap();
    assert_eq!(summary["count"], 2);
    assert_eq!(watermark_list(&removed).as_array().unwrap().len(), 0);
    let text_out = Command::new(pdftool_bin())
        .args(["--json", "text"])
        .arg(&removed)
        .output()
        .unwrap();
    let pages: serde_json::Value = serde_json::from_slice(&text_out.stdout).unwrap();
    assert!(!pages[0]["text"].as_str().unwrap().contains("FINAL"));

    // Move-paths translates the region's vector ops (and accepts negative deltas).
    let vec_src = dir.join("paths.pdf");
    let mut vec_doc = vector_path_pdf();
    save_document(&mut vec_doc, &vec_src).unwrap();
    let moved = dir.join("moved.pdf");
    let mv_out = Command::new(pdftool_bin())
        .args(["--json", "edit", "move-paths", "-o"])
        .arg(&moved)
        .args(["--page", "1", "--rect", "90,90,320,120", "--dx", "30", "--dy", "10"])
        .arg(&vec_src)
        .output()
        .unwrap();
    assert!(mv_out.status.success(), "move-paths failed: {}", String::from_utf8_lossy(&mv_out.stderr));
    let mv_summary: serde_json::Value = serde_json::from_slice(&mv_out.stdout).unwrap();
    assert_eq!(mv_summary["count"], 2);
    let moved_bytes = std::fs::read(&moved).unwrap();
    assert!(contains(&moved_bytes, b"130 110 m"), "m must land at 130 110");
    assert!(contains(&moved_bytes, b"330 110 l"), "l must land at 330 110");

    let back = dir.join("back.pdf");
    let back_out = Command::new(pdftool_bin())
        .args(["--json", "edit", "move-paths", "-o"])
        .arg(&back)
        .args(["--page", "1", "--rect", "90,90,320,120", "--dx", "-30", "--dy", "-10"])
        .arg(&moved)
        .output()
        .unwrap();
    assert!(back_out.status.success(), "negative move failed: {}", String::from_utf8_lossy(&back_out.stderr));
    let back_bytes = std::fs::read(&back).unwrap();
    assert!(contains(&back_bytes, b"100 100 m"));

    let _ = std::fs::remove_dir_all(&dir);
}

fn watermark_list(path: &Path) -> serde_json::Value {
    let out = Command::new(pdftool_bin())
        .args(["--json", "watermark", "list"])
        .arg(path)
        .output()
        .unwrap();
    assert!(out.status.success(), "list failed: {}", String::from_utf8_lossy(&out.stderr));
    serde_json::from_slice(&out.stdout).unwrap()
}

/// One-page PDF with a single stroked line from (100,100) to (300,100), uncompressed stream.
fn vector_path_pdf() -> lopdf::Document {
    let mut doc = lopdf::Document::with_version("1.5");
    let pages_id = doc.new_object_id();
    let content = lopdf::content::Content {
        operations: vec![
            lopdf::content::Operation::new("m", vec![100.into(), 100.into()]),
            lopdf::content::Operation::new("l", vec![300.into(), 100.into()]),
            lopdf::content::Operation::new("S", vec![]),
        ],
    };
    let content_id = doc.add_object(lopdf::Stream::new(dictionary! {}, content.encode().unwrap()));
    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "Contents" => content_id,
        "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
    });
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Count" => 1_i64,
            "Kids" => vec![page_id.into()],
        }),
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);
    doc
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

#[test]
fn cli_end_to_end_pipeline() {
    let dir = temp_dir("e2e");
    let src1 = dir.join("a.pdf");
    let src2 = dir.join("b.pdf");
    let merged = dir.join("merged.pdf");
    let watermarked = dir.join("wm.pdf");
    let encrypted = dir.join("enc.pdf");
    let decrypted = dir.join("dec.pdf");

    let mut d1 = create_sample_pdf(&["Hello Alpha", "Page Two"], Some("AlphaDoc"));
    save_document(&mut d1, &src1).unwrap();
    let mut d2 = create_sample_pdf(&["Hello Beta"], Some("BetaDoc"));
    save_document(&mut d2, &src2).unwrap();

    let merge_out = Command::new(pdftool_bin())
        .args(["--json", "merge"])
        .arg(&src1)
        .arg(&src2)
        .arg("-o")
        .arg(&merged)
        .output()
        .unwrap();
    assert!(
        merge_out.status.success(),
        "merge failed: {}",
        String::from_utf8_lossy(&merge_out.stderr)
    );

    let inspect_out = Command::new(pdftool_bin())
        .args(["--json", "inspect"])
        .arg(&merged)
        .output()
        .unwrap();
    assert!(inspect_out.status.success());
    let inspected: serde_json::Value = serde_json::from_slice(&inspect_out.stdout).unwrap();
    assert_eq!(inspected["page_count"], 3);

    let wm_out = Command::new(pdftool_bin())
        .args(["watermark", "add", "--text", "CONFIDENTIAL", "-o"])
        .arg(&watermarked)
        .arg(&merged)
        .output()
        .unwrap();
    assert!(wm_out.status.success());

    let enc_out = Command::new(pdftool_bin())
        .args([
            "security",
            "encrypt",
            "--user-password",
            "secret",
            "--owner-password",
            "master",
            "--algorithm",
            "aes256",
            "-o",
        ])
        .arg(&encrypted)
        .arg(&watermarked)
        .output()
        .unwrap();
    assert!(
        enc_out.status.success(),
        "encrypt failed: {}",
        String::from_utf8_lossy(&enc_out.stderr)
    );

    let locked_inspect = Command::new(pdftool_bin())
        .args(["inspect"])
        .arg(&encrypted)
        .output()
        .unwrap();
    assert!(!locked_inspect.status.success());

    let unlocked_text = Command::new(pdftool_bin())
        .args(["--password", "secret", "--json", "text"])
        .arg(&encrypted)
        .output()
        .unwrap();
    assert!(
        unlocked_text.status.success(),
        "unlocked text failed: {}",
        String::from_utf8_lossy(&unlocked_text.stderr)
    );
    let pages_json: serde_json::Value = serde_json::from_slice(&unlocked_text.stdout).unwrap();
    assert!(pages_json[0]["text"].as_str().unwrap().contains("CONFIDENTIAL"));

    let dec_out = Command::new(pdftool_bin())
        .args(["security", "decrypt", "--decrypt-password", "secret", "-o"])
        .arg(&decrypted)
        .arg(&encrypted)
        .output()
        .unwrap();
    assert!(dec_out.status.success());

    let unlocked_after_decrypt = Command::new(pdftool_bin())
        .args(["--json", "text"])
        .arg(&decrypted)
        .output()
        .unwrap();
    assert!(unlocked_after_decrypt.status.success());
    let dec_pages: serde_json::Value =
        serde_json::from_slice(&unlocked_after_decrypt.stdout).unwrap();
    assert!(dec_pages[0]["text"].as_str().unwrap().contains("CONFIDENTIAL"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cli_edit_text_style_recolors_region_text() {
    let dir = temp_dir("e2e-edit-style");
    let src = dir.join("in.pdf");
    let mut doc = create_sample_pdf(&["Region Text"], None);
    save_document(&mut doc, &src).unwrap();

    let out_pdf = dir.join("styled.pdf");
    let out = Command::new(pdftool_bin())
        .args(["--json", "edit", "text-style"])
        .arg(&src)
        .args(["-o"])
        .arg(&out_pdf)
        .args(["--page", "1", "--rect", "0,700,595,842", "--color", "1,0,0", "--font-size", "18"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "edit text-style failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let summary: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(summary["status"], "ok");
    assert_eq!(summary["count"], 1);

    // Content streams are stored uncompressed: the new parameters must be visible bytes.
    let bytes = std::fs::read(&out_pdf).unwrap();
    assert!(
        bytes.windows(b"1.0 0.0 0.0 rg".len()).any(|w| w == b"1.0 0.0 0.0 rg"),
        "injected red rg must be present in the content stream"
    );
    assert!(
        bytes.windows(b"18 Tf".len()).any(|w| w == b"18 Tf"),
        "resized Tf must be present in the content stream (integer operand preserved)"
    );

    // The text itself survives the style edit.
    let text_out = Command::new(pdftool_bin())
        .args(["--json", "text", "--pages", "1"])
        .arg(&out_pdf)
        .output()
        .unwrap();
    assert!(text_out.status.success(), "text failed: {}", String::from_utf8_lossy(&text_out.stderr));
    let pages: serde_json::Value = serde_json::from_slice(&text_out.stdout).unwrap();
    assert!(pages[0]["text"].as_str().unwrap().contains("Region Text"));

    // Invalid style arguments fail with a clear error.
    let bad = Command::new(pdftool_bin())
        .args(["edit", "text-style"])
        .arg(&src)
        .args(["-o"])
        .arg(&out_pdf)
        .args(["--page", "1", "--rect", "0,700,595,842", "--font-size", "0"])
        .output()
        .unwrap();
    assert!(!bad.status.success(), "font-size 0 must be rejected");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cli_font_swap_and_image_set_opacity() {
    use pdf_core::inspect::list_images;
    use pdf_core::PageSelection;

    let dir = temp_dir("e2e-fontswap-opacity");
    let src = dir.join("in.pdf");
    let mut doc = create_sample_pdf(&["Swap Me"], None);
    save_document(&mut doc, &src).unwrap();

    // Font swap end-to-end: the swap font lands in the file, the text survives.
    let out = dir.join("swapped.pdf");
    let res = Command::new(pdftool_bin())
        .args(["--json", "edit", "font-swap"])
        .arg(&src)
        .args(["-o"])
        .arg(&out)
        .args(["--page", "1", "--rect", "0,700,595,842", "--font", "helvetica-bold"])
        .output()
        .unwrap();
    assert!(
        res.status.success(),
        "font-swap failed: {}",
        String::from_utf8_lossy(&res.stderr)
    );
    let summary: serde_json::Value = serde_json::from_slice(&res.stdout).unwrap();
    assert_eq!(summary["status"], "ok");
    assert_eq!(summary["count"], 1);
    let bytes = std::fs::read(&out).unwrap();
    assert!(
        contains(&bytes, b"/Helvetica-Bold"),
        "the swap font object must be registered in the output"
    );
    let text_out = Command::new(pdftool_bin())
        .args(["--json", "text", "--pages", "1"])
        .arg(&out)
        .output()
        .unwrap();
    assert!(text_out.status.success());
    let pages: serde_json::Value = serde_json::from_slice(&text_out.stdout).unwrap();
    assert!(pages[0]["text"].as_str().unwrap().contains("Swap Me"));

    // Unknown font names are rejected before any file is written.
    let bad = Command::new(pdftool_bin())
        .args(["edit", "font-swap"])
        .arg(&src)
        .args(["-o"])
        .arg(&out)
        .args(["--page", "1", "--rect", "0,700,595,842", "--font", "comic-sans"])
        .output()
        .unwrap();
    assert!(!bad.status.success(), "unknown font names must be rejected");

    // Image opacity end-to-end: the image object gains a /SMask soft mask.
    let png = dir.join("dot.png");
    image::RgbImage::from_pixel(16, 16, image::Rgb([200, 30, 30])).save(&png).unwrap();
    let img_pdf = dir.join("img.pdf");
    let mut img_doc =
        pdf_core::images::images_to_pdf(&[png.as_path()], pdf_core::ImagePagePreset::A4).unwrap();
    save_document(&mut img_doc, &img_pdf).unwrap();
    let faded = dir.join("faded.pdf");
    let res = Command::new(pdftool_bin())
        .args(["--json", "images", "set-opacity"])
        .arg(&img_pdf)
        .args(["-o"])
        .arg(&faded)
        .args(["--page", "1", "--name", "Im1", "--opacity", "0.5"])
        .output()
        .unwrap();
    assert!(
        res.status.success(),
        "set-opacity failed: {}",
        String::from_utf8_lossy(&res.stderr)
    );
    let faded_doc = pdf_core::helpers::load_document(&faded, None).unwrap();
    let listed = list_images(&faded_doc, &PageSelection::All).unwrap();
    assert_eq!(listed.len(), 1);
    let img_id = listed[0].object_id;
    let stream = faded_doc.get_object(img_id).unwrap().as_stream().unwrap();
    let mask_ref = stream.dict.get(b"SMask").unwrap().as_reference().unwrap();
    let mask = faded_doc.get_object(mask_ref).unwrap().as_stream().unwrap();
    assert_eq!(mask.dict.get(b"ColorSpace").unwrap().as_name().unwrap(), b"DeviceGray");
    let decoded = mask.decompressed_content().unwrap();
    assert!(decoded.iter().all(|byte| *byte == 128));

    // Passing both selectors at once is rejected.
    let both = Command::new(pdftool_bin())
        .args(["images", "set-opacity"])
        .arg(&img_pdf)
        .args(["-o"])
        .arg(&faded)
        .args(["--page", "1", "--name", "Im1", "--object-id", "1:0", "--opacity", "0.5"])
        .output()
        .unwrap();
    assert!(!both.status.success(), "--name and --object-id are mutually exclusive");

    let _ = std::fs::remove_dir_all(&dir);
}
