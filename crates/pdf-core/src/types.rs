use std::collections::BTreeSet;
use std::num::NonZeroU32;
use std::str::FromStr;

use lopdf::Permissions;
use serde::{Deserialize, Serialize};

use crate::error::{PdfError, Result};

/// Validated 1-based page number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct PageNumber(NonZeroU32);

impl PageNumber {
    pub fn new(n: u32) -> Result<Self> {
        NonZeroU32::new(n)
            .map(Self)
            .ok_or(PdfError::InvalidPageNumber(n))
    }

    pub fn get(self) -> u32 {
        self.0.get()
    }
}

/// Inclusive 1-based page range.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageRange {
    pub start: PageNumber,
    pub end: PageNumber,
}

impl PageRange {
    pub fn new(start: PageNumber, end: PageNumber) -> Result<Self> {
        if start > end {
            return Err(PdfError::InvalidPageRange(format!(
                "{}-{} has start > end",
                start.get(),
                end.get()
            )));
        }
        Ok(Self { start, end })
    }
}

/// Parsed page selection (e.g., `"1,3-5,8"` or `"even"` / `"odd"` / `"all"`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PageSelection {
    All,
    Odd,
    Even,
    Ranges(Vec<PageRange>),
}

impl PageSelection {
    /// Resolve selection into ordered, deduplicated 1-based page numbers within `1..=total_pages`.
    pub fn resolve(&self, total_pages: u32) -> Result<Vec<u32>> {
        if total_pages == 0 {
            return Ok(Vec::new());
        }
        match self {
            Self::All => Ok((1..=total_pages).collect()),
            Self::Odd => Ok((1..=total_pages).filter(|p| p % 2 == 1).collect()),
            Self::Even => Ok((1..=total_pages).filter(|p| p % 2 == 0).collect()),
            Self::Ranges(ranges) => {
                let mut selected = Vec::new();
                let mut seen = BTreeSet::new();
                for range in ranges {
                    let s = range.start.get();
                    let e = range.end.get();
                    if e > total_pages {
                        return Err(PdfError::PageOutOfBounds {
                            page: e,
                            total: total_pages,
                        });
                    }
                    for p in s..=e {
                        if seen.insert(p) {
                            selected.push(p);
                        }
                    }
                }
                Ok(selected)
            }
        }
    }

    /// Resolve selection preserving explicit order and duplicates (useful for page reorder).
    pub fn resolve_ordered(&self, total_pages: u32) -> Result<Vec<u32>> {
        match self {
            Self::All => Ok((1..=total_pages).collect()),
            Self::Odd => Ok((1..=total_pages).filter(|p| p % 2 == 1).collect()),
            Self::Even => Ok((1..=total_pages).filter(|p| p % 2 == 0).collect()),
            Self::Ranges(ranges) => {
                let mut selected = Vec::new();
                for range in ranges {
                    let s = range.start.get();
                    let e = range.end.get();
                    if e > total_pages {
                        return Err(PdfError::PageOutOfBounds {
                            page: e,
                            total: total_pages,
                        });
                    }
                    for p in s..=e {
                        selected.push(p);
                    }
                }
                Ok(selected)
            }
        }
    }
}

impl FromStr for PageSelection {
    type Err = PdfError;

    fn from_str(spec: &str) -> Result<Self> {
        let trimmed = spec.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("all") {
            return Ok(Self::All);
        }
        if trimmed.eq_ignore_ascii_case("odd") {
            return Ok(Self::Odd);
        }
        if trimmed.eq_ignore_ascii_case("even") {
            return Ok(Self::Even);
        }

        let mut ranges = Vec::new();
        for part in trimmed.split(',') {
            let token = part.trim();
            if token.is_empty() {
                return Err(PdfError::InvalidPageRange(spec.to_string()));
            }
            if let Some((a, b)) = token.split_once('-') {
                let start = a
                    .trim()
                    .parse::<u32>()
                    .map_err(|_| PdfError::InvalidPageRange(token.to_string()))?;
                let end = b
                    .trim()
                    .parse::<u32>()
                    .map_err(|_| PdfError::InvalidPageRange(token.to_string()))?;
                ranges.push(PageRange::new(PageNumber::new(start)?, PageNumber::new(end)?)?);
            } else {
                let page = token
                    .parse::<u32>()
                    .map_err(|_| PdfError::InvalidPageRange(token.to_string()))?;
                let num = PageNumber::new(page)?;
                ranges.push(PageRange::new(num, num)?);
            }
        }
        Ok(Self::Ranges(ranges))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RotationAngle {
    Deg0,
    Deg90,
    Deg180,
    Deg270,
}

impl RotationAngle {
    pub fn from_degrees(deg: i32) -> Result<Self> {
        match deg.rem_euclid(360) {
            0 => Ok(Self::Deg0),
            90 => Ok(Self::Deg90),
            180 => Ok(Self::Deg180),
            270 => Ok(Self::Deg270),
            _ => Err(PdfError::InvalidRotation(deg)),
        }
    }

    pub fn degrees(self) -> i64 {
        match self {
            Self::Deg0 => 0,
            Self::Deg90 => 90,
            Self::Deg180 => 180,
            Self::Deg270 => 270,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageBox {
    pub llx: i64,
    pub lly: i64,
    pub urx: i64,
    pub ury: i64,
}

impl PageBox {
    pub fn a4() -> Self {
        Self {
            llx: 0,
            lly: 0,
            urx: 595,
            ury: 842,
        }
    }

    pub fn letter() -> Self {
        Self {
            llx: 0,
            lly: 0,
            urx: 612,
            ury: 792,
        }
    }

    pub fn width(self) -> f32 {
        (self.urx - self.llx) as f32
    }

    pub fn height(self) -> f32 {
        (self.ury - self.lly) as f32
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MergeOptions {
    pub preserve_bookmarks: bool,
    pub pad_odd_pages: bool,
    pub title: Option<String>,
}

impl Default for MergeOptions {
    fn default() -> Self {
        Self {
            preserve_bookmarks: true,
            pad_odd_pages: false,
            title: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum SplitStrategy {
    EachPage,
    EveryNPages(NonZeroU32),
    Ranges(Vec<PageSelection>),
    TopLevelBookmarks,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WatermarkSpec {
    pub text: String,
    pub font_size: f32,
    pub opacity: f32,
    pub angle_deg: f32,
    pub color_rgb: [f32; 3],
    pub pages: PageSelection,
}

impl Default for WatermarkSpec {
    fn default() -> Self {
        Self {
            text: "CONFIDENTIAL".to_string(),
            font_size: 48.0,
            opacity: 0.25,
            angle_deg: 45.0,
            color_rgb: [0.5, 0.5, 0.5],
            pages: PageSelection::All,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HeaderFooterSpec {
    pub header_left: Option<String>,
    pub header_center: Option<String>,
    pub header_right: Option<String>,
    pub footer_left: Option<String>,
    pub footer_center: Option<String>,
    pub footer_right: Option<String>,
    pub font_size: f32,
    pub margin: f32,
    pub color_rgb: [f32; 3],
    pub pages: PageSelection,
}

impl Default for HeaderFooterSpec {
    fn default() -> Self {
        Self {
            header_left: None,
            header_center: None,
            header_right: None,
            footer_left: None,
            footer_center: Some("{page} / {total}".to_string()),
            footer_right: None,
            font_size: 10.0,
            margin: 28.0,
            color_rgb: [0.2, 0.2, 0.2],
            pages: PageSelection::All,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionFlags {
    pub printable: bool,
    pub printable_high_quality: bool,
    pub modifiable: bool,
    pub copyable: bool,
    pub annotable: bool,
    pub fillable: bool,
    pub copyable_accessibility: bool,
    pub assemblable: bool,
}

impl Default for PermissionFlags {
    fn default() -> Self {
        Self::all_allowed()
    }
}

impl PermissionFlags {
    pub fn all_allowed() -> Self {
        Self {
            printable: true,
            printable_high_quality: true,
            modifiable: true,
            copyable: true,
            annotable: true,
            fillable: true,
            copyable_accessibility: true,
            assemblable: true,
        }
    }

    pub fn read_only() -> Self {
        Self {
            printable: true,
            printable_high_quality: false,
            modifiable: false,
            copyable: false,
            annotable: false,
            fillable: false,
            copyable_accessibility: true,
            assemblable: false,
        }
    }

    pub fn to_lopdf(self) -> Permissions {
        let mut p = Permissions::empty();
        if self.printable {
            p |= Permissions::PRINTABLE;
        }
        if self.printable_high_quality {
            p |= Permissions::PRINTABLE_IN_HIGH_QUALITY;
        }
        if self.modifiable {
            p |= Permissions::MODIFIABLE;
        }
        if self.copyable {
            p |= Permissions::COPYABLE;
        }
        if self.annotable {
            p |= Permissions::ANNOTABLE;
        }
        if self.fillable {
            p |= Permissions::FILLABLE;
        }
        if self.copyable_accessibility {
            p |= Permissions::COPYABLE_FOR_ACCESSIBILITY;
        }
        if self.assemblable {
            p |= Permissions::ASSEMBLABLE;
        }
        p
    }

    pub fn from_lopdf(p: Permissions) -> Self {
        Self {
            printable: p.contains(Permissions::PRINTABLE),
            printable_high_quality: p.contains(Permissions::PRINTABLE_IN_HIGH_QUALITY),
            modifiable: p.contains(Permissions::MODIFIABLE),
            copyable: p.contains(Permissions::COPYABLE),
            annotable: p.contains(Permissions::ANNOTABLE),
            fillable: p.contains(Permissions::FILLABLE),
            copyable_accessibility: p.contains(Permissions::COPYABLE_FOR_ACCESSIBILITY),
            assemblable: p.contains(Permissions::ASSEMBLABLE),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EncryptAlgorithm {
    Rc4_128,
    Aes128,
    Aes256,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EncryptSpec {
    pub user_password: String,
    pub owner_password: String,
    pub algorithm: EncryptAlgorithm,
    pub permissions: PermissionFlags,
    pub encrypt_metadata: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SanitizeOptions {
    pub metadata: bool,
    pub annotations: bool,
    pub javascript: bool,
    pub embedded_files: bool,
    pub outlines: bool,
    pub thumbnails: bool,
}

impl SanitizeOptions {
    pub fn all() -> Self {
        Self {
            metadata: true,
            annotations: true,
            javascript: true,
            embedded_files: true,
            outlines: true,
            thumbnails: true,
        }
    }
}

impl Default for SanitizeOptions {
    fn default() -> Self {
        Self::all()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct OptimizeOptions {
    pub compress_streams: bool,
    pub prune_unused: bool,
    pub delete_zero_streams: bool,
    pub renumber: bool,
    pub use_object_streams: bool,
    pub use_xref_streams: bool,
    pub linearize: bool,
}

impl Default for OptimizeOptions {
    fn default() -> Self {
        Self {
            compress_streams: true,
            prune_unused: true,
            delete_zero_streams: true,
            renumber: true,
            use_object_streams: true,
            use_xref_streams: true,
            linearize: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ImagePagePreset {
    FitImage,
    A4,
    Letter,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DocumentMetadata {
    pub title: Option<String>,
    pub author: Option<String>,
    pub subject: Option<String>,
    pub keywords: Option<String>,
    pub creator: Option<String>,
    pub producer: Option<String>,
    pub creation_date: Option<String>,
    pub mod_date: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PageInfo {
    pub page: u32,
    pub width: f32,
    pub height: f32,
    pub rotation: i64,
    pub font_count: usize,
    pub image_count: usize,
    pub annotation_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SecurityReport {
    pub encrypted: bool,
    pub version: Option<i64>,
    pub revision: Option<i64>,
    pub filter: Option<String>,
    pub permissions: Option<PermissionFlags>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DocumentReport {
    pub pdf_version: String,
    pub page_count: u32,
    pub object_count: usize,
    pub metadata: DocumentMetadata,
    pub security: SecurityReport,
    pub bookmark_count: usize,
    pub attachment_count: usize,
    pub form_field_count: usize,
    pub has_xfa: bool,
    pub pages: Vec<PageInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PageText {
    pub page: u32,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchMatch {
    pub page: u32,
    pub line: usize,
    pub snippet: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BookmarkItem {
    pub title: String,
    pub page: Option<u32>,
    pub uri: Option<String>,
    pub children: Vec<BookmarkItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AttachmentInfo {
    pub name: String,
    pub mime_type: Option<String>,
    pub size_bytes: usize,
    pub description: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImageInfo {
    pub page: u32,
    /// XObject resource name in the page's `/Resources /XObject` dictionary (without leading `/`).
    pub name: String,
    /// Object id of the image stream; `(0, 0)` when the stream is stored inline in the
    /// resource dictionary (rare).
    pub object_id: (u32, u16),
    pub width: i64,
    pub height: i64,
    pub color_space: Option<String>,
    pub bits_per_component: Option<i64>,
    pub filters: Vec<String>,
    pub byte_len: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FormFieldInfo {
    pub name: String,
    pub field_type: String,
    pub value: Option<String>,
    pub default_value: Option<String>,
    pub read_only: bool,
    pub required: bool,
    pub options: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnnotationInfo {
    pub page: u32,
    pub object_id: Option<(u32, u16)>,
    pub subtype: String,
    pub contents: Option<String>,
    pub author: Option<String>,
    pub rect: Option<[f32; 4]>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SanitizeReport {
    pub info_cleared: bool,
    pub xmp_metadata_removed: bool,
    pub annotations_removed: usize,
    pub javascript_entries_removed: usize,
    pub embedded_files_removed: usize,
    pub outlines_removed: bool,
    pub thumbnails_removed: usize,
    pub pruned_objects: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OptimizeReport {
    pub objects_before: usize,
    pub objects_after: usize,
    pub pruned_objects: usize,
    pub zero_streams_removed: usize,
    pub bytes_before: usize,
    pub bytes_after: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PageDiff {
    pub page: u32,
    pub left_chars: usize,
    pub right_chars: usize,
    pub text_changed: bool,
    pub size_changed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompareReport {
    pub left_pages: u32,
    pub right_pages: u32,
    pub metadata_changed: bool,
    pub security_changed: bool,
    pub bookmark_count_left: usize,
    pub bookmark_count_right: usize,
    pub differing_pages: Vec<PageDiff>,
}
