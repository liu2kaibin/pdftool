pub mod compare;
pub mod convert;
pub mod edit;
pub mod error;
pub mod fonts;
pub mod forms_annots;
pub mod helpers;
pub mod images;
pub mod inspect;
pub mod merge_split;
pub mod optimize;
pub mod overlay;
pub mod pages;
pub mod security;
pub mod types;

pub use error::{PdfError, Result};
pub use types::*;

pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}
