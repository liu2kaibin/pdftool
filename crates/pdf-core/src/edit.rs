//! Content-stream level editing: region text removal (true deletion), deep redaction, region
//! style edits for text and vector paths, region font replacement, and region path translation.
//!
//! Everything here rewrites page content streams in place. `delete_text_in_regions` and
//! `apply_redactions_deep` remove text operators so the bytes are gone from the file;
//! `style_text_in_regions` and `style_paths_in_regions` change the presentation parameters (font
//! size, colors, render mode, line width) of the content that falls inside a region without
//! adding or removing content; `replace_font_in_regions` rewrites the font of decodable region
//! text in place. All of them share one tracking engine ([`ContentState`]) that follows the
//! text/graphics matrices, the `q`/`Q` stack, the current style-setting operators, and path
//! construction sequences through the stream.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::error::{PdfError, Result};
use crate::fonts::CjkFont;
use crate::forms_annots::apply_redactions;
use crate::helpers::{obj_as_f32, object_to_f32_rect};
use lopdf::content::{Content, Operation};
use lopdf::{Document, Object, ObjectId, Stream, dictionary};

/// One rectangle to edit, in page space.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegionEdit {
    /// 1-based page number.
    pub page: u32,
    /// `[llx, lly, urx, ury]` in points.
    pub rect: [f32; 4],
}

/// What a region edit removed.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegionEditReport {
    /// Number of text-showing operators (`Tj`, `TJ`, `'`, `"`) removed.
    pub removed_text_ops: usize,
    /// Number of pages whose content stream changed.
    pub pages_changed: usize,
}

/// Style changes to apply to text whose line origin falls inside a region.
///
/// `None` fields leave the corresponding aspect untouched. Style edits change the presentation
/// parameters of existing content; they never add or remove text.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TextStyle {
    /// New font size for the `Tf` in effect inside the region; the font name is kept.
    pub font_size: Option<f32>,
    /// New fill color (`rg`) for the text.
    pub color_rgb: Option<[f32; 3]>,
    /// `true` paints the text with `2 Tr` (fill + stroke) and a matching stroke color, faking a
    /// bold weight without touching fonts; `false` restores plain `0 Tr` fill.
    pub fake_bold: Option<bool>,
}

/// Style changes to apply to vector paths whose start point falls inside a region.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PathStyle {
    /// New stroke color (`RG`).
    pub stroke_rgb: Option<[f32; 3]>,
    /// New fill color (`rg`).
    pub fill_rgb: Option<[f32; 3]>,
    /// New line width (`w`).
    pub stroke_width: Option<f32>,
}

/// What a region style edit changed.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StyleEditReport {
    /// Number of text-showing operators (text style) or path-painting operators (path style)
    /// whose effective style changed.
    pub modified_ops: usize,
    /// Number of pages whose content stream changed.
    pub pages_changed: usize,
}

/// Deletes text whose drawing position falls inside any of the regions, removing the operators from
/// the content stream so the text is truly gone from the file.
///
/// A text operator is removed when the origin of its text line (the text matrix translation at the
/// time the operator runs) lies inside the region rectangle.
///
/// Deletion granularity is one text-showing operator: a `TJ` array whose line origin is inside the
/// region is dropped as a whole, even if only part of it would overlap. Glyph advances inside a
/// string are not tracked (that would need font metrics), so two `Tj` operators on the same line
/// are both judged by the line origin. Page `/Rotate` is ignored; rectangles are interpreted in
/// unrotated page space.
pub fn delete_text_in_regions(doc: &mut Document, regions: &[RegionEdit]) -> Result<RegionEditReport> {
    let rects_by_page = group_regions(doc, regions)?;
    let (removed_text_ops, pages_changed) = rewrite_pages_with(doc, &rects_by_page, |operations, rects| {
        let (kept, removed) = filter_operations(operations, rects);
        (kept, removed)
    })?;
    Ok(RegionEditReport { removed_text_ops, pages_changed })
}

/// Deep redaction: for every `/Redact` annotation, truly deletes the text under its rectangle from
/// the content stream, then paints the black box and removes the annotation (same visual steps as
/// `apply_redactions`).
///
/// Returns the number of redactions applied. After this runs, the text bytes under the box are no
/// longer extractable.
pub fn apply_redactions_deep(doc: &mut Document) -> Result<usize> {
    let regions = collect_redact_regions(doc);
    if !regions.is_empty() {
        delete_text_in_regions(doc, &regions)?;
    }
    apply_redactions(doc)
}

/// Restyles the text whose line origin falls inside any of the regions.
///
/// For every text-showing operator inside a region (judged by its line origin, exactly like
/// [`delete_text_in_regions`]):
///
/// - `font_size` rewrites the size operand of the `Tf` in effect;
/// - `color_rgb` rewrites the nearest preceding `rg`, or injects a new one if the stream never set
///   the fill color;
/// - `fake_bold` ensures `2 Tr` plus a stroke color (`RG`) matching the fill color, or restores
///   `0 Tr` when `false`.
///
/// Shared setters are respected: an operator that also styles text outside the region is left
/// alone and the new value is injected just for the region operators instead, with the original
/// state restored right after them, so text outside every region keeps its exact previous
/// appearance.
pub fn style_text_in_regions(doc: &mut Document, regions: &[RegionEdit], style: &TextStyle) -> Result<StyleEditReport> {
    validate_text_style(style)?;
    let rects_by_page = group_regions(doc, regions)?;
    let (modified_ops, pages_changed) = rewrite_pages_with(doc, &rects_by_page, |operations, rects| {
        plan_text_style(operations, rects, style)
    })?;
    Ok(StyleEditReport { modified_ops, pages_changed })
}

/// Restyles the vector paths whose construction start point falls inside any of the regions.
///
/// A path sequence is a run of construction operators (`m`/`l`/`c`/`v`/`y`/`h`/`re`, possibly with
/// `q`/`Q` and style operators interleaved) up to its painting operator (`S`/`s`/`f`/`F`/`B`/`B*`/
/// `b`/`b*`; `n` discards the path). A sequence is restyled when the CTM-transformed start point of
/// its first `m` or `re` lies inside a region:
///
/// - `stroke_rgb` rewrites `RG` and applies to stroking paints (`S`/`s`/`B`/...);
/// - `fill_rgb` rewrites `rg` and applies to filling paints (`f`/`F`/`B`/...);
/// - `stroke_width` rewrites `w` and applies to stroking paints.
///
/// Like [`style_text_in_regions`], a setter shared with paths outside the regions is not modified;
/// the new value is injected at the start of the region's sequence and the original state is
/// restored after its painting operator.
pub fn style_paths_in_regions(doc: &mut Document, regions: &[RegionEdit], style: &PathStyle) -> Result<StyleEditReport> {
    validate_path_style(style)?;
    let rects_by_page = group_regions(doc, regions)?;
    let (modified_ops, pages_changed) = rewrite_pages_with(doc, &rects_by_page, |operations, rects| {
        plan_path_style(operations, rects, style)
    })?;
    Ok(StyleEditReport { modified_ops, pages_changed })
}

/// Translates the vector paths whose construction sequences start inside any of the regions by
/// (`dx`, `dy`).
///
/// A path sequence is judged and moved as a whole, exactly like [`style_paths_in_regions`]: the
/// CTM-transformed start point of its first `m` or `re` must lie inside a region, and then every
/// construction operator of that sequence (`m`/`l`/`c`/`v`/`y`/`re`; `h` carries no coordinates)
/// gets `dx`/`dy` added to its coordinate components. `re` moves only its origin; width/height
/// stay. Painting operators and style setters are untouched, so colors, line widths, and fill
/// rules survive the move.
///
/// The in-region test runs in page space (the start point composed with the current CTM), but the
/// shift is applied to the raw, untransformed operands: under an identity or translation CTM this
/// equals a page-space translation, while under scaled or rotated CTM the shift happens in the
/// path's local coordinate system (`dx`/`dy` are not inverse-transformed).
///
/// The report's `removed_text_ops` field carries the number of moved construction operators — the
/// region-edit report is reused because a move changes no operator count (nothing is removed, and
/// `pages_changed` counts the rewritten pages). A zero delta is a byte-identical no-op.
pub fn move_paths_in_regions(doc: &mut Document, regions: &[RegionEdit], dx: f32, dy: f32) -> Result<RegionEditReport> {
    let rects_by_page = group_regions(doc, regions)?;
    if dx == 0.0 && dy == 0.0 {
        // A zero shift changes nothing; skip the rewrite so the file stays byte-identical.
        return Ok(RegionEditReport { removed_text_ops: 0, pages_changed: 0 });
    }
    let (moved_ops, pages_changed) = rewrite_pages_with(doc, &rects_by_page, |operations, rects| {
        plan_path_move(operations, rects, f64::from(dx), f64::from(dy))
    })?;
    Ok(RegionEditReport { removed_text_ops: moved_ops, pages_changed })
}

/// Collects one `RegionEdit` per `/Subtype /Redact` annotation, mirroring the rectangle collection
/// in `forms_annots::apply_redactions`.
fn collect_redact_regions(doc: &Document) -> Vec<RegionEdit> {
    let mut regions = Vec::new();
    for (page_number, page_id) in doc.get_pages() {
        let redactions: Vec<[f32; 4]> = (|| {
            let page_dict = doc.get_dictionary(page_id).ok()?;
            let annots = page_dict.get(b"Annots").ok()?.as_array().ok()?;
            Some(
                annots
                    .iter()
                    .filter_map(|entry| {
                        let id = entry.as_reference().ok()?;
                        let dict = doc.get_dictionary(id).ok()?;
                        let subtype = dict.get(b"Subtype").ok()?.as_name().ok()?;
                        if subtype != b"Redact" {
                            return None;
                        }
                        object_to_f32_rect(dict.get(b"Rect").ok()?)
                    })
                    .collect(),
            )
        })()
        .unwrap_or_default();
        regions.extend(redactions.into_iter().map(|rect| RegionEdit { page: page_number, rect }));
    }
    regions
}

const BLACK: [f32; 3] = [0.0, 0.0, 0.0];

fn validate_color(color: [f32; 3], label: &str) -> Result<()> {
    if color.iter().any(|c| !(0.0..=1.0).contains(c)) {
        return Err(PdfError::InvalidInput(format!("{label} color components must be within 0.0..=1.0")));
    }
    Ok(())
}

fn validate_text_style(style: &TextStyle) -> Result<()> {
    if let Some(size) = style.font_size {
        if !(size > 0.0) {
            return Err(PdfError::InvalidInput("font_size must be greater than zero".into()));
        }
    }
    if let Some(color) = style.color_rgb {
        validate_color(color, "text")?;
    }
    Ok(())
}

fn validate_path_style(style: &PathStyle) -> Result<()> {
    if let Some(width) = style.stroke_width {
        if !(width >= 0.0) {
            return Err(PdfError::InvalidInput("stroke_width must be zero or positive".into()));
        }
    }
    if let Some(color) = style.stroke_rgb {
        validate_color(color, "stroke")?;
    }
    if let Some(color) = style.fill_rgb {
        validate_color(color, "fill")?;
    }
    Ok(())
}

/// Groups normalized rectangles by 1-based page number, validating page references up front so a
/// bad page fails before any content stream is touched.
fn group_regions(doc: &Document, regions: &[RegionEdit]) -> Result<BTreeMap<u32, Vec<[f64; 4]>>> {
    let page_map = doc.get_pages();
    let mut rects_by_page: BTreeMap<u32, Vec<[f64; 4]>> = BTreeMap::new();
    for region in regions {
        if !page_map.contains_key(&region.page) {
            return Err(PdfError::PageOutOfBounds {
                page: region.page,
                total: page_map.len() as u32,
            });
        }
        let [x0, y0, x1, y1] = region.rect;
        let rect = [f64::from(x0.min(x1)), f64::from(y0.min(y1)), f64::from(x0.max(x1)), f64::from(y0.max(y1))];
        rects_by_page.entry(region.page).or_default().push(rect);
    }
    Ok(rects_by_page)
}

/// Runs one planner over every page that has regions, replacing changed content streams.
///
/// Returns `(modified ops, pages changed)`. A page whose planner reports zero modifications keeps
/// its original stream object, so no-op edits leave the file byte-identical.
pub(crate) fn rewrite_pages_with<F>(doc: &mut Document, rects_by_page: &BTreeMap<u32, Vec<[f64; 4]>>, mut plan: F) -> Result<(usize, usize)>
where
    F: FnMut(Vec<Operation>, &[[f64; 4]]) -> (Vec<Operation>, usize),
{
    rewrite_pages_with_ctx(doc, rects_by_page, &BTreeMap::<u32, ()>::new(), |operations, rects, _| plan(operations, rects))
}

/// Context-aware variant of [`rewrite_pages_with`]: the planner additionally receives the
/// per-page context entry captured before the rewrite (if any), so multi-pass edits such as
/// font swap can carry decoded page state (font resources, scan results) into the planner.
pub(crate) fn rewrite_pages_with_ctx<C>(
    doc: &mut Document,
    rects_by_page: &BTreeMap<u32, Vec<[f64; 4]>>,
    contexts: &BTreeMap<u32, C>,
    mut plan: impl FnMut(Vec<Operation>, &[[f64; 4]], Option<&C>) -> (Vec<Operation>, usize),
) -> Result<(usize, usize)> {
    let page_map = doc.get_pages();
    let mut modified = 0usize;
    let mut pages_changed = 0usize;
    for (page_number, rects) in rects_by_page {
        let Some(&page_id) = page_map.get(page_number) else {
            return Err(PdfError::PageOutOfBounds {
                page: *page_number,
                total: page_map.len() as u32,
            });
        };
        // `get_page_content` concatenates and decompresses every stream of a possibly array-valued
        // /Contents entry, which is exactly how PDF treats multiple content streams.
        let content_bytes = doc.get_page_content(page_id);
        if content_bytes.is_empty() {
            continue;
        }
        // An unparsable stream is left untouched rather than corrupting the page.
        let Ok(content) = Content::decode(&content_bytes) else {
            continue;
        };
        let (new_operations, count) = plan(content.operations, rects, contexts.get(page_number));
        if count == 0 {
            continue;
        }
        // Write the planned operations back as a single replacement stream (not an append), the
        // same way `helpers::append_page_operations` points /Contents at a fresh object.
        let encoded = Content { operations: new_operations }.encode()?;
        let stream_id = doc.add_object(Stream::new(dictionary! {}, encoded));
        doc.get_dictionary_mut(page_id)?.set("Contents", Object::Reference(stream_id));
        modified += count;
        pages_changed += 1;
    }
    if pages_changed > 0 {
        // The replaced original content streams are now unreachable; drop them so the edit is
        // reflected in the saved file, not merely in an unreferenced object.
        doc.prune_objects();
    }
    Ok((modified, pages_changed))
}

/// Affine matrix `[a b c d e f]`: `x' = a·x + c·y + e`, `y' = b·x + d·y + f`.
type Matrix = [f64; 6];

const IDENTITY: Matrix = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];

/// Multiplies two matrices; `then` is applied to points first, then `by`
/// (PDF concatenation `A cm` on an existing matrix `B` is `multiply(A, B)`).
fn multiply(then: Matrix, by: Matrix) -> Matrix {
    [
        then[0] * by[0] + then[1] * by[2],
        then[0] * by[1] + then[1] * by[3],
        then[2] * by[0] + then[3] * by[2],
        then[2] * by[1] + then[3] * by[3],
        then[4] * by[0] + then[5] * by[2] + by[4],
        then[4] * by[1] + then[5] * by[3] + by[5],
    ]
}

fn translation(tx: f64, ty: f64) -> Matrix {
    [1.0, 0.0, 0.0, 1.0, tx, ty]
}

fn operands_to_matrix(operands: &[Object]) -> Option<Matrix> {
    if operands.len() < 6 {
        return None;
    }
    let mut matrix = [0.0; 6];
    for (slot, operand) in matrix.iter_mut().zip(operands) {
        *slot = f64::from(obj_as_f32(operand)?);
    }
    Some(matrix)
}

fn operand_number(operands: &[Object], index: usize) -> Option<f64> {
    operands.get(index).and_then(obj_as_f32).map(f64::from)
}

fn operand_int(operands: &[Object], index: usize) -> Option<i64> {
    operands.get(index).and_then(obj_as_f32).map(|v| v as i64)
}

fn operands_color(operands: &[Object]) -> Option<[f32; 3]> {
    if operands.len() < 3 {
        return None;
    }
    Some([obj_as_f32(&operands[0])?, obj_as_f32(&operands[1])?, obj_as_f32(&operands[2])?])
}

fn point_in_rect(x: f64, y: f64, rect: &[f64; 4]) -> bool {
    let [llx, lly, urx, ury] = *rect;
    x >= llx && x <= urx && y >= lly && y <= ury
}

fn transform_point(ctm: &Matrix, x: f64, y: f64) -> (f64, f64) {
    let [a, b, c, d, e, f] = *ctm;
    (a * x + c * y + e, b * x + d * y + f)
}

/// What a tracked operator means for the caller of [`ContentState::update`].
enum OpClass {
    /// A text-showing operator (`Tj`/`TJ`/`'`/`"`); the line advance for `'`/`"` is applied first.
    TextShow,
    /// A path-construction operator (`m`/`l`/`c`/`v`/`y`/`h`/`re`).
    PathConstruct,
    /// A path-painting operator.
    PathPaint(PathPaintKind),
    /// Anything else (state handling, clipping, shading, marked content, XObjects, ...).
    Other,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PathPaintKind {
    /// `S` / `s`: stroke the path.
    Stroke,
    /// `f` / `F`: fill the path.
    Fill,
    /// `B` / `B*` / `b` / `b*`: fill and stroke the path.
    FillStroke,
    /// `n`: end the path without painting it.
    EndNoPaint,
}

impl PathPaintKind {
    fn strokes(self) -> bool {
        matches!(self, PathPaintKind::Stroke | PathPaintKind::FillStroke)
    }

    fn fills(self) -> bool {
        matches!(self, PathPaintKind::Fill | PathPaintKind::FillStroke)
    }
}

/// Indices (into the page's operation list) of the operators that currently set each style aspect,
/// plus their last values. Indices let style edits modify the setter in place when it is safe;
/// values let no-op requests (already in the desired state) be skipped.
#[derive(Clone)]
struct StyleSlots {
    tf: Option<usize>,
    tf_size: f64,
    rg: Option<usize>,
    fill_rgb: Option<[f32; 3]>,
    rg_stroke: Option<usize>,
    stroke_rgb: Option<[f32; 3]>,
    tr: Option<usize>,
    tr_value: i64,
    w: Option<usize>,
    w_value: f64,
}

impl StyleSlots {
    fn new() -> Self {
        StyleSlots {
            tf: None,
            tf_size: 0.0,
            rg: None,
            fill_rgb: None,
            rg_stroke: None,
            stroke_rgb: None,
            tr: None,
            tr_value: 0,
            w: None,
            w_value: 1.0,
        }
    }
}

/// Graphics state that `q`/`Q` save and restore: everything the trackers need.
#[derive(Clone)]
struct GraphicsFrame {
    ctm: Matrix,
    leading: f64,
    slots: StyleSlots,
}

/// Tracker for the graphics and text position state while walking one page's operations.
///
/// This is the shared engine behind region deletion ([`filter_operations`]) and region styling
/// ([`plan_text_style`], [`plan_path_style`]): it follows the CTM (`cm`, `q`/`Q`), the text/line
/// matrices (`Tm`/`Td`/`TD`/`T*`/`'`/`"`), the leading (`TL`/`TD`), the style setters
/// (`Tf`/`rg`/`RG`/`Tr`/`w`), and path construction sequences.
struct ContentState {
    ctm: Matrix,
    leading: f64,
    /// Text matrix (`Tm`), the one glyph positions are derived from.
    text_matrix: Matrix,
    /// Line matrix (`Tlm`), what `Td`/`TD`/`T*` translate relative to.
    line_matrix: Matrix,
    in_text_object: bool,
    slots: StyleSlots,
    stack: Vec<GraphicsFrame>,
}

impl ContentState {
    fn new() -> Self {
        ContentState {
            ctm: IDENTITY,
            leading: 0.0,
            text_matrix: IDENTITY,
            line_matrix: IDENTITY,
            in_text_object: false,
            slots: StyleSlots::new(),
            stack: Vec::new(),
        }
    }

    fn slots(&self) -> &StyleSlots {
        &self.slots
    }

    /// Line origin (the text matrix translation) in page space, composing the `cm` state.
    fn line_origin(&self) -> (f64, f64) {
        transform_point(&self.ctm, self.text_matrix[4], self.text_matrix[5])
    }

    /// Applies `Td`/`TD`-style line movement: the operands translate the line matrix.
    fn move_line(&mut self, tx: f64, ty: f64) {
        self.line_matrix = multiply(translation(tx, ty), self.line_matrix);
        self.text_matrix = self.line_matrix;
    }

    /// Applies `T*`-style line feed using the current leading.
    fn next_line(&mut self) {
        let leading = self.leading;
        self.move_line(0.0, -leading);
    }

    /// Advances every piece of tracked state for `op` (matrix updates run for positioning
    /// operators and style slots update even when the caller later drops or restyles the
    /// operator) and classifies the operator for the caller.
    fn update(&mut self, index: usize, op: &Operation) -> OpClass {
        match op.operator.as_str() {
            "q" => self.stack.push(GraphicsFrame {
                ctm: self.ctm,
                leading: self.leading,
                slots: self.slots.clone(),
            }),
            "Q" => {
                if let Some(frame) = self.stack.pop() {
                    self.ctm = frame.ctm;
                    self.leading = frame.leading;
                    self.slots = frame.slots;
                }
            }
            "cm" => {
                if let Some(m) = operands_to_matrix(&op.operands) {
                    self.ctm = multiply(m, self.ctm);
                }
            }
            // BT resets the text and line matrices to identity (PDF 32000-1 §9.4.1).
            "BT" => {
                self.in_text_object = true;
                self.text_matrix = IDENTITY;
                self.line_matrix = IDENTITY;
            }
            "ET" => self.in_text_object = false,
            "TL" => {
                if let Some(leading) = operand_number(&op.operands, 0) {
                    self.leading = leading;
                }
            }
            "Tm" => {
                if let Some(m) = operands_to_matrix(&op.operands) {
                    self.text_matrix = m;
                    self.line_matrix = m;
                }
            }
            "Td" => {
                if let (Some(tx), Some(ty)) = (operand_number(&op.operands, 0), operand_number(&op.operands, 1)) {
                    self.move_line(tx, ty);
                }
            }
            "TD" => {
                if let (Some(tx), Some(ty)) = (operand_number(&op.operands, 0), operand_number(&op.operands, 1)) {
                    self.leading = -ty;
                    self.move_line(tx, ty);
                }
            }
            "T*" => self.next_line(),
            // `'` is `T* Tj`, `"` is `aw ac T* Tj` (spacing operands don't move the origin).
            "'" | "\"" => {
                self.next_line();
                return OpClass::TextShow;
            }
            "Tj" | "TJ" => return OpClass::TextShow,
            "Tf" => {
                self.slots.tf = Some(index);
                if let Some(size) = operand_number(&op.operands, 1) {
                    self.slots.tf_size = size;
                }
            }
            "rg" => {
                self.slots.rg = Some(index);
                self.slots.fill_rgb = operands_color(&op.operands);
            }
            "RG" => {
                self.slots.rg_stroke = Some(index);
                self.slots.stroke_rgb = operands_color(&op.operands);
            }
            "Tr" => {
                self.slots.tr = Some(index);
                if let Some(mode) = operand_int(&op.operands, 0) {
                    self.slots.tr_value = mode;
                }
            }
            "w" => {
                self.slots.w = Some(index);
                if let Some(width) = operand_number(&op.operands, 0) {
                    self.slots.w_value = width;
                }
            }
            "m" | "l" | "c" | "v" | "y" | "h" | "re" => return OpClass::PathConstruct,
            "S" | "s" => return OpClass::PathPaint(PathPaintKind::Stroke),
            "f" | "F" => return OpClass::PathPaint(PathPaintKind::Fill),
            "B" | "B*" | "b" | "b*" => return OpClass::PathPaint(PathPaintKind::FillStroke),
            "n" => return OpClass::PathPaint(PathPaintKind::EndNoPaint),
            _ => {}
        }
        OpClass::Other
    }
}

/// Removes text-showing operators whose line origin falls inside any of `rects`.
///
/// Matrix tracking keeps running for every operator — including ones being removed — so the line
/// matrix of later operators stays exactly as the viewer would compute it (`Td`/`TD`/`T*` continue
/// from a removed line's position). Returns the kept operations and how many were dropped.
fn filter_operations(operations: Vec<Operation>, rects: &[[f64; 4]]) -> (Vec<Operation>, usize) {
    let mut state = ContentState::new();
    let mut kept = Vec::with_capacity(operations.len());
    let mut removed = 0usize;

    for (index, op) in operations.into_iter().enumerate() {
        let shows_text = matches!(state.update(index, &op), OpClass::TextShow);
        // Stray showing operators outside BT/ET are invalid PDF; keep them untouched.
        let drop = shows_text
            && state.in_text_object
            && rects.iter().any(|rect| {
                let (x, y) = state.line_origin();
                point_in_rect(x, y, rect)
            });
        if drop {
            removed += 1;
        } else {
            kept.push(op);
        }
    }
    (kept, removed)
}

/// One parameter change requested by a style planner.
#[derive(Clone, PartialEq)]
enum ParamEdit {
    /// Replace one numeric operand (Tf size, Tr mode, w width).
    Number { slot: usize, value: f64 },
    /// Replace the three color operands of an `rg`/`RG`.
    Color([f32; 3]),
    /// Font swap on a `Tf`: replace the font name operand, optionally also the size operand.
    Font { name: Vec<u8>, size: Option<f64> },
}

/// One desired style change at one consumer operator, together with its injection fallback.
#[derive(Clone)]
struct Want {
    /// The showing/painting operator that motivated the change.
    consumer: usize,
    /// Insert the injected setter before this op index (the consumer for text, the sequence start
    /// for paths).
    inject_at: usize,
    /// Insert the state restore before this op index (right after the consumer).
    restore_at: usize,
    /// In-place parameter change on the current setter, taken when the setter is exclusive to the
    /// region and all consumers want the same value.
    edit: ParamEdit,
    /// Setter to inject when the in-place edit is unsafe.
    inject: Operation,
    /// Setter to re-install after the consumer when the injection path is taken, so content after
    /// the region keeps its previous state. `None` means the injection cannot leak (unused today).
    restore: Option<Operation>,
}

/// Routes one color change for `operator` (`rg`/`RG`) at one consumer: as a candidate in-place
/// edit when a setter exists, or as a direct injection (with the PDF default restored) when the
/// stream never set that color.
#[allow(clippy::too_many_arguments)]
fn route_color(
    wants: &mut BTreeMap<usize, Vec<Want>>,
    sets: &mut BTreeMap<usize, Vec<Operation>>,
    restores: &mut BTreeMap<usize, Vec<Operation>>,
    changed: &mut BTreeSet<usize>,
    operations: &[Operation],
    setter: Option<usize>,
    consumer: usize,
    inject_at: usize,
    restore_at: usize,
    color: [f32; 3],
    operator: &str,
) {
    match setter {
        Some(idx) => wants.entry(idx).or_default().push(Want {
            consumer,
            inject_at,
            restore_at,
            edit: ParamEdit::Color(color),
            inject: Operation::new(operator, color_operands(color)),
            restore: Some(operations[idx].clone()),
        }),
        None => {
            sets.entry(inject_at).or_default().push(Operation::new(operator, color_operands(color)));
            restores.entry(restore_at).or_default().push(Operation::new(operator, color_operands(BLACK)));
            changed.insert(consumer);
        }
    }
}

/// Routes one numeric change for `operator` (`Tf`/`Tr`/`w`) at one consumer, mirroring
/// [`route_color`]; `default_operands` is the PDF default restored after an injected value.
#[allow(clippy::too_many_arguments)]
fn route_number(
    wants: &mut BTreeMap<usize, Vec<Want>>,
    sets: &mut BTreeMap<usize, Vec<Operation>>,
    restores: &mut BTreeMap<usize, Vec<Operation>>,
    changed: &mut BTreeSet<usize>,
    operations: &[Operation],
    setter: Option<usize>,
    consumer: usize,
    inject_at: usize,
    restore_at: usize,
    slot: usize,
    value: f64,
    operator: &str,
    inject_operands: Vec<Object>,
    default_operands: Vec<Object>,
) {
    match setter {
        Some(idx) => wants.entry(idx).or_default().push(Want {
            consumer,
            inject_at,
            restore_at,
            edit: ParamEdit::Number { slot, value },
            inject: Operation::new(operator, inject_operands),
            restore: Some(operations[idx].clone()),
        }),
        None => {
            sets.entry(inject_at).or_default().push(Operation::new(operator, inject_operands));
            restores.entry(restore_at).or_default().push(Operation::new(operator, default_operands));
            changed.insert(consumer);
        }
    }
}

/// Resolves the collected wants into final edits: in-place operand rewrites when the setter is
/// consumed exclusively by region operators (and all wants agree), injections plus restores
/// otherwise. Returns the in-place edits per op index and the consumers actually changed.
fn resolve_wants(
    wants: BTreeMap<usize, Vec<Want>>,
    consumers: &BTreeMap<usize, Vec<usize>>,
    in_region: &BTreeSet<usize>,
    sets: &mut BTreeMap<usize, Vec<Operation>>,
    restores: &mut BTreeMap<usize, Vec<Operation>>,
) -> (BTreeMap<usize, ParamEdit>, BTreeSet<usize>) {
    let mut edits: BTreeMap<usize, ParamEdit> = BTreeMap::new();
    let mut changed: BTreeSet<usize> = BTreeSet::new();
    for (setter, group) in wants {
        // A setter is exclusive when every consumer that saw its value lies inside a region; only
        // then may its operand be rewritten without changing content outside the regions.
        let exclusive = consumers
            .get(&setter)
            .map_or(true, |list| list.iter().all(|c| in_region.contains(c)));
        let uniform = group.iter().all(|want| want.edit == group[0].edit);
        if exclusive && uniform {
            edits.insert(setter, group[0].edit.clone());
            for want in &group {
                if in_region.contains(&want.consumer) {
                    changed.insert(want.consumer);
                }
            }
        } else {
            for want in group {
                sets.entry(want.inject_at).or_default().push(want.inject);
                if let Some(restore) = want.restore {
                    restores.entry(want.restore_at).or_default().push(restore);
                }
                changed.insert(want.consumer);
            }
        }
    }
    (edits, changed)
}

/// Applies in-place edits to the operations and interleaves restores (first) and injected setters
/// (second) at their insertion indices.
fn rebuild(
    operations: Vec<Operation>,
    edits: &BTreeMap<usize, ParamEdit>,
    sets: &BTreeMap<usize, Vec<Operation>>,
    restores: &BTreeMap<usize, Vec<Operation>>,
) -> Vec<Operation> {
    let total = operations.len();
    let mut applied = operations;
    for (index, edit) in edits {
        apply_param_edit(&mut applied[*index], edit);
    }
    // Restores must precede sets at the same index: the restore of a previous consumer re-establishes
    // the old state before the next consumer's injected setter takes over.
    let mut out = Vec::with_capacity(applied.len() + 8);
    for (index, op) in applied.into_iter().enumerate() {
        if let Some(list) = restores.get(&index) {
            out.extend(list.iter().cloned());
        }
        if let Some(list) = sets.get(&index) {
            out.extend(list.iter().cloned());
        }
        out.push(op);
    }
    if let Some(list) = restores.get(&total) {
        out.extend(list.iter().cloned());
    }
    if let Some(list) = sets.get(&total) {
        out.extend(list.iter().cloned());
    }
    out
}

fn apply_param_edit(op: &mut Operation, edit: &ParamEdit) {
    match edit {
        ParamEdit::Number { slot, value } => {
            if let Some(target) = op.operands.get_mut(*slot) {
                // Keep integer operands integral (Tr 0 stays `0`, not `0.0`).
                if matches!(target, Object::Integer(_)) && value.fract() == 0.0 && value.abs() < i64::MAX as f64 {
                    *target = Object::Integer(*value as i64);
                } else {
                    *target = Object::Real(*value as f32);
                }
            }
        }
        ParamEdit::Color(rgb) => {
            for (target, component) in op.operands.iter_mut().zip(rgb) {
                *target = Object::Real(*component);
            }
        }
        ParamEdit::Font { name, size } => {
            if let Some(target) = op.operands.get_mut(0) {
                *target = Object::Name(name.clone());
            }
            if let Some(value) = size
                && let Some(target) = op.operands.get_mut(1)
            {
                // Keep integer operands integral (Tf 12 stays `12`, not `12.0`).
                if matches!(target, Object::Integer(_)) && value.fract() == 0.0 && value.abs() < i64::MAX as f64 {
                    *target = Object::Integer(*value as i64);
                } else {
                    *target = Object::Real(*value as f32);
                }
            }
        }
    }
}

fn color_operands(color: [f32; 3]) -> Vec<Object> {
    color.iter().map(|c| Object::Real(*c)).collect()
}

/// Plans text style edits: every text-showing operator whose line origin lies inside `rects` gets
/// the requested `style`. Returns the new operations and how many operators changed.
fn plan_text_style(operations: Vec<Operation>, rects: &[[f64; 4]], style: &TextStyle) -> (Vec<Operation>, usize) {
    let total = operations.len();
    let mut state = ContentState::new();
    let mut consumers: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    let mut in_region: BTreeSet<usize> = BTreeSet::new();
    let mut wants: BTreeMap<usize, Vec<Want>> = BTreeMap::new();
    let mut sets: BTreeMap<usize, Vec<Operation>> = BTreeMap::new();
    let mut restores: BTreeMap<usize, Vec<Operation>> = BTreeMap::new();
    let mut changed: BTreeSet<usize> = BTreeSet::new();

    for (index, op) in operations.iter().enumerate() {
        if !matches!(state.update(index, op), OpClass::TextShow) {
            continue;
        }
        let slots = state.slots().clone();
        // Every showing operator is a consumer of all current setters, so a setter shared with
        // text outside the regions is detected and injected around instead of rewritten in place.
        for setter in [slots.tf, slots.rg, slots.rg_stroke, slots.tr, slots.w].into_iter().flatten() {
            consumers.entry(setter).or_default().push(index);
        }
        // Stray showing operators outside BT/ET are invalid PDF; leave them untouched.
        if !state.in_text_object {
            continue;
        }
        let (x, y) = state.line_origin();
        if !rects.iter().any(|rect| point_in_rect(x, y, rect)) {
            continue;
        }
        in_region.insert(index);
        let inject_at = index;
        let restore_at = (index + 1).min(total);

        if let Some(size) = style.font_size {
            let size = f64::from(size);
            if slots.tf_size != size {
                if let Some(tf) = slots.tf {
                    // Keep the font name; only the size operand changes (or a fresh Tf with the
                    // same font is injected when that Tf also styles text outside the region).
                    let font = operations[tf].operands.first().cloned().unwrap_or(Object::Null);
                    route_number(
                        &mut wants, &mut sets, &mut restores, &mut changed,
                        &operations, Some(tf), index, inject_at, restore_at,
                        1, size, "Tf",
                        vec![font, Object::Real(size as f32)],
                        vec![],
                    );
                }
                // Without a current Tf the font resource is unknown; resizing is impossible.
            }
        }
        if let Some(color) = style.color_rgb {
            if slots.fill_rgb.unwrap_or(BLACK) != color {
                route_color(
                    &mut wants, &mut sets, &mut restores, &mut changed,
                    &operations, slots.rg, index, inject_at, restore_at, color, "rg",
                );
            }
        }
        match style.fake_bold {
            Some(true) => {
                if slots.tr_value != 2 {
                    route_number(
                        &mut wants, &mut sets, &mut restores, &mut changed,
                        &operations, slots.tr, index, inject_at, restore_at,
                        0, 2.0, "Tr",
                        vec![Object::Integer(2)],
                        vec![Object::Integer(0)],
                    );
                }
                // Sync the stroke color to the fill color so the stroked outline reads as weight,
                // not as an outline in an unrelated color.
                let desired = style.color_rgb.or(slots.fill_rgb).unwrap_or(BLACK);
                if slots.stroke_rgb.unwrap_or(BLACK) != desired {
                    route_color(
                        &mut wants, &mut sets, &mut restores, &mut changed,
                        &operations, slots.rg_stroke, index, inject_at, restore_at, desired, "RG",
                    );
                }
            }
            Some(false) => {
                if slots.tr_value != 0 {
                    route_number(
                        &mut wants, &mut sets, &mut restores, &mut changed,
                        &operations, slots.tr, index, inject_at, restore_at,
                        0, 0.0, "Tr",
                        vec![Object::Integer(0)],
                        vec![Object::Integer(0)],
                    );
                }
            }
            None => {}
        }
    }

    let (edits, resolved) = resolve_wants(wants, &consumers, &in_region, &mut sets, &mut restores);
    changed.extend(resolved);
    let out = rebuild(operations, &edits, &sets, &restores);
    (out, changed.len())
}

/// Plans path style edits: every path sequence whose CTM-transformed start point (first `m`/`re`)
/// lies inside `rects` gets the requested `style` on the parameters its painting operator uses.
/// Returns the new operations and how many path sequences changed.
fn plan_path_style(operations: Vec<Operation>, rects: &[[f64; 4]], style: &PathStyle) -> (Vec<Operation>, usize) {
    let total = operations.len();
    let mut state = ContentState::new();
    let mut consumers: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    let mut in_region: BTreeSet<usize> = BTreeSet::new();
    let mut wants: BTreeMap<usize, Vec<Want>> = BTreeMap::new();
    let mut sets: BTreeMap<usize, Vec<Operation>> = BTreeMap::new();
    let mut restores: BTreeMap<usize, Vec<Operation>> = BTreeMap::new();
    let mut changed: BTreeSet<usize> = BTreeSet::new();
    let mut seq_start: Option<usize> = None;
    let mut path_start: Option<(f64, f64)> = None;

    for (index, op) in operations.iter().enumerate() {
        match state.update(index, op) {
            OpClass::PathConstruct => {
                if seq_start.is_none() {
                    seq_start = Some(index);
                }
                if path_start.is_none() {
                    let origin = match op.operator.as_str() {
                        // `re x y w h` appends a rectangle starting at (x, y); `m` starts a subpath.
                        "m" | "re" => match (operand_number(&op.operands, 0), operand_number(&op.operands, 1)) {
                            (Some(x), Some(y)) => Some((x, y)),
                            _ => None,
                        },
                        _ => None,
                    };
                    if let Some((x, y)) = origin {
                        path_start = Some(transform_point(&state.ctm, x, y));
                    }
                }
            }
            OpClass::PathPaint(kind) => {
                let sequence = seq_start.take();
                let start = path_start.take();
                if kind == PathPaintKind::EndNoPaint {
                    // `n` discards the path; nothing is painted, nobody consumes style state.
                    continue;
                }
                let slots = state.slots().clone();
                for setter in [slots.rg, slots.rg_stroke, slots.w].into_iter().flatten() {
                    consumers.entry(setter).or_default().push(index);
                }
                let (Some(seq), Some((x, y))) = (sequence, start) else {
                    continue;
                };
                if !rects.iter().any(|rect| point_in_rect(x, y, rect)) {
                    continue;
                }
                in_region.insert(index);
                let inject_at = seq;
                let restore_at = (index + 1).min(total);

                if kind.strokes() {
                    if let Some(color) = style.stroke_rgb {
                        if slots.stroke_rgb.unwrap_or(BLACK) != color {
                            route_color(
                                &mut wants, &mut sets, &mut restores, &mut changed,
                                &operations, slots.rg_stroke, index, inject_at, restore_at, color, "RG",
                            );
                        }
                    }
                    if let Some(width) = style.stroke_width {
                        let width = f64::from(width);
                        if slots.w_value != width {
                            route_number(
                                &mut wants, &mut sets, &mut restores, &mut changed,
                                &operations, slots.w, index, inject_at, restore_at,
                                0, width, "w",
                                vec![Object::Real(width as f32)],
                                vec![Object::Real(1.0)],
                            );
                        }
                    }
                }
                if kind.fills() {
                    if let Some(color) = style.fill_rgb {
                        if slots.fill_rgb.unwrap_or(BLACK) != color {
                            route_color(
                                &mut wants, &mut sets, &mut restores, &mut changed,
                                &operations, slots.rg, index, inject_at, restore_at, color, "rg",
                            );
                        }
                    }
                }
            }
            _ => {}
        }
    }

    let (edits, resolved) = resolve_wants(wants, &consumers, &in_region, &mut sets, &mut restores);
    changed.extend(resolved);
    let out = rebuild(operations, &edits, &sets, &restores);
    (out, changed.len())
}

/// Plans a path translation: every construction operator of a path sequence whose CTM-transformed
/// start point (first `m`/`re`) lies inside `rects` gets (`dx`, `dy`) added to its raw coordinate
/// operands. Returns the new operations and how many construction operators were shifted.
fn plan_path_move(operations: Vec<Operation>, rects: &[[f64; 4]], dx: f64, dy: f64) -> (Vec<Operation>, usize) {
    let mut state = ContentState::new();
    let mut sequence_open = false;
    let mut sequence_in_region = false;
    let mut moved = 0usize;
    let mut out = operations;

    for (index, op) in out.iter_mut().enumerate() {
        match state.update(index, op) {
            OpClass::PathConstruct => {
                if !sequence_open {
                    sequence_open = true;
                    sequence_in_region = path_start_in_region(op, &state, rects);
                }
                if sequence_in_region && shift_construct_operands(op, dx, dy) {
                    moved += 1;
                }
            }
            OpClass::PathPaint(_) => {
                sequence_open = false;
                sequence_in_region = false;
            }
            _ => {}
        }
    }

    (out, moved)
}

/// Whether the CTM-transformed start point of the sequence opener (`m`/`re`) lies in `rects`.
/// Sequences that begin with another operator (or a `m`/`re` without numeric operands) never move.
fn path_start_in_region(op: &Operation, state: &ContentState, rects: &[[f64; 4]]) -> bool {
    let Some((x, y)) = (match op.operator.as_str() {
        "m" | "re" => match (operand_number(&op.operands, 0), operand_number(&op.operands, 1)) {
            (Some(x), Some(y)) => Some((x, y)),
            _ => None,
        },
        _ => None,
    }) else {
        return false;
    };
    let (px, py) = transform_point(&state.ctm, x, y);
    rects.iter().any(|rect| point_in_rect(px, py, rect))
}

/// Coordinate pairs shifted by a path translation per construction operator. `re` moves only its
/// origin; width/height are untouched. Returns whether any numeric operand was shifted (`h` and
/// non-numeric operands never shift).
fn shift_construct_operands(op: &mut Operation, dx: f64, dy: f64) -> bool {
    let pair_slots: &[usize] = match op.operator.as_str() {
        "m" | "l" => &[0],
        "c" => &[0, 2, 4],
        "v" | "y" => &[0, 2],
        "re" => &[0],
        _ => return false,
    };
    let mut shifted = false;
    for &slot in pair_slots {
        let (Some(x), Some(y)) = (
            op.operands.get(slot).and_then(obj_as_f32),
            op.operands.get(slot + 1).and_then(obj_as_f32),
        ) else {
            continue;
        };
        set_operand_number(&mut op.operands[slot], f64::from(x) + dx);
        set_operand_number(&mut op.operands[slot + 1], f64::from(y) + dy);
        shifted = true;
    }
    shifted
}

/// Writes a number into an operand, keeping integer operands integral (mirrors `apply_param_edit`).
fn set_operand_number(target: &mut Object, value: f64) {
    if matches!(target, Object::Integer(_)) && value.fract() == 0.0 && value.abs() < i64::MAX as f64 {
        *target = Object::Integer(value as i64);
    } else {
        *target = Object::Real(value as f32);
    }
}

// ---------------------------------------------------------------------------
// Region font swap
// ---------------------------------------------------------------------------

/// Resource alias under which the standard (Helvetica family) swap font is registered.
const STANDARD_FONT_ALIAS: &[u8] = b"F_FS";
/// Resource alias under which the embedded CJK swap font is registered.
const CJK_FONT_ALIAS: &[u8] = b"F_FSC";

/// Target font for [`replace_font_in_regions`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SwapFont {
    /// Standard Helvetica (base-14, not embedded).
    Helvetica,
    /// Standard Helvetica-Bold.
    HelveticaBold,
    /// Standard Helvetica-Oblique.
    HelveticaOblique,
    /// Freshly embedded CJK subset (Type0/Identity-H; the system font is picked by
    /// `fonts::find_cjk_font`).
    Cjk,
}

impl SwapFont {
    /// Parses a swap font name: `helvetica`, `helvetica-bold`, `helvetica-oblique` or `cjk`
    /// (case-insensitive, surrounding whitespace ignored). Any other name is rejected: font
    /// swap can only install fonts the tool knows how to build, not arbitrary font files.
    pub fn parse(name: &str) -> Result<SwapFont> {
        match name.trim().to_ascii_lowercase().as_str() {
            "helvetica" => Ok(SwapFont::Helvetica),
            "helvetica-bold" => Ok(SwapFont::HelveticaBold),
            "helvetica-oblique" => Ok(SwapFont::HelveticaOblique),
            "cjk" => Ok(SwapFont::Cjk),
            other => Err(PdfError::InvalidInput(format!(
                "unknown swap font '{other}'; expected helvetica, helvetica-bold, helvetica-oblique, or cjk"
            ))),
        }
    }

    /// `/BaseFont` of the standard-14 variant; unused for [`SwapFont::Cjk`].
    fn base_font(self) -> &'static str {
        match self {
            SwapFont::Helvetica => "Helvetica",
            SwapFont::HelveticaBold => "Helvetica-Bold",
            SwapFont::HelveticaOblique => "Helvetica-Oblique",
            SwapFont::Cjk => "",
        }
    }
}

/// What a region font swap changed.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FontSwapReport {
    /// Text-showing operators rewritten with the new font.
    pub rewritten_ops: usize,
    /// Text-showing operators inside the regions left untouched because their text could not
    /// be safely decoded and re-encoded (non-ASCII bytes, undecodable CID strings, TJ arrays
    /// with undecodable elements, or operators without a current font and size).
    pub skipped_ops: usize,
    /// Number of pages whose content stream changed.
    pub pages_changed: usize,
}

/// How one `/Font` resource decodes text bytes.
#[derive(Debug, Clone)]
pub(crate) enum PageFontKind {
    /// Simple font (Type1/TrueType/Type3): single-byte codes, of which only plain ASCII
    /// `0x20..=0x7E` is accepted (high-byte WinAnsi depends on the declared encoding and is
    /// skipped rather than misdecoded).
    Simple,
    /// Type0 with Identity-H encoding and a parsed `/ToUnicode` CMap (code point → text).
    Cid(BTreeMap<u32, String>),
    /// Type0 whose text cannot be decoded (missing `/ToUnicode`, unsupported CMap).
    CidOpaque,
}

/// Per-page font resource kinds keyed by resource name, captured before planning.
pub(crate) type PageFonts = BTreeMap<Vec<u8>, PageFontKind>;

/// One text-showing operator selected for a font rewrite.
#[derive(Debug, Clone)]
struct SwapTarget {
    /// Operator index in the page's operation list.
    index: usize,
    /// Where the string operand(s) live.
    carrier: StringCarrier,
    /// Unicode text per string operand, parallel to the carrier's string slots.
    parts: Vec<String>,
    /// Index of the `Tf` in effect (targets always have one; otherwise they are skipped).
    tf: usize,
    /// Size operand of the `Tf` in effect.
    tf_size: f64,
    /// The decoded text is not plain ASCII, so the rewrite needs the CJK subset even for a
    /// Helvetica-family target font.
    needs_cjk: bool,
}

impl SwapTarget {
    /// All string operands combined, in draw order.
    fn combined_text(&self) -> String {
        self.parts.concat()
    }
}

/// Where the string operand(s) of a text-showing operator live.
#[derive(Debug, Clone)]
enum StringCarrier {
    /// A single string operand at this operand index (`Tj`/`'` → 0, `"` → 2).
    Operand(usize),
    /// A `TJ` array operand: the indices of its string items (kern numbers are kept as-is).
    TjArray(Vec<usize>),
}

/// Read-only page state captured by pass 1 and consumed by the pass-2 planner.
struct PageScan {
    targets: Vec<SwapTarget>,
    /// For every text-showing operator, which `Tf` it consumes — keeps shared `Tf` setters
    /// from being rewritten in place (mirrors the consumer map of the style planners).
    consumers: BTreeMap<usize, Vec<usize>>,
    skipped: usize,
}

/// Everything the per-page planner needs: the captured scan plus the call parameters.
struct FontSwapPageCtx<'a> {
    scan: PageScan,
    font: SwapFont,
    new_font_size: Option<f32>,
    /// Prepared CJK subset covering every rewritten text, when a rewrite needs it.
    cjk: Option<&'a CjkFont>,
}

fn wants_cjk(target: &SwapTarget, font: SwapFont) -> bool {
    font == SwapFont::Cjk || target.needs_cjk
}

/// Swaps the font of the text drawn inside the regions: every decodable text-showing operator
/// whose line origin falls inside a region keeps its text and position but is drawn with the
/// requested font instead of its current one.
///
/// Rewrite strategy (region membership judged by line origin, exactly like
/// [`delete_text_in_regions`]):
///
/// - A selected operator is rewritten in place: its string operand(s) are replaced with the same
///   text encoded for the new font (plain ASCII bytes for the Helvetica family, CID glyph ids
///   for the CJK subset). Positioning operators (`Td`/`TD`/`Tm`/`T*`) are never touched, so line
///   starts stay put and the original operator's draw position is preserved exactly.
/// - The new font is selected by rewriting the nearest preceding `Tf` in place when it is
///   exclusive to the rewritten operators; otherwise a fresh `Tf` is injected just before the
///   operator and the original state restored right after it, so text outside the regions keeps
///   its exact previous font.
/// - `Tj`, `'`, `"` and `TJ` arrays whose string elements are all decodable are rewritten; `TJ`
///   kern numbers are kept unchanged.
///
/// Skipping: an operator counts as `skipped_ops` when its text cannot be safely recovered —
/// simple-font strings containing bytes outside `0x20..=0x7E` (high-byte WinAnsi), Type0 strings
/// whose font has no usable `/ToUnicode` CMap (or unmapped code points), `TJ` arrays containing
/// any undecodable string element, and operators without a current `Tf` (no size to inherit).
/// Skipped operators still count as consumers of their `Tf`, so they block in-place edits.
///
/// Font selection: the `helvetica*` variants register a standard Type1 font (WinAnsiEncoding,
/// no embedding); `cjk` embeds a fresh subset over every rewritten text. Decoded text that is
/// not plain ASCII always falls back to the CJK subset because the standard fonts cannot render
/// it. Each swap font is registered per page under a dedicated alias (`F_FS` / `F_FSC`).
///
/// `new_font_size` overrides the size operand; `None` keeps the size currently in effect for
/// each operator.
///
/// Metrics boundary: the original font's metrics are unknown, so the advance widths of rewritten
/// text differ from the original — glyph spacing and the position of same-line content drawn
/// after a rewritten operator (without explicit positioning) may shift, and `TJ` kern numbers
/// from the old font are not re-adjusted. Line starts are unaffected.
pub fn replace_font_in_regions(
    doc: &mut Document,
    regions: &[RegionEdit],
    font: SwapFont,
    new_font_size: Option<f32>,
) -> Result<FontSwapReport> {
    if regions.is_empty() {
        return Err(PdfError::InvalidInput("font swap needs at least one region".to_string()));
    }
    if let Some(size) = new_font_size {
        if !(size > 0.0) {
            return Err(PdfError::InvalidInput("font size must be greater than zero".into()));
        }
    }
    let rects_by_page = group_regions(doc, regions)?;
    let page_map = doc.get_pages();

    // Pass 1 (read-only): scan every region page to learn the swap targets, which texts must be
    // covered by the CJK subset, and whether any rewrite needs it.
    let mut scans: BTreeMap<u32, PageScan> = BTreeMap::new();
    let mut texts: Vec<String> = Vec::new();
    let mut any_target = false;
    let mut needs_cjk = font == SwapFont::Cjk;
    for (&page, rects) in &rects_by_page {
        let &page_id = page_map.get(&page).expect("validated by group_regions");
        let content_bytes = doc.get_page_content(page_id);
        if content_bytes.is_empty() {
            continue;
        }
        // Unparsable streams are left untouched, mirroring rewrite_pages_with_ctx.
        let Ok(content) = Content::decode(&content_bytes) else {
            continue;
        };
        let fonts = page_font_map(doc, page_id);
        let scan = scan_font_swap(&content.operations, rects, &fonts);
        any_target |= !scan.targets.is_empty();
        for target in &scan.targets {
            needs_cjk |= wants_cjk(target, font);
            texts.push(target.combined_text());
        }
        scans.insert(page, scan);
    }

    // Build the fonts the rewrites will reference and register them on the pages that need them.
    let cjk = if any_target && needs_cjk {
        let Some((path, face)) = crate::fonts::find_cjk_font() else {
            return Err(PdfError::InvalidInput(
                "font swap needs a CJK font but no system CJK font was found (looked for simhei.ttf, msyh.ttc, simsun.ttc, simkai.ttf)"
                    .to_string(),
            ));
        };
        let refs: Vec<&str> = texts.iter().map(String::as_str).collect();
        let prepared = crate::fonts::prepare_cjk_subset(&path, face, &refs)?;
        let font_id = crate::fonts::build_cjk_font_objects(doc, &prepared)?;
        Some((prepared, font_id))
    } else {
        None
    };
    let uses_standard = any_target
        && scans
            .values()
            .any(|scan| scan.targets.iter().any(|target| !wants_cjk(target, font)));
    let standard_font_id = if uses_standard {
        Some(doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => font.base_font(),
            "Encoding" => "WinAnsiEncoding",
        }))
    } else {
        None
    };
    for (&page, scan) in &scans {
        if scan.targets.is_empty() {
            continue;
        }
        let &page_id = page_map.get(&page).expect("validated by group_regions");
        if let (Some((_, font_id)), true) = (&cjk, scan.targets.iter().any(|t| wants_cjk(t, font))) {
            attach_font_inherited(doc, page_id, CJK_FONT_ALIAS, *font_id)?;
        }
        if let (Some(font_id), true) = (standard_font_id, scan.targets.iter().any(|t| !wants_cjk(t, font))) {
            attach_font_inherited(doc, page_id, STANDARD_FONT_ALIAS, font_id)?;
        }
    }

    // Pass 2: plan each page against its captured scan and rewrite changed content streams.
    let contexts: BTreeMap<u32, FontSwapPageCtx> = scans
        .into_iter()
        .map(|(page, scan)| {
            (
                page,
                FontSwapPageCtx {
                    scan,
                    font,
                    new_font_size,
                    cjk: cjk.as_ref().map(|(prepared, _)| prepared),
                },
            )
        })
        .collect();
    let mut skipped_ops = 0usize;
    let (rewritten_ops, pages_changed) = rewrite_pages_with_ctx(doc, &rects_by_page, &contexts, |operations, _rects, ctx| {
        match ctx {
            Some(ctx) => plan_font_swap(operations, ctx, &mut skipped_ops),
            None => (operations, 0),
        }
    })?;

    Ok(FontSwapReport { rewritten_ops, skipped_ops, pages_changed })
}

/// Walks one page's operations with the tracking engine, deciding per text-showing operator
/// whether it can be rewritten, and collecting the `Tf` consumer map used for scope-safe edits.
fn scan_font_swap(operations: &[Operation], rects: &[[f64; 4]], fonts: &PageFonts) -> PageScan {
    let mut state = ContentState::new();
    let mut targets = Vec::new();
    let mut skipped = 0usize;
    let mut consumers: BTreeMap<usize, Vec<usize>> = BTreeMap::new();

    for (index, op) in operations.iter().enumerate() {
        if !matches!(state.update(index, op), OpClass::TextShow) {
            continue;
        }
        let slots = state.slots().clone();
        // Every showing operator consumes the current Tf — inside or outside the regions — so a
        // setter shared with text outside the rewrite set is detected and injected around.
        if let Some(tf) = slots.tf {
            consumers.entry(tf).or_default().push(index);
        }
        // Stray showing operators outside BT/ET are invalid PDF; leave them untouched.
        if !state.in_text_object {
            continue;
        }
        let (x, y) = state.line_origin();
        if !rects.iter().any(|rect| point_in_rect(x, y, rect)) {
            continue;
        }
        let Some(tf) = slots.tf else {
            skipped += 1;
            continue;
        };
        let font_kind = operations[tf]
            .operands
            .first()
            .and_then(|operand| operand.as_name().ok())
            .and_then(|name| fonts.get(name));
        let Some((parts, carrier)) = decode_show_op(op, font_kind) else {
            skipped += 1;
            continue;
        };
        let needs_cjk = parts
            .iter()
            .flat_map(|part| part.chars())
            .any(|ch| !(0x20..=0x7E).contains(&(ch as u32)));
        targets.push(SwapTarget { index, carrier, parts, tf, tf_size: slots.tf_size, needs_cjk });
    }
    PageScan { targets, consumers, skipped }
}

/// Decodes the string operand(s) of a text-showing operator against the current font kind.
/// Returns the per-string Unicode texts (in draw order) and where the strings live.
/// `None` = not safely decodable.
fn decode_show_op(op: &Operation, font_kind: Option<&PageFontKind>) -> Option<(Vec<String>, StringCarrier)> {
    match op.operator.as_str() {
        "Tj" | "'" => {
            let text = decode_string_operand(&op.operands, 0, font_kind)?;
            Some((vec![text], StringCarrier::Operand(0)))
        }
        // `" aw ac string`: the string is the third operand; the spacing values stay.
        "\"" => {
            let text = decode_string_operand(&op.operands, 2, font_kind)?;
            Some((vec![text], StringCarrier::Operand(2)))
        }
        "TJ" => {
            let Some(Object::Array(items)) = op.operands.first() else {
                return None;
            };
            let mut parts = Vec::new();
            let mut string_items = Vec::new();
            for (item_index, item) in items.iter().enumerate() {
                if let Object::String(bytes, _) = item {
                    parts.push(decode_font_bytes(bytes, font_kind)?);
                    string_items.push(item_index);
                }
            }
            if string_items.is_empty() {
                None
            } else {
                Some((parts, StringCarrier::TjArray(string_items)))
            }
        }
        _ => None,
    }
}

fn decode_string_operand(operands: &[Object], slot: usize, font_kind: Option<&PageFontKind>) -> Option<String> {
    match operands.get(slot) {
        Some(Object::String(bytes, _)) => decode_font_bytes(bytes, font_kind),
        _ => None,
    }
}

/// Decodes one string's bytes for the given font kind. Simple fonts accept only plain ASCII;
/// Identity-H fonts decode two bytes per CID through their ToUnicode map (any unmapped code
/// point fails the whole string so it is skipped instead of partially rewritten).
fn decode_font_bytes(bytes: &[u8], font_kind: Option<&PageFontKind>) -> Option<String> {
    match font_kind {
        Some(PageFontKind::Simple) => {
            if bytes.iter().all(|byte| (0x20..=0x7E).contains(byte)) {
                Some(String::from_utf8_lossy(bytes).into_owned())
            } else {
                None
            }
        }
        Some(PageFontKind::Cid(cmap)) => {
            if bytes.len() % 2 != 0 {
                return None;
            }
            let mut text = String::new();
            for pair in bytes.chunks_exact(2) {
                let code = (u32::from(pair[0]) << 8) | u32::from(pair[1]);
                text.push_str(cmap.get(&code)?);
            }
            Some(text)
        }
        _ => None,
    }
}

/// Plans and applies one page's font rewrites against the pass-1 scan: string operands are
/// re-encoded in place, then the `Tf` setters are edited when exclusive to the rewritten
/// operators and injected + restored otherwise. Returns the new operations and how many were
/// rewritten.
fn plan_font_swap(operations: Vec<Operation>, ctx: &FontSwapPageCtx, skipped_out: &mut usize) -> (Vec<Operation>, usize) {
    *skipped_out += ctx.scan.skipped;
    let targets = &ctx.scan.targets;
    if targets.is_empty() {
        return (operations, 0);
    }
    let total = operations.len();
    let mut operations = operations;
    let mut in_region: BTreeSet<usize> = BTreeSet::new();
    let mut wants: BTreeMap<usize, Vec<Want>> = BTreeMap::new();

    for target in targets {
        in_region.insert(target.index);
        let alias: &[u8] = if wants_cjk(target, ctx.font) { CJK_FONT_ALIAS } else { STANDARD_FONT_ALIAS };
        let size = f64::from(ctx.new_font_size.unwrap_or(target.tf_size as f32));
        let size_change = ctx.new_font_size.is_some() && (size - target.tf_size).abs() > 1e-6;
        wants.entry(target.tf).or_default().push(Want {
            consumer: target.index,
            inject_at: target.index,
            restore_at: (target.index + 1).min(total),
            edit: ParamEdit::Font { name: alias.to_vec(), size: size_change.then_some(size) },
            inject: Operation::new("Tf", vec![Object::Name(alias.to_vec()), Object::Real(size as f32)]),
            restore: Some(operations[target.tf].clone()),
        });
    }

    // Re-encode the string operands before rebuild, which only adds/moves operators around them.
    // Each string operand carries its own text slice, so TJ arrays keep their element structure.
    let encode_part = |part: &str, needs_cjk_target: bool| -> Vec<u8> {
        if needs_cjk_target {
            let Some(cjk) = ctx.cjk else {
                // Pass 1 guarantees a prepared CJK font whenever a rewrite wants one.
                debug_assert!(false, "CJK rewrite without a prepared CJK font");
                return Vec::new();
            };
            crate::fonts::encode_cid_text(part, cjk)
        } else {
            // Pure ASCII by the decode gate, so byte-by-byte is the WinAnsi encoding.
            part.bytes().collect()
        }
    };
    for target in targets {
        let cjk_target = wants_cjk(target, ctx.font);
        let encoded_parts: Vec<Vec<u8>> = target
            .parts
            .iter()
            .map(|part| encode_part(part, cjk_target))
            .collect();
        let op = &mut operations[target.index];
        write_encoded_strings(&target.carrier, op, &encoded_parts);
    }

    let mut sets: BTreeMap<usize, Vec<Operation>> = BTreeMap::new();
    let mut restores: BTreeMap<usize, Vec<Operation>> = BTreeMap::new();
    let (edits, resolved) = resolve_wants(wants, &ctx.scan.consumers, &in_region, &mut sets, &mut restores);
    let changed = resolved.intersection(&in_region).count();
    let out = rebuild(operations, &edits, &sets, &restores);
    (out, changed)
}

/// Replaces the string bytes targeted by a [`StringCarrier`], keeping each string's format.
/// `encoded_parts` is parallel to the carrier's string slots.
fn write_encoded_strings(carrier: &StringCarrier, op: &mut Operation, encoded_parts: &[Vec<u8>]) {
    match carrier {
        StringCarrier::Operand(slot) => {
            if let (Object::String(bytes, _format), Some(encoded)) = (&mut op.operands[*slot], encoded_parts.first()) {
                *bytes = encoded.clone();
            }
        }
        StringCarrier::TjArray(items) => {
            if let Object::Array(array) = &mut op.operands[0] {
                for (&item_index, encoded) in items.iter().zip(encoded_parts) {
                    if let Object::String(bytes, _format) = &mut array[item_index] {
                        *bytes = encoded.clone();
                    }
                }
            }
        }
    }
}

/// Reads the `/Font` resources of a page (walking up the page tree for inherited resources).
fn page_font_map(doc: &Document, page_id: ObjectId) -> PageFonts {
    let mut node = Some(page_id);
    for _ in 0..64 {
        let Some(id) = node else { break };
        let Ok(dict) = doc.get_dictionary(id) else { break };
        let parent = dict.get(b"Parent").and_then(Object::as_reference).ok();
        if let Ok(resources) = dict.get(b"Resources") {
            return match resources {
                Object::Reference(res_id) => match doc.get_dictionary(*res_id) {
                    Ok(res) => fonts_of_resources(doc, res),
                    Err(_) => PageFonts::new(),
                },
                Object::Dictionary(res) => fonts_of_resources(doc, res),
                _ => PageFonts::new(),
            };
        }
        node = parent;
    }
    PageFonts::new()
}

fn fonts_of_resources(doc: &Document, resources: &lopdf::Dictionary) -> PageFonts {
    let mut map = PageFonts::new();
    let Ok(Object::Dictionary(fonts)) = resources.get(b"Font") else {
        return map;
    };
    for (name, value) in fonts.iter() {
        let kind = match value {
            Object::Reference(id) => doc
                .get_object(*id)
                .ok()
                .and_then(|obj| obj.as_dict().ok())
                .and_then(|dict| font_kind_of(doc, dict)),
            Object::Dictionary(dict) => font_kind_of(doc, dict),
            _ => None,
        };
        if let Some(kind) = kind {
            map.insert(name.to_vec(), kind);
        }
    }
    map
}

fn font_kind_of(doc: &Document, font: &lopdf::Dictionary) -> Option<PageFontKind> {
    let subtype = font.get(b"Subtype").ok().and_then(|obj| obj.as_name().ok()).unwrap_or(b"");
    if subtype == b"Type0" {
        // Only Identity-H two-byte CIDs are decodable here; other CMaps are skipped wholesale.
        let encoding = font.get(b"Encoding").ok().and_then(|obj| obj.as_name().ok()).unwrap_or(b"");
        if encoding != b"Identity-H" {
            return Some(PageFontKind::CidOpaque);
        }
        let Ok(Object::Reference(to_unicode_id)) = font.get(b"ToUnicode") else {
            return Some(PageFontKind::CidOpaque);
        };
        let cmap = doc
            .get_object(*to_unicode_id)
            .ok()
            .and_then(|obj| obj.as_stream().ok())
            .and_then(|stream| stream.decompressed_content().ok())
            .map(|bytes| parse_to_unicode_cmap(&bytes))
            .unwrap_or_default();
        Some(PageFontKind::Cid(cmap))
    } else {
        Some(PageFontKind::Simple)
    }
}

/// Parses the `bfchar`/`bfrange` sections of a `/ToUnicode` CMap into a code point → text map.
/// Entries the parser cannot understand are ignored (they make affected operators skip).
fn parse_to_unicode_cmap(bytes: &[u8]) -> BTreeMap<u32, String> {
    let text = String::from_utf8_lossy(bytes);
    let tokens: Vec<&str> = text.split_whitespace().collect();
    let mut map = BTreeMap::new();
    let mut i = 0usize;
    while i < tokens.len() {
        match tokens[i] {
            "beginbfchar" => {
                i += 1;
                while i + 1 < tokens.len() && tokens[i] != "endbfchar" {
                    if let (Some(code), Some(target)) = (parse_hex_u32(tokens[i]), parse_hex_text(tokens[i + 1])) {
                        map.insert(code, target);
                    }
                    i += 2;
                }
                i += 1;
            }
            "beginbfrange" => {
                i += 1;
                while i + 2 < tokens.len() && tokens[i] != "endbfrange" {
                    let low = parse_hex_u32(tokens[i]);
                    if tokens[i + 2] == "[" {
                        // `<lo> <hi> [<d1> <d2> ...]`: the k-th array entry belongs to lo + k.
                        i += 3;
                        let mut offset = 0u32;
                        while i < tokens.len() && tokens[i] != "]" && tokens[i] != "endbfrange" {
                            if let (Some(low), Some(target)) = (low, parse_hex_text(tokens[i])) {
                                map.insert(low + offset, target);
                            }
                            offset += 1;
                            i += 1;
                        }
                        i += 1;
                    } else {
                        let high = parse_hex_u32(tokens[i + 1]);
                        let target = parse_hex_text(tokens[i + 2]);
                        if let (Some(low), Some(high), Some(target)) = (low, high, target) {
                            // Cap runaway ranges; PDF allows lo..hi but sane CMaps stay small.
                            let high = high.min(low + 0xFFFF);
                            for code in low..=high {
                                let mut mapped = target.clone();
                                bump_last_utf16_unit(&mut mapped, code - low);
                                map.insert(code, mapped);
                            }
                        }
                        i += 3;
                    }
                }
                i += 1;
            }
            _ => i += 1,
        }
    }
    map
}

fn parse_hex_u32(token: &str) -> Option<u32> {
    u32::from_str_radix(token.trim_matches(|c| c == '<' || c == '>').trim(), 16).ok()
}

/// Decodes a `<UTF16HEX>` CMap token into text (surrogate pairs supported).
fn parse_hex_text(token: &str) -> Option<String> {
    let hex = token.trim_matches(|c| c == '<' || c == '>').trim();
    if hex.len() % 4 != 0 {
        return None;
    }
    let mut units = Vec::with_capacity(hex.len() / 4);
    for chunk in hex.as_bytes().chunks_exact(4) {
        let chunk = std::str::from_utf8(chunk).ok()?;
        units.push(u16::from_str_radix(chunk, 16).ok()?);
    }
    Some(String::from_utf16_lossy(&units))
}

/// Increments the last UTF-16 unit of `text` by `delta`, per the CMap range semantics.
fn bump_last_utf16_unit(text: &mut String, delta: u32) {
    if delta == 0 {
        return;
    }
    let mut units: Vec<u16> = text.encode_utf16().collect();
    if let Some(last) = units.last_mut() {
        *last = last.saturating_add(delta as u16);
    }
    *text = String::from_utf16_lossy(&units);
}

/// Registers the swap font on a page, updating inherited `/Resources` at their owning page-tree
/// node so existing entries keep working (unlike `fonts::attach_font_to_page`, which would
/// shadow an inherited resource dictionary with a fresh inline one).
fn attach_font_inherited(doc: &mut Document, page_id: ObjectId, alias: &[u8], font_id: ObjectId) -> Result<()> {
    let mut node = page_id;
    for _ in 0..64 {
        let Ok(dict) = doc.get_dictionary(node) else { break };
        let parent = dict.get(b"Parent").and_then(Object::as_reference).ok();
        if dict.has(b"Resources") {
            let indirect = dict.get(b"Resources").ok().and_then(|obj| obj.as_reference().ok());
            if let Some(res_id) = indirect {
                set_font_entry(doc.get_dictionary_mut(res_id)?, alias, font_id)?;
                return Ok(());
            }
            // Inline resources: clone-modify-set (same pattern as attach_font_to_page).
            let page_dict = doc.get_dictionary_mut(node)?;
            let mut inline = match page_dict.get(b"Resources") {
                Ok(Object::Dictionary(existing)) => existing.clone(),
                _ => lopdf::Dictionary::new(),
            };
            set_font_entry(&mut inline, alias, font_id)?;
            page_dict.set("Resources", inline);
            return Ok(());
        }
        match parent {
            Some(parent_id) => node = parent_id,
            None => break,
        }
    }
    // No /Resources anywhere up the tree: create one on the page itself.
    crate::fonts::attach_font_to_page(doc, page_id, alias, font_id)
}

fn set_font_entry(resources: &mut lopdf::Dictionary, alias: &[u8], font_id: ObjectId) -> Result<()> {
    if !resources.has(b"Font") {
        resources.set("Font", lopdf::Dictionary::new());
    }
    match resources.get_mut(b"Font") {
        Ok(Object::Dictionary(fonts)) => {
            fonts.set(alias.to_vec(), Object::Reference(font_id));
            Ok(())
        }
        _ => Err(PdfError::InvalidInput("/Resources has a non-dictionary /Font entry".to_string())),
    }
}
