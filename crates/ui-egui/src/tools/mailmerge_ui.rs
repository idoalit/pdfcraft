//! Mail merge: load a recipient table, place its columns on the template (drag a column onto the
//! page, click it then click the page, or "Place on page" from the keyboard), look at a row, and
//! generate one PDF per row or generate and email them. The setup lives here until it is saved as
//! `<template>.mailmerge.json`; the document itself never changes.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use craft::behavior::{CancelReason, Cursor, CursorIcon, DisplayOrder, ItemSource, Selection};
use craft::host::{PickRequest, Picked, WriteIntent};
use craft::theme::variant::Tone;
use craft::ui::buttons::Button;
use craft::ui::canvas::{CanvasTool, ToolAction, ToolClaims, ToolContext, ToolKey, ToolPath, ToolPointer};
use craft::ui::choice::{Checkbox, Segmented};
use craft::ui::contract::{Bind, CollectionEvent, Entry, Props as _, SelectMode, Show as _, ShowCollection as _, ShowContainer as _};
use craft::ui::display::{Shade, Text};
use craft::ui::fonts::FontRef;
use craft::ui::form::Field;
use craft::ui::list::{List, ListRow};
use craft::ui::notices::Notice;
use craft::ui::pickers::Select;
use craft::ui::primitives::{DocRun, DocText, Draw, HAlign, PaintShape, StrokeWidth};
use craft::ui::sections::Section;
use craft::ui::style::DataColor;
use craft::ui::text::{NumberField, TextField};
use egui::{CornerRadius, Pos2, Rect};
use pdfcraft_engine::mailmerge::Issue;
use pdfcraft_engine::mailmerge::data::{self, Align, Family, Fit, MergeField, MergeSetup, SIDECAR_SUFFIX, Table, TextStyle};

use crate::canvas::PageXform;
use crate::{LeftPanel, PdfCraftApp, QuickTool};

/// The width a new field gets, in points, at most the page's.
const NEW_WIDTH: f64 = 360.0;

/// What a column chip carries while it is dragged onto a page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ColumnDrag(pub String);

/// A field being moved or widened by the pointer.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Gesture {
    field: usize,
    /// Where the press was, in the page's view space.
    from: [f64; 2],
    /// The field's box at the press.
    rect: [f64; 4],
    /// The right edge is dragged (the width changes) rather than the box.
    widen: bool,
}

/// The issues of the preview row, for the setup, table and document they were checked against.
#[derive(Clone, Debug, PartialEq)]
struct Checked {
    setup: MergeSetup,
    row: usize,
    generation: u64,
    table: usize,
    result: Result<Vec<Issue>, String>,
}

/// Mail merge state of one document view.
#[derive(Clone, Debug, Default)]
pub struct MergeView {
    pub setup: MergeSetup,
    pub table: Option<Arc<Table>>,
    /// The table's file name, shown in the panel.
    pub data_name: String,
    /// Where the setup was opened from or saved to.
    pub sidecar: Option<PathBuf>,
    /// The row the page overlay and the preview show, counting from 0.
    pub preview_row: usize,
    pub selected: Option<usize>,
    /// A column waiting for a click on a page.
    pub armed: Option<String>,
    /// The setup changed since it was opened or saved.
    pub dirty: bool,
    /// The style new fields get.
    pub style: TextStyle,
    gesture: Option<Gesture>,
    checked: Option<Checked>,
    /// The sidecar next to the template was looked for.
    looked_for_sidecar: bool,
    /// A stamp that changes whenever the table does, so a check against an older one is redone.
    table_serial: usize,
}

impl MergeView {
    /// The preview row's cells with the row number, as patterns read them.
    fn preview_values(&self) -> Vec<String> {
        let Some(t) = &self.table else { return Vec::new() };
        let cells = t.rows.get(self.preview_row).cloned().unwrap_or_default();
        data::with_row_value(&t.columns, &cells, self.preview_row)
    }

    /// `field`'s text for the preview row; the pattern itself without a table or when it can't be read.
    fn preview_text(&self, field: &MergeField) -> String {
        let Some(t) = &self.table else { return field.text.clone() };
        match data::Pattern::compile(&field.text, &data::with_row_column(&t.columns)) {
            Ok(p) => p.render(&self.preview_values()),
            Err(_) => field.text.clone(),
        }
    }

    fn set_table(&mut self, table: Table, name: String) {
        self.preview_row = self.preview_row.min(table.rows.len().saturating_sub(1));
        self.table = Some(Arc::new(table));
        self.data_name = name;
        self.table_serial += 1;
        self.checked = None;
    }

    /// Place a field showing `column` with its top-left at `at` (view space) on `page` (from 0).
    pub(crate) fn place(&mut self, page: usize, at: [f64; 2], page_width: f64, column: &str) {
        let width = NEW_WIDTH.min((page_width - at[0]).max(40.0));
        let field = MergeField::column(page + 1, at, width, column, self.style.clone());
        self.setup.fields.push(field);
        self.selected = Some(self.setup.fields.len() - 1);
        self.armed = None;
        self.dirty = true;
    }

    fn nudge(&mut self, dx: f64, dy: f64) -> bool {
        let Some(f) = self.selected.and_then(|i| self.setup.fields.get_mut(i)) else { return false };
        f.rect = [f.rect[0] + dx, f.rect[1] + dy, f.rect[2] + dx, f.rect[3] + dy];
        self.dirty = true;
        true
    }

    fn delete_selected(&mut self) -> bool {
        let Some(i) = self.selected.filter(|i| *i < self.setup.fields.len()) else { return false };
        self.setup.fields.remove(i);
        self.selected = None;
        self.dirty = true;
        true
    }
}

/// The colour a style paints in, for the overlay.
fn color32(c: [f64; 3]) -> egui::Color32 {
    let b = |v: f64| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    egui::Color32::from_rgb(b(c[0]), b(c[1]), b(c[2]))
}

/// The fields over the pages: they move by drag, widen by their right edge, nudge with the arrow
/// keys and go with Delete; a column armed in the panel is placed by a click.
pub(crate) struct MergeTool<'a> {
    view: &'a mut crate::canvas::PageSession,
    xforms: &'a [(usize, PageXform)],
    widths: Vec<f64>,
}

impl<'a> MergeTool<'a> {
    pub(crate) fn new(view: &'a mut crate::canvas::PageSession, xforms: &'a [(usize, PageXform)], info: &pdfcraft_render::DocInfo) -> Self {
        let widths = info.pages.iter().map(|p| f64::from(p.width)).collect();
        MergeTool { view, xforms, widths }
    }

    fn merge(&mut self) -> &mut MergeView {
        &mut self.view.mailmerge
    }

    /// The page under `at` and the point in its view space.
    fn locate(&self, at: Pos2) -> Option<(usize, [f64; 2], &PageXform)> {
        self.xforms.iter().find(|(_, xf)| xf.rect.contains(at)).map(|(page, xf)| {
            let (x, y) = xf.screen_to_view(at);
            (*page, [f64::from(x), f64::from(y)], xf)
        })
    }

    fn screen_rect(xf: &PageXform, r: [f64; 4]) -> Rect {
        xf.view_rect([r[0] as f32, r[1] as f32, r[2] as f32, r[3] as f32])
    }

    /// The field drawn at `at` on `page`, the last one drawn first, and whether `at` is on its right edge.
    fn field_at(&self, page: usize, at: Pos2, xf: &PageXform, slop: f32) -> Option<(usize, bool)> {
        let m = &self.view.mailmerge;
        m.setup.fields.iter().enumerate().rev().find_map(|(i, f)| {
            if f.page != page + 1 {
                return None;
            }
            let r = Self::screen_rect(xf, f.rect).expand(slop * 0.5);
            r.contains(at).then(|| (i, (at.x - r.right()).abs() <= slop))
        })
    }
}

impl CanvasTool for MergeTool<'_> {
    fn press(&mut self, pointer: &ToolPointer, cx: &mut ToolContext<'_>) -> ToolAction {
        let Some((page, at, xf)) = self.locate(pointer.pos) else { return ToolAction::Ignored };
        let xf = *xf;
        if let Some((field, widen)) = self.field_at(page, pointer.pos, &xf, cx.slop) {
            let m = self.merge();
            m.selected = Some(field);
            m.armed = None;
            m.gesture = m.setup.fields.get(field).map(|f| Gesture { field, from: at, rect: f.rect, widen });
            return ToolAction::Claimed;
        }
        let width = self.widths.get(page).copied().unwrap_or(NEW_WIDTH);
        let m = self.merge();
        match m.armed.clone() {
            Some(column) => m.place(page, at, width, &column),
            None => m.selected = None,
        }
        ToolAction::Done
    }

    fn drag(&mut self, pointer: &ToolPointer, _cx: &mut ToolContext<'_>) {
        let Some((_, at, _)) = self.locate(pointer.pos) else { return };
        let m = self.merge();
        let Some(g) = m.gesture else { return };
        let Some(f) = m.setup.fields.get_mut(g.field) else { return };
        let (dx, dy) = (at[0] - g.from[0], at[1] - g.from[1]);
        f.rect = if g.widen {
            [g.rect[0], g.rect[1], (g.rect[2] + dx).max(g.rect[0] + 8.0), g.rect[3]]
        } else {
            [g.rect[0] + dx, g.rect[1] + dy, g.rect[2] + dx, g.rect[3] + dy]
        };
        m.dirty = true;
    }

    fn release(&mut self, _pointer: &ToolPointer, _cx: &mut ToolContext<'_>) {
        self.merge().gesture = None;
    }

    fn cancel(&mut self, _reason: CancelReason, _cx: &mut ToolContext<'_>) {
        let m = self.merge();
        if let Some(g) = m.gesture.take()
            && let Some(f) = m.setup.fields.get_mut(g.field)
        {
            f.rect = g.rect;
        }
    }

    fn claims(&self) -> ToolClaims {
        if self.view.mailmerge.selected.is_some() { ToolClaims::NONE.nudges().deletes() } else { ToolClaims::NONE }
    }

    fn key(&mut self, key: &ToolKey, _cx: &mut ToolContext<'_>) -> bool {
        match key {
            ToolKey::Nudge { direction, mods, .. } => {
                let step = if mods.shift { 10.0 } else { 1.0 };
                self.merge().nudge(f64::from(direction.x) * step, f64::from(direction.y) * step)
            }
            ToolKey::Delete { .. } => self.merge().delete_selected(),
            ToolKey::Cancel => {
                let m = self.merge();
                let had = m.selected.is_some() || m.armed.is_some();
                m.selected = None;
                m.armed = None;
                had
            }
            _ => false,
        }
    }

    fn paint(&self, draw: &Draw<'_>, cx: &ToolContext<'_>) {
        let Some(style) = cx.style() else { return };
        let accent = style.color(style.tokens.color.accent.solid);
        let m = &self.view.mailmerge;
        for (i, f) in m.setup.fields.iter().enumerate() {
            let Some((_, xf)) = self.xforms.iter().find(|(p, _)| *p + 1 == f.page) else { continue };
            let text = m.preview_text(f);
            let size = (f.style.size as f32 * xf.zoom()).max(1.0);
            let mut run = DocRun::new(text, FontRef::proportional(), size, DataColor::new(color32(f.style.color)));
            if f.style.bold {
                run = run.bold();
            }
            if f.style.italic {
                run = run.italic();
            }
            let runs = [run];
            let align = match f.style.align {
                Align::Left => HAlign::Start,
                Align::Center => HAlign::Center,
                Align::Right => HAlign::End,
            };
            let mut text = DocText::new(&runs);
            text.align = align;
            let r = Self::screen_rect(xf, f.rect);
            let layout = draw.doc(r, &text);
            let shown = Rect::from_min_size(r.min, egui::vec2(r.width(), r.height().max(layout.size().y)));
            let width = if m.selected == Some(i) { StrokeWidth::Medium } else { StrokeWidth::Thin };
            draw.dashed(&outline(shown), draw.dashes(), width, accent);
            if m.selected == Some(i) {
                let side = draw.width(StrokeWidth::Heavy) * 2.0;
                let grip = Rect::from_center_size(egui::pos2(shown.right(), shown.center().y), egui::vec2(side, side * 2.0));
                draw.fill(&PaintShape::Rect(grip, CornerRadius::same(2)), accent);
            }
        }
    }

    fn cursor(&self, cx: &ToolContext<'_>) -> Cursor {
        if self.view.mailmerge.armed.is_some() {
            return Cursor::System(CursorIcon::Crosshair);
        }
        let over = cx.pointer.and_then(|p| self.locate(p.pos).and_then(|(page, _, xf)| self.field_at(page, p.pos, xf, cx.slop)));
        match over {
            Some((_, true)) => Cursor::System(CursorIcon::ResizeHorizontal),
            Some((_, false)) => Cursor::System(CursorIcon::Move),
            None => Cursor::System(CursorIcon::Default),
        }
    }

    fn command_form(&self) -> ToolPath {
        ToolPath::Command("the Mail merge panel's Place on page button and its field position boxes")
    }
}

/// The four sides of `r` as one closed path.
fn outline(r: Rect) -> Vec<Pos2> {
    vec![r.left_top(), r.right_top(), r.right_bottom(), r.left_bottom(), r.left_top()]
}

/// A column chip dragged from the panel and let go over a page: a field there.
fn take_drop(app: &mut PdfCraftApp, ctx: &egui::Context, index: usize) {
    if !egui::DragAndDrop::has_payload_of_type::<ColumnDrag>(ctx) || !ctx.input(|i| i.pointer.any_released()) {
        return;
    }
    let Some(payload) = egui::DragAndDrop::take_payload::<ColumnDrag>(ctx) else { return };
    let Some(at) = ctx.input(|i| i.pointer.interact_pos().or(i.pointer.latest_pos())) else { return };
    let view = &mut app.views[index];
    let Some((page, xf)) = view.page_xforms().into_iter().find(|(_, xf)| xf.rect.contains(at)) else { return };
    let (x, y) = xf.screen_to_view(at);
    let width = f64::from(xf.pw);
    view.session.mailmerge.place(page, [f64::from(x), f64::from(y)], width, &payload.0);
    app.quick_tool = QuickTool::MergeFields;
}

/// The keyed rows of a list of `n` things.
struct Rows(usize);

impl DisplayOrder<usize> for Rows {
    fn len(&self) -> usize {
        self.0
    }

    fn key(&self, at: usize) -> usize {
        at
    }
}

impl ItemSource<usize> for Rows {}

/// The sidecar path of a template at `pdf`.
fn sidecar_of(pdf: &Path) -> PathBuf {
    let stem = pdf.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "template".into());
    pdf.with_file_name(format!("{stem}{SIDECAR_SUFFIX}"))
}

pub(crate) fn panel(app: &mut PdfCraftApp, ui: &mut egui::Ui) {
    let Some((index, id)) = app.active_ids() else {
        Notice::new(Tone::Info, tl!("Open a PDF template, such as a certificate, to start a mail merge.")).show(ui);
        return;
    };
    take_drop(app, ui.ctx(), index);
    let Some(doc) = app.session.get(id) else { return };
    let pages = doc.info.pages.len();
    let generation = doc.edit_generation();
    let doc_path = doc.path.clone();
    let current = app.views[index].current();
    let page_width = doc.info.pages.get(current).map_or(NEW_WIDTH, |p| f64::from(p.width));
    let page_height = doc.info.pages.get(current).map_or(0.0, |p| f64::from(p.height));
    // Offer the setup saved next to the template once.
    if !app.views[index].session.mailmerge.looked_for_sidecar {
        app.views[index].session.mailmerge.looked_for_sidecar = true;
        if let Some(path) = doc_path.as_deref().map(|p| sidecar_of(Path::new(p))).filter(|p| p.is_file()) {
            load_setup_from(app, index, &path);
        }
    }
    let issues = check(app, index, id, generation);
    let mut run: Option<&'static str> = None;
    let m = &mut app.views[index].session.mailmerge;
    let mut quick_tool = false;

    // 1. Recipients.
    Section::new(tl!("1. Recipients")).id_salt("mm-sec-data").show(ui, |ui, _| {
        match &m.table {
            None => {
                Notice::new(Tone::Neutral, tl!("Load a CSV file with one row per recipient and a header row of column names.")).show(ui);
            }
            Some(t) => {
                let summary = crate::i18n::fmt(
                    tl!("{name}: {rows} rows, {columns} columns"),
                    &[("name", &m.data_name), ("rows", &t.rows.len().to_string()), ("columns", &t.columns.len().to_string())],
                );
                Notice::new(Tone::Good, summary).show(ui);
            }
        }
        if Button::new(if m.table.is_some() { tl!("Load other recipient data…") } else { tl!("Load recipient data…") }).show(ui).clicked() {
            run = Some("mailmerge.load_data");
        }
    });

    // 2. Fields: drag a column onto the page, or pick it and click the page, or place it at once.
    if let Some(t) = m.table.clone() {
        Section::new(tl!("2. Place data on the page")).id_salt("mm-sec-fields").show(ui, |ui, _| {
            Text::new(tl!("Drag a column onto the page, or click it and then click the page.")).shade(Shade::Muted).show(ui);
            for (i, column) in t.columns.iter().enumerate() {
                let label = format!("{{{column}}}");
                let armed = m.armed.as_deref() == Some(column.as_str());
                let chip = ui.dnd_drag_source(egui::Id::unique(("mailmerge-column", i)), ColumnDrag(column.clone()), |ui| {
                    Button::new(if armed { crate::i18n::fmt(tl!("{column} — click the page"), &[("column", &label)]) } else { label.clone() })
                        .tooltip(crate::i18n::fmt(tl!("Place column {column} on the page"), &[("column", column)]))
                        .show(ui)
                        .clicked()
                });
                if chip.inner {
                    m.armed = if armed { None } else { Some(column.clone()) };
                    quick_tool = true;
                }
            }
            if let Some(column) = m.armed.clone()
                && Button::new(tl!("Place on page")).tooltip(tl!("Put the column in the middle of the current page")).show(ui).clicked()
            {
                let at = [(page_width - NEW_WIDTH.min(page_width)) / 2.0, page_height / 2.0];
                m.place(current, at, page_width, &column);
                quick_tool = true;
            }
            if !m.setup.fields.is_empty() {
                let mut selection = m.selected.map_or_else(Selection::default, Selection::single);
                let fields = &m.setup.fields;
                let out = List::new(tl!("Fields on the page")).select(SelectMode::Single).selection(Bind::bound(&mut selection)).show_items(
                    ui,
                    &Rows(fields.len()),
                    &mut |&at, _| {
                        let f = &fields[at];
                        ListRow::new(crate::i18n::fmt(tl!("Page {page}: {text}"), &[("page", &f.page.to_string()), ("text", &f.text)]))
                    },
                );
                if out
                    .events
                    .iter()
                    .any(|e| matches!(e, CollectionEvent::Activate(_) | CollectionEvent::Selection(_) | CollectionEvent::LeadMoved { .. }))
                {
                    m.selected = selection.lead.or_else(|| selection.items.first().copied());
                    quick_tool = true;
                }
            }
            let unknown = m.setup.unknown_columns(&t.columns);
            if !unknown.is_empty() {
                Notice::new(Tone::Bad, crate::i18n::fmt(tl!("No column named: {names}"), &[("names", &unknown.join(", "))])).show(ui);
            }
        });
    }

    // 3. Format: the selected field's, else the one new fields get.
    match m.selected.filter(|i| *i < m.setup.fields.len()) {
        Some(i) => {
            Section::new(tl!("3. Format of the selected field")).id_salt("mm-sec-format").show(ui, |ui, _| {
                field_editor(ui, m, i, pages);
            });
        }
        None => {
            Section::new(tl!("3. Format")).id_salt("mm-sec-format").show(ui, |ui, _| {
                let hint = if m.setup.fields.is_empty() {
                    tl!("Fields you place get this format.")
                } else {
                    tl!("Click a field on the page or in the list above to change its text and format. Fields you place next get this format.")
                };
                Text::new(hint).shade(Shade::Muted).show(ui);
                style_editor(ui, &mut m.style, "mm-new");
            });
        }
    }

    // 4. Preview.
    if let Some(t) = m.table.clone() {
        Section::new(tl!("4. Preview")).id_salt("mm-sec-preview").show(ui, |ui, _| {
            let rows = t.rows.len();
            let mut row = Some((m.preview_row + 1) as f64);
            Field::new(tl!("Preview row")).id_salt("mm-preview-row").show(ui, |ui, _| {
                NumberField::new(tl!("Preview row"), Bind::bound(&mut row)).range(1.0..=rows.max(1) as f64).step(1.0).show(ui);
            });
            m.preview_row = row.map_or(m.preview_row, |r| (r.round().max(1.0) as usize - 1).min(rows.saturating_sub(1)));
            let values: Vec<String> =
                t.columns.iter().zip(t.rows.get(m.preview_row).cloned().unwrap_or_default()).map(|(c, v)| format!("{c}: {v}")).collect();
            Notice::new(Tone::Neutral, crate::i18n::fmt(tl!("Row {n}"), &[("n", &(m.preview_row + 1).to_string())])).lines(values).show(ui);
            match &issues {
                Some(Ok(issues)) if !issues.is_empty() => {
                    let blocks = issues.iter().any(Issue::blocks);
                    let lines: Vec<String> = issues.iter().map(ToString::to_string).collect();
                    let title = if blocks { tl!("This row can't be made") } else { tl!("Check this row") };
                    Notice::new(if blocks { Tone::Bad } else { Tone::Warn }, title).lines(lines).show(ui);
                }
                Some(Ok(_)) => {
                    Notice::new(Tone::Good, tl!("This row is ready.")).show(ui);
                }
                Some(Err(e)) => {
                    Notice::new(Tone::Bad, e.clone()).show(ui);
                }
                None => {}
            }
            if Button::new(tl!("Open preview of this row"))
                .enabled(!m.setup.fields.is_empty())
                .tooltip(tl!("Make this row's PDF exactly as Generate does and open it in a new tab"))
                .show(ui)
                .clicked()
            {
                run = Some("mailmerge.preview");
            }
        });
    }

    // 5. Output and email.
    Section::new(tl!("5. File names and email")).id_salt("mm-sec-output").show(ui, |ui, _| {
        let before = m.setup.output.file_name.clone();
        Field::new(tl!("File name")).id_salt("mm-file-name").show(ui, |ui, _| {
            TextField::new(tl!("File name"), Bind::bound(&mut m.setup.output.file_name)).placeholder("Sertifikat {nama}.pdf").show(ui);
        });
        m.dirty |= before != m.setup.output.file_name;
        email_editor(ui, m);
        if Button::new(tl!("Email settings…")).enabled(!cfg!(target_arch = "wasm32")).show(ui).clicked() {
            run = Some("mailmerge.email_settings");
        }
    });

    // 6. The setup file.
    Section::new(tl!("6. Merge setup")).id_salt("mm-sec-setup").initially_open(false).show(ui, |ui, _| {
        Text::new(tl!("Save the fields, formats and email next to the template to use them again.")).shade(Shade::Muted).show(ui);
        if Button::new(tl!("Open merge setup…")).show(ui).clicked() {
            run = Some("mailmerge.open_setup");
        }
        if Button::new(if m.dirty { tl!("Save merge setup… (unsaved changes)") } else { tl!("Save merge setup…") }).show(ui).clicked() {
            run = Some("mailmerge.save_setup");
        }
    });

    if quick_tool {
        app.quick_tool = QuickTool::MergeFields;
    }
    if let Some(cmd) = run {
        app.run_command(ui.ctx(), cmd);
    }
}

/// The Mail merge actions, pinned under the panel's body so they stay in view while it scrolls.
pub(crate) fn footer(app: &mut PdfCraftApp, ui: &mut egui::Ui) {
    let Some((index, _)) = app.active_ids() else { return };
    let m = &app.views[index].session.mailmerge;
    let ready = m.table.is_some() && !m.setup.fields.is_empty();
    let has_email = m.setup.email.is_some();
    let browser = cfg!(target_arch = "wasm32");
    let unavailable = tl!("Not available in the browser");
    let mut run: Option<&'static str> = None;
    if !ready {
        Text::new(tl!("Load recipient data and place at least one field to generate.")).shade(Shade::Muted).show(ui);
    }
    if Button::new(tl!("Preview row")).enabled(ready).tooltip(tl!("Open the preview row's PDF in a new tab")).show(ui).clicked() {
        run = Some("mailmerge.preview");
    }
    let mut generate = Button::new(tl!("Generate PDFs…")).enabled(ready && !browser);
    if browser {
        generate = generate.tooltip(unavailable);
    }
    if generate.show(ui).clicked() {
        run = Some("mailmerge.generate");
    }
    let mut send = Button::new(tl!("Generate and email…")).enabled(ready && !browser && has_email);
    send = if browser {
        send.tooltip(unavailable)
    } else if !has_email {
        send.tooltip(tl!("Turn on \"Email each recipient their PDF\" in section 5 first"))
    } else {
        send
    };
    if send.show(ui).clicked() {
        run = Some("mailmerge.send");
    }
    if let Some(cmd) = run {
        app.run_command(ui.ctx(), cmd);
    }
}

/// The issues of the preview row, checked again when the setup, the row, the table or the
/// document changed. `None` with nothing to check.
fn check(app: &mut PdfCraftApp, index: usize, id: pdfcraft_engine::DocId, generation: u64) -> Option<Result<Vec<Issue>, String>> {
    let m = &app.views[index].session.mailmerge;
    let t = m.table.clone()?;
    if m.setup.fields.is_empty() {
        return None;
    }
    let fresh =
        m.checked.as_ref().is_some_and(|c| c.setup == m.setup && c.row == m.preview_row && c.generation == generation && c.table == m.table_serial);
    if !fresh {
        let result = match app.session.merger(id, &m.setup, &t.columns) {
            Ok(merger) => Ok(t.rows.get(m.preview_row).map(|cells| merger.issues(m.preview_row, cells)).unwrap_or_default()),
            Err(e) => Err(e.to_string()),
        };
        let checked = Checked { setup: m.setup.clone(), row: m.preview_row, generation, table: m.table_serial, result };
        app.views[index].session.mailmerge.checked = Some(checked);
    }
    app.views[index].session.mailmerge.checked.as_ref().map(|c| c.result.clone())
}

/// The selected field: its text, page, box and look.
fn field_editor(ui: &mut egui::Ui, m: &mut MergeView, i: usize, pages: usize) {
    let Some(f) = m.setup.fields.get_mut(i) else { return };
    let before = f.clone();
    Field::new(tl!("Field text")).id_salt("mm-field-text").show(ui, |ui, _| {
        TextField::new(tl!("Field text"), Bind::bound(&mut f.text)).lines(2).placeholder("Diberikan kepada {nama}").show(ui);
    });
    let mut page = Some(f.page as f64);
    Field::new(tl!("Page")).id_salt("mm-field-page").show(ui, |ui, _| {
        NumberField::new(tl!("Page"), Bind::bound(&mut page)).range(1.0..=pages.max(1) as f64).step(1.0).show(ui);
    });
    f.page = page.map_or(f.page, |p| (p.round().max(1.0) as usize).min(pages.max(1)));
    let w = f.width();
    let h = (f.rect[3] - f.rect[1]).abs();
    let mut x = Some(f.rect[0]);
    let mut y = Some(f.rect[1]);
    let mut width = Some(w);
    for (label, salt, value) in [(tl!("Left (pt)"), "mm-x", &mut x), (tl!("Top (pt)"), "mm-y", &mut y), (tl!("Width (pt)"), "mm-w", &mut width)] {
        Field::new(label).id_salt(salt).show(ui, |ui, _| {
            NumberField::new(label, Bind::bound(value)).range(0.0..=14_400.0).show(ui);
        });
    }
    let (x, y, width) = (x.unwrap_or(f.rect[0]), y.unwrap_or(f.rect[1]), width.unwrap_or(w).max(8.0));
    f.rect = [x, y, x + width, y + h];
    style_editor(ui, &mut f.style, "mm-field");
    let mut shrink = matches!(f.fit, Fit::Shrink { .. });
    Checkbox::new(Bind::bound(&mut shrink)).label(tl!("Shrink long text to fit the width")).show(ui);
    f.fit = match (shrink, f.fit) {
        (true, Fit::Shrink { min_size }) => Fit::Shrink { min_size },
        (true, Fit::Wrap) => Fit::Shrink { min_size: (f.style.size / 2.0).max(6.0) },
        (false, _) => Fit::Wrap,
    };
    let changed = *f != before;
    m.dirty |= changed;
    let delete = Button::new(tl!("Delete field")).show(ui).clicked();
    let duplicate = Button::new(tl!("Duplicate field")).show(ui).clicked();
    if delete {
        m.delete_selected();
    } else if duplicate && let Some(f) = m.setup.fields.get(i).cloned() {
        let mut copy = f;
        copy.rect = [copy.rect[0], copy.rect[1] + copy.style.size * 1.5, copy.rect[2], copy.rect[3] + copy.style.size * 1.5];
        m.setup.fields.push(copy);
        m.selected = Some(m.setup.fields.len() - 1);
        m.dirty = true;
    }
}

/// Font, size, bold, italic, colour and alignment.
fn style_editor(ui: &mut egui::Ui, s: &mut TextStyle, salt: &str) {
    let families = [Entry::new(Family::Helvetica, "Helvetica"), Entry::new(Family::Times, "Times"), Entry::new(Family::Courier, "Courier")];
    let picked =
        Field::new(tl!("Font")).id_salt((salt, "font")).show(ui, |ui, _| Select::new(tl!("Font"), Bind::given(s.family), &families).show(ui));
    if let Some(f) = picked.inner.as_ref().and_then(|p| p.value().copied()) {
        s.family = f;
    }
    let mut size = Some(s.size);
    Field::new(tl!("Size (pt)")).id_salt((salt, "size")).show(ui, |ui, _| {
        NumberField::new(tl!("Size (pt)"), Bind::bound(&mut size)).range(1.0..=500.0).show(ui);
    });
    s.size = size.unwrap_or(s.size).clamp(1.0, 500.0);
    Checkbox::new(Bind::bound(&mut s.bold)).label(tl!("Bold")).show(ui);
    Checkbox::new(Bind::bound(&mut s.italic)).label(tl!("Italic")).show(ui);
    let aligns = [Entry::new(Align::Left, tl!("Left")), Entry::new(Align::Center, tl!("Center")), Entry::new(Align::Right, tl!("Right"))];
    if let Some(a) = Segmented::new(tl!("Alignment"), Bind::given(s.align), &aligns).show(ui).value().copied() {
        s.align = a;
    }
    let mut hex =
        format!("#{:02X}{:02X}{:02X}", (s.color[0] * 255.0).round() as u8, (s.color[1] * 255.0).round() as u8, (s.color[2] * 255.0).round() as u8);
    let before = hex.clone();
    Field::new(tl!("Colour")).id_salt((salt, "colour")).show(ui, |ui, _| {
        TextField::new(tl!("Colour"), Bind::bound(&mut hex)).placeholder("#000000").show(ui);
    });
    if hex != before
        && let Some(c) = parse_hex(&hex)
    {
        s.color = c;
    }
}

/// `#RRGGBB` as RGB from 0 to 1.
fn parse_hex(s: &str) -> Option<[f64; 3]> {
    let h = s.trim().trim_start_matches('#');
    if h.len() != 6 || !h.is_ascii() {
        return None;
    }
    let c = |i: usize| u8::from_str_radix(&h[i..i + 2], 16).ok().map(|v| f64::from(v) / 255.0);
    Some([c(0)?, c(2)?, c(4)?])
}

/// The email each row gets: on or off, the recipient column, subject, body and attachment.
fn email_editor(ui: &mut egui::Ui, m: &mut MergeView) {
    let mut on = m.setup.email.is_some();
    Checkbox::new(Bind::bound(&mut on)).label(tl!("Email each recipient their PDF")).show(ui);
    if on != m.setup.email.is_some() {
        m.dirty = true;
        m.setup.email = if on {
            let mut e = data::EmailSpec::default();
            if let Some(t) = &m.table
                && let Some(c) = t.columns.iter().find(|c| ["email", "e-mail", "surel", "mail", "alamat email"].contains(&c.to_lowercase().as_str()))
            {
                e.recipient_column = c.clone();
            }
            Some(e)
        } else {
            None
        };
    }
    let columns = m.table.as_ref().map(|t| t.columns.clone()).unwrap_or_default();
    let Some(e) = m.setup.email.as_mut() else { return };
    let before = e.clone();
    if !columns.is_empty() {
        let entries: Vec<Entry<String>> = columns.iter().map(|c| Entry::new(c.clone(), c.clone())).collect();
        let picked = Field::new(tl!("Recipient address column"))
            .id_salt("mm-recipient")
            .show(ui, |ui, _| Select::new(tl!("Recipient address column"), Bind::given(e.recipient_column.clone()), &entries).show(ui));
        if let Some(c) = picked.inner.as_ref().and_then(|p| p.value().cloned()) {
            e.recipient_column = c;
        }
    }
    Field::new(tl!("Subject")).id_salt("mm-subject").show(ui, |ui, _| {
        TextField::new(tl!("Subject"), Bind::bound(&mut e.subject)).placeholder("Sertifikat {nama}").show(ui);
    });
    Field::new(tl!("Message")).id_salt("mm-body").show(ui, |ui, _| {
        TextField::new(tl!("Message"), Bind::bound(&mut e.body)).lines(6).placeholder("Yth. {nama},\n\nTerlampir sertifikat Anda.").show(ui);
    });
    Checkbox::new(Bind::bound(&mut e.attach)).label(tl!("Attach the PDF")).show(ui);
    if e.attach {
        Field::new(tl!("Attachment name")).id_salt("mm-attachment").show(ui, |ui, _| {
            TextField::new(tl!("Attachment name"), Bind::bound(&mut e.attachment_name)).placeholder(tl!("Same as the file name")).show(ui);
        });
    }
    m.dirty |= *e != before;
}

/// Mail merge commands from the menus, the Tools panel and the automation interface.
pub(crate) fn command(app: &mut PdfCraftApp, id: &str) {
    app.left = LeftPanel::Tool("mailmerge");
    app.set_left_open(true);
    let Some((index, _)) = app.active_ids() else { return };
    match id {
        "mailmerge.open" | "mailmerge.add_field" => {
            app.quick_tool = QuickTool::MergeFields;
            if id == "mailmerge.add_field" {
                let m = &mut app.views[index].session.mailmerge;
                if m.armed.is_none() {
                    m.armed = m.table.as_ref().and_then(|t| t.columns.first().cloned());
                }
            }
        }
        "mailmerge.load_data" => load_data(app),
        "mailmerge.open_setup" => open_setup(app),
        "mailmerge.save_setup" => save_setup(app),
        "mailmerge.preview" => open_preview(app, index),
        "mailmerge.generate" => crate::dialogs::mailmerge_run_ui::start(app, false),
        "mailmerge.send" => crate::dialogs::mailmerge_run_ui::start(app, true),
        "mailmerge.email_settings" => crate::dialogs::mailmerge_run_ui::open_settings(app),
        _ => {}
    }
}

fn load_data(app: &mut PdfCraftApp) {
    let request = PickRequest::open("mailmerge.data").title(tl!("Load recipient data")).filter(tl!("Tables"), &["csv", "tsv", "txt"]);
    app.pick_file(request, None, |app, _, picked| match app.read_picked(picked) {
        Ok(files) => {
            let Some((name, bytes)) = files.into_iter().next() else { return };
            let Some((index, _)) = app.active_ids() else { return };
            match data::read(&bytes) {
                Ok(table) => {
                    let short = Path::new(&name).file_name().map_or(name.clone(), |n| n.to_string_lossy().into_owned());
                    let m = &mut app.views[index].session.mailmerge;
                    m.setup.data = Some(name.clone());
                    m.set_table(table, short);
                    m.dirty = true;
                    app.quick_tool = QuickTool::MergeFields;
                }
                Err(e) => app.notify_fmt("Couldn't read {name}: {e}", &[("name", &name), ("e", &e.to_string())]),
            }
        }
        Err((name, e)) => app.notify_fmt("Couldn't read {name}: {e}", &[("name", &name), ("e", &e)]),
    });
}

/// Read the setup at `path` into view `index`, and its table when it names one that is there.
fn load_setup_from(app: &mut PdfCraftApp, index: usize, path: &Path) {
    let read = std::fs::read(path).map_err(|e| e.to_string()).and_then(|b| MergeSetup::from_json(&b).map_err(|e| e.to_string()));
    let name = path.display().to_string();
    match read {
        Ok(setup) => {
            let table = setup.data.as_ref().map(|d| {
                let p = Path::new(d);
                if p.is_relative() { path.parent().map_or(p.to_path_buf(), |dir| dir.join(p)) } else { p.to_path_buf() }
            });
            let m = &mut app.views[index].session.mailmerge;
            m.setup = setup;
            m.sidecar = Some(path.to_path_buf());
            m.selected = None;
            m.dirty = false;
            m.checked = None;
            if let Some(t) = table {
                match std::fs::read(&t).map_err(|e| e.to_string()).and_then(|b| data::read(&b).map_err(|e| e.to_string())) {
                    Ok(table) => {
                        let short = t.file_name().map_or(String::new(), |n| n.to_string_lossy().into_owned());
                        app.views[index].session.mailmerge.set_table(table, short);
                    }
                    Err(e) => app.notify_fmt("Couldn't read {name}: {e}", &[("name", &t.display().to_string()), ("e", &e)]),
                }
            }
        }
        Err(e) => app.notify_fmt("Couldn't read {name}: {e}", &[("name", &name), ("e", &e)]),
    }
}

fn open_setup(app: &mut PdfCraftApp) {
    let request = PickRequest::open("mailmerge.setup").title(tl!("Open merge setup")).filter(tl!("Merge setups"), &["json"]);
    app.pick_file(request, None, |app, _, picked| {
        let Some(path) = picked.first_path() else { return };
        let Some((index, _)) = app.active_ids() else { return };
        match picked {
            Picked::Paths(_) => load_setup_from(app, index, &path),
            _ => app.notify(tl!("Merge setups can be opened only from a folder on this computer.")),
        }
    });
}

fn save_setup(app: &mut PdfCraftApp) {
    let Some((index, id)) = app.active_ids() else { return };
    let fingerprint = app.session.merge_fingerprint(id);
    let doc_path = app.session.get(id).and_then(|d| d.path.clone());
    let m = &mut app.views[index].session.mailmerge;
    m.setup.template = fingerprint;
    let json = m.setup.to_json();
    let suggested = m.sidecar.clone().or_else(|| doc_path.as_deref().map(|p| sidecar_of(Path::new(p))));
    let mut request = PickRequest::save("mailmerge.setup").title(tl!("Save merge setup")).filter(tl!("Merge setups"), &["json"]);
    if let Some(p) = &suggested {
        if let Some(name) = p.file_name() {
            request = request.file_name(name.to_string_lossy().into_owned());
        }
        if let Some(dir) = p.parent() {
            request = request.default_directory(dir.to_path_buf());
        }
    }
    app.pick_file(request, None, move |app, _, picked| {
        let Some(path) = picked.first_path() else { return };
        let written = match picked {
            Picked::Paths(_) => craft::atomic::atomic_write(&path, json.as_bytes()).map_err(|e| e.to_string()),
            _ => app.host.files().write(&path, json.as_bytes(), WriteIntent::SaveAs).map(|_| ()).map_err(|e| e.to_string()),
        };
        match written {
            Ok(()) => {
                if let Some((index, _)) = app.active_ids() {
                    let m = &mut app.views[index].session.mailmerge;
                    m.sidecar = Some(path.clone());
                    m.dirty = false;
                }
                app.notify_fmt("Saved {path}", &[("path", &path.display().to_string())]);
            }
            Err(e) => app.notify_fmt("Couldn't write {name}: {e}", &[("name", &path.display().to_string()), ("e", &e)]),
        }
    });
}

/// The preview row made exactly as Generate makes it, opened as a new unsaved tab.
fn open_preview(app: &mut PdfCraftApp, index: usize) {
    let Some((_, id)) = app.active_ids() else { return };
    let m = &app.views[index].session.mailmerge;
    let Some(t) = m.table.clone() else {
        app.notify(tl!("Load recipient data first."));
        return;
    };
    let row = m.preview_row;
    let result = app.session.merger(id, &m.setup, &t.columns).map_err(|e| e.to_string()).and_then(|merger| {
        let cells = t.rows.get(row).cloned().unwrap_or_default();
        merger.render(row, &cells).map(|b| (merger.file_name(row, &cells), b)).map_err(|e| e.to_string())
    });
    match result {
        Ok((name, bytes)) => app.open_created(&crate::i18n::fmt(tl!("Preview – {name}"), &[("name", &name)]), bytes, "Opened a preview of the row"),
        Err(e) => app.notify(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use craft::host::{ManualJobs, Wake};
    use egui_kittest::Harness;
    use egui_kittest::kittest::Queryable as _;

    fn app() -> PdfCraftApp {
        let info = craft::host::AppInfo { id: "pdfcraft", name: "PdfCraft", version: env!("CARGO_PKG_VERSION") };
        let host = craft::host::Host::builder(info).jobs(Arc::new(ManualJobs::new())).build();
        let (intake, _) = craft::platform::open::FileIntake::new(Wake::none());
        let clipboard = craft::platform::clipboard::Clipboard::new(craft::platform::clipboard::EventClipboard::new(|| 0, |_| Ok(0)));
        let watch = craft::platform::watch::FileWatch::new(Wake::none());
        let services = crate::AppServices::new(Wake::none(), clipboard, None, None, intake, watch);
        PdfCraftApp::with_host(Arc::new(host), services)
    }

    /// Load a table, place a column from the keyboard path, preview a row: the field lands on the
    /// page, the preview is a new tab and the template is left as it was.
    #[test]
    fn a_column_is_placed_on_the_page_and_previewed_without_touching_the_template() {
        let bytes = pdfcraft_engine::Session::new().create_from_text("Certificate", "Certificate of participation").unwrap();
        let mut h = Harness::builder().with_size(egui::vec2(1400.0, 900.0)).build_eframe(move |cc| {
            PdfCraftApp::install_runtime(&cc.egui_ctx);
            let mut app = app();
            app.set_option(&cc.egui_ctx, "language", "en").unwrap();
            app.open_bytes(&egui::Context::default(), "certificate.pdf", None, bytes.as_ref().clone()).unwrap();
            let table = data::read(b"nama,email\nAni Lestari,ani@example.test\nBudi Santoso,budi@example.test\n").unwrap();
            app.views[0].session.mailmerge.set_table(table, "peserta.csv".into());
            app.run_command(&cc.egui_ctx, "mailmerge.open");
            app
        });
        h.run_steps(3);
        let (_, template) = h.state().active_ids().expect("the template is open");
        let generation = h.state().session.get(template).unwrap().edit_generation();

        // Every column is offered.
        h.get_by_label("{email}");
        h.get_by_label("{nama}").click();
        h.run_steps(2);
        assert_eq!(h.state().views[0].session.mailmerge.armed.as_deref(), Some("nama"));
        h.get_by_label("Place on page").click();
        h.run_steps(2);

        let m = &h.state().views[0].session.mailmerge;
        assert_eq!(m.setup.fields.len(), 1);
        let field = &m.setup.fields[0];
        let page = &h.state().session.get(template).unwrap().info.pages[0];
        let [x0, y0, x1, y1] = field.rect;
        assert!(
            x0 >= 0.0 && y0 >= 0.0 && x1 <= f64::from(page.width) && y1 <= f64::from(page.height) && x1 > x0,
            "{:?} inside {}x{}",
            field.rect,
            page.width,
            page.height
        );
        assert!(m.armed.is_none() && m.dirty);

        let ctx = h.ctx.clone();
        let views = h.state().views.len();
        h.state_mut().run_command(&ctx, "mailmerge.preview");
        h.run_steps(2);
        assert!(h.state().views.len() > views, "the preview opens as a tab of its own");
        let doc = h.state().session.get(template).unwrap();
        assert_eq!(doc.edit_generation(), generation, "the template is not edited");
        assert!(doc.can_undo().is_none());
    }

    /// With two fields placed, either is picked from the list or by a click on the page, and the
    /// format section then edits that one.
    #[test]
    fn a_field_picked_in_the_list_or_on_the_page_gets_its_own_format() {
        let bytes = pdfcraft_engine::Session::new().create_from_text("Certificate", "Certificate of participation").unwrap();
        let mut h = Harness::builder().with_size(egui::vec2(1400.0, 900.0)).build_eframe(move |cc| {
            PdfCraftApp::install_runtime(&cc.egui_ctx);
            let mut app = app();
            app.set_option(&cc.egui_ctx, "language", "en").unwrap();
            app.open_bytes(&egui::Context::default(), "certificate.pdf", None, bytes.as_ref().clone()).unwrap();
            let table = data::read(
                b"nama,peran
Ani Lestari,Peserta
",
            )
            .unwrap();
            let m = &mut app.views[0].session.mailmerge;
            m.set_table(table, "peserta.csv".into());
            m.place(0, [100.0, 100.0], 600.0, "nama");
            m.place(0, [100.0, 300.0], 600.0, "peran");
            m.selected = None;
            app.run_command(&cc.egui_ctx, "mailmerge.open");
            app
        });
        h.run_steps(3);
        assert!(h.query_by_label("3. Format of the selected field").is_none());

        h.get_by_label("Page 1: {nama}").click();
        h.run_steps(2);
        assert_eq!(h.state().views[0].session.mailmerge.selected, Some(0), "the list picks the field");
        assert!(h.query_all_by_label("3. Format of the selected field").next().is_some());
        h.state_mut().views[0].session.mailmerge.setup.fields[0].style.size = 40.0;
        h.run_steps(2);
        let fields = &h.state().views[0].session.mailmerge.setup.fields;
        assert!(fields[0].style.size > fields[1].style.size, "only the picked field changed");

        // A click on the other field on the page picks it.
        let page = h.state().views[0].page_screen_rect(0).expect("the page is on screen");
        let pw = f64::from(h.state().session.get(h.state().views[0].id).unwrap().info.pages[0].width);
        let zoom = f64::from(page.width()) / pw;
        let r = h.state().views[0].session.mailmerge.setup.fields[1].rect;
        let at = egui::pos2(page.min.x + ((r[0] + 20.0) * zoom) as f32, page.min.y + (((r[1] + r[3]) / 2.0) * zoom) as f32);
        h.event(egui::Event::PointerMoved(at));
        for pressed in [true, false] {
            h.event(egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE });
        }
        h.run_steps(3);
        assert_eq!(h.state().views[0].session.mailmerge.selected, Some(1), "a click on the page picks the field under it");
    }
}
