use lopdf::Document;

use crate::error::Result;
use crate::inspect::inspect_document;
use crate::types::{CompareReport, DocumentMetadata, PageDiff};

pub fn compare_documents(left: &Document, right: &Document) -> Result<CompareReport> {
    let left_report = inspect_document(left);
    let right_report = inspect_document(right);

    let metadata_changed = !metadata_eq(&left_report.metadata, &right_report.metadata);
    let security_changed = left_report.security.encrypted != right_report.security.encrypted
        || left_report.security.permissions != right_report.security.permissions;

    let max_pages = left_report.page_count.max(right_report.page_count);
    let mut differing_pages = Vec::new();

    for p in 1..=max_pages {
        let left_text = if p <= left_report.page_count {
            left.extract_text(&[p]).unwrap_or_default()
        } else {
            String::new()
        };
        let right_text = if p <= right_report.page_count {
            right.extract_text(&[p]).unwrap_or_default()
        } else {
            String::new()
        };

        let left_info = left_report.pages.get((p - 1) as usize);
        let right_info = right_report.pages.get((p - 1) as usize);
        let size_changed = match (left_info, right_info) {
            (Some(a), Some(b)) => {
                (a.width - b.width).abs() > 0.5
                    || (a.height - b.height).abs() > 0.5
                    || a.rotation != b.rotation
            }
            _ => true,
        };
        let text_changed = left_text.trim() != right_text.trim();
        if text_changed || size_changed {
            differing_pages.push(PageDiff {
                page: p,
                left_chars: left_text.chars().count(),
                right_chars: right_text.chars().count(),
                text_changed,
                size_changed,
            });
        }
    }

    Ok(CompareReport {
        left_pages: left_report.page_count,
        right_pages: right_report.page_count,
        metadata_changed,
        security_changed,
        bookmark_count_left: left_report.bookmark_count,
        bookmark_count_right: right_report.bookmark_count,
        differing_pages,
    })
}

fn metadata_eq(a: &DocumentMetadata, b: &DocumentMetadata) -> bool {
    a.title == b.title
        && a.author == b.author
        && a.subject == b.subject
        && a.keywords == b.keywords
        && a.creator == b.creator
        && a.producer == b.producer
}
