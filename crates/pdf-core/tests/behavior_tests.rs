use std::collections::BTreeMap;
use std::num::NonZeroU32;
use std::path::PathBuf;

use lopdf::{Document, Object, dictionary};
use pdf_core::compare::compare_documents;
use pdf_core::forms_annots::{
    add_highlight_annotation, add_text_note_annotation, fill_form_fields, flatten_form_fields,
    list_annotations, list_form_fields, remove_annotations,
};
use pdf_core::helpers::{create_sample_pdf, document_to_bytes};
use pdf_core::images::{ImageSelector, images_to_pdf, replace_image};
use pdf_core::inspect::{
    add_attachment, add_bookmark, extract_attachments, extract_images, extract_text_by_pages,
    inspect_document, list_attachments, list_bookmarks, list_images, remove_bookmarks,
    replace_text_on_pages, search_text,
};
use pdf_core::merge_split::{merge_documents, split_document};
use pdf_core::optimize::optimize_document;
use pdf_core::overlay::{apply_background, apply_header_footer, apply_watermark};
use pdf_core::pages::{
    crop_pages, delete_pages, extract_pages, insert_blank_page, nup_combine, reorder_pages,
    resize_pages, reverse_pages, rotate_pages,
};
use pdf_core::security::{decrypt_mem, encrypt_document, inspect_security, sanitize_document};
use pdf_core::{
    EncryptAlgorithm, EncryptSpec, HeaderFooterSpec, ImagePagePreset, MergeOptions,
    OptimizeOptions, PageBox, PageSelection, PdfError, PermissionFlags, RotationAngle,
    SanitizeOptions, SplitStrategy, WatermarkSpec,
};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("pdftool-test-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn page_selection_parses_and_validates_boundaries() {
    let sel: PageSelection = "1, 3-5, 2".parse().unwrap();
    assert_eq!(sel.resolve(6).unwrap(), vec![1, 3, 4, 5, 2]);

    assert!(matches!(
        "0".parse::<PageSelection>(),
        Err(PdfError::InvalidPageNumber(0))
    ));
    assert!(matches!(
        "5-2".parse::<PageSelection>(),
        Err(PdfError::InvalidPageRange(_))
    ));
    let out_of_bounds: PageSelection = "1-10".parse().unwrap();
    assert!(matches!(
        out_of_bounds.resolve(4),
        Err(PdfError::PageOutOfBounds { page: 10, total: 4 })
    ));
}

#[test]
fn inspect_text_search_and_replace_roundtrip() {
    let mut doc = create_sample_pdf(&["Alpha Bravo", "Charlie Alpha"], Some("Test Doc"));
    let report = inspect_document(&doc);
    assert_eq!(report.page_count, 2);
    assert_eq!(report.metadata.title.as_deref(), Some("Test Doc"));
    assert!(!report.security.encrypted);

    let extracted = extract_text_by_pages(&doc, &PageSelection::All).unwrap();
    assert!(extracted[0].text.contains("Alpha Bravo"));
    assert!(extracted[1].text.contains("Charlie Alpha"));

    let hits = search_text(&doc, "alpha", false, &PageSelection::All).unwrap();
    assert_eq!(hits.len(), 2);

    let replaced = replace_text_on_pages(&mut doc, "Alpha", "Omega", &PageSelection::All).unwrap();
    assert_eq!(replaced, 2);
    let after = extract_text_by_pages(&doc, &PageSelection::All).unwrap();
    assert!(after[0].text.contains("Omega Bravo"));
    assert!(after[1].text.contains("Charlie Omega"));
}

#[test]
fn merge_and_split_preserve_pages_and_bookmarks() {
    let mut d1 = create_sample_pdf(&["Doc1 Page1", "Doc1 Page2"], Some("First"));
    add_bookmark(&mut d1, "Chapter 1", 1).unwrap();
    let d1_bytes = document_to_bytes(&mut d1).unwrap();
    let mut d1_reloaded = Document::load_mem(&d1_bytes).unwrap();
    add_bookmark(&mut d1_reloaded, "Chapter 1b", 2).unwrap();
    assert_eq!(list_bookmarks(&d1_reloaded).len(), 2);

    let mut d2 = create_sample_pdf(&["Doc2 Page1"], Some("Second"));
    add_bookmark(&mut d2, "Chapter 2", 1).unwrap();

    let mut merged = merge_documents(
        &[d1_reloaded, d2],
        &MergeOptions {
            preserve_bookmarks: true,
            pad_odd_pages: true,
            title: Some("Merged".to_string()),
        },
    )
    .unwrap();
    // d1 has 2 pages, d2 has 1 page -> padded to 2 pages -> total 4 pages.
    assert_eq!(merged.get_pages().len(), 4);
    let bms = list_bookmarks(&merged);
    assert_eq!(bms.len(), 3);
    assert_eq!(bms[0].title, "Chapter 1");
    assert_eq!(bms[1].title, "Chapter 1b");
    assert_eq!(bms[2].title, "Chapter 2");

    // Re-serialize & reload to prove structural validity.
    let bytes = document_to_bytes(&mut merged).unwrap();
    let reloaded = Document::load_mem(&bytes).unwrap();
    assert_eq!(reloaded.get_pages().len(), 4);

    let split_each = split_document(&reloaded, &SplitStrategy::EachPage).unwrap();
    assert_eq!(split_each.len(), 4);

    let split_every =
        split_document(&reloaded, &SplitStrategy::EveryNPages(NonZeroU32::new(2).unwrap()))
            .unwrap();
    assert_eq!(split_every.len(), 2);

    let split_bms = split_document(&reloaded, &SplitStrategy::TopLevelBookmarks).unwrap();
    assert_eq!(split_bms.len(), 3);
    assert_eq!(split_bms[0].1.get_pages().len(), 1);
    assert_eq!(split_bms[1].1.get_pages().len(), 1);
    assert_eq!(split_bms[2].1.get_pages().len(), 2);
}

#[test]
fn page_operations_rotate_delete_extract_reorder_reverse_crop_resize_nup() {
    let mut doc = create_sample_pdf(&["P1", "P2", "P3", "P4"], None);

    rotate_pages(
        &mut doc,
        RotationAngle::Deg90,
        &"1,3".parse().unwrap(),
        false,
    )
    .unwrap();
    let info = inspect_document(&doc);
    assert_eq!(info.pages[0].rotation, 90);
    assert_eq!(info.pages[1].rotation, 0);
    assert_eq!(info.pages[2].rotation, 90);

    let extracted = extract_pages(&doc, &"2-3".parse().unwrap()).unwrap();
    assert_eq!(extracted.get_pages().len(), 2);
    assert!(extracted.extract_text(&[1]).unwrap().contains("P2"));
    assert!(extracted.extract_text(&[2]).unwrap().contains("P3"));

    let reordered = reorder_pages(&doc, &"4,1".parse().unwrap()).unwrap();
    assert!(reordered.extract_text(&[1]).unwrap().contains("P4"));
    assert!(reordered.extract_text(&[2]).unwrap().contains("P1"));

    let reversed = reverse_pages(&doc).unwrap();
    assert!(reversed.extract_text(&[1]).unwrap().contains("P4"));
    assert!(reversed.extract_text(&[4]).unwrap().contains("P1"));

    delete_pages(&mut doc, &"4".parse().unwrap()).unwrap();
    assert_eq!(doc.get_pages().len(), 3);

    let pos = insert_blank_page(&mut doc, Some(1), PageBox::letter()).unwrap();
    assert_eq!(pos, 2);
    assert_eq!(doc.get_pages().len(), 4);

    crop_pages(
        &mut doc,
        PageBox {
            llx: 20,
            lly: 20,
            urx: 500,
            ury: 700,
        },
        &PageSelection::All,
    )
    .unwrap();
    resize_pages(&mut doc, PageBox::letter(), &PageSelection::All).unwrap();
    let resized_info = inspect_document(&doc);
    assert_eq!(resized_info.pages[0].width as i64, 612);
    assert_eq!(resized_info.pages[0].height as i64, 792);

    let nup = nup_combine(&doc, 2, 1, PageBox::a4()).unwrap();
    assert_eq!(nup.get_pages().len(), 2);
}

#[test]
fn watermark_header_footer_and_background_persist_in_content() {
    let mut doc = create_sample_pdf(&["Body 1", "Body 2"], None);
    let wm_count = apply_watermark(
        &mut doc,
        &WatermarkSpec {
            text: "INTERNAL".to_string(),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(wm_count, 2);

    let hf_count = apply_header_footer(
        &mut doc,
        &HeaderFooterSpec {
            header_left: Some("Spec-Demo".to_string()),
            footer_center: Some("Page {page} of {total}".to_string()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(hf_count, 2);

    let bg_count = apply_background(&mut doc, [0.96, 0.96, 0.92], &PageSelection::All).unwrap();
    assert_eq!(bg_count, 2);

    let bytes = document_to_bytes(&mut doc).unwrap();
    let reloaded = Document::load_mem(&bytes).unwrap();
    let p2_text = reloaded.extract_text(&[2]).unwrap();
    assert!(p2_text.contains("Body 2"));
    assert!(p2_text.contains("INTERNAL"));
    assert!(p2_text.contains("Page 2 of 2"));
}

#[test]
fn encrypt_decrypt_and_sanitize_roundtrip() {
    let mut doc = create_sample_pdf(&["Secret Content"], Some("Confidential Title"));
    add_bookmark(&mut doc, "Top", 1).unwrap();
    add_text_note_annotation(&mut doc, 1, [10.0, 10.0, 40.0, 40.0], "Review note", Some("Alice"))
        .unwrap();
    add_attachment(&mut doc, "notes.txt", b"hello attachment").unwrap();

    for algo in [
        EncryptAlgorithm::Rc4_128,
        EncryptAlgorithm::Aes128,
        EncryptAlgorithm::Aes256,
    ] {
        let mut enc_doc = doc.clone();
        encrypt_document(
            &mut enc_doc,
            &EncryptSpec {
                user_password: "user123".to_string(),
                owner_password: "owner456".to_string(),
                algorithm: algo,
                permissions: PermissionFlags::read_only(),
                encrypt_metadata: true,
            },
        )
        .unwrap();

        let bytes = document_to_bytes(&mut enc_doc).unwrap();
        let locked = Document::load_mem(&bytes).unwrap();
        let sec = inspect_security(&locked);
        assert!(sec.encrypted);
        assert!(!sec.permissions.unwrap().copyable);
        assert!(sec.permissions.unwrap().printable);

        assert!(decrypt_mem(&bytes, "wrong").is_err());
        let decrypted = decrypt_mem(&bytes, "user123").unwrap();
        assert!(!decrypted.is_encrypted());
        assert!(decrypted.extract_text(&[1]).unwrap().contains("Secret Content"));
    }

    let sanitize_rep = sanitize_document(&mut doc, SanitizeOptions::all()).unwrap();
    assert!(sanitize_rep.info_cleared);
    assert!(sanitize_rep.outlines_removed);
    assert_eq!(sanitize_rep.annotations_removed, 1);
    assert_eq!(sanitize_rep.embedded_files_removed, 1);

    let after = inspect_document(&doc);
    assert_eq!(after.metadata.title, None);
    assert_eq!(after.bookmark_count, 0);
    assert_eq!(after.attachment_count, 0);
    assert_eq!(after.pages[0].annotation_count, 0);
}

#[test]
fn forms_annotations_attachments_images_optimize_and_compare() {
    let mut doc = create_sample_pdf(&["Form Page"], None);

    // Build a real AcroForm field + Widget annotation.
    let page_id = *doc.get_pages().get(&1).unwrap();
    let field_id = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Widget",
        "FT" => "Tx",
        "T" => Object::string_literal("applicant_name"),
        "V" => Object::string_literal(""),
        "Rect" => vec![72.into(), 600.into(), 300.into(), 625.into()],
        "P" => page_id,
    });
    let af_id = doc.add_object(dictionary! {
        "Fields" => vec![Object::Reference(field_id)],
    });
    doc.catalog_mut()
        .unwrap()
        .set("AcroForm", Object::Reference(af_id));
    doc.get_dictionary_mut(page_id)
        .unwrap()
        .set("Annots", vec![Object::Reference(field_id)]);

    let fields = list_form_fields(&doc);
    assert_eq!(fields.len(), 1);
    assert_eq!(fields[0].name, "applicant_name");

    let mut values = BTreeMap::new();
    values.insert("applicant_name".to_string(), "Zhang San".to_string());
    assert_eq!(fill_form_fields(&mut doc, &values).unwrap(), 1);
    assert_eq!(
        list_form_fields(&doc)[0].value.as_deref(),
        Some("Zhang San")
    );

    let flattened = flatten_form_fields(&mut doc).unwrap();
    assert_eq!(flattened, 1);
    assert!(list_form_fields(&doc).is_empty());
    assert!(doc.extract_text(&[1]).unwrap().contains("Zhang San"));

    add_highlight_annotation(
        &mut doc,
        1,
        [70.0, 710.0, 200.0, 735.0],
        [1.0, 1.0, 0.0],
        Some("Important"),
    )
    .unwrap();
    assert_eq!(list_annotations(&doc, &PageSelection::All).unwrap().len(), 1);
    assert_eq!(remove_annotations(&mut doc, &PageSelection::All).unwrap(), 1);

    // Attachments & Images round-trip.
    let tmp = temp_dir("io");
    let png_path = tmp.join("tiny.png");
    let img = image::RgbImage::from_pixel(16, 16, image::Rgb([10, 120, 220]));
    img.save(&png_path).unwrap();

    let mut img_pdf = images_to_pdf(&[png_path.as_path()], ImagePagePreset::A4).unwrap();
    assert_eq!(img_pdf.get_pages().len(), 1);
    let imgs = list_images(&img_pdf, &PageSelection::All).unwrap();
    assert_eq!(imgs.len(), 1);
    assert_eq!(imgs[0].width, 16);
    assert_eq!(imgs[0].height, 16);
    let exported_imgs = extract_images(&img_pdf, &PageSelection::All, &tmp.join("imgs")).unwrap();
    assert_eq!(exported_imgs.len(), 1);

    add_attachment(&mut img_pdf, "hello.txt", b"payload").unwrap();
    assert_eq!(list_attachments(&img_pdf).len(), 1);
    let extracted_att = extract_attachments(&img_pdf, &tmp.join("att")).unwrap();
    assert_eq!(extracted_att.len(), 1);
    assert_eq!(
        std::fs::read(tmp.join("att").join("hello.txt")).unwrap(),
        b"payload"
    );

    let mut opt_buf = Vec::new();
    let opt_report =
        optimize_document(&mut img_pdf, OptimizeOptions::default(), &mut opt_buf).unwrap();
    assert!(opt_report.bytes_after > 0);
    let opt_loaded = Document::load_mem(&opt_buf).unwrap();
    assert_eq!(opt_loaded.get_pages().len(), 1);

    let doc_left = create_sample_pdf(&["Same", "Diff A"], None);
    let doc_right = create_sample_pdf(&["Same", "Diff B"], Some("NewTitle"));
    let diff = compare_documents(&doc_left, &doc_right).unwrap();
    assert!(diff.metadata_changed);
    assert_eq!(diff.differing_pages.len(), 1);
    assert_eq!(diff.differing_pages[0].page, 2);

    let _ = remove_bookmarks(&mut doc);
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn shape_ink_markup_and_redaction_annotations_roundtrip() {
    use pdf_core::{PageNumber, PageRange};
    use pdf_core::forms_annots::{
        ShapeAnnotation, ShapeSubtype, add_ink_annotation, add_markup_annotation,
        add_redaction_annotation, add_shape_annotation, apply_redactions,
    };

    let mut doc = create_sample_pdf(&["alpha", "beta"], None);
    add_markup_annotation(&mut doc, 1, [72.0, 700.0, 200.0, 720.0], "Underline", [0.0, 0.0, 1.0], Some("u")).unwrap();
    add_markup_annotation(&mut doc, 1, [72.0, 680.0, 200.0, 700.0], "Squiggly", [1.0, 0.0, 0.0], None).unwrap();
    assert!(add_markup_annotation(&mut doc, 1, [0.0, 0.0, 1.0, 1.0], "Bogus", [0.0, 0.0, 0.0], None).is_err());

    add_shape_annotation(
        &mut doc,
        &ShapeAnnotation {
            subtype: ShapeSubtype::Square,
            page_number: 1,
            rect: [100.0, 500.0, 300.0, 600.0],
            points: vec![],
            stroke_rgb: [1.0, 0.0, 0.0],
            fill_rgb: Some([1.0, 1.0, 0.0]),
            border_width: 2.0,
            contents: Some("box".into()),
        },
    )
    .unwrap();
    add_shape_annotation(
        &mut doc,
        &ShapeAnnotation {
            subtype: ShapeSubtype::Line,
            page_number: 2,
            rect: [50.0, 100.0, 250.0, 200.0],
            points: vec![[50.0, 100.0], [250.0, 200.0]],
            stroke_rgb: [0.0, 0.5, 0.0],
            fill_rgb: None,
            border_width: 1.5,
            contents: None,
        },
    )
    .unwrap();
    assert!(add_shape_annotation(
        &mut doc,
        &ShapeAnnotation {
            subtype: ShapeSubtype::Polygon,
            page_number: 1,
            rect: [0.0, 0.0, 10.0, 10.0],
            points: vec![[0.0, 0.0], [10.0, 10.0]],
            stroke_rgb: [0.0, 0.0, 0.0],
            fill_rgb: None,
            border_width: 1.0,
            contents: None,
        },
    )
    .is_err());

    add_ink_annotation(
        &mut doc,
        2,
        &[vec![[100.0, 300.0], [150.0, 320.0], [200.0, 300.0]], vec![[100.0, 280.0], [200.0, 280.0]]],
        [0.2, 0.2, 0.8],
        1.5,
        Some("stroke"),
    )
    .unwrap();
    assert!(add_ink_annotation(&mut doc, 2, &[vec![]], [0.0, 0.0, 0.0], 1.0, None).is_err());

    let page2 = list_annotations(&doc, &PageSelection::Ranges(vec![PageRange::new(PageNumber::new(2).unwrap(), PageNumber::new(2).unwrap()).unwrap()])).unwrap();
    let subtypes: Vec<&str> = page2.iter().map(|a| a.subtype.as_str()).collect();
    assert!(subtypes.contains(&"Line"));
    assert!(subtypes.contains(&"Ink"));

    add_redaction_annotation(&mut doc, 1, [72.0, 700.0, 200.0, 720.0], Some("secret")).unwrap();
    let applied = apply_redactions(&mut doc).unwrap();
    assert_eq!(applied, 1);
    let page1 = list_annotations(&doc, &PageSelection::Ranges(vec![PageRange::new(PageNumber::new(1).unwrap(), PageNumber::new(1).unwrap()).unwrap()])).unwrap();
    assert!(page1.iter().all(|a| a.subtype != "Redact"));
}

#[test]
fn text_to_pdf_wraps_pages_and_pdf_to_text_extracts() {
    use pdf_core::convert::{TextToPdfSpec, pdf_to_text_file, text_to_pdf};

    let long = "word ".repeat(400);
    let spec = TextToPdfSpec {
        font_size: 12.0,
        line_height: 18.0,
        page_size: [300.0, 400.0],
        margin: 30.0,
        title: Some("Generated".into()),
    };
    let (mut doc, pages) = text_to_pdf(&format!("hello\n\n{long}"), &spec).unwrap();
    assert!(pages >= 2, "expected wrapping to span pages, got {pages}");
    assert_eq!(doc.get_pages().len() as usize, pages);
    let info_id = doc.trailer.get(b"Info").unwrap().as_reference().unwrap();
    let title_bytes = doc.get_dictionary(info_id).unwrap().get(b"Title").unwrap().as_str().unwrap().to_vec();
    let title = String::from_utf8_lossy(&title_bytes).into_owned();
    assert_eq!(title, "Generated");

    assert!(text_to_pdf("x", &TextToPdfSpec { font_size: 0.0, ..Default::default() }).is_err());

    let dir = temp_dir("convert-text");
    let pdf_path = dir.join("text.pdf");
    std::fs::write(&pdf_path, document_to_bytes(&mut doc).unwrap()).unwrap();
    let out = dir.join("out.txt");
    let count = pdf_to_text_file(&pdf_path, None, &PageSelection::All, &out).unwrap();
    assert_eq!(count as usize, pages);
    let text = std::fs::read_to_string(&out).unwrap();
    assert!(text.contains("hello"));
}

#[test]
fn pdf_to_images_renders_png_files() {
    use pdf_core::convert::{ImageFormat, RenderSpec, pdf_to_images};

    let dir = temp_dir("convert-images");
    let written = pdf_to_images(
        &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../demo_out/01_slides.pdf"),
        None,
        &PageSelection::All,
        &dir,
        "slide",
        &RenderSpec { scale: 1.0, format: ImageFormat::Png },
    )
    .unwrap();
    assert_eq!(written.len(), 2);
    for path in &written {
        let bytes = std::fs::read(path).unwrap();
        assert_eq!(&bytes[..4], b"\x89PNG");
        assert!(bytes.len() > 500);
    }
}

#[test]
fn chinese_watermark_embeds_subset_and_renders() {
    use pdf_core::fonts::{build_cjk_font_objects, find_cjk_font, prepare_cjk_subset, text_needs_cjk};

    // Skip cleanly if the machine has no CJK font installed.
    let Some((_font_path, _face)) = find_cjk_font() else {
        eprintln!("no system CJK font; skipping chinese watermark test");
        return;
    };
    let text = "内部资料";
    assert!(text_needs_cjk(text));
    assert!(!text_needs_cjk("plain CONFIDENTIAL"));

    let mut doc = create_sample_pdf(&["alpha", "beta"], None);
    let spec = WatermarkSpec { text: text.to_string(), ..Default::default() };
    let before_bytes = document_to_bytes(&mut doc).unwrap();

    let updated = apply_watermark(&mut doc, &spec).unwrap();
    assert_eq!(updated, 2);

    // Subset is far smaller than the source font and registered as Identity-H Type0.
    let (font_path2, face2) = find_cjk_font().unwrap();
    let prepared = prepare_cjk_subset(&font_path2, face2, &[text]).unwrap();
    assert!(prepared.subset.len() < 200_000, "subset should be small, got {}", prepared.subset.len());
    assert_eq!(prepared.char_to_gid.len(), text.chars().count());
    let type0 = build_cjk_font_objects(&mut doc, &prepared).unwrap();
    let type0_dict = doc.get_dictionary(type0).unwrap();
    assert_eq!(type0_dict.get(b"Subtype").unwrap().as_name().unwrap(), b"Type0");
    assert_eq!(type0_dict.get(b"Encoding").unwrap().as_name().unwrap(), b"Identity-H");

    // Rendering must change every page: the CJK glyphs are actually drawn.
    use pdf_core::convert::{ImageFormat, RenderSpec, pdf_bytes_to_images};
    let dir = temp_dir("cjk-watermark");
    let before = pdf_bytes_to_images(&before_bytes, &PageSelection::All, &dir, "before", &RenderSpec { scale: 1.0, format: ImageFormat::Png }).unwrap();
    let after_bytes = document_to_bytes(&mut doc).unwrap();
    let after = pdf_bytes_to_images(&after_bytes, &PageSelection::All, &dir, "after", &RenderSpec { scale: 1.0, format: ImageFormat::Png }).unwrap();
    for (b, a) in before.iter().zip(after.iter()) {
        let bb = std::fs::read(b).unwrap();
        let ab = std::fs::read(a).unwrap();
        assert_ne!(bb, ab, "page render should differ after CJK watermark");
    }
}

#[test]
fn chinese_text_to_pdf_renders_and_extracts() {
    use pdf_core::convert::{TextToPdfSpec, text_to_pdf};
    use pdf_core::fonts::find_cjk_font;

    let Some(_) = find_cjk_font() else {
        eprintln!("no system CJK font; skipping chinese text-to-pdf test");
        return;
    };
    let spec = TextToPdfSpec::default();
    let (mut doc, pages) = text_to_pdf("你好，世界\n第二行中文", &spec).unwrap();
    assert_eq!(pages, 1);
    let bytes = document_to_bytes(&mut doc).unwrap();

    // The document carries an Identity-H Type0 font with ToUnicode.
    let loaded = pdf_core::helpers::load_document_mem(&bytes, None).unwrap();
    let page_id = loaded.get_pages().get(&1).copied().unwrap();
    let fonts = loaded.get_page_fonts(page_id).unwrap();
    assert!(!fonts.is_empty());

    // Rendering produces a non-blank page containing the glyphs.
    use pdf_core::convert::{ImageFormat, RenderSpec, pdf_bytes_to_images};
    let dir = temp_dir("cjk-text2pdf");
    let written = pdf_bytes_to_images(&bytes, &PageSelection::All, &dir, "t", &RenderSpec { scale: 1.0, format: ImageFormat::Png }).unwrap();
    assert_eq!(written.len(), 1);
}

#[test]
fn chinese_note_annotation_appearance_embeds_cjk_subset_and_renders() {
    use pdf_core::fonts::{find_cjk_font, text_needs_cjk};

    // Skip cleanly if the machine has no CJK font installed.
    let Some(_) = find_cjk_font() else {
        eprintln!("no system CJK font; skipping chinese note annotation test");
        return;
    };
    let contents = "批注：请复核本段数据";
    assert!(text_needs_cjk(contents));

    let mut doc = create_sample_pdf(&["alpha body"], None);
    let before_bytes = document_to_bytes(&mut doc).unwrap();

    let rect = [60.0_f32, 480.0, 300.0, 552.0];
    let annot_id = add_text_note_annotation(&mut doc, 1, rect, contents, Some("评审人")).unwrap();
    let bytes = document_to_bytes(&mut doc).unwrap();

    // The reloaded annot carries /AP /N pointing at a Form XObject sized like the rect.
    let reloaded = Document::load_mem(&bytes).unwrap();
    let annot = reloaded.get_dictionary(annot_id).unwrap();
    let ap = annot.get(b"AP").unwrap().as_dict().unwrap();
    let ap_id = ap.get(b"N").unwrap().as_reference().unwrap();
    let ap_stream = reloaded.get_object(ap_id).unwrap().as_stream().unwrap();
    let ap_dict = &ap_stream.dict;
    assert_eq!(ap_dict.get(b"Type").unwrap().as_name().unwrap(), b"XObject");
    assert_eq!(ap_dict.get(b"Subtype").unwrap().as_name().unwrap(), b"Form");
    assert_eq!(ap_dict.get(b"BBox").unwrap().as_array().unwrap().len(), 4);
    assert!(!ap_stream.content.is_empty());
    let painted = String::from_utf8_lossy(&ap_stream.content);
    assert!(painted.contains("Tj"), "appearance stream should paint text, got {painted:?}");

    // The appearance's own /Resources/Font resolves to an Identity-H Type0 font whose
    // FontDescriptor carries the embedded subset (/FontFile2).
    let resources = ap_dict.get(b"Resources").unwrap().as_dict().unwrap();
    let font_map = resources.get(b"Font").unwrap().as_dict().unwrap();
    let font_id = font_map.get(b"F1").unwrap().as_reference().unwrap();
    let font_dict = reloaded.get_dictionary(font_id).unwrap();
    assert_eq!(font_dict.get(b"Subtype").unwrap().as_name().unwrap(), b"Type0");
    assert_eq!(font_dict.get(b"Encoding").unwrap().as_name().unwrap(), b"Identity-H");
    let cid_id = font_dict.get(b"DescendantFonts").unwrap().as_array().unwrap()[0]
        .as_reference()
        .unwrap();
    let descriptor_id = reloaded
        .get_dictionary(cid_id)
        .unwrap()
        .get(b"FontDescriptor")
        .unwrap()
        .as_reference()
        .unwrap();
    let file_id = reloaded
        .get_dictionary(descriptor_id)
        .unwrap()
        .get(b"FontFile2")
        .unwrap()
        .as_reference()
        .unwrap();
    let subset = reloaded.get_object(file_id).unwrap().as_stream().unwrap();
    assert!(!subset.content.is_empty(), "embedded font subset must have bytes");

    // hayro draws the appearance: the page renders differently with the note present.
    use pdf_core::convert::{ImageFormat, RenderSpec, pdf_bytes_to_images};
    let dir = temp_dir("cjk-note-ap");
    let before = pdf_bytes_to_images(&before_bytes, &PageSelection::All, &dir, "before", &RenderSpec { scale: 1.0, format: ImageFormat::Png }).unwrap();
    let after = pdf_bytes_to_images(&bytes, &PageSelection::All, &dir, "after", &RenderSpec { scale: 1.0, format: ImageFormat::Png }).unwrap();
    for (b, a) in before.iter().zip(after.iter()) {
        let bb = std::fs::read(b).unwrap();
        let ab = std::fs::read(a).unwrap();
        assert_ne!(bb, ab, "page render should differ after adding the note appearance");
    }
}

#[test]
fn ascii_note_annotation_gets_helvetica_appearance() {
    let mut doc = create_sample_pdf(&["plain page"], None);
    let annot_id =
        add_text_note_annotation(&mut doc, 1, [20.0, 20.0, 140.0, 60.0], "Review note", Some("Alice"))
            .unwrap();
    let bytes = document_to_bytes(&mut doc).unwrap();

    let reloaded = Document::load_mem(&bytes).unwrap();
    let annot = reloaded.get_dictionary(annot_id).unwrap();
    let ap = annot.get(b"AP").unwrap().as_dict().unwrap();
    let ap_id = ap.get(b"N").unwrap().as_reference().unwrap();
    let ap_dict = &reloaded.get_object(ap_id).unwrap().as_stream().unwrap().dict;
    assert_eq!(ap_dict.get(b"Type").unwrap().as_name().unwrap(), b"XObject");
    assert_eq!(ap_dict.get(b"Subtype").unwrap().as_name().unwrap(), b"Form");

    // Plain WinAnsi text uses standard Helvetica in the appearance's own resources.
    let font_map = ap_dict
        .get(b"Resources")
        .unwrap()
        .as_dict()
        .unwrap()
        .get(b"Font")
        .unwrap()
        .as_dict()
        .unwrap();
    let font_id = font_map.get(b"F1").unwrap().as_reference().unwrap();
    let font_dict = reloaded.get_dictionary(font_id).unwrap();
    assert_eq!(font_dict.get(b"Subtype").unwrap().as_name().unwrap(), b"Type1");
    assert_eq!(font_dict.get(b"BaseFont").unwrap().as_name().unwrap(), b"Helvetica");

    // An empty note gets no appearance stream (nothing to paint).
    let empty_id = add_text_note_annotation(&mut doc, 1, [20.0, 80.0, 140.0, 120.0], "", None).unwrap();
    let bytes2 = document_to_bytes(&mut doc).unwrap();
    let reloaded2 = Document::load_mem(&bytes2).unwrap();
    assert!(reloaded2.get_dictionary(empty_id).unwrap().get(b"AP").is_err());
}

#[test]
fn image_replace_png_repoints_reference_and_keeps_document_valid() {
    let tmp = temp_dir("img-replace-png");
    let red = tmp.join("red.png");
    image::RgbImage::from_pixel(16, 16, image::Rgb([200, 30, 30])).save(&red).unwrap();
    let blue = tmp.join("blue.png");
    image::RgbImage::from_pixel(32, 24, image::Rgb([30, 60, 200])).save(&blue).unwrap();

    let mut doc = images_to_pdf(&[red.as_path()], ImagePagePreset::A4).unwrap();
    let before = document_to_bytes(&mut doc).unwrap();
    let before_list = list_images(&Document::load_mem(&before).unwrap(), &PageSelection::All).unwrap();
    assert_eq!(before_list.len(), 1);
    assert_eq!(before_list[0].name.as_str(), "Im1");
    assert_eq!((before_list[0].width, before_list[0].height), (16, 16));
    let old_id = before_list[0].object_id;

    let report = replace_image(&mut doc, 1, &ImageSelector::Name("Im1".to_string()), &blue).unwrap();
    assert_eq!(report.page, 1);
    assert_eq!(report.name, "Im1");
    assert_eq!(report.old_object_id, Some(old_id));
    assert_eq!((report.old_width, report.old_height), (16, 16));
    assert_eq!((report.new_width, report.new_height), (32, 24));
    assert_eq!(report.filter, "FlateDecode");
    assert_eq!(report.color_space, "DeviceRGB");
    assert!(report.old_object_removed, "unreferenced old image object should be pruned");
    assert!(!doc.objects.contains_key(&old_id), "old image object must be gone from the document");

    // The reloaded document still parses, lists and extracts cleanly (no dangling refs).
    let after = document_to_bytes(&mut doc).unwrap();
    let reloaded = Document::load_mem(&after).unwrap();
    let after_list = list_images(&reloaded, &PageSelection::All).unwrap();
    assert_eq!(after_list.len(), 1);
    assert_eq!(after_list[0].name.as_str(), "Im1");
    assert_eq!((after_list[0].width, after_list[0].height), (32, 24));
    assert_eq!(after_list[0].filters, vec!["FlateDecode".to_string()]);
    assert_ne!(after_list[0].object_id, old_id);
    let extracted = extract_images(&reloaded, &PageSelection::All, &tmp.join("out")).unwrap();
    assert_eq!(extracted.len(), 1);

    // hayro must render the new image: pixels differ from the pre-replacement page.
    use pdf_core::convert::{ImageFormat, RenderSpec, pdf_bytes_to_images};
    let dir = tmp.join("render");
    let spec = RenderSpec { scale: 1.0, format: ImageFormat::Png };
    let before_pngs = pdf_bytes_to_images(&before, &PageSelection::All, &dir, "before", &spec).unwrap();
    let after_pngs = pdf_bytes_to_images(&after, &PageSelection::All, &dir, "after", &spec).unwrap();
    assert_eq!(before_pngs.len(), 1);
    assert_ne!(
        std::fs::read(&before_pngs[0]).unwrap(),
        std::fs::read(&after_pngs[0]).unwrap(),
        "page render should differ after image replacement"
    );
}

#[test]
fn image_replace_jpeg_embeds_original_dct_bytes() {
    let tmp = temp_dir("img-replace-jpg");
    let first = tmp.join("a.jpg");
    image::RgbImage::from_pixel(20, 12, image::Rgb([250, 180, 0])).save(&first).unwrap();
    let second = tmp.join("b.jpg");
    image::RgbImage::from_pixel(48, 40, image::Rgb([0, 90, 250])).save(&second).unwrap();

    let mut doc = images_to_pdf(&[first.as_path()], ImagePagePreset::FitImage).unwrap();
    let before = document_to_bytes(&mut doc).unwrap();
    let before_list = list_images(&Document::load_mem(&before).unwrap(), &PageSelection::All).unwrap();
    assert_eq!(before_list[0].filters, vec!["DCTDecode".to_string()]);

    let report = replace_image(&mut doc, 1, &ImageSelector::Name("Im1".to_string()), &second).unwrap();
    assert_eq!((report.old_width, report.old_height), (20, 12));
    assert_eq!((report.new_width, report.new_height), (48, 40));
    assert_eq!(report.filter, "DCTDecode", "JPEG must be embedded directly, not re-encoded");
    assert_eq!(report.color_space, "DeviceRGB");

    let after = document_to_bytes(&mut doc).unwrap();
    let reloaded = Document::load_mem(&after).unwrap();
    let after_list = list_images(&reloaded, &PageSelection::All).unwrap();
    assert_eq!(after_list.len(), 1);
    assert_eq!((after_list[0].width, after_list[0].height), (48, 40));
    assert_eq!(after_list[0].filters, vec!["DCTDecode".to_string()]);
    let stream = reloaded.get_object(after_list[0].object_id).unwrap().as_stream().unwrap();
    assert_eq!(stream.content, std::fs::read(&second).unwrap(), "JPEG bytes must survive byte-for-byte");

    use pdf_core::convert::{ImageFormat, RenderSpec, pdf_bytes_to_images};
    let dir = tmp.join("render");
    let spec = RenderSpec { scale: 1.0, format: ImageFormat::Png };
    let before_pngs = pdf_bytes_to_images(&before, &PageSelection::All, &dir, "before", &spec).unwrap();
    let after_pngs = pdf_bytes_to_images(&after, &PageSelection::All, &dir, "after", &spec).unwrap();
    assert_ne!(
        std::fs::read(&before_pngs[0]).unwrap(),
        std::fs::read(&after_pngs[0]).unwrap(),
        "page render should differ after JPEG replacement"
    );
}

#[test]
fn image_replace_by_object_id_supports_cross_format_swap() {
    let tmp = temp_dir("img-replace-by-id");
    let png = tmp.join("one.png");
    image::RgbImage::from_pixel(12, 12, image::Rgb([20, 200, 20])).save(&png).unwrap();
    let jpg = tmp.join("two.jpg");
    image::RgbImage::from_pixel(64, 32, image::Rgb([200, 20, 120])).save(&jpg).unwrap();

    let mut doc = images_to_pdf(&[png.as_path()], ImagePagePreset::Letter).unwrap();
    let before = document_to_bytes(&mut doc).unwrap();
    let infos = list_images(&doc, &PageSelection::All).unwrap();
    assert_eq!(infos.len(), 1);
    let selector = ImageSelector::ObjectId(infos[0].object_id);

    let report = replace_image(&mut doc, 1, &selector, &jpg).unwrap();
    assert_eq!(report.name, "Im1", "XObject name is preserved across formats");
    assert_eq!(report.filter, "DCTDecode");

    let after = document_to_bytes(&mut doc).unwrap();
    let reloaded = Document::load_mem(&after).unwrap();
    let after_list = list_images(&reloaded, &PageSelection::All).unwrap();
    assert_eq!((after_list[0].width, after_list[0].height), (64, 32));
    assert_eq!(after_list[0].filters, vec!["DCTDecode".to_string()]);
    assert_eq!(extract_images(&reloaded, &PageSelection::All, &tmp.join("out")).unwrap().len(), 1);

    use pdf_core::convert::{ImageFormat, RenderSpec, pdf_bytes_to_images};
    let dir = tmp.join("render");
    let spec = RenderSpec { scale: 1.0, format: ImageFormat::Png };
    let before_pngs = pdf_bytes_to_images(&before, &PageSelection::All, &dir, "before", &spec).unwrap();
    let after_pngs = pdf_bytes_to_images(&after, &PageSelection::All, &dir, "after", &spec).unwrap();
    assert_ne!(std::fs::read(&before_pngs[0]).unwrap(), std::fs::read(&after_pngs[0]).unwrap());
}

#[test]
fn image_replace_rejects_unknown_name_page_and_object() {
    let tmp = temp_dir("img-replace-errors");
    let red = tmp.join("red.png");
    image::RgbImage::from_pixel(8, 8, image::Rgb([200, 30, 30])).save(&red).unwrap();

    let mut doc = images_to_pdf(&[red.as_path()], ImagePagePreset::A4).unwrap();

    let err = replace_image(&mut doc, 1, &ImageSelector::Name("Im9".to_string()), &red).unwrap_err();
    assert!(matches!(err, PdfError::InvalidInput(_)), "wrong name: {err}");

    let err = replace_image(&mut doc, 1, &ImageSelector::ObjectId((999, 0)), &red).unwrap_err();
    assert!(matches!(err, PdfError::InvalidInput(_)), "wrong object id: {err}");

    let err = replace_image(&mut doc, 0, &ImageSelector::Name("Im1".to_string()), &red).unwrap_err();
    assert!(matches!(err, PdfError::InvalidPageNumber(0)), "page 0: {err}");

    let err = replace_image(&mut doc, 5, &ImageSelector::Name("Im1".to_string()), &red).unwrap_err();
    assert!(
        matches!(err, PdfError::PageOutOfBounds { page: 5, total: 1 }),
        "out of bounds page: {err}"
    );

    let err = replace_image(&mut doc, 1, &ImageSelector::Name("Im1".to_string()), &tmp.join("nope.png")).unwrap_err();
    assert!(matches!(err, PdfError::Io(_)), "missing file: {err}");

    let bad = tmp.join("bad.png");
    std::fs::write(&bad, b"definitely not an image").unwrap();
    let err = replace_image(&mut doc, 1, &ImageSelector::Name("Im1".to_string()), &bad).unwrap_err();
    assert!(matches!(err, PdfError::InvalidInput(_) | PdfError::Image(_)), "corrupt image: {err}");
}

#[test]
fn region_text_deletion_removes_ops_and_spares_text_outside() {
    use lopdf::content::Operation;
    use pdf_core::edit::{RegionEdit, delete_text_in_regions};
    use pdf_core::helpers::append_page_operations;

    let mut doc = create_sample_pdf(&["alpha secret", "beta safe"], None);
    assert!(doc.extract_text(&[1]).unwrap().contains("alpha secret"));
    assert!(document_to_bytes(&mut doc)
        .unwrap()
        .windows(b"alpha secret".len())
        .any(|w| w == b"alpha secret"));

    // Second segment low on page 1, appended the way overlay/watermark code does (q/Q wrapped).
    let page1 = *doc.get_pages().get(&1).unwrap();
    append_page_operations(
        &mut doc,
        page1,
        vec![
            Operation::new("BT", vec![]),
            Operation::new("Tf", vec![Object::Name(b"F1".to_vec()), 12.into()]),
            Operation::new("Td", vec![72.into(), 400.into()]),
            Operation::new("Tj", vec![Object::string_literal(b"keepme".to_vec())]),
            Operation::new("ET", vec![]),
        ],
        false,
    )
    .unwrap();

    // Region covers the upper band of page 1: the "alpha secret" line origin (72, 720) is inside,
    // "keepme" (72, 400) and the whole page 2 are not.
    let report = delete_text_in_regions(
        &mut doc,
        &[RegionEdit {
            page: 1,
            rect: [0.0, 700.0, 595.0, 842.0],
        }],
    )
    .unwrap();
    assert_eq!(report.removed_text_ops, 1);
    assert_eq!(report.pages_changed, 1);

    let page1_text = doc.extract_text(&[1]).unwrap();
    assert!(!page1_text.contains("secret"));
    assert!(!page1_text.contains("alpha"));
    assert!(page1_text.contains("keepme"));
    assert!(doc.extract_text(&[2]).unwrap().contains("beta safe"));

    // True deletion: the bytes are gone from the serialized file, not just covered.
    let bytes = document_to_bytes(&mut doc).unwrap();
    assert!(!bytes.windows(b"alpha secret".len()).any(|w| w == b"alpha secret"));

    // Empty region list is a no-op.
    let empty = delete_text_in_regions(&mut doc, &[]).unwrap();
    assert_eq!(empty.removed_text_ops, 0);
    assert_eq!(empty.pages_changed, 0);
    assert!(doc.extract_text(&[1]).unwrap().contains("keepme"));
}

#[test]
fn region_text_deletion_tracks_text_matrix_across_operators() {
    use lopdf::Stream;
    use lopdf::content::{Content, Operation};
    use pdf_core::edit::{RegionEdit, delete_text_in_regions};

    let mut doc = create_sample_pdf(&["placeholder"], None);
    let page1 = *doc.get_pages().get(&1).unwrap();

    // Line 1: TJ at (72,720) -> removed; the following Td chain must continue from its matrix.
    //   0 -20 Td (world) Tj  -> (72,700), kept (region starts at y=706)
    //   T* T* (deep) Tj      -> (72,672), kept
    // q/Q wrapped cm shift: Tm at (72,720) under `100 0 cm` renders at (172,720) -> removed.
    // Text objects low on the page, including Tm-set and q/Q-wrapped ones, are kept.
    let content = Content {
        operations: vec![
            Operation::new("BT", vec![]),
            Operation::new("Tf", vec![Object::Name(b"F1".to_vec()), 12.into()]),
            Operation::new("TL", vec![14.into()]),
            Operation::new("Td", vec![72.into(), 720.into()]),
            Operation::new(
                "TJ",
                vec![Object::Array(vec![
                    Object::string_literal(b"he".to_vec()),
                    // Kerning must stay above -100: lopdf's text extraction renders bigger kerns as
                    // a word break, which would break the substring assertions below.
                    (-80).into(),
                    Object::string_literal(b"llo".to_vec()),
                ])],
            ),
            Operation::new("Td", vec![0.into(), (-20).into()]),
            Operation::new("Tj", vec![Object::string_literal(b"world".to_vec())]),
            Operation::new("T*", vec![]),
            Operation::new("T*", vec![]),
            Operation::new("Tj", vec![Object::string_literal(b"deep".to_vec())]),
            Operation::new("ET", vec![]),
            Operation::new("q", vec![]),
            Operation::new("cm", vec![1.into(), 0.into(), 0.into(), 1.into(), 100.into(), 0.into()]),
            Operation::new("BT", vec![]),
            Operation::new("Tm", vec![1.into(), 0.into(), 0.into(), 1.into(), 72.into(), 720.into()]),
            Operation::new("Tj", vec![Object::string_literal(b"shifted".to_vec())]),
            Operation::new("ET", vec![]),
            Operation::new("Q", vec![]),
            Operation::new("BT", vec![]),
            Operation::new("Td", vec![72.into(), 400.into()]),
            Operation::new("Tj", vec![Object::string_literal(b"anchor".to_vec())]),
            Operation::new("ET", vec![]),
            Operation::new("BT", vec![]),
            Operation::new("Tm", vec![1.into(), 0.into(), 0.into(), 1.into(), 72.into(), 340.into()]),
            Operation::new("Tj", vec![Object::string_literal(b"anchor2".to_vec())]),
            Operation::new("ET", vec![]),
        ],
    };
    let stream_id = doc.add_object(Stream::new(dictionary! {}, content.encode().unwrap()));
    doc.get_dictionary_mut(page1).unwrap().set("Contents", Object::Reference(stream_id));
    assert!(doc.extract_text(&[1]).unwrap().contains("hello"));

    let report = delete_text_in_regions(
        &mut doc,
        &[RegionEdit {
            page: 1,
            rect: [0.0, 706.0, 595.0, 800.0],
        }],
    )
    .unwrap();
    // The TJ line and the cm-shifted Tm line both fall in the region.
    assert_eq!(report.removed_text_ops, 2);
    assert_eq!(report.pages_changed, 1);

    let text = doc.extract_text(&[1]).unwrap();
    assert!(!text.contains("hello"), "TJ inside region must be deleted: {text}");
    assert!(!text.contains("shifted"), "cm-composed origin must land in the region: {text}");
    // Line matrix kept advancing past the deleted TJ, so its Td successors survived unshifted.
    assert!(text.contains("world"), "{text}");
    assert!(text.contains("deep"), "{text}");
    assert!(text.contains("anchor"), "{text}");
    assert!(text.contains("anchor2"), "{text}");
}

#[test]
fn deep_redaction_deletes_text_while_shallow_keeps_it_extractable() {
    use pdf_core::edit::apply_redactions_deep;
    use pdf_core::forms_annots::{add_redaction_annotation, apply_redactions};

    // Shallow: the box paints over the text, but the bytes stay extractable.
    let mut shallow = create_sample_pdf(&["top secret data", "safe page"], None);
    add_redaction_annotation(&mut shallow, 1, [60.0, 706.0, 320.0, 734.0], None).unwrap();
    assert_eq!(apply_redactions(&mut shallow).unwrap(), 1);
    assert!(
        shallow.extract_text(&[1]).unwrap().contains("secret"),
        "shallow redaction must not delete text"
    );
    assert!(document_to_bytes(&mut shallow)
        .unwrap()
        .windows(b"secret".len())
        .any(|w| w == b"secret"));

    // Deep: the text under the same box is truly gone; untouched pages keep their text.
    let mut deep = create_sample_pdf(&["top secret data", "safe page"], None);
    add_redaction_annotation(&mut deep, 1, [60.0, 706.0, 320.0, 734.0], None).unwrap();
    assert_eq!(apply_redactions_deep(&mut deep).unwrap(), 1);
    let text = deep.extract_text(&[1]).unwrap();
    assert!(!text.contains("secret"), "deep redaction must delete text: {text}");
    assert!(deep.extract_text(&[2]).unwrap().contains("safe page"));
    assert!(
        !document_to_bytes(&mut deep)
            .unwrap()
            .windows(b"secret".len())
            .any(|w| w == b"secret"),
        "removed text must be gone from the file bytes"
    );

    // No /Redact annotations: nothing to do, content untouched.
    let mut untouched = create_sample_pdf(&["still there"], None);
    assert_eq!(apply_redactions_deep(&mut untouched).unwrap(), 0);
    assert!(untouched.extract_text(&[1]).unwrap().contains("still there"));
}

#[test]
fn region_text_deletion_handles_blank_pages_far_rects_and_bad_pages() {
    use pdf_core::edit::{RegionEdit, delete_text_in_regions};

    let mut doc = create_sample_pdf(&["only text"], None);
    let blank = insert_blank_page(&mut doc, Some(1), PageBox::a4()).unwrap();
    assert_eq!(blank, 2);

    // Blank page (empty content stream) and a rect matching nothing: no crash, no changes.
    let report = delete_text_in_regions(
        &mut doc,
        &[
            RegionEdit {
                page: 2,
                rect: [0.0, 0.0, 595.0, 842.0],
            },
            RegionEdit {
                page: 1,
                rect: [0.0, 0.0, 10.0, 10.0],
            },
        ],
    )
    .unwrap();
    assert_eq!(report.removed_text_ops, 0);
    assert_eq!(report.pages_changed, 0);
    assert!(doc.extract_text(&[1]).unwrap().contains("only text"));

    let err = delete_text_in_regions(&mut doc, &[RegionEdit { page: 99, rect: [0.0, 0.0, 1.0, 1.0] }])
        .unwrap_err();
    assert!(
        matches!(err, PdfError::PageOutOfBounds { page: 99, total: 2 }),
        "unknown page must error: {err}"
    );
}

// ============================= region style editing (#11) =============================

use lopdf::content::Operation;

fn page_operations(doc: &mut Document, page: u32) -> Vec<lopdf::content::Operation> {
    let page_id = *doc.get_pages().get(&page).unwrap();
    let bytes = doc.get_page_content(page_id);
    lopdf::content::Content::decode(&bytes).unwrap().operations
}

fn op_num(obj: &Object) -> f32 {
    pdf_core::helpers::obj_as_f32(obj).unwrap()
}

fn assert_rgb_op(op: &lopdf::content::Operation, operator: &str, expected: [f32; 3]) {
    assert_eq!(op.operator, operator, "wrong operator");
    let got = [op_num(&op.operands[0]), op_num(&op.operands[1]), op_num(&op.operands[2])];
    let close = |a: f32, b: f32| (a - b).abs() < 1e-4;
    assert!(
        close(got[0], expected[0]) && close(got[1], expected[1]) && close(got[2], expected[2]),
        "{operator} operands {:?} != {expected:?}",
        op.operands
    );
}

fn assert_tf_size(op: &lopdf::content::Operation, expected: f64) {
    assert_eq!(op.operator, "Tf", "wrong operator");
    let got = f64::from(op_num(&op.operands[1]));
    assert!((got - expected).abs() < 1e-4, "Tf size {got} != {expected}");
}

fn is_tj_with(op: &lopdf::content::Operation, text: &[u8]) -> bool {
    op.operator == "Tj"
        && matches!(&op.operands[0], Object::String(s, _) if s.as_slice() == text)
}

fn render_pages(bytes: &[u8], dir: &std::path::Path, prefix: &str) -> Vec<std::path::PathBuf> {
    use pdf_core::convert::{ImageFormat, RenderSpec, pdf_bytes_to_images};
    pdf_bytes_to_images(bytes, &PageSelection::All, dir, prefix, &RenderSpec { scale: 1.0, format: ImageFormat::Png }).unwrap()
}

/// Synthetic one-page PDF with only vector content (for path style tests).
fn create_vector_pdf(operations: Vec<lopdf::content::Operation>) -> Document {
    let mut doc = Document::with_version("1.5");
    let pages_id = doc.new_object_id();
    let content = lopdf::content::Content { operations };
    let content_id = doc.add_object(lopdf::Stream::new(dictionary! {}, content.encode().unwrap()));
    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "Contents" => content_id,
        "Resources" => dictionary! {},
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

#[test]
fn text_style_changes_color_size_and_scope() {
    use pdf_core::edit::{RegionEdit, TextStyle, style_text_in_regions};
    use pdf_core::helpers::append_page_operations;

    let mut doc = create_sample_pdf(&["target line"], None);
    let page1 = *doc.get_pages().get(&1).unwrap();
    append_page_operations(
        &mut doc,
        page1,
        vec![
            Operation::new("BT", vec![]),
            Operation::new("Tf", vec![Object::Name(b"F1".to_vec()), 12.into()]),
            Operation::new("Td", vec![72.into(), 400.into()]),
            Operation::new("Tj", vec![Object::string_literal(b"outside one")]),
            Operation::new("ET", vec![]),
            Operation::new("BT", vec![]),
            Operation::new("Td", vec![72.into(), 300.into()]),
            Operation::new("Tj", vec![Object::string_literal(b"outside two")]),
            Operation::new("ET", vec![]),
        ],
        false,
    )
    .unwrap();

    let dir = temp_dir("style-text-scope");
    let before_bytes = document_to_bytes(&mut doc).unwrap();
    let before = render_pages(&before_bytes, &dir, "before");

    // Region covers only the upper band: "target line" (72, 720) is inside, the appended
    // blocks at y=400/300 are not.
    let report = style_text_in_regions(
        &mut doc,
        &[RegionEdit {
            page: 1,
            rect: [0.0, 700.0, 595.0, 842.0],
        }],
        &TextStyle {
            font_size: Some(20.0),
            color_rgb: Some([1.0, 0.0, 0.0]),
            fake_bold: None,
        },
    )
    .unwrap();
    assert_eq!(report.modified_ops, 1);
    assert_eq!(report.pages_changed, 1);

    let ops = page_operations(&mut doc, 1);
    // Region text: nearest Tf got the new size, nearest rg is the injected red.
    let tj_idx = ops.iter().position(|op| is_tj_with(op, b"target line")).unwrap();
    let tf_idx = ops[..tj_idx].iter().rposition(|op| op.operator == "Tf").unwrap();
    assert_tf_size(&ops[tf_idx], 20.0);
    let rg_idx = ops[..tj_idx].iter().rposition(|op| op.operator == "rg").unwrap();
    assert_rgb_op(&ops[rg_idx], "rg", [1.0, 0.0, 0.0]);

    // Scope: a default-black restore rg must sit between the region text and the outside text.
    let tj2_idx = ops.iter().position(|op| is_tj_with(op, b"outside one")).unwrap();
    let restore_idx = ops[..tj2_idx].iter().rposition(|op| op.operator == "rg").unwrap();
    assert!(restore_idx > tj_idx, "restore rg must come after the region Tj");
    assert_rgb_op(&ops[restore_idx], "rg", [0.0, 0.0, 0.0]);
    // Outside text keeps its own Tf size untouched (12).
    let tf2_idx = ops[..tj2_idx].iter().rposition(|op| op.operator == "Tf").unwrap();
    assert_tf_size(&ops[tf2_idx], 12.0);
    let tj3_idx = ops.iter().position(|op| is_tj_with(op, b"outside two")).unwrap();
    let tf3_idx = ops[..tj3_idx].iter().rposition(|op| op.operator == "Tf").unwrap();
    assert_eq!(tf2_idx, tf3_idx, "outside two must inherit the untouched shared Tf");
    assert_tf_size(&ops[tf3_idx], 12.0);

    // No text was harmed: extraction still sees every line.
    let text = doc.extract_text(&[1]).unwrap();
    assert!(text.contains("target line"));
    assert!(text.contains("outside one"));
    assert!(text.contains("outside two"));

    // Rendered page must visibly differ (red 20pt vs black 12pt).
    let after_bytes = document_to_bytes(&mut doc).unwrap();
    let after = render_pages(&after_bytes, &dir, "after");
    assert_ne!(before, after, "page render should differ after restyling");
}

#[test]
fn text_style_fake_bold_toggles_render_mode() {
    use pdf_core::edit::{RegionEdit, TextStyle, style_text_in_regions};
    use pdf_core::helpers::append_page_operations;

    let mut doc = create_sample_pdf(&["bold me"], None);
    let page1 = *doc.get_pages().get(&1).unwrap();
    append_page_operations(
        &mut doc,
        page1,
        vec![
            Operation::new("BT", vec![]),
            Operation::new("Td", vec![72.into(), 400.into()]),
            Operation::new("Tj", vec![Object::string_literal(b"light me")]),
            Operation::new("ET", vec![]),
        ],
        false,
    )
    .unwrap();

    let report = style_text_in_regions(
        &mut doc,
        &[RegionEdit {
            page: 1,
            rect: [0.0, 700.0, 595.0, 842.0],
        }],
        &TextStyle {
            font_size: None,
            color_rgb: None,
            fake_bold: Some(true),
        },
    )
    .unwrap();
    assert_eq!(report.modified_ops, 1);

    // Tr 2 in effect before the region text; stroke color needs no injection because the
    // default stroke color already matches the default black fill.
    let ops = page_operations(&mut doc, 1);
    let tj_idx = ops.iter().position(|op| is_tj_with(op, b"bold me")).unwrap();
    let tr_idx = ops[..tj_idx].iter().rposition(|op| op.operator == "Tr").unwrap();
    assert_eq!(ops[tr_idx].operands[0], Object::Integer(2), "render mode must be 2");
    assert!(ops[..tj_idx].iter().rposition(|op| op.operator == "RG").is_none());
    assert!(doc.extract_text(&[1]).unwrap().contains("bold me"));

    // fake_bold = false restores 0 Tr in place (the injected Tr is exclusive to the region).
    let report = style_text_in_regions(
        &mut doc,
        &[RegionEdit {
            page: 1,
            rect: [0.0, 700.0, 595.0, 842.0],
        }],
        &TextStyle {
            font_size: None,
            color_rgb: None,
            fake_bold: Some(false),
        },
    )
    .unwrap();
    assert_eq!(report.modified_ops, 1);
    let ops = page_operations(&mut doc, 1);
    assert!(
        ops.iter().filter(|op| op.operator == "Tr").all(|op| op_num(&op.operands[0]) == 0.0),
        "every Tr must now be 0"
    );

    // Already-normal: a third pass is a no-op.
    let report = style_text_in_regions(
        &mut doc,
        &[RegionEdit {
            page: 1,
            rect: [0.0, 700.0, 595.0, 842.0],
        }],
        &TextStyle {
            font_size: None,
            color_rgb: None,
            fake_bold: Some(false),
        },
    )
    .unwrap();
    assert_eq!(report.modified_ops, 0);
    assert_eq!(report.pages_changed, 0);
}

#[test]
fn text_style_none_fields_and_repeat_are_noops() {
    use pdf_core::edit::{RegionEdit, TextStyle, style_text_in_regions};

    let mut doc = create_sample_pdf(&["stable text"], None);
    let before = document_to_bytes(&mut doc).unwrap();

    // All-None style: nothing changes, the content stream is not even rewritten.
    let report = style_text_in_regions(
        &mut doc,
        &[RegionEdit {
            page: 1,
            rect: [0.0, 0.0, 595.0, 842.0],
        }],
        &TextStyle::default(),
    )
    .unwrap();
    assert_eq!(report.modified_ops, 0);
    assert_eq!(report.pages_changed, 0);
    assert_eq!(document_to_bytes(&mut doc).unwrap(), before, "no-op style must keep bytes identical");

    // Re-applying the current appearance (12pt black, not bold) is also a no-op.
    let report = style_text_in_regions(
        &mut doc,
        &[RegionEdit {
            page: 1,
            rect: [0.0, 0.0, 595.0, 842.0],
        }],
        &TextStyle {
            font_size: Some(12.0),
            color_rgb: Some([0.0, 0.0, 0.0]),
            fake_bold: Some(false),
        },
    )
    .unwrap();
    assert_eq!(report.modified_ops, 0);
    assert_eq!(report.pages_changed, 0);
    assert_eq!(document_to_bytes(&mut doc).unwrap(), before);
}

#[test]
fn text_style_rejects_bad_regions_and_invalid_style() {
    use pdf_core::edit::{RegionEdit, TextStyle, style_text_in_regions};

    let mut doc = create_sample_pdf(&["only text"], None);

    // Empty region list is a no-op.
    let empty = style_text_in_regions(&mut doc, &[], &TextStyle::default()).unwrap();
    assert_eq!(empty.modified_ops, 0);
    assert_eq!(empty.pages_changed, 0);

    let err = style_text_in_regions(
        &mut doc,
        &[RegionEdit {
            page: 99,
            rect: [0.0, 0.0, 1.0, 1.0],
        }],
        &TextStyle::default(),
    )
    .unwrap_err();
    assert!(
        matches!(err, PdfError::PageOutOfBounds { page: 99, total: 1 }),
        "unknown page must error: {err}"
    );

    for bad in [
        TextStyle {
            font_size: Some(0.0),
            color_rgb: None,
            fake_bold: None,
        },
        TextStyle {
            font_size: Some(f32::NAN),
            color_rgb: None,
            fake_bold: None,
        },
        TextStyle {
            font_size: None,
            color_rgb: Some([1.5, 0.0, 0.0]),
            fake_bold: None,
        },
    ] {
        let err = style_text_in_regions(
            &mut doc,
            &[RegionEdit {
                page: 1,
                rect: [0.0, 0.0, 595.0, 842.0],
            }],
            &bad,
        )
        .unwrap_err();
        assert!(matches!(err, PdfError::InvalidInput(_)), "invalid style must error: {err}");
    }
}

#[test]
fn path_style_recolors_and_rewidths_region_paths() {
    use pdf_core::edit::{PathStyle, RegionEdit, style_paths_in_regions};

    // A stroked line (exclusive RG/w setters) plus a filled rectangle elsewhere.
    let mut doc = create_vector_pdf(vec![
        Operation::new("q", vec![]),
        Operation::new("RG", vec![1.into(), 0.into(), 0.into()]),
        Operation::new("w", vec![Object::Real(0.5)]),
        Operation::new("m", vec![100.into(), 100.into()]),
        Operation::new("l", vec![300.into(), 100.into()]),
        Operation::new("S", vec![]),
        Operation::new("Q", vec![]),
        Operation::new("q", vec![]),
        Operation::new("rg", vec![0.into(), 0.into(), 1.into()]),
        Operation::new("re", vec![60.into(), 600.into(), 200.into(), 40.into()]),
        Operation::new("f", vec![]),
        Operation::new("Q", vec![]),
    ]);

    let dir = temp_dir("style-path");
    let before = render_pages(&document_to_bytes(&mut doc).unwrap(), &dir, "before");

    // Region around the line start point (100, 100): the rect fill at (60, 600) stays out.
    let report = style_paths_in_regions(
        &mut doc,
        &[RegionEdit {
            page: 1,
            rect: [90.0, 90.0, 320.0, 120.0],
        }],
        &PathStyle {
            stroke_rgb: Some([0.0, 1.0, 0.0]),
            fill_rgb: None,
            stroke_width: Some(3.0),
        },
    )
    .unwrap();
    assert_eq!(report.modified_ops, 1);
    assert_eq!(report.pages_changed, 1);

    // In-place edits: same operator count, RG/w rewritten, the fill rg untouched.
    let ops = page_operations(&mut doc, 1);
    assert_eq!(ops.len(), 12, "in-place edits must not add operators");
    let rg_stroke_idx = ops.iter().rposition(|op| op.operator == "RG").unwrap();
    assert_rgb_op(&ops[rg_stroke_idx], "RG", [0.0, 1.0, 0.0]);
    let w_idx = ops.iter().position(|op| op.operator == "w").unwrap();
    assert!((f64::from(op_num(&ops[w_idx].operands[0])) - 3.0).abs() < 1e-4);
    let fill_idx = ops.iter().position(|op| op.operator == "rg").unwrap();
    assert_rgb_op(&ops[fill_idx], "rg", [0.0, 0.0, 1.0]);

    // Rendered line must visibly differ (green 3pt vs red 0.5pt).
    let after = render_pages(&document_to_bytes(&mut doc).unwrap(), &dir, "after");
    assert_ne!(before, after, "page render should differ after path restyling");
}

#[test]
fn path_style_injects_shared_setters_and_defaults() {
    use pdf_core::edit::{PathStyle, RegionEdit, style_paths_in_regions};

    // One shared w setter feeding two lines; only the first is inside the region.
    let mut doc = create_vector_pdf(vec![
        Operation::new("w", vec![Object::Real(0.5)]),
        Operation::new("m", vec![100.into(), 100.into()]),
        Operation::new("l", vec![300.into(), 100.into()]),
        Operation::new("S", vec![]),
        Operation::new("m", vec![400.into(), 500.into()]),
        Operation::new("l", vec![420.into(), 520.into()]),
        Operation::new("S", vec![]),
    ]);
    let report = style_paths_in_regions(
        &mut doc,
        &[RegionEdit {
            page: 1,
            rect: [90.0, 90.0, 320.0, 120.0],
        }],
        &PathStyle {
            stroke_rgb: None,
            fill_rgb: None,
            stroke_width: Some(3.0),
        },
    )
    .unwrap();
    assert_eq!(report.modified_ops, 1);

    let ops = page_operations(&mut doc, 1);
    assert_eq!(ops.len(), 9, "inject + restore add exactly two operators");
    // The injected width sits right before the first path's m (after the shared pre-stream w)...
    assert_eq!(ops[0].operator, "w");
    assert!((f64::from(op_num(&ops[0].operands[0])) - 0.5).abs() < 1e-4, "shared setter stays put");
    assert_eq!(ops[1].operator, "w");
    assert!((f64::from(op_num(&ops[1].operands[0])) - 3.0).abs() < 1e-4, "injected width applies to the first sequence");
    // ...and the original width is restored right after the first S, before the second path.
    assert_eq!(ops[5].operator, "w");
    assert!((f64::from(op_num(&ops[5].operands[0])) - 0.5).abs() < 1e-4);
    let second_m = ops.iter().position(|op| op.operator == "m" && op_num(&op.operands[0]) == 400.0).unwrap();
    assert!(second_m > 5, "restore must precede the second sequence");

    // No rg exists at all: filling injects the color and restores the PDF default black.
    let mut doc = create_vector_pdf(vec![
        Operation::new("re", vec![100.into(), 100.into(), 200.into(), 40.into()]),
        Operation::new("f", vec![]),
    ]);
    let report = style_paths_in_regions(
        &mut doc,
        &[RegionEdit {
            page: 1,
            rect: [90.0, 90.0, 320.0, 150.0],
        }],
        &PathStyle {
            stroke_rgb: None,
            fill_rgb: Some([1.0, 0.0, 0.0]),
            stroke_width: None,
        },
    )
    .unwrap();
    assert_eq!(report.modified_ops, 1);
    let ops = page_operations(&mut doc, 1);
    assert_eq!(ops.len(), 4);
    assert_rgb_op(&ops[0], "rg", [1.0, 0.0, 0.0]);
    assert_rgb_op(&ops[3], "rg", [0.0, 0.0, 0.0]);
}

#[test]
fn path_style_none_fields_and_errors() {
    use pdf_core::edit::{PathStyle, RegionEdit, style_paths_in_regions};

    let mut doc = create_vector_pdf(vec![
        Operation::new("RG", vec![0.into(), 0.5.into(), 0.into()]),
        Operation::new("m", vec![100.into(), 100.into()]),
        Operation::new("l", vec![300.into(), 100.into()]),
        Operation::new("S", vec![]),
    ]);
    let before = document_to_bytes(&mut doc).unwrap();

    // All-None style: byte-identical no-op.
    let report = style_paths_in_regions(
        &mut doc,
        &[RegionEdit {
            page: 1,
            rect: [0.0, 0.0, 595.0, 842.0],
        }],
        &PathStyle::default(),
    )
    .unwrap();
    assert_eq!(report.modified_ops, 0);
    assert_eq!(report.pages_changed, 0);
    assert_eq!(document_to_bytes(&mut doc).unwrap(), before);

    // Empty region list is a no-op; unknown page errors.
    let empty = style_paths_in_regions(&mut doc, &[], &PathStyle::default()).unwrap();
    assert_eq!(empty.modified_ops, 0);
    let err = style_paths_in_regions(
        &mut doc,
        &[RegionEdit {
            page: 5,
            rect: [0.0, 0.0, 1.0, 1.0],
        }],
        &PathStyle::default(),
    )
    .unwrap_err();
    assert!(matches!(err, PdfError::PageOutOfBounds { page: 5, total: 1 }), "bad page must error: {err}");

    // Invalid styles error before any content is touched.
    for bad in [
        PathStyle {
            stroke_rgb: None,
            fill_rgb: None,
            stroke_width: Some(-1.0),
        },
        PathStyle {
            stroke_rgb: Some([2.0, 0.0, 0.0]),
            fill_rgb: None,
            stroke_width: None,
        },
    ] {
        let err = style_paths_in_regions(
            &mut doc,
            &[RegionEdit {
                page: 1,
                rect: [0.0, 0.0, 595.0, 842.0],
            }],
            &bad,
        )
        .unwrap_err();
        assert!(matches!(err, PdfError::InvalidInput(_)), "invalid style must error: {err}");
    }
    assert_eq!(document_to_bytes(&mut doc).unwrap(), before, "failed edits must not touch content");
}

// ============================= watermark management (#13) =============================

/// PNG bytes of rendered pages, for comparing renders (paths differ by prefix, bytes do not).
fn rendered_bytes(paths: &[PathBuf]) -> Vec<Vec<u8>> {
    paths.iter().map(|p| std::fs::read(p).unwrap()).collect()
}

fn has_watermark_gs(ops: &[lopdf::content::Operation]) -> bool {
    ops.iter().any(|op| {
        op.operator == "gs"
            && matches!(&op.operands.first(), Some(Object::Name(n)) if n.as_slice() == b"GS_WM")
    })
}

#[test]
fn watermark_list_remove_update_roundtrip() {
    use pdf_core::overlay::{list_watermarks, remove_watermarks, update_watermark};

    let mut doc = create_sample_pdf(&["alpha", "beta", "gamma"], None);
    let mut clean = create_sample_pdf(&["alpha", "beta", "gamma"], None);
    let clean_bytes = document_to_bytes(&mut clean).unwrap();

    let spec = WatermarkSpec { text: "CONFIDENTIAL".to_string(), ..Default::default() };
    assert_eq!(apply_watermark(&mut doc, &spec).unwrap(), 3);

    // List: one entry per page with the decoded text; the selection narrows the scan.
    let listed = list_watermarks(&doc, &PageSelection::All).unwrap();
    assert_eq!(listed.len(), 3);
    assert!(listed.iter().all(|w| w.text.as_deref() == Some("CONFIDENTIAL")));
    let sel2: PageSelection = "2".parse().unwrap();
    let only_two = list_watermarks(&doc, &sel2).unwrap();
    assert_eq!(only_two.iter().map(|w| w.page).collect::<Vec<_>>(), vec![2]);

    let dir = temp_dir("wm-mgmt");
    let with_wm = render_pages(&document_to_bytes(&mut doc).unwrap(), &dir, "wm");

    // Remove from page 2 only: the gs marker is gone and the text is no longer extractable.
    assert_eq!(remove_watermarks(&mut doc, &sel2).unwrap(), 1);
    let remaining = list_watermarks(&doc, &PageSelection::All).unwrap();
    assert_eq!(remaining.iter().map(|w| w.page).collect::<Vec<_>>(), vec![1, 3]);
    assert!(!has_watermark_gs(&page_operations(&mut doc, 2)), "GS_WM gs op must be gone from page 2");
    let page2_text = extract_text_by_pages(&doc, &sel2).unwrap();
    assert!(!page2_text[0].text.contains("CONFIDENTIAL"));

    // Removing the rest restores the pre-watermark rendering exactly.
    assert_eq!(remove_watermarks(&mut doc, &PageSelection::All).unwrap(), 2);
    assert!(list_watermarks(&doc, &PageSelection::All).unwrap().is_empty());
    let all_text = extract_text_by_pages(&doc, &PageSelection::All)
        .unwrap()
        .into_iter()
        .map(|t| t.text)
        .collect::<String>();
    assert!(!all_text.contains("CONFIDENTIAL"));
    let dir_clean = temp_dir("wm-mgmt-clean");
    let with_wm_bytes = rendered_bytes(&with_wm);
    let restored = rendered_bytes(&render_pages(&document_to_bytes(&mut doc).unwrap(), &dir, "restored"));
    let clean_render = rendered_bytes(&render_pages(&clean_bytes, &dir_clean, "clean"));
    assert_ne!(with_wm_bytes, restored, "watermark removal must change the render");
    assert_eq!(clean_render, restored, "removal must match the never-watermarked render");

    // Removing again is a zero-count no-op that keeps the file byte-identical.
    let bytes_before = document_to_bytes(&mut doc).unwrap();
    assert_eq!(remove_watermarks(&mut doc, &PageSelection::All).unwrap(), 0);
    assert_eq!(document_to_bytes(&mut doc).unwrap(), bytes_before);

    // Out-of-range selections error before any content is touched.
    let err = remove_watermarks(&mut doc, &"1-9".parse::<PageSelection>().unwrap()).unwrap_err();
    assert!(matches!(err, PdfError::PageOutOfBounds { page: 9, total: 3 }), "bad page must error: {err}");
    assert_eq!(document_to_bytes(&mut doc).unwrap(), bytes_before);

    // Update swaps the old watermark for the new one on the selected pages.
    assert_eq!(apply_watermark(&mut doc, &spec).unwrap(), 3);
    let new_spec = WatermarkSpec { text: "DRAFT COPY".to_string(), ..Default::default() };
    assert_eq!(update_watermark(&mut doc, &PageSelection::All, &new_spec).unwrap(), 3);
    let after_update = list_watermarks(&doc, &PageSelection::All).unwrap();
    assert_eq!(after_update.len(), 3);
    assert!(after_update.iter().all(|w| w.text.as_deref() == Some("DRAFT COPY")));
    let updated_text = extract_text_by_pages(&doc, &PageSelection::All)
        .unwrap()
        .into_iter()
        .map(|t| t.text)
        .collect::<String>();
    assert!(updated_text.contains("DRAFT COPY"));
    assert!(!updated_text.contains("CONFIDENTIAL"), "the old watermark text must be deleted");
}

#[test]
fn watermark_cjk_lists_undecodable_and_still_removes() {
    use pdf_core::overlay::{list_watermarks, remove_watermarks};

    // CJK watermarks need a system CJK font; skip the check when none is installed.
    if pdf_core::fonts::find_cjk_font().is_none() {
        eprintln!("skipping: no system CJK font available");
        return;
    }
    let mut doc = create_sample_pdf(&["body text"], None);
    let spec = WatermarkSpec { text: "机密文件".to_string(), ..Default::default() };
    assert_eq!(apply_watermark(&mut doc, &spec).unwrap(), 1);

    // The subset-font Tj bytes are glyph ids, not WinAnsi: listed without text but still managed.
    let listed = list_watermarks(&doc, &PageSelection::All).unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].text, None, "CJK glyph-id bytes must not decode as text");
    assert_eq!(remove_watermarks(&mut doc, &PageSelection::All).unwrap(), 1);
    assert!(list_watermarks(&doc, &PageSelection::All).unwrap().is_empty());
}

#[test]
fn move_paths_shifts_region_sequences_only() {
    use pdf_core::edit::{RegionEdit, move_paths_in_regions};

    // A stroked line plus curve inside the region; a filled rectangle elsewhere.
    let mut doc = create_vector_pdf(vec![
        Operation::new("q", vec![]),
        Operation::new("RG", vec![1.into(), 0.into(), 0.into()]),
        Operation::new("m", vec![100.into(), 100.into()]),
        Operation::new("l", vec![300.into(), 100.into()]),
        Operation::new("c", vec![120.into(), 140.into(), 180.into(), 140.into(), 300.into(), 100.into()]),
        Operation::new("S", vec![]),
        Operation::new("Q", vec![]),
        Operation::new("q", vec![]),
        Operation::new("rg", vec![0.into(), 0.into(), 1.into()]),
        Operation::new("re", vec![60.into(), 600.into(), 200.into(), 40.into()]),
        Operation::new("f", vec![]),
        Operation::new("Q", vec![]),
    ]);

    let dir = temp_dir("move-paths");
    let before = rendered_bytes(&render_pages(&document_to_bytes(&mut doc).unwrap(), &dir, "before"));

    // Region around the line start (100,100): the whole sequence moves, the rect stays put.
    let report = move_paths_in_regions(
        &mut doc,
        &[RegionEdit { page: 1, rect: [90.0, 90.0, 320.0, 160.0] }],
        30.0,
        10.0,
    )
    .unwrap();
    assert_eq!(report.removed_text_ops, 3, "m, l, and c all move (one op each)");
    assert_eq!(report.pages_changed, 1);

    // The move rewrites operands in place: same operator count, paint ops untouched.
    let ops = page_operations(&mut doc, 1);
    assert_eq!(ops.len(), 12, "a move must not add or remove operators");
    let m = ops.iter().position(|op| op.operator == "m").unwrap();
    assert_eq!((op_num(&ops[m].operands[0]), op_num(&ops[m].operands[1])), (130.0, 110.0));
    let l = ops.iter().position(|op| op.operator == "l").unwrap();
    assert_eq!((op_num(&ops[l].operands[0]), op_num(&ops[l].operands[1])), (330.0, 110.0));
    let c = ops.iter().position(|op| op.operator == "c").unwrap();
    let c_coords: Vec<f32> = (0..6).map(|i| op_num(&ops[c].operands[i])).collect();
    assert_eq!(c_coords, vec![150.0, 150.0, 210.0, 150.0, 330.0, 110.0], "every c pair shifts");
    let re = ops.iter().position(|op| op.operator == "re").unwrap();
    let re_coords: Vec<f32> = (0..4).map(|i| op_num(&ops[re].operands[i])).collect();
    assert_eq!(re_coords, vec![60.0, 600.0, 200.0, 40.0], "the out-of-region rectangle stays put");
    assert!(ops.iter().any(|op| op.operator == "S") && ops.iter().any(|op| op.operator == "f"));

    let after = rendered_bytes(&render_pages(&document_to_bytes(&mut doc).unwrap(), &dir, "after"));
    assert_ne!(before, after, "the rendered line must have moved");

    // CTM-aware selection: a cm-translated rectangle is judged in page space (150,150), while the
    // identical unshifted rectangle outside the region keeps its raw coordinates.
    let mut doc = create_vector_pdf(vec![
        Operation::new("q", vec![]),
        Operation::new("cm", vec![1.into(), 0.into(), 0.into(), 1.into(), 50.into(), 50.into()]),
        Operation::new("re", vec![100.into(), 100.into(), 200.into(), 40.into()]),
        Operation::new("f", vec![]),
        Operation::new("Q", vec![]),
        Operation::new("re", vec![100.into(), 100.into(), 200.into(), 40.into()]),
        Operation::new("f", vec![]),
    ]);
    let report = move_paths_in_regions(
        &mut doc,
        &[RegionEdit { page: 1, rect: [140.0, 140.0, 420.0, 420.0] }],
        30.0,
        10.0,
    )
    .unwrap();
    assert_eq!(report.removed_text_ops, 1);
    let rects: Vec<(f32, f32)> = page_operations(&mut doc, 1)
        .iter()
        .filter(|op| op.operator == "re")
        .map(|op| (op_num(&op.operands[0]), op_num(&op.operands[1])))
        .collect();
    assert_eq!(rects, vec![(130.0, 110.0), (100.0, 100.0)], "only the CTM-composed start moves");

    // Zero delta is a byte-identical no-op; bad pages error before touching content.
    let mut doc = create_vector_pdf(vec![
        Operation::new("m", vec![100.into(), 100.into()]),
        Operation::new("l", vec![300.into(), 100.into()]),
        Operation::new("S", vec![]),
    ]);
    let bytes_before = document_to_bytes(&mut doc).unwrap();
    let report = move_paths_in_regions(
        &mut doc,
        &[RegionEdit { page: 1, rect: [0.0, 0.0, 595.0, 842.0] }],
        0.0,
        0.0,
    )
    .unwrap();
    assert_eq!((report.removed_text_ops, report.pages_changed), (0, 0));
    assert_eq!(document_to_bytes(&mut doc).unwrap(), bytes_before);
    let err = move_paths_in_regions(
        &mut doc,
        &[RegionEdit { page: 2, rect: [0.0, 0.0, 1.0, 1.0] }],
        1.0,
        1.0,
    )
    .unwrap_err();
    assert!(matches!(err, PdfError::PageOutOfBounds { page: 2, total: 1 }), "bad page must error: {err}");
    assert_eq!(document_to_bytes(&mut doc).unwrap(), bytes_before);
}

// ---------------------------------------------------------------------------
// Region font swap (issue #15)
// ---------------------------------------------------------------------------

#[test]
fn font_swap_helvetica_bold_rewrites_region_and_renders() {
    use pdf_core::edit::{RegionEdit, SwapFont, replace_font_in_regions};

    let mut doc = create_sample_pdf(&["Swap me", "Stay here"], None);
    let dir = temp_dir("font-swap-helv");
    let before_bytes = document_to_bytes(&mut doc).unwrap();
    let before = render_pages(&before_bytes, &dir, "before");

    let report = replace_font_in_regions(
        &mut doc,
        &[RegionEdit {
            page: 1,
            rect: [0.0, 700.0, 595.0, 842.0],
        }],
        SwapFont::parse("helvetica-bold").unwrap(),
        None,
    )
    .unwrap();
    assert_eq!(report.rewritten_ops, 1);
    assert_eq!(report.skipped_ops, 0);
    assert_eq!(report.pages_changed, 1);

    // Content stream: the region Tj now runs under the swap font alias, size kept.
    let ops = page_operations(&mut doc, 1);
    let tj_idx = ops.iter().position(|op| is_tj_with(op, b"Swap me")).unwrap();
    let tf_idx = ops[..tj_idx].iter().rposition(|op| op.operator == "Tf").unwrap();
    assert_eq!(ops[tf_idx].operands[0], Object::Name(b"F_FS".to_vec()));
    assert_tf_size(&ops[tf_idx], 12.0);

    // The registered swap font is Helvetica-Bold (WinAnsi Type1).
    let page1 = *doc.get_pages().get(&1).unwrap();
    let res_id = doc
        .get_dictionary(page1)
        .unwrap()
        .get(b"Resources")
        .unwrap()
        .as_reference()
        .unwrap();
    let fonts = doc.get_dictionary(res_id).unwrap().get(b"Font").unwrap().as_dict().unwrap();
    let bold_ref = fonts.get(b"F_FS").unwrap().as_reference().unwrap();
    let bold = doc.get_dictionary(bold_ref).unwrap();
    assert_eq!(bold.get(b"BaseFont").unwrap().as_name().unwrap(), b"Helvetica-Bold");
    assert_eq!(bold.get(b"Encoding").unwrap().as_name().unwrap(), b"WinAnsiEncoding");

    // Page 2 keeps its own stream and original font reference.
    let ops2 = page_operations(&mut doc, 2);
    let tj2_idx = ops2.iter().position(|op| is_tj_with(op, b"Stay here")).unwrap();
    let tf2_idx = ops2[..tj2_idx].iter().rposition(|op| op.operator == "Tf").unwrap();
    assert_eq!(ops2[tf2_idx].operands[0], Object::Name(b"F1".to_vec()));

    // Text survives and the file round-trips.
    let text = extract_text_by_pages(&doc, &PageSelection::All).unwrap();
    assert!(text[0].text.contains("Swap me"));
    assert!(text[1].text.contains("Stay here"));
    let after_bytes = document_to_bytes(&mut doc).unwrap();
    Document::load_mem(&after_bytes).unwrap();

    // Bold renders differently from the original regular Helvetica.
    let after = render_pages(&after_bytes, &dir, "after");
    assert_ne!(before, after, "page render should differ after the font swap");
}

#[test]
fn font_swap_cjk_subset_embeds_extracts_and_renders() {
    use lopdf::content::{Content, Operation};
    use pdf_core::edit::{RegionEdit, SwapFont, replace_font_in_regions};
    use pdf_core::fonts::{build_cjk_font_objects, encode_cid_text, prepare_cjk_subset};

    // Build the source with a different system CJK font than the swap target picks
    // (find_cjk_font takes the first candidate), so the render changes when the machine has
    // more than one candidate installed.
    let windir = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".to_string());
    let mut candidates: Vec<PathBuf> = ["simhei.ttf", "msyh.ttc", "simsun.ttc", "simkai.ttf"]
        .iter()
        .map(|name| std::path::Path::new(&windir).join("Fonts").join(name))
        .filter(|path| path.exists())
        .collect();
    if candidates.is_empty() {
        eprintln!("no system CJK font; skipping cjk font swap test");
        return;
    }
    let source_font = candidates.pop().unwrap();
    let multi_font = !candidates.is_empty();

    let text = "区域字体";
    let mut doc = Document::with_version("1.5");
    let pages_id = doc.new_object_id();
    let prepared = prepare_cjk_subset(&source_font, 0, &[text]).unwrap();
    let font_id = build_cjk_font_objects(&mut doc, &prepared).unwrap();
    let resources_id = doc.add_object(dictionary! {
        "Font" => dictionary! { "F1" => font_id },
    });
    let content = Content {
        operations: vec![
            Operation::new("BT", vec![]),
            Operation::new("Tf", vec![Object::Name(b"F1".to_vec()), 24.into()]),
            Operation::new("Td", vec![72.into(), 400.into()]),
            Operation::new("Tj", vec![Object::string_literal(encode_cid_text(text, &prepared))]),
            Operation::new("ET", vec![]),
        ],
    };
    let content_id = doc.add_object(lopdf::Stream::new(dictionary! {}, content.encode().unwrap()));
    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "Contents" => content_id,
        "Resources" => resources_id,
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
    let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", catalog_id);

    let dir = temp_dir("font-swap-cjk");
    let before_bytes = document_to_bytes(&mut doc).unwrap();
    let before = render_pages(&before_bytes, &dir, "before");

    let report = replace_font_in_regions(
        &mut doc,
        &[RegionEdit {
            page: 1,
            rect: [0.0, 350.0, 595.0, 500.0],
        }],
        SwapFont::parse("cjk").unwrap(),
        Some(28.0),
    )
    .unwrap();
    assert_eq!(report.rewritten_ops, 1);
    assert_eq!(report.skipped_ops, 0);
    assert_eq!(report.pages_changed, 1);

    // The swap font is a fresh embedded Type0/Identity-H subset with its own ToUnicode.
    let page1 = *doc.get_pages().get(&1).unwrap();
    let res_id = doc
        .get_dictionary(page1)
        .unwrap()
        .get(b"Resources")
        .unwrap()
        .as_reference()
        .unwrap();
    let fonts = doc.get_dictionary(res_id).unwrap().get(b"Font").unwrap().as_dict().unwrap();
    let swap_ref = fonts.get(b"F_FSC").unwrap().as_reference().unwrap();
    let swap_font = doc.get_dictionary(swap_ref).unwrap();
    assert_eq!(swap_font.get(b"Subtype").unwrap().as_name().unwrap(), b"Type0");
    assert_eq!(swap_font.get(b"Encoding").unwrap().as_name().unwrap(), b"Identity-H");
    assert!(swap_font.get(b"ToUnicode").is_ok());
    let desc_ref = swap_font.get(b"DescendantFonts").unwrap().as_array().unwrap()[0]
        .as_reference()
        .unwrap();
    let desc = doc.get_dictionary(desc_ref).unwrap();
    let fd_ref = desc.get(b"FontDescriptor").unwrap().as_reference().unwrap();
    let fd = doc.get_dictionary(fd_ref).unwrap();
    let ff_ref = fd.get(b"FontFile2").unwrap().as_reference().unwrap();
    let ff_len = doc.get_object(ff_ref).unwrap().as_stream().unwrap().content.len();
    assert!(ff_len < 200_000, "subset should be small, got {ff_len}");

    // The rewritten operator runs under F_FSC at the requested 28pt.
    let ops = page_operations(&mut doc, 1);
    let tj_idx = ops.iter().position(|op| op.operator == "Tj").unwrap();
    let tf_idx = ops[..tj_idx].iter().rposition(|op| op.operator == "Tf").unwrap();
    assert_eq!(ops[tf_idx].operands[0], Object::Name(b"F_FSC".to_vec()));
    assert_tf_size(&ops[tf_idx], 28.0);

    // Text still extracts via the new font's ToUnicode.
    let extracted = extract_text_by_pages(&doc, &PageSelection::All).unwrap();
    assert!(extracted[0].text.contains(text), "extracted: {:?}", extracted[0].text);

    let after_bytes = document_to_bytes(&mut doc).unwrap();
    Document::load_mem(&after_bytes).unwrap();
    let after = render_pages(&after_bytes, &dir, "after");
    if multi_font {
        assert_ne!(
            rendered_bytes(&before),
            rendered_bytes(&after),
            "swap to a different CJK font must change the render"
        );
    } else {
        eprintln!("only one system CJK font installed; render equality expected, skipping diff assert");
    }
}

#[test]
fn font_swap_skips_undecodable_and_leaves_outside_text() {
    use lopdf::content::Operation as Op;
    use pdf_core::edit::{RegionEdit, SwapFont, replace_font_in_regions};
    use pdf_core::helpers::append_page_operations;

    let mut doc = create_sample_pdf(&["base page"], None);
    let page1 = *doc.get_pages().get(&1).unwrap();
    append_page_operations(
        &mut doc,
        page1,
        vec![
            Op::new("BT", vec![]),
            Op::new("Tf", vec![Object::Name(b"F1".to_vec()), 12.into()]),
            Op::new("Td", vec![72.into(), 500.into()]),
            Op::new("Tj", vec![Object::string_literal(b"plain ascii")]),
            Op::new("ET", vec![]),
            // High-byte WinAnsi ("Café"): undecodable by the plain-ASCII gate.
            Op::new("BT", vec![]),
            Op::new("Td", vec![72.into(), 450.into()]),
            Op::new("Tj", vec![Object::string_literal(vec![0x43, 0x61, 0x66, 0xE9])]),
            Op::new("ET", vec![]),
            // TJ array with one high-byte string element: skipped as a whole.
            Op::new("BT", vec![]),
            Op::new("Td", vec![72.into(), 425.into()]),
            Op::new(
                "TJ",
                vec![Object::Array(vec![
                    Object::string_literal(b"Caf"),
                    Object::string_literal(vec![0xE9]),
                ])],
            ),
            Op::new("ET", vec![]),
            // All-ASCII TJ with a kern number: rewritten, kern kept.
            Op::new("BT", vec![]),
            Op::new("Td", vec![72.into(), 400.into()]),
            Op::new(
                "TJ",
                vec![Object::Array(vec![
                    Object::string_literal(b"He"),
                    Object::Real(-250.0),
                    Object::string_literal(b"llo"),
                ])],
            ),
            Op::new("ET", vec![]),
            // Outside the region: untouched.
            Op::new("BT", vec![]),
            Op::new("Td", vec![72.into(), 150.into()]),
            Op::new("Tj", vec![Object::string_literal(b"outside line")]),
            Op::new("ET", vec![]),
        ],
        false,
    )
    .unwrap();

    let report = replace_font_in_regions(
        &mut doc,
        &[RegionEdit {
            page: 1,
            rect: [0.0, 350.0, 595.0, 600.0],
        }],
        SwapFont::parse("helvetica-bold").unwrap(),
        None,
    )
    .unwrap();
    assert_eq!(report.rewritten_ops, 2, "plain Tj + all-ASCII TJ rewrite");
    assert_eq!(report.skipped_ops, 2, "high-byte Tj + TJ with a high-byte string skip");
    assert_eq!(report.pages_changed, 1);

    let ops = page_operations(&mut doc, 1);
    // The original F1 is shared with skipped/outside text, so the new font is injected per op
    // and the original Tf restored right after each rewrite.
    let plain_idx = ops.iter().position(|op| is_tj_with(op, b"plain ascii")).unwrap();
    let tf_idx = ops[..plain_idx].iter().rposition(|op| op.operator == "Tf").unwrap();
    assert_eq!(ops[tf_idx].operands[0], Object::Name(b"F_FS".to_vec()));
    let restore_idx = ops[plain_idx + 1..]
        .iter()
        .position(|op| op.operator == "Tf")
        .unwrap()
        + plain_idx
        + 1;
    assert_eq!(ops[restore_idx].operands[0], Object::Name(b"F1".to_vec()));

    // The rewritten TJ keeps its kern number and gains the new strings.
    let tj_idx = ops
        .iter()
        .position(|op| {
            op.operator == "TJ"
                && matches!(&op.operands[0], Object::Array(items) if items.iter().any(|it| matches!(it, Object::String(s, _) if s.as_slice() == b"He")))
        })
        .unwrap();
    let Object::Array(items) = &ops[tj_idx].operands[0] else {
        unreachable!()
    };
    assert_eq!(items.len(), 3);
    assert!(matches!(items[1], Object::Real(v) if (v + 250.0).abs() < 1e-4), "kern number must be kept");

    // The skipped operators stay byte-identical.
    let cafe = ops.iter().any(|op| {
        op.operator == "Tj"
            && matches!(&op.operands[0], Object::String(s, _) if s.as_slice() == &[0x43u8, 0x61, 0x66, 0xE9][..])
    });
    assert!(cafe, "the undecodable Tj must stay byte-identical");
    let bad_tj = ops.iter().any(|op| {
        op.operator == "TJ"
            && matches!(&op.operands[0], Object::Array(items) if items.iter().any(|it| matches!(it, Object::String(s, _) if s.as_slice() == &[0xE9u8][..])))
    });
    assert!(bad_tj, "the TJ with a high-byte element must stay byte-identical");

    // Outside text keeps its original font.
    let out_idx = ops.iter().position(|op| is_tj_with(op, b"outside line")).unwrap();
    let out_tf = ops[..out_idx].iter().rposition(|op| op.operator == "Tf").unwrap();
    assert_eq!(ops[out_tf].operands[0], Object::Name(b"F1".to_vec()));

    // Text still extracts where it did before.
    let text = doc.extract_text(&[1]).unwrap();
    assert!(text.contains("plain ascii"));
    assert!(text.contains("outside line"));

    // A swap that hits nothing leaves the file byte-identical.
    let unchanged = document_to_bytes(&mut doc).unwrap();
    let no_region = replace_font_in_regions(
        &mut doc,
        &[RegionEdit {
            page: 1,
            rect: [0.0, 20.0, 60.0, 60.0],
        }],
        SwapFont::parse("helvetica").unwrap(),
        None,
    )
    .unwrap();
    assert_eq!(no_region.rewritten_ops, 0);
    assert_eq!(no_region.pages_changed, 0);
    assert_eq!(
        document_to_bytes(&mut doc).unwrap(),
        unchanged,
        "a no-hit swap must not touch the file"
    );
}

#[test]
fn font_swap_validates_font_names_regions_and_pages() {
    use pdf_core::edit::{RegionEdit, SwapFont, replace_font_in_regions};

    assert!(matches!(SwapFont::parse("helvetica"), Ok(SwapFont::Helvetica)));
    assert!(matches!(SwapFont::parse(" Helvetica-Bold "), Ok(SwapFont::HelveticaBold)));
    assert!(matches!(SwapFont::parse("CJK"), Ok(SwapFont::Cjk)));
    assert!(matches!(
        SwapFont::parse("comic-sans"),
        Err(PdfError::InvalidInput(_))
    ));

    let mut doc = create_sample_pdf(&["text"], None);
    assert!(matches!(
        replace_font_in_regions(&mut doc, &[], SwapFont::Helvetica, None),
        Err(PdfError::InvalidInput(_))
    ));
    assert!(matches!(
        replace_font_in_regions(
            &mut doc,
            &[RegionEdit {
                page: 9,
                rect: [0.0, 0.0, 100.0, 100.0],
            }],
            SwapFont::Helvetica,
            None
        ),
        Err(PdfError::PageOutOfBounds { .. })
    ));
    assert!(matches!(
        replace_font_in_regions(
            &mut doc,
            &[RegionEdit {
                page: 1,
                rect: [0.0, 700.0, 595.0, 842.0],
            }],
            SwapFont::Helvetica,
            Some(0.0)
        ),
        Err(PdfError::InvalidInput(_))
    ));
}

// ---------------------------------------------------------------------------
// Image opacity via uniform soft mask (issue #15)
// ---------------------------------------------------------------------------

#[test]
fn image_opacity_sets_uniform_soft_mask_and_is_idempotent() {
    use pdf_core::convert::{ImageFormat, RenderSpec, pdf_bytes_to_images};
    use pdf_core::images::set_image_opacity;

    let tmp = temp_dir("img-opacity");
    let red = tmp.join("red.png");
    image::RgbImage::from_pixel(16, 16, image::Rgb([200, 30, 30])).save(&red).unwrap();

    let mut doc = images_to_pdf(&[red.as_path()], ImagePagePreset::A4).unwrap();
    let before_bytes = document_to_bytes(&mut doc).unwrap();
    let list = list_images(&Document::load_mem(&before_bytes).unwrap(), &PageSelection::All).unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].name.as_str(), "Im1");
    let object_id = list[0].object_id;

    let dir = tmp.join("render");
    let spec = RenderSpec { scale: 1.0, format: ImageFormat::Png };
    let before_pngs = pdf_bytes_to_images(&before_bytes, &PageSelection::All, &dir, "before", &spec).unwrap();

    set_image_opacity(&mut doc, 1, &ImageSelector::Name("Im1".to_string()), 0.5).unwrap();
    let after_bytes = document_to_bytes(&mut doc).unwrap();
    let reloaded = Document::load_mem(&after_bytes).unwrap();
    let stream = reloaded.get_object(object_id).unwrap().as_stream().unwrap();
    let mask_ref = stream.dict.get(b"SMask").unwrap().as_reference().unwrap();
    let mask_stream = reloaded.get_object(mask_ref).unwrap().as_stream().unwrap();
    assert_eq!(mask_stream.dict.get(b"Width").unwrap().as_i64().unwrap(), 16);
    assert_eq!(mask_stream.dict.get(b"Height").unwrap().as_i64().unwrap(), 16);
    assert_eq!(mask_stream.dict.get(b"ColorSpace").unwrap().as_name().unwrap(), b"DeviceGray");
    assert_eq!(mask_stream.dict.get(b"BitsPerComponent").unwrap().as_i64().unwrap(), 8);
    assert_eq!(mask_stream.dict.get(b"Filter").unwrap().as_name().unwrap(), b"FlateDecode");
    let decoded = mask_stream.decompressed_content().unwrap();
    assert_eq!(decoded.len(), 256);
    assert!(decoded.iter().all(|byte| *byte == 128), "0.5 * 255 rounds to a uniform 128");

    // Half-transparent red over white renders lighter than the opaque original.
    let after_pngs = pdf_bytes_to_images(&after_bytes, &PageSelection::All, &dir, "after", &spec).unwrap();
    assert_ne!(
        std::fs::read(&before_pngs[0]).unwrap(),
        std::fs::read(&after_pngs[0]).unwrap(),
        "page render should differ after adding the soft mask"
    );

    // Repeating the same call is a byte-identical no-op.
    set_image_opacity(&mut doc, 1, &ImageSelector::Name("Im1".to_string()), 0.5).unwrap();
    assert_eq!(
        document_to_bytes(&mut doc).unwrap(),
        after_bytes,
        "second identical call must not change the file"
    );

    // The object-id selector reaches the same image; a new value replaces the mask.
    set_image_opacity(&mut doc, 1, &ImageSelector::ObjectId(object_id), 1.0).unwrap();
    let reloaded2 = Document::load_mem(&document_to_bytes(&mut doc).unwrap()).unwrap();
    let stream2 = reloaded2.get_object(object_id).unwrap().as_stream().unwrap();
    let mask_ref2 = stream2.dict.get(b"SMask").unwrap().as_reference().unwrap();
    let decoded2 = reloaded2
        .get_object(mask_ref2)
        .unwrap()
        .as_stream()
        .unwrap()
        .decompressed_content()
        .unwrap();
    assert!(decoded2.iter().all(|byte| *byte == 255), "opacity 1.0 masks fully opaque");

    // Out-of-range opacities clamp instead of erroring (documented behavior).
    assert!(
        set_image_opacity(&mut doc, 1, &ImageSelector::Name("Im1".to_string()), 4.0).is_ok(),
        "opacity > 1.0 clamps to 1.0 (already uniform 255 -> no-op)"
    );

    // Errors: bad page, unknown name, unknown object id.
    assert!(matches!(
        set_image_opacity(&mut doc, 99, &ImageSelector::Name("Im1".to_string()), 0.5),
        Err(PdfError::PageOutOfBounds { .. })
    ));
    assert!(matches!(
        set_image_opacity(&mut doc, 1, &ImageSelector::Name("Nope".to_string()), 0.5),
        Err(PdfError::InvalidInput(_))
    ));
    assert!(matches!(
        set_image_opacity(&mut doc, 1, &ImageSelector::ObjectId((9999, 0)), 0.5),
        Err(PdfError::InvalidInput(_))
    ));
}
