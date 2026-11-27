//! Mail merge: one PDF per row of a recipient table, made from a template and a
//! [`MergeSetup`], and optionally emailed. Each row's PDF is the template's object graph (a
//! copy-on-write clone) with the setup's fields added as page text, written in full and reopened
//! before anyone sees it. The open document is never changed: no undo step, no dirty flag.

use std::sync::Arc;
use std::time::Duration;

pub use pdfcraft_mailmerge as data;
use pdfcraft_mailmerge::{
    Align, Attachment, Date, Family, Fingerprint, Fit, Mailbox, Mailer, MergeSetup, Message, Pattern, SetupError, Table, plausible_address,
    with_row_column, with_row_value,
};
use thiserror::Error;

use crate::edit::check_permission;
use crate::{AddedContent, AddedText, DocId, Edit, EditError, FontFamily, Session, TextAlign};

/// The most rows one run takes.
pub const MAX_RUN_ROWS: usize = pdfcraft_mailmerge::table::MAX_ROWS;

/// Why a template and setup cannot be merged at all.
#[derive(Debug, Error)]
pub enum MergeError {
    #[error(transparent)]
    Document(#[from] EditError),
    #[error(transparent)]
    Setup(#[from] SetupError),
    #[error("the setup has no fields to place")]
    NoFields,
    #[error("a signed document can't be used as a template: changing it would break its signatures")]
    Signed,
}

/// Why one row has no PDF or message.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum RowError {
    #[error("{}", undrawable_text(.column.as_deref(), *.ch))]
    Undrawable { field: usize, column: Option<String>, ch: char },
    #[error("the PDF could not be made: {0}")]
    Render(String),
    #[error("the recipient address \"{0}\" is not valid")]
    BadAddress(String),
    #[error("the row has no recipient address")]
    NoAddress,
    #[error("the setup has no email")]
    NoEmail,
}

fn undrawable_text(column: Option<&str>, ch: char) -> String {
    let code = format!("U+{:04X}", ch as u32);
    match column {
        Some(c) => format!("\"{ch}\" ({code}) in column \"{c}\" can't be drawn with the standard fonts"),
        None => format!("\"{ch}\" ({code}) in the field text can't be drawn with the standard fonts"),
    }
}

/// Something to check about a row before running it. Only [`Issue::Undrawable`] and the address
/// issues stop the row; the rest are warnings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Issue {
    /// Field `field` (counting from 1) shows a character the standard fonts can't draw.
    Undrawable {
        field: usize,
        column: Option<String>,
        ch: char,
    },
    /// The row's cell in `column`, which a field shows, is empty.
    Empty {
        column: String,
    },
    /// Field `field`'s text is wider than its box and wraps onto more lines.
    Wraps {
        field: usize,
    },
    BadAddress {
        address: String,
    },
    NoAddress,
}

impl Issue {
    /// Whether the row can't be run with this issue.
    pub fn blocks(&self) -> bool {
        matches!(self, Issue::Undrawable { .. } | Issue::BadAddress { .. } | Issue::NoAddress)
    }
}

impl std::fmt::Display for Issue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Issue::Undrawable { column, ch, .. } => f.write_str(&undrawable_text(column.as_deref(), *ch)),
            Issue::Empty { column } => write!(f, "column \"{column}\" is empty"),
            Issue::Wraps { field } => write!(f, "field {field} is wider than its box and wraps"),
            Issue::BadAddress { address } => write!(f, "\"{address}\" is not a valid email address"),
            Issue::NoAddress => f.write_str("there is no email address"),
        }
    }
}

struct Field {
    page: usize,
    /// Display space (y up), like [`AddedText::rect`].
    rect: [f64; 4],
    text: Pattern,
    style: pdfcraft_mailmerge::TextStyle,
    fit: Fit,
}

struct Email {
    recipient: usize,
    subject: Pattern,
    body: Pattern,
    attach: bool,
    attachment_name: Option<Pattern>,
}

/// A template and setup, checked and ready to make rows. It owns a copy of the template, so it
/// can move to a worker thread while the document stays open.
pub struct Merger {
    cos: pdfcraft_cos::Document,
    columns: Vec<String>,
    fields: Vec<Field>,
    file_name: Pattern,
    email: Option<Email>,
    now: Option<i64>,
}

impl Session {
    /// The template's pages as a setup records them.
    pub fn merge_fingerprint(&self, id: DocId) -> Option<Fingerprint> {
        let doc = self.get(id)?;
        Some(Fingerprint { pages: doc.info.pages.len(), sizes: doc.info.pages.iter().map(|p| [p.width as f64, p.height as f64]).collect() })
    }

    /// Check `setup` against document `id` and a table with `columns`, and get ready to make
    /// rows. Refused for a read-only or signed document, one whose permissions don't allow
    /// adding page content, and any field or placeholder that doesn't fit the template or table.
    pub fn merger(&self, id: DocId, setup: &MergeSetup, columns: &[String]) -> Result<Merger, MergeError> {
        let doc = self.get(id).ok_or(EditError::NoDocument)?;
        if doc.is_signed() {
            return Err(MergeError::Signed);
        }
        let editor = doc.editor.as_ref().ok_or_else(|| EditError::ReadOnly(doc.read_only_reason.clone().unwrap_or_default()))?;
        if let Some(p) = editor.cos.permissions() {
            check_permission(&Edit::AddText { page: 0, text: AddedText::default() }, &p)?;
        }
        if setup.fields.is_empty() {
            return Err(MergeError::NoFields);
        }
        let pages = doc.info.pages.len();
        setup.check(pages, Some(columns))?;
        let all = with_row_column(columns);
        // `check` compiled every pattern already; these can't fail.
        let compile = |p: &str| Pattern::compile(p, &all).map_err(|_| MergeError::NoFields);
        let mut fields = Vec::with_capacity(setup.fields.len());
        for f in &setup.fields {
            let page = f.page - 1;
            // Top-left view space → display space, as the page-content tools convert it.
            let ph = doc.info.pages.get(page).map_or(0.0, |p| p.height as f64);
            let r = f.rect;
            let rect = [r[0].min(r[2]), ph - r[1].max(r[3]), r[0].max(r[2]), ph - r[1].min(r[3])];
            fields.push(Field { page, rect, text: compile(&f.text)?, style: f.style.clone(), fit: f.fit });
        }
        let mut file_name = setup.output.file_name.clone();
        if !file_name.to_ascii_lowercase().ends_with(".pdf") {
            file_name.push_str(".pdf");
        }
        let email = match &setup.email {
            Some(e) => Some(Email {
                recipient: pdfcraft_mailmerge::find_column(columns, &e.recipient_column)
                    .ok_or_else(|| SetupError::RecipientColumn(e.recipient_column.clone()))?,
                subject: compile(&e.subject)?,
                body: compile(&e.body)?,
                attach: e.attach,
                attachment_name: if e.attachment_name.trim().is_empty() { None } else { Some(compile(&e.attachment_name)?) },
            }),
            None => None,
        };
        Ok(Merger { cos: editor.cos.clone(), columns: columns.to_vec(), fields, file_name: compile(&file_name)?, email, now: self.now() })
    }
}

fn family(f: Family) -> FontFamily {
    match f {
        Family::Helvetica => FontFamily::Helvetica,
        Family::Times => FontFamily::Times,
        Family::Courier => FontFamily::Courier,
    }
}

fn align(a: Align) -> TextAlign {
    match a {
        Align::Left => TextAlign::Left,
        Align::Center => TextAlign::Center,
        Align::Right => TextAlign::Right,
    }
}

impl Merger {
    /// The table columns the merger was made for.
    pub fn columns(&self) -> &[String] {
        &self.columns
    }

    /// Whether the setup has an email.
    pub fn has_email(&self) -> bool {
        self.email.is_some()
    }

    fn values(&self, index: usize, cells: &[String]) -> Vec<String> {
        with_row_value(&self.columns, cells, index)
    }

    /// Field `f`'s text for a row, as drawn, with the size `Fit::Shrink` picks.
    fn text(&self, f: &Field, values: &[String]) -> AddedText {
        let s = &f.style;
        let mut t = AddedText {
            rect: f.rect,
            text: f.text.render(values),
            family: family(s.family),
            bold: s.bold,
            italic: s.italic,
            size: s.size,
            color: s.color,
            align: align(s.align),
            ..AddedText::default()
        };
        if let Fit::Shrink { min_size } = f.fit {
            let box_w = (f.rect[2] - f.rect[0]).abs();
            let w = crate::added_text_width(&t);
            if w > box_w && w > 0.0 {
                // Width grows with the size: one step lands on the fitting size.
                t.size = ((s.size * box_w / w * 0.995 * 10.0).floor() / 10.0).max(min_size);
            }
        }
        t
    }

    /// The column whose value in field `f` holds `ch`, if a value does.
    fn column_with(&self, f: &Field, values: &[String], ch: char) -> Option<String> {
        let all = with_row_column(&self.columns);
        f.text.columns().find(|c| values.get(*c).is_some_and(|v| v.contains(ch))).and_then(|c| all.get(c).cloned())
    }

    /// What to check about row `index` (counting from 0) with `cells`.
    pub fn issues(&self, index: usize, cells: &[String]) -> Vec<Issue> {
        let values = self.values(index, cells);
        let all = with_row_column(&self.columns);
        let mut out = Vec::new();
        for (i, f) in self.fields.iter().enumerate() {
            for c in f.text.columns() {
                if values.get(c).is_some_and(|v| v.trim().is_empty()) {
                    let column = all.get(c).cloned().unwrap_or_default();
                    if !out.contains(&Issue::Empty { column: column.clone() }) {
                        out.push(Issue::Empty { column });
                    }
                }
            }
            let t = self.text(f, &values);
            if let Some(ch) = crate::first_undrawable(&t) {
                out.push(Issue::Undrawable { field: i + 1, column: self.column_with(f, &values, ch), ch });
            } else if crate::added_text_width(&t) > (f.rect[2] - f.rect[0]).abs() + 0.01 {
                out.push(Issue::Wraps { field: i + 1 });
            }
        }
        if let Some(e) = &self.email {
            match values.get(e.recipient).map(|a| a.trim()) {
                None | Some("") => out.push(Issue::NoAddress),
                Some(a) if !plausible_address(a) => out.push(Issue::BadAddress { address: a.to_string() }),
                Some(_) => {}
            }
        }
        out
    }

    /// Row `index`'s output file name: the setup's pattern, made safe for every file system (not
    /// yet unique in the run; see [`pdfcraft_mailmerge::Unique`]).
    pub fn file_name(&self, index: usize, cells: &[String]) -> String {
        let name = self.file_name.render_line(&self.values(index, cells));
        let fallback = format!("row-{}.pdf", index + 1);
        let mut s = pdfcraft_mailmerge::sanitize(&name, &fallback);
        if !s.to_ascii_lowercase().ends_with(".pdf") {
            s.push_str(".pdf");
        }
        s
    }

    /// Row `index`'s PDF (`index` counting from 0, `cells` one per column).
    pub fn render(&self, index: usize, cells: &[String]) -> Result<Arc<Vec<u8>>, RowError> {
        let values = self.values(index, cells);
        let mut doc = self.cos.clone();
        for (i, f) in self.fields.iter().enumerate() {
            let t = self.text(f, &values);
            if let Some(ch) = crate::first_undrawable(&t) {
                return Err(RowError::Undrawable { field: i + 1, column: self.column_with(f, &values, ch), ch });
            }
            if t.text.trim().is_empty() {
                continue;
            }
            crate::guard(|| pdfcraft_edit::add_content(&mut doc, f.page, &AddedContent::Text(t)))
                .map_err(RowError::Render)?
                .map_err(|e| RowError::Render(e.to_string()))?;
        }
        crate::guard(|| crate::session::write_checked(&doc, self.now)).map_err(RowError::Render)?.map_err(|e| RowError::Render(e.to_string()))
    }

    /// Row `index`'s message from `from`, with `pdf` attached when the setup says so (named
    /// `file_name` unless the setup names attachments). Returns the recipient's address too.
    pub fn message(&self, index: usize, cells: &[String], from: &Mailbox, pdf: Option<(&str, &[u8])>) -> Result<(String, Message), RowError> {
        let e = self.email.as_ref().ok_or(RowError::NoEmail)?;
        let values = self.values(index, cells);
        let to = values.get(e.recipient).map(|a| a.trim().to_string()).unwrap_or_default();
        if to.is_empty() {
            return Err(RowError::NoAddress);
        }
        if !plausible_address(&to) {
            return Err(RowError::BadAddress(to));
        }
        let attachment = match (e.attach, pdf) {
            (true, Some((name, bytes))) => {
                let name = match &e.attachment_name {
                    Some(p) => {
                        let n = pdfcraft_mailmerge::sanitize(&p.render_line(&values), name);
                        if n.to_ascii_lowercase().ends_with(".pdf") { n } else { format!("{n}.pdf") }
                    }
                    None => name.to_string(),
                };
                Some(Attachment { name, content_type: "application/pdf".into(), bytes: bytes.to_vec() })
            }
            _ => None,
        };
        let message = Message {
            from: from.clone(),
            to: Mailbox::new("", to.clone()),
            subject: e.subject.render_line(&values),
            body: e.body.render(&values),
            attachment,
        };
        Ok((to, message))
    }

    /// Whether the setup attaches each row's PDF.
    pub fn attaches(&self) -> bool {
        self.email.as_ref().is_some_and(|e| e.attach)
    }
}

/// Now in the local time zone, for a message's Date header.
pub fn local_now() -> Date {
    #[cfg(not(target_arch = "wasm32"))]
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(0));
    #[cfg(target_arch = "wasm32")]
    let secs = 0;
    pdfcraft_mailmerge::date_at(secs, i32::try_from(crate::local_utc_offset()).unwrap_or(0))
}

/// Where a run puts its files.
pub trait OutputSink {
    /// Write `bytes` as `name`; returns where it went, for the report. [`SinkError::Exists`] when
    /// a file of that name is already there: it is never replaced.
    fn write(&mut self, name: &str, bytes: &[u8]) -> Result<String, SinkError>;
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum SinkError {
    #[error("{0} already exists")]
    Exists(String),
    #[error("{0}")]
    Failed(String),
}

/// The part of a row that failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Render,
    Write,
    Send,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RowStatus {
    Done,
    Failed { stage: Stage, error: String },
    Skipped { reason: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RowReport {
    /// Counting from 1, as the table's rows are numbered for people.
    pub row: usize,
    pub file: Option<String>,
    pub to: Option<String>,
    pub status: RowStatus,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RunReport {
    pub rows: Vec<RowReport>,
    /// Whether the run stopped before its last row (cancelled, or `stop_on_error`).
    pub stopped: bool,
}

impl RunReport {
    pub fn done(&self) -> usize {
        self.rows.iter().filter(|r| r.status == RowStatus::Done).count()
    }

    pub fn failed(&self) -> usize {
        self.rows.iter().filter(|r| matches!(r.status, RowStatus::Failed { .. })).count()
    }

    pub fn skipped(&self) -> usize {
        self.rows.iter().filter(|r| matches!(r.status, RowStatus::Skipped { .. })).count()
    }
}

/// How a run sends email.
pub struct SendPlan<'a> {
    pub mailer: &'a mut dyn Mailer,
    pub from: Mailbox,
    /// The pause after each message, so the server's rate limits hold.
    pub delay: Duration,
    /// The Date header's time.
    pub now: &'a dyn Fn() -> Date,
}

/// What a run does.
pub struct RunPlan<'a> {
    /// Rows to run, counting from 0, in order.
    pub rows: Vec<usize>,
    /// Write each row's PDF to the sink (always when not sending).
    pub write: bool,
    pub send: Option<SendPlan<'a>>,
    /// Stop at the first failed row.
    pub stop_on_error: bool,
}

/// Run `plan` over `table`: for each row make the PDF, write it and/or send it. `cancelled` is
/// asked before each row; `wait` pauses between messages and returns `false` when cancelled
/// during the pause; `progress` hears each row as it ends. A row that fails never counts as done.
pub fn run(
    merger: &Merger,
    table: &Table,
    mut plan: RunPlan<'_>,
    sink: &mut dyn OutputSink,
    cancelled: &dyn Fn() -> bool,
    wait: &dyn Fn(Duration) -> bool,
    progress: &mut dyn FnMut(&RowReport),
) -> RunReport {
    let mut report = RunReport::default();
    let mut names = pdfcraft_mailmerge::Unique::new();
    let write = plan.write || plan.send.is_none();
    let count = plan.rows.len();
    for (n, &index) in plan.rows.iter().enumerate() {
        if cancelled() {
            report.stopped = true;
            break;
        }
        let Some(cells) = table.rows.get(index) else { continue };
        let file = names.claim(&merger.file_name(index, cells));
        let mut row = RowReport { row: index + 1, file: Some(file.clone()), to: None, status: RowStatus::Done };
        let fail = |stage, error: String| RowStatus::Failed { stage, error };
        let mut sent = false;
        match merger.render(index, cells) {
            Err(e) => row.status = fail(Stage::Render, e.to_string()),
            Ok(pdf) => {
                if write {
                    match sink.write(&file, &pdf) {
                        Ok(at) => row.file = Some(at),
                        Err(SinkError::Exists(at)) => row.status = RowStatus::Skipped { reason: format!("{at} already exists") },
                        Err(SinkError::Failed(e)) => row.status = fail(Stage::Write, e),
                    }
                }
                if let (RowStatus::Done, Some(send)) = (&row.status, plan.send.as_mut()) {
                    match merger.message(index, cells, &send.from, Some((&file, &pdf))) {
                        Err(e) => row.status = fail(Stage::Send, e.to_string()),
                        Ok((to, message)) => {
                            row.to = Some(to.clone());
                            let date = (send.now)();
                            let unique = format!("{}r{}", date.timestamp_micros(), index + 1);
                            let raw = pdfcraft_mailmerge::compose(&message, date, &unique);
                            sent = true;
                            if let Err(e) = send.mailer.send(&send.from.address, &to, &raw) {
                                row.status = fail(Stage::Send, e.to_string());
                            }
                        }
                    }
                }
            }
        }
        let failed = matches!(row.status, RowStatus::Failed { .. });
        progress(&row);
        report.rows.push(row);
        if failed && plan.stop_on_error {
            report.stopped = n + 1 < count;
            break;
        }
        if sent
            && n + 1 < count
            && let Some(send) = &plan.send
            && !send.delay.is_zero()
            && !wait(send.delay)
        {
            report.stopped = true;
            break;
        }
    }
    report
}
