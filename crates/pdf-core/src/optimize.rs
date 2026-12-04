use std::io::Write;

use lopdf::{Document, SaveOptions};

use crate::error::Result;
use crate::helpers::document_to_bytes;
use crate::types::{OptimizeOptions, OptimizeReport};

pub fn optimize_document<W: Write>(
    doc: &mut Document,
    opts: OptimizeOptions,
    writer: &mut W,
) -> Result<OptimizeReport> {
    let objects_before = doc.objects.len();
    let bytes_before = document_to_bytes(doc)?.len();

    let zero_streams_removed = if opts.delete_zero_streams {
        doc.delete_zero_length_streams().len()
    } else {
        0
    };

    let pruned_objects = if opts.prune_unused {
        doc.prune_objects().len()
    } else {
        0
    };

    if opts.compress_streams {
        doc.compress();
    }

    if opts.renumber {
        doc.renumber_objects();
    }

    let mut buf = Vec::new();
    let can_use_object_streams = opts.use_object_streams && !doc.is_encrypted();
    let save_opts = SaveOptions::builder()
        .use_object_streams(can_use_object_streams)
        .use_xref_streams(opts.use_xref_streams)
        .linearize(opts.linearize)
        .compression_level(6)
        .build();
    doc.save_with_options(&mut buf, save_opts)?;
    let bytes_after = buf.len();
    writer.write_all(&buf)?;

    Ok(OptimizeReport {
        objects_before,
        objects_after: doc.objects.len(),
        pruned_objects,
        zero_streams_removed,
        bytes_before,
        bytes_after,
    })
}
