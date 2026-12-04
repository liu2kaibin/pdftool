use thiserror::Error;

pub type Result<T> = std::result::Result<T, PdfError>;

#[derive(Debug, Error)]
pub enum PdfError {
    #[error("invalid page number: {0} (pages are 1-based)")]
    InvalidPageNumber(u32),

    #[error("page {page} out of bounds (document has {total} pages)")]
    PageOutOfBounds { page: u32, total: u32 },

    #[error("invalid page range expression: {0}")]
    InvalidPageRange(String),

    #[error("invalid rotation angle {0}: expected 0, 90, 180, 270, or -90")]
    InvalidRotation(i32),

    #[error("invalid parameter: {0}")]
    InvalidInput(String),

    #[error("document is encrypted; provide a password or decrypt it first")]
    EncryptedDocument,

    #[error("document is not encrypted")]
    NotEncrypted,

    #[error("no input files provided")]
    EmptyInputList,

    #[error("document has no top-level bookmarks to split on")]
    NoBookmarks,

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("PDF error: {0}")]
    Pdf(#[from] lopdf::Error),

    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("image error: {0}")]
    Image(#[from] image::ImageError),
}
