use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use lopdf::encryption::crypt_filters::{Aes128CryptFilter, Aes256CryptFilter, CryptFilter};
use lopdf::encryption::{EncryptionState, EncryptionVersion, Permissions};
use lopdf::{Document, LoadOptions, Object, ObjectId};
use rand::RngExt as _;

use crate::error::{PdfError, Result};
use crate::types::{
    EncryptAlgorithm, EncryptSpec, PermissionFlags, SanitizeOptions, SanitizeReport,
    SecurityReport,
};

pub fn inspect_security_file(path: &Path) -> Result<SecurityReport> {
    let doc = Document::load(path)?;
    Ok(inspect_security(&doc))
}

pub fn decrypt_file(path: &Path, password: &str) -> Result<Document> {
    let probe = Document::load(path)?;
    if !probe.is_encrypted() && !probe.was_encrypted() {
        return Err(PdfError::NotEncrypted);
    }
    let mut doc = Document::load_with_password(path, password)?;
    doc.encryption_state = None;
    Ok(doc)
}

pub fn decrypt_mem(bytes: &[u8], password: &str) -> Result<Document> {
    let probe = Document::load_mem(bytes)?;
    if !probe.is_encrypted() && !probe.was_encrypted() {
        return Err(PdfError::NotEncrypted);
    }
    let mut doc = Document::load_mem_with_options(bytes, LoadOptions::with_password(password))?;
    doc.encryption_state = None;
    Ok(doc)
}

pub fn inspect_security(doc: &Document) -> SecurityReport {
    if let Ok(enc) = doc.get_encrypted() {
        let version = enc.get(b"V").ok().and_then(|o| o.as_i64().ok());
        let revision = enc.get(b"R").ok().and_then(|o| o.as_i64().ok());
        let filter = enc
            .get(b"Filter")
            .ok()
            .and_then(|o| o.as_name().ok())
            .map(|n| String::from_utf8_lossy(n).to_string());
        let permissions = enc
            .get(b"P")
            .ok()
            .and_then(|o| o.as_i64().ok())
            .map(|p| PermissionFlags::from_lopdf(Permissions::from_bits_retain(p as u64)));

        return SecurityReport {
            encrypted: true,
            version,
            revision,
            filter,
            permissions,
        };
    }

    if let Some(state) = doc.encryption_state.as_ref() {
        return SecurityReport {
            encrypted: true,
            version: Some(state.version()),
            revision: Some(state.revision()),
            filter: Some("Standard".to_string()),
            permissions: Some(PermissionFlags::from_lopdf(state.permissions())),
        };
    }

    SecurityReport {
        encrypted: false,
        version: None,
        revision: None,
        filter: None,
        permissions: None,
    }
}

pub fn encrypt_document(doc: &mut Document, spec: &EncryptSpec) -> Result<()> {
    let permissions = spec.permissions.to_lopdf();
    let owner = if spec.owner_password.is_empty() {
        spec.user_password.as_str()
    } else {
        spec.owner_password.as_str()
    };

    // Ensure trailer has /ID before encryption (required by PDF standard handlers).
    if !doc.trailer.has(b"ID") {
        let mut id_bytes = [0u8; 16];
        rand::rng().fill(&mut id_bytes);
        let id_obj = Object::string_literal(id_bytes.to_vec());
        doc.trailer.set("ID", Object::Array(vec![id_obj.clone(), id_obj]));
    }

    let state = match spec.algorithm {
        EncryptAlgorithm::Rc4_128 => EncryptionState::try_from(EncryptionVersion::V2 {
            document: doc,
            owner_password: owner,
            user_password: &spec.user_password,
            key_length: 128,
            permissions,
        })?,
        EncryptAlgorithm::Aes128 => {
            let filter: Arc<dyn CryptFilter> = Arc::new(Aes128CryptFilter);
            EncryptionState::try_from(EncryptionVersion::V4 {
                document: doc,
                encrypt_metadata: spec.encrypt_metadata,
                crypt_filters: BTreeMap::from([(b"StdCF".to_vec(), filter)]),
                stream_filter: b"StdCF".to_vec(),
                string_filter: b"StdCF".to_vec(),
                owner_password: owner,
                user_password: &spec.user_password,
                permissions,
            })?
        }
        EncryptAlgorithm::Aes256 => {
            let mut key = [0u8; 32];
            rand::rng().fill(&mut key);
            let filter: Arc<dyn CryptFilter> = Arc::new(Aes256CryptFilter);
            if doc.version.as_str() < "1.7" {
                doc.version = "2.0".to_string();
            }
            EncryptionState::try_from(EncryptionVersion::V5 {
                encrypt_metadata: spec.encrypt_metadata,
                crypt_filters: BTreeMap::from([(b"StdCF".to_vec(), filter)]),
                file_encryption_key: &key,
                stream_filter: b"StdCF".to_vec(),
                string_filter: b"StdCF".to_vec(),
                owner_password: owner,
                user_password: &spec.user_password,
                permissions,
            })?
        }
    };

    doc.encrypt(&state)?;
    Ok(())
}

pub fn decrypt_document(doc: &mut Document, password: &str) -> Result<()> {
    if !doc.is_encrypted() {
        return Err(PdfError::NotEncrypted);
    }
    doc.decrypt(password)?;
    Ok(())
}

pub fn sanitize_document(doc: &mut Document, opts: SanitizeOptions) -> Result<SanitizeReport> {
    let mut report = SanitizeReport {
        info_cleared: false,
        xmp_metadata_removed: false,
        annotations_removed: 0,
        javascript_entries_removed: 0,
        embedded_files_removed: 0,
        outlines_removed: false,
        thumbnails_removed: 0,
        pruned_objects: 0,
    };

    if opts.metadata {
        if let Ok(info_obj) = doc.trailer.get(b"Info").cloned() {
            doc.trailer.remove(b"Info");
            if let Ok(info_id) = info_obj.as_reference() {
                doc.objects.remove(&info_id);
            }
            report.info_cleared = true;
        }
        if let Ok(cat) = doc.catalog_mut()
            && let Some(meta) = cat.remove(b"Metadata")
        {
            if let Ok(meta_id) = meta.as_reference() {
                doc.objects.remove(&meta_id);
            }
            report.xmp_metadata_removed = true;
        }
    }

    if opts.outlines
        && let Ok(cat) = doc.catalog()
        && cat.has(b"Outlines")
    {
        let _ = doc.delete_outlines();
        if let Ok(cat_mut) = doc.catalog_mut() {
            cat_mut.remove(b"Outlines");
        }
        report.outlines_removed = true;
    }

    if opts.embedded_files
        && let Ok(names_id) = doc
            .catalog()
            .and_then(|c| c.get(b"Names"))
            .and_then(Object::as_reference)
        && let Ok(names_dict) = doc.get_dictionary_mut(names_id)
        && names_dict.remove(b"EmbeddedFiles").is_some()
    {
        report.embedded_files_removed += 1;
    }

    if opts.javascript {
        if let Ok(cat_mut) = doc.catalog_mut() {
            if cat_mut.remove(b"OpenAction").is_some() {
                report.javascript_entries_removed += 1;
            }
            if cat_mut.remove(b"AA").is_some() {
                report.javascript_entries_removed += 1;
            }
        }
        if let Ok(names_id) = doc
            .catalog()
            .and_then(|c| c.get(b"Names"))
            .and_then(Object::as_reference)
            && let Ok(names_dict) = doc.get_dictionary_mut(names_id)
            && names_dict.remove(b"JavaScript").is_some()
        {
            report.javascript_entries_removed += 1;
        }

        let js_ids: Vec<ObjectId> = doc
            .objects
            .iter()
            .filter_map(|(&id, obj)| {
                let dict = obj.as_dict().ok()?;
                let is_js_action = dict.get(b"S").ok().and_then(|o| o.as_name().ok()) == Some(b"JavaScript")
                    || dict.has(b"JS");
                is_js_action.then_some(id)
            })
            .collect();
        for id in js_ids {
            doc.delete_object(id);
            report.javascript_entries_removed += 1;
        }
    }

    if opts.annotations {
        let page_ids: Vec<ObjectId> = doc.get_pages().values().copied().collect();
        for pid in page_ids {
            if let Ok(page_dict) = doc.get_dictionary_mut(pid)
                && let Some(annots_val) = page_dict.remove(b"Annots")
            {
                let count = match annots_val {
                    Object::Array(arr) => arr.len(),
                    Object::Reference(arr_id) => doc
                        .get_object(arr_id)
                        .and_then(Object::as_array)
                        .map(|a| a.len())
                        .unwrap_or(1),
                    _ => 1,
                };
                report.annotations_removed += count;
            }
        }
    }

    if opts.thumbnails {
        let page_ids: Vec<ObjectId> = doc.get_pages().values().copied().collect();
        for pid in page_ids {
            if let Ok(page_dict) = doc.get_dictionary_mut(pid)
                && page_dict.remove(b"Thumb").is_some()
            {
                report.thumbnails_removed += 1;
            }
        }
    }

    let pruned = doc.prune_objects();
    report.pruned_objects = pruned.len();
    doc.renumber_objects();
    Ok(report)
}
