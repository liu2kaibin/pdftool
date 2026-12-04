use lopdf::{Bookmark, Document, Object, dictionary};

use crate::error::{PdfError, Result};
use crate::helpers::{encode_pdf_text, read_outline_tree};
use crate::pages::{build_document_from_page_order, insert_blank_page};
use crate::types::{BookmarkItem, MergeOptions, PageBox, SplitStrategy};

pub fn merge_documents(docs: &[Document], options: &MergeOptions) -> Result<Document> {
    if docs.is_empty() {
        return Err(PdfError::EmptyInputList);
    }

    let mut merged = Document::with_version(docs[0].version.clone());
    let pages_id = merged.new_object_id();
    let mut all_kids: Vec<Object> = Vec::new();
    let mut next_obj_id = 10u32;
    let mut collected_bookmarks: Vec<(String, lopdf::ObjectId)> = Vec::new();

    for (doc_idx, original) in docs.iter().enumerate() {
        let mut doc = original.clone();
        if options.pad_odd_pages && (doc.get_pages().len() % 2 == 1) {
            let _ = insert_blank_page(&mut doc, None, PageBox::a4());
        }

        // Materialize inherited MediaBox & Resources on each page before detaching from its own /Pages tree.
        let orig_pages = doc.get_pages();
        for &pid in orig_pages.values() {
            let mb = crate::helpers::page_media_box(&doc, pid);
            let res = doc
                .get_page_resources(pid)
                .ok()
                .and_then(|(opt, _)| opt.cloned());
            if let Ok(page_dict) = doc.get_dictionary_mut(pid) {
                if !page_dict.has(b"MediaBox") {
                    page_dict.set(
                        "MediaBox",
                        vec![
                            mb.llx.into(),
                            mb.lly.into(),
                            mb.urx.into(),
                            mb.ury.into(),
                        ],
                    );
                }
                if !page_dict.has(b"Resources")
                    && let Some(r) = res
                {
                    page_dict.set("Resources", Object::Dictionary(r));
                }
            }
        }

        doc.renumber_objects_with(next_obj_id);
        next_obj_id = doc.max_id + 1;

        let renumbered_pages = doc.get_pages();
        let outlines = if options.preserve_bookmarks {
            read_outline_tree(&doc)
        } else {
            Vec::new()
        };

        for (id, obj) in doc.objects {
            merged.objects.insert(id, obj);
            if id.0 > merged.max_id {
                merged.max_id = id.0;
            }
        }

        for &pid in renumbered_pages.values() {
            if let Ok(page_dict) = merged.get_dictionary_mut(pid) {
                page_dict.set("Parent", Object::Reference(pages_id));
            }
            all_kids.push(Object::Reference(pid));
        }

        if options.preserve_bookmarks {
            if outlines.is_empty() {
                if let Some(&first_pid) = renumbered_pages.values().next() {
                    let label = format!("Document {}", doc_idx + 1);
                    collected_bookmarks.push((label, first_pid));
                }
            } else {
                flatten_bookmarks(&outlines, &renumbered_pages, &mut collected_bookmarks);
            }
        }
    }

    merged.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Count" => all_kids.len() as i64,
            "Kids" => all_kids,
        }),
    );

    let catalog_id = merged.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    merged.trailer.set("Root", Object::Reference(catalog_id));

    if options.preserve_bookmarks && !collected_bookmarks.is_empty() {
        for (title, pid) in collected_bookmarks {
            merged.add_bookmark(Bookmark::new(title, [0.0, 0.0, 0.0], 0, pid), None);
        }
        if let Some(outline_id) = merged.build_outline() {
            merged
                .catalog_mut()?
                .set("Outlines", Object::Reference(outline_id));
        }
    }

    if let Some(title) = &options.title {
        let info_id = merged.add_object(dictionary! {
            "Title" => encode_pdf_text(title),
            "Producer" => Object::string_literal("pdftool"),
        });
        merged.trailer.set("Info", Object::Reference(info_id));
    }

    merged.prune_objects();
    merged.renumber_objects();
    Ok(merged)
}

fn flatten_bookmarks(
    items: &[BookmarkItem],
    pages: &std::collections::BTreeMap<u32, lopdf::ObjectId>,
    out: &mut Vec<(String, lopdf::ObjectId)>,
) {
    for item in items {
        if let Some(page_num) = item.page
            && let Some(&pid) = pages.get(&page_num)
        {
            out.push((item.title.clone(), pid));
        }
        flatten_bookmarks(&item.children, pages, out);
    }
}

pub fn split_document(doc: &Document, strategy: &SplitStrategy) -> Result<Vec<(String, Document)>> {
    let total = doc.get_pages().len() as u32;
    if total == 0 {
        return Err(PdfError::InvalidInput("document has no pages".to_string()));
    }

    match strategy {
        SplitStrategy::EachPage => {
            let mut out = Vec::with_capacity(total as usize);
            for p in 1..=total {
                let part = build_document_from_page_order(doc, &[p])?;
                out.push((format!("page-{p:04}.pdf"), part));
            }
            Ok(out)
        }
        SplitStrategy::EveryNPages(n) => {
            let step = n.get();
            let mut out = Vec::new();
            let mut start = 1u32;
            let mut part_idx = 1u32;
            while start <= total {
                let end = (start + step - 1).min(total);
                let order: Vec<u32> = (start..=end).collect();
                let part = build_document_from_page_order(doc, &order)?;
                out.push((format!("part-{part_idx:03}_p{start}-{end}.pdf"), part));
                start = end + 1;
                part_idx += 1;
            }
            Ok(out)
        }
        SplitStrategy::Ranges(selections) => {
            if selections.is_empty() {
                return Err(PdfError::InvalidInput("no split ranges specified".to_string()));
            }
            let mut out = Vec::with_capacity(selections.len());
            for (idx, sel) in selections.iter().enumerate() {
                let order = sel.resolve_ordered(total)?;
                if order.is_empty() {
                    return Err(PdfError::InvalidInput(format!(
                        "range #{} matched zero pages",
                        idx + 1
                    )));
                }
                let part = build_document_from_page_order(doc, &order)?;
                out.push((format!("split-{:03}.pdf", idx + 1), part));
            }
            Ok(out)
        }
        SplitStrategy::TopLevelBookmarks => {
            let bookmarks = read_outline_tree(doc);
            let mut starts: Vec<(u32, String)> = bookmarks
                .into_iter()
                .filter_map(|b| b.page.map(|p| (p, b.title)))
                .collect();
            starts.sort_by_key(|(p, _)| *p);
            starts.dedup_by_key(|(p, _)| *p);

            if starts.is_empty() {
                return Err(PdfError::NoBookmarks);
            }

            let mut out = Vec::with_capacity(starts.len());
            for i in 0..starts.len() {
                let start_page = starts[i].0;
                let end_page = if i + 1 < starts.len() {
                    (starts[i + 1].0 - 1).max(start_page)
                } else {
                    total
                };
                let order: Vec<u32> = (start_page..=end_page).collect();
                let part = build_document_from_page_order(doc, &order)?;
                let slug: String = starts[i]
                    .1
                    .chars()
                    .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
                    .take(40)
                    .collect();
                let name = if slug.trim_matches('_').is_empty() {
                    format!("section-{:03}.pdf", i + 1)
                } else {
                    format!("{:03}_{}.pdf", i + 1, slug.trim_matches('_'))
                };
                out.push((name, part));
            }
            Ok(out)
        }
    }
}
