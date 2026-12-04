use std::path::{Path, PathBuf};

mod operations;

use pdf_core::helpers::{document_to_bytes, load_document};
use pdf_core::inspect::{extract_text_by_pages, inspect_document, list_bookmarks};
use pdf_core::security::decrypt_file;
use pdf_core::types::{BookmarkItem, DocumentReport, PageSelection, PageText};
use serde::Serialize;
use tauri::Manager;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct OpenedDocument {
    path: String,
    file_name: String,
    /// URL the webview may fetch. Null only if the path cannot be encoded.
    asset_url: Option<String>,
    report: serde_json::Value,
    bookmarks: Vec<BookmarkItem>,
    pages_text: Vec<PageText>,
}

fn camel_report(report: &DocumentReport) -> serde_json::Value {
    let mut value = serde_json::to_value(report).expect("report serializes");
    camelize(&mut value);
    value
}

fn camelize(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(map) => {
            let entries = std::mem::take(map);
            for (key, mut child) in entries {
                camelize(&mut child);
                map.insert(snake_to_camel(&key), child);
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                camelize(item);
            }
        }
        _ => {}
    }
}

fn snake_to_camel(key: &str) -> String {
    let mut out = String::new();
    let mut upper = false;
    for ch in key.chars() {
        if ch == '_' {
            upper = true;
        } else if upper {
            out.extend(ch.to_uppercase());
            upper = false;
        } else {
            out.push(ch);
        }
    }
    out
}

fn file_name_of(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

fn allow_asset<R: tauri::Runtime>(app: &tauri::AppHandle<R>, path: &Path) -> Result<(), String> {
    app.asset_protocol_scope()
        .allow_file(path)
        .map_err(|err| err.to_string())
}

fn asset_url<R: tauri::Runtime>(app: &tauri::AppHandle<R>, path: &Path) -> Result<String, String> {
    allow_asset(app, path)?;
    let window = app
        .get_webview_window("main")
        .ok_or_else(|| "main window is not open".to_string())?;
    window
        .convert_file_src(path, None)
        .map_err(|err| err.to_string())
}



/// Opens a PDF for viewing.
///
/// Unencrypted files stay on disk. Encrypted files are decrypted and written to the app temp dir.
/// The webview fetches bytes through the asset protocol. This command does not send file bytes over IPC.
#[tauri::command]
fn inspect_pdf<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    path: String,
    password: Option<String>,
) -> Result<OpenedDocument, String> {
    let path = PathBuf::from(&path);
    let file_name = file_name_of(&path);
    let secret = password.filter(|value| !value.is_empty());

    if secret.is_none() {
        let doc = load_document(&path, None).map_err(|err| err.to_string())?;
        let report = camel_report(&inspect_document(&doc));
        let bookmarks = list_bookmarks(&doc);
        let pages_text = extract_text_by_pages(&doc, &PageSelection::All).unwrap_or_default();
        return Ok(OpenedDocument {
            asset_url: Some(asset_url(&app, &path)?),
            path: path.display().to_string(),
            file_name,
            report,
            bookmarks,
            pages_text,
        });
    }

    let mut doc = decrypt_file(&path, secret.as_deref().unwrap_or_default())
        .map_err(|err| err.to_string())?;
    let report = camel_report(&inspect_document(&doc));
    let bookmarks = list_bookmarks(&doc);
    let pages_text = extract_text_by_pages(&doc, &PageSelection::All).unwrap_or_default();
    let bytes = document_to_bytes(&mut doc).map_err(|err| err.to_string())?;
    let temp_dir = app.path().temp_dir().map_err(|err| err.to_string())?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let temp_path = temp_dir.join(format!("pdftool-{}-{stamp}.pdf", std::process::id()));
    std::fs::write(&temp_path, bytes).map_err(|err| err.to_string())?;
    Ok(OpenedDocument {
        asset_url: Some(asset_url(&app, &temp_path)?),
        path: path.display().to_string(),
        file_name,
        report,
        bookmarks,
        pages_text,
    })
}

/// Runs one editing operation and writes the result to `output`. The input file is never modified.
#[tauri::command]
fn run_operation(
    operation: String,
    input: Option<String>,
    password: Option<String>,
    output: String,
    params: serde_json::Value,
) -> Result<operations::OperationResult, String> {
    let input_path = input.map(PathBuf::from);
    let secret = password.clone();
    operations::run(
        &operation,
        input_path.as_deref(),
        secret.as_deref(),
        Path::new(&output),
        &params,
    )
}

/// Writes PNG bytes exported from the current page canvas to the chosen path.
/// Only the single-page PNG travels over IPC; the source PDF file itself is never sent.
#[tauri::command]
fn save_canvas_png(path: String, bytes: Vec<u8>) -> Result<String, String> {
    let target = PathBuf::from(&path);
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent).map_err(|err| err.to_string())?;
    }
    std::fs::write(&target, bytes).map_err(|err| err.to_string())?;
    Ok(target.display().to_string())
}

#[cfg(test)]
mod tests {
    use super::inspect_pdf;
    use serde_json::json;
    use std::path::PathBuf;
    use tauri::webview::InvokeRequest;

    fn workspace_file(name: &str) -> String {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../")
            .join(name)
            .display()
            .to_string()
    }

    fn invoke(path: &str, password: Option<&str>) -> Result<serde_json::Value, String> {
        let app = tauri::test::mock_builder()
            .invoke_handler(tauri::generate_handler![inspect_pdf])
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .expect("mock app");
        let window = tauri::WebviewWindowBuilder::new(&app, "main", Default::default())
            .build()
            .expect("mock window");
        let body = tauri::ipc::InvokeBody::Json(json!({
            "path": path,
            "password": password,
        }));
        match tauri::test::get_ipc_response(
            &window,
            InvokeRequest {
                cmd: "inspect_pdf".into(),
                callback: tauri::ipc::CallbackFn(0),
                error: tauri::ipc::CallbackFn(1),
                url: "http://tauri.localhost".parse().unwrap(),
                body,
                headers: Default::default(),
                invoke_key: tauri::test::INVOKE_KEY.to_string(),
            },
        ) {
            Ok(body) => Ok(body.deserialize().expect("json")),
            Err(err) => Err(err.to_string()),
        }
    }

    #[test]
    fn opens_plain_pdf_without_sending_bytes() {
        let value = invoke(&workspace_file("demo_out/01_slides.pdf"), None).expect("open");
        assert_eq!(value["fileName"], "01_slides.pdf");
        assert_eq!(value["report"]["pageCount"], 2);
        assert_eq!(value["report"]["pdfVersion"], "1.5");
        assert_eq!(value["report"]["security"]["encrypted"], false);
        assert!(value.get("bytes").is_none());
        let url = value["assetUrl"].as_str().expect("asset url");
        assert!(url.contains("01_slides"));
        assert!(value["bookmarks"].as_array().unwrap().is_empty());
    }

    #[test]
    fn wrong_password_is_an_error() {
        let err = invoke(&workspace_file("demo_out/01_slides.pdf"), Some("nope")).unwrap_err();
        assert!(!err.is_empty());
    }

    #[test]
    fn opens_encrypted_pdf_without_exposing_ciphertext() {
        let plain = workspace_file("demo_out/01_slides.pdf");
        let marked = std::env::temp_dir().join("pdftool-desktop-marked.pdf");
        let encrypted = std::env::temp_dir().join("pdftool-desktop-enc.pdf");
        let bin = workspace_file("target/debug/pdftool.exe");
        let marked_status = std::process::Command::new(&bin)
            .args(["bookmarks", "add", "--title", "Cover Slide", "--page", "1", "-o"])
            .arg(&marked)
            .arg(&plain)
            .status()
            .expect("pdftool bookmark");
        assert!(marked_status.success(), "bookmark fixture");
        let status = std::process::Command::new(&bin)
            .args([
                "security",
                "encrypt",
                "--user-password",
                "secret",
                "--owner-password",
                "master",
                "-o",
            ])
            .arg(&encrypted)
            .arg(&marked)
            .status()
            .expect("pdftool encrypt");
        assert!(status.success(), "encrypt fixture");

        let denied = invoke(&encrypted.display().to_string(), None).unwrap_err();
        assert!(!denied.is_empty());

        let value = invoke(&encrypted.display().to_string(), Some("secret")).expect("decrypt");
        assert_eq!(value["report"]["pageCount"], 2);
        assert_eq!(value["report"]["bookmarkCount"], 1);
        assert_eq!(value["bookmarks"][0]["title"], "Cover Slide");
        assert_eq!(value["bookmarks"][0]["page"], 1);
        let url = value["assetUrl"].as_str().expect("asset url");
        assert!(url.contains("pdftool-"));
        assert!(!url.contains("pdftool-desktop-enc"));
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .invoke_handler(tauri::generate_handler![inspect_pdf, run_operation, save_canvas_png])
        .run(tauri::generate_context!())
        .expect("error while running pdftool desktop");
}

#[cfg(test)]
mod operation_tests {
    use super::operations::run;
    use serde_json::json;

    fn workspace_file(name: &str) -> String {
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../")
            .join(name)
            .display()
            .to_string()
    }

    fn temp_out(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("pdftool-op-{name}-{}.pdf", std::process::id()))
    }

    #[test]
    fn rotate_watermark_encrypt_chain_each_writes_a_new_file() {
        let src = std::path::PathBuf::from(workspace_file("demo_out/01_slides.pdf"));
        let rotated_path = temp_out("rotated");
        let rotated = run("pages.rotate", Some(&src), None, &rotated_path, &json!({"angle": 180, "pages": "1"})).expect("rotate");
        assert!(rotated.is_pdf);
        assert_eq!(rotated.summary["rotated"], 1);

        let marked_path = temp_out("marked");
        let marked = run("decor.watermark", Some(&rotated_path), None, &marked_path, &json!({"text": "内部", "fontSize": 20})).expect("watermark");
        assert_eq!(marked.summary["pages"], 2);

        let note_path = temp_out("note");
        let noted = run("annot.note", Some(&marked_path), None, &note_path, &json!({"page": 2, "text": "看这里"})).expect("note");
        assert_eq!(noted.summary["added"], 1);

        let listed = run("annot.list", Some(&note_path), None, &note_path, &json!({})).expect("list");
        assert_eq!(listed.summary["annotations"].as_array().map(Vec::len), Some(1));

        let encrypted_path = temp_out("encrypted");
        let encrypted = run("security.encrypt", Some(&note_path), None, &encrypted_path, &json!({"userPassword": "secret", "ownerPassword": "master"})).expect("encrypt");
        assert_eq!(encrypted.summary["encrypted"], true);

        let denied = run("security.decrypt", Some(&encrypted_path), Some("wrong"), &temp_out("nope"), &json!({}));
        assert!(denied.is_err());

        let plain_path = temp_out("plain");
        run("security.decrypt", Some(&encrypted_path), Some("secret"), &plain_path, &json!({})).expect("decrypt");

        let text_path = temp_out("out.txt");
        let text = run("convert.to_text", Some(&plain_path), None, &text_path, &json!({})).expect("to text");
        assert_eq!(text.summary["pages"], 2);
        assert!(text_path.exists());

        let _ = std::fs::remove_file(rotated_path);
        let _ = std::fs::remove_file(marked_path);
        let _ = std::fs::remove_file(note_path);
        let _ = std::fs::remove_file(encrypted_path);
        let _ = std::fs::remove_file(plain_path);
        let _ = std::fs::remove_file(text_path);
    }

    #[test]
    fn edit_replace_text_rewrites_content_and_reports_count() {
        // 05_wm.pdf 两页各含一行 "SAMPLE-WM DEMO"，是磁盘上的真实文字样例（01_slides 是纯图片页，无法替换）
        let src = std::path::PathBuf::from(workspace_file("demo_out/05_wm.pdf"));
        let replaced_path = temp_out("replaced");
        let replaced = run(
            "edit.replace_text",
            Some(&src),
            None,
            &replaced_path,
            &json!({"find": "SAMPLE-WM", "replace": "ACME-EDIT", "caseSensitive": true, "pages": ""}),
        )
        .expect("replace");
        assert!(replaced.is_pdf);
        assert_eq!(replaced.summary["replaced"], 2);

        let text_path = temp_out("replaced.txt");
        run("convert.to_text", Some(&replaced_path), None, &text_path, &json!({})).expect("to text");
        let body = std::fs::read_to_string(&text_path).expect("read extracted text");
        assert!(body.contains("ACME-EDIT DEMO"), "replaced text present: {body}");
        assert!(!body.contains("SAMPLE-WM"), "old text gone: {body}");

        // 匹配固定区分大小写：小写查不到大写文字
        let none_path = temp_out("none");
        let none = run("edit.replace_text", Some(&src), None, &none_path, &json!({"find": "sample-wm", "replace": "x"})).expect("no match");
        assert_eq!(none.summary["replaced"], 0);
        assert!(none.summary.get("note").is_none());

        // caseSensitive=false 走同样的精确匹配，但 summary 带说明
        let insensitive_path = temp_out("insensitive");
        let insensitive = run("edit.replace_text", Some(&src), None, &insensitive_path, &json!({"find": "SAMPLE-WM", "replace": "ACME-EDIT", "caseSensitive": false})).expect("insensitive");
        assert_eq!(insensitive.summary["replaced"], 2);
        assert!(insensitive.summary["note"].as_str().expect("note").contains("大小写"));

        // 缺 find 参数、页范围越界都要报错
        assert!(run("edit.replace_text", Some(&src), None, &temp_out("nofind"), &json!({"replace": "x"})).is_err());
        assert!(run("edit.replace_text", Some(&src), None, &temp_out("badpages"), &json!({"find": "SAMPLE-WM", "pages": "9-99"})).is_err());

        let _ = std::fs::remove_file(replaced_path);
        let _ = std::fs::remove_file(text_path);
        let _ = std::fs::remove_file(none_path);
        let _ = std::fs::remove_file(insensitive_path);
    }

    #[test]
    fn merge_split_and_unknown_operation() {
        let a = std::path::PathBuf::from(workspace_file("demo_out/01_slides.pdf"));
        let b = std::path::PathBuf::from(workspace_file("demo_out/02_bm1.pdf"));
        let merged_path = temp_out("merged");
        let merged = run("pages.merge", Some(&a), None, &merged_path, &json!({"files": [a.to_string_lossy(), b.to_string_lossy()]})).expect("merge");
        assert_eq!(merged.summary["merged"], 2);

        let split_path = temp_out("split");
        let split = run("pages.split", Some(&merged_path), None, &split_path, &json!({"mode": "every", "every": 2})).expect("split");
        let parts = split.summary["parts"].as_array().expect("parts");
        assert_eq!(parts.len(), 2);
        for p in parts {
            assert!(std::path::Path::new(p.as_str().unwrap()).exists());
            let _ = std::fs::remove_file(p.as_str().unwrap());
        }
        let _ = std::fs::remove_file(merged_path);

        assert!(run("nope.nope", Some(&a), None, &temp_out("x"), &json!({})).is_err());
        assert!(run("pages.rotate", None, None, &temp_out("x"), &json!({})).is_err());
        assert!(run("pages.rotate", Some(&a), None, &temp_out("x"), &json!({"pages": "9-99"})).is_err());
    }

    #[test]
    fn edit_delete_region_and_redaction_modes_report_expected_shapes() {
        // 05_wm.pdf 每页含一行 "SAMPLE-WM DEMO" 真实文字；库层 delete_text_in_regions 目前是
        // stub（返回 0），所以只断言 summary 含 removedTextOps/pagesChanged 且为数字，不断言数值。
        let src = std::path::PathBuf::from(workspace_file("demo_out/05_wm.pdf"));

        // regions 数组形式
        let regions_path = temp_out("region-del");
        let regions = run(
            "edit.delete_region",
            Some(&src),
            None,
            &regions_path,
            &json!({
                "regions": [
                    {"page": 1, "rect": [40.0, 380.0, 300.0, 460.0]},
                    {"page": 2, "rect": [40.0, 380.0, 300.0, 460.0]}
                ]
            }),
        )
        .expect("delete region (regions)");
        assert!(regions.is_pdf);
        assert!(regions_path.exists());
        assert!(regions.summary["removedTextOps"].is_u64(), "removedTextOps must be a number: {}", regions.summary);
        assert!(regions.summary["pagesChanged"].is_u64(), "pagesChanged must be a number: {}", regions.summary);
        let _ = std::fs::remove_file(&regions_path);

        // 顶层 page+rect 单矩形形式同样可调
        let single_path = temp_out("region-del-single");
        let single = run(
            "edit.delete_region",
            Some(&src),
            None,
            &single_path,
            &json!({"page": 2, "rect": [40.0, 380.0, 300.0, 460.0]}),
        )
        .expect("delete region (single)");
        assert!(single.summary["removedTextOps"].is_u64());
        assert!(single.summary["pagesChanged"].is_u64());
        let _ = std::fs::remove_file(&single_path);

        // 缺 rect 要报错
        assert!(run("edit.delete_region", Some(&src), None, &temp_out("region-bad"), &json!({"page": 1})).is_err());

        // 密文：没有独立标记入口，用 annot.redact 造标记，再分别以 removeContent=false / true 应用
        let mark = |name: &str| {
            let path = temp_out(name);
            let marked = run(
                "annot.redact",
                Some(&src),
                None,
                &path,
                &json!({"page": 1, "rect": [50.0, 380.0, 300.0, 460.0], "text": "销毁"}),
            )
            .expect("mark redaction");
            assert_eq!(marked.summary["marked"], 1);
            path
        };

        let shallow_src = mark("redact-marked-shallow");
        let shallow_path = temp_out("redact-shallow");
        let shallow = run("annot.apply_redactions", Some(&shallow_src), None, &shallow_path, &json!({"removeContent": false})).expect("apply shallow");
        assert!(shallow.is_pdf);
        assert!(shallow.summary["applied"].is_u64());
        assert_eq!(shallow.summary["removeContent"], false);
        let _ = std::fs::remove_file(&shallow_src);
        let _ = std::fs::remove_file(&shallow_path);

        let deep_src = mark("redact-marked-deep");
        let deep_path = temp_out("redact-deep");
        let deep = run("annot.apply_redactions", Some(&deep_src), None, &deep_path, &json!({"removeContent": true})).expect("apply deep");
        assert!(deep.is_pdf);
        assert!(deep.summary["applied"].is_u64());
        assert_eq!(deep.summary["removeContent"], true);
        let _ = std::fs::remove_file(&deep_src);
        let _ = std::fs::remove_file(&deep_path);
    }

    #[test]
    fn watermark_list_remove_update_report_expected_shapes() {
        // 库层水印管理函数（issue #13）合入前是 stub：list 为空数组、remove/update 返回 0。
        // 这里只断言 summary 结构（键存在、类型正确、文件落盘），数值等真实现合入后自然变实。
        let src = std::path::PathBuf::from(workspace_file("demo_out/05_wm.pdf"));

        // list：只读动作，产出 watermarks 数组；页范围参数与留空两条路径都走一遍
        let listed = run("decor.watermark_list", Some(&src), None, &temp_out("wm-list"), &json!({})).expect("watermark list");
        assert!(!listed.is_pdf);
        assert!(listed.summary["watermarks"].is_array(), "watermarks must be an array: {}", listed.summary);
        let listed_pages = run("decor.watermark_list", Some(&src), None, &temp_out("wm-list-p"), &json!({"pages": "1"})).expect("watermark list with pages");
        assert!(listed_pages.summary["watermarks"].is_array());

        // remove：产出 PDF 且 removed 是数字
        let removed_path = temp_out("wm-remove");
        let removed = run("decor.watermark_remove", Some(&src), None, &removed_path, &json!({"pages": ""})).expect("watermark remove");
        assert!(removed.is_pdf);
        assert!(removed_path.exists());
        assert!(removed.summary["removed"].is_u64(), "removed must be a number: {}", removed.summary);

        // update：字段复用 decor.watermark（text/fontSize/angle/color + pages），产出 PDF 且 updated 是数字
        let updated_path = temp_out("wm-update");
        let updated = run(
            "decor.watermark_update",
            Some(&src),
            None,
            &updated_path,
            &json!({"text": "机密", "fontSize": 40, "angle": 30, "color": "#8a5a2b", "pages": "1"}),
        )
        .expect("watermark update");
        assert!(updated.is_pdf);
        assert!(updated_path.exists());
        assert!(updated.summary["updated"].is_u64(), "updated must be a number: {}", updated.summary);

        // 页范围越界报错，确认参数校验路径生效
        assert!(run("decor.watermark_remove", Some(&src), None, &temp_out("wm-bad"), &json!({"pages": "9-99"})).is_err());
        assert!(run("decor.watermark_update", Some(&src), None, &temp_out("wm-bad2"), &json!({"text": "x", "pages": "9-99"})).is_err());

        let _ = std::fs::remove_file(&removed_path);
        let _ = std::fs::remove_file(&updated_path);
    }

    #[test]
    fn move_paths_and_image_opacity_wire_through_with_expected_shapes() {
        // edit.move_paths（库层 #13 已是真实现）：demo_out/06_hf.pdf 是纯文字页眉页脚样例（内容流无
        // 路径操作），所以只断言 summary 结构与落盘。RegionEditReport 与 delete 共用，字段名是
        // removedTextOps/pagesChanged，move 语义下 removedTextOps 装的是平移的路径操作数。
        let src = std::path::PathBuf::from(workspace_file("demo_out/06_hf.pdf"));

        let moved_path = temp_out("move-paths");
        let moved = run(
            "edit.move_paths",
            Some(&src),
            None,
            &moved_path,
            &json!({"page": 1, "rect": [0.0, 0.0, 595.0, 842.0], "dx": 10.0, "dy": -5.0}),
        )
        .expect("move paths");
        assert!(moved.is_pdf);
        assert!(moved_path.exists());
        assert!(moved.summary["removedTextOps"].is_u64(), "removedTextOps must be a number: {}", moved.summary);
        assert!(moved.summary["pagesChanged"].is_u64(), "pagesChanged must be a number: {}", moved.summary);
        let _ = std::fs::remove_file(&moved_path);

        // 缺 rect、dx/dy 全 0、页码越界都要报错
        assert!(run("edit.move_paths", Some(&src), None, &temp_out("mv-bad"), &json!({"page": 1, "dx": 5.0})).is_err());
        assert!(run("edit.move_paths", Some(&src), None, &temp_out("mv-zero"), &json!({"page": 1, "rect": [0.0, 0.0, 100.0, 100.0], "dx": 0, "dy": 0})).is_err());
        assert!(run("edit.move_paths", Some(&src), None, &temp_out("mv-page"), &json!({"page": 99, "rect": [0.0, 0.0, 100.0, 100.0], "dx": 1})).is_err());

        // images.set_opacity：用有图片的 01_slides（Im1/obj(6,0)）；纯文字页应报“页上无图”。
        let slides = std::path::PathBuf::from(workspace_file("demo_out/01_slides.pdf"));
        let opacity_path = temp_out("img-opacity");
        let opacity = run(
            "images.set_opacity",
            Some(&slides),
            None,
            &opacity_path,
            &json!({"page": 1, "image": "Im1", "opacity": 0.5}),
        )
        .expect("set image opacity");
        assert!(opacity.is_pdf);
        assert!(opacity_path.exists());
        assert_eq!(opacity.summary["page"], 1);
        assert_eq!(opacity.summary["opacity"], 0.5);
        let _ = std::fs::remove_file(&opacity_path);

        // objectId 数组形式同样可调用（ImageSelector 无 serde 派生，接线层手工构造）
        let by_id_path = temp_out("img-opacity-id");
        let by_id = run(
            "images.set_opacity",
            Some(&slides),
            None,
            &by_id_path,
            &json!({"page": 2, "objectId": [6, 0], "opacity": 0.25}),
        )
        .expect("set image opacity by objectId");
        assert_eq!(by_id.summary["page"], 2);
        assert_eq!(by_id.summary["opacity"], 0.25);
        let _ = std::fs::remove_file(&by_id_path);

        // 坏页码在接线层校验报错（stub 的库实现不校验页码）；缺 selector、透明度越界也要报错
        assert!(run("images.set_opacity", Some(&slides), None, &temp_out("img-bad-page"), &json!({"page": 99, "image": "Im1", "opacity": 0.5})).is_err());
        assert!(run("images.set_opacity", Some(&slides), None, &temp_out("img-bad-zero"), &json!({"page": 0, "image": "Im1"})).is_err());
        assert!(run("images.set_opacity", Some(&src), None, &temp_out("img-bad-sel"), &json!({"page": 1, "opacity": 0.5})).is_err());
        assert!(run("images.set_opacity", Some(&slides), None, &temp_out("img-bad-op"), &json!({"page": 1, "image": "Im1", "opacity": 1.5})).is_err());
    }

    #[test]
    fn save_canvas_png_writes_bytes_to_disk() {
        let dir = std::env::temp_dir().join(format!("pdftool-canvas-{}", std::process::id()));
        let target = dir.join("sub").join("page.png");
        let bytes: Vec<u8> = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 1, 2, 3, 250];
        let written = super::save_canvas_png(target.display().to_string(), bytes.clone()).expect("save canvas png");
        assert_eq!(written, target.display().to_string());
        let on_disk = std::fs::read(&target).expect("read back png");
        assert_eq!(on_disk, bytes, "bytes on disk must match what the command received");
        let _ = std::fs::remove_file(&target);
        let _ = std::fs::remove_dir(dir);
    }
}
