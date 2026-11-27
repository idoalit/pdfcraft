//! A merge setup: where each field goes on the template, how it looks, how output files are named
//! and what the email says. It is saved as JSON next to the template (`<name>.mailmerge.json`),
//! never inside the PDF.

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::placeholder::{self, Pattern, PlaceholderError};

/// The value of [`MergeSetup::format`].
pub const FORMAT: &str = "pdfcraft-mail-merge";
/// The setup version this build writes and reads.
pub const VERSION: u32 = 1;
/// The most fields a setup may have.
pub const MAX_FIELDS: usize = 500;
/// The largest setup file accepted, in bytes.
pub const MAX_SETUP: usize = 4 * 1024 * 1024;
/// Font sizes a field may have, in points.
pub const SIZE_RANGE: std::ops::RangeInclusive<f64> = 1.0..=500.0;

/// The suffix of a setup saved next to its template: `sertifikat.pdf` → `sertifikat.mailmerge.json`.
pub const SIDECAR_SUFFIX: &str = ".mailmerge.json";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MergeSetup {
    pub format: String,
    pub version: u32,
    /// What the template looked like when the setup was made, to warn when it is used on another.
    #[serde(default)]
    pub template: Option<Fingerprint>,
    /// The recipient table, relative to the setup file when not absolute.
    #[serde(default)]
    pub data: Option<String>,
    #[serde(default)]
    pub fields: Vec<MergeField>,
    #[serde(default)]
    pub output: OutputSpec,
    #[serde(default)]
    pub email: Option<EmailSpec>,
}

impl Default for MergeSetup {
    fn default() -> Self {
        Self { format: FORMAT.into(), version: VERSION, template: None, data: None, fields: Vec::new(), output: OutputSpec::default(), email: None }
    }
}

/// Page count and page sizes (points, as displayed) of a template.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Fingerprint {
    pub pages: usize,
    #[serde(default)]
    pub sizes: Vec<[f64; 2]>,
}

impl Fingerprint {
    /// Whether `other` has the same pages, to within a point.
    pub fn matches(&self, other: &Fingerprint) -> bool {
        self.pages == other.pages
            && (self.sizes.is_empty()
                || other.sizes.is_empty()
                || self.sizes.iter().zip(&other.sizes).all(|(a, b)| (a[0] - b[0]).abs() <= 1.0 && (a[1] - b[1]).abs() <= 1.0))
    }
}

/// One text box filled from each row.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MergeField {
    /// The page, counting from 1.
    pub page: usize,
    /// `[x0, y0, x1, y1]` in points from the top-left of the displayed page (y down), as the
    /// automation tools take it. The text wraps at the box's width and starts at its top; the
    /// height follows the text.
    pub rect: [f64; 4],
    /// The text with `{column}` placeholders: `{nama}`, or `Diberikan kepada {nama}`.
    pub text: String,
    #[serde(default)]
    pub style: TextStyle,
    #[serde(default)]
    pub fit: Fit,
}

impl MergeField {
    /// A field showing `column` with its top-left at `at`, `width` points wide.
    pub fn column(page: usize, at: [f64; 2], width: f64, column: &str, style: TextStyle) -> Self {
        let h = style.size * 1.2;
        Self { page, rect: [at[0], at[1], at[0] + width, at[1] + h], text: format!("{{{}}}", escape(column)), style, fit: Fit::default() }
    }

    /// The box's width in points.
    pub fn width(&self) -> f64 {
        (self.rect[2] - self.rect[0]).abs()
    }
}

/// `name` with its braces doubled, for a placeholder.
fn escape(name: &str) -> String {
    name.replace('{', "{{").replace('}', "}}")
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Family {
    #[default]
    Helvetica,
    Times,
    Courier,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Align {
    Left,
    #[default]
    Center,
    Right,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct TextStyle {
    pub family: Family,
    pub bold: bool,
    pub italic: bool,
    /// Points.
    pub size: f64,
    /// RGB, each 0 to 1.
    pub color: [f64; 3],
    pub align: Align,
}

impl Default for TextStyle {
    fn default() -> Self {
        Self { family: Family::Helvetica, bold: false, italic: false, size: 24.0, color: [0.0; 3], align: Align::Center }
    }
}

/// What happens to text wider than its box.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase", tag = "mode")]
pub enum Fit {
    /// It wraps onto more lines.
    #[default]
    Wrap,
    /// The size shrinks until it fits on one line, down to `min_size`; below that it wraps.
    Shrink { min_size: f64 },
}

/// How output files are named.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct OutputSpec {
    /// The file name with `{column}` placeholders; `.pdf` is added when missing.
    pub file_name: String,
}

impl Default for OutputSpec {
    fn default() -> Self {
        Self { file_name: "{row}.pdf".into() }
    }
}

/// The message sent to each row.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct EmailSpec {
    /// The column holding each recipient's address.
    pub recipient_column: String,
    pub subject: String,
    /// Plain text.
    pub body: String,
    /// Whether the row's PDF is attached.
    pub attach: bool,
    /// The attachment's name with placeholders; empty means the output file name.
    pub attachment_name: String,
}

impl Default for EmailSpec {
    fn default() -> Self {
        Self { recipient_column: "email".into(), subject: String::new(), body: String::new(), attach: true, attachment_name: String::new() }
    }
}

/// The column name `{row}` stands for: the row's number counting from 1. It is available in every
/// pattern unless the table has its own column of that name.
pub const ROW_COLUMN: &str = "row";

/// Why a setup cannot be used.
#[derive(Debug, Error, Clone, PartialEq)]
pub enum SetupError {
    #[error("not a mail merge setup: {0}")]
    Malformed(String),
    #[error("the setup is larger than {max} bytes")]
    TooLarge { max: usize },
    #[error("this setup is version {found}; this version of PdfCraft reads version {VERSION}")]
    Version { found: u32 },
    #[error("the setup has more than {max} fields")]
    TooManyFields { max: usize },
    #[error("field {field}: page {page} is not in the template (it has {pages})")]
    Page { field: usize, page: usize, pages: usize },
    #[error("field {field}: the box is too small or not a number")]
    Rect { field: usize },
    #[error("field {field}: the size must be from 1 to 500 points")]
    Size { field: usize },
    #[error("field {field}: a colour must be from 0 to 1")]
    Color { field: usize },
    #[error("field {field}: the text is empty")]
    EmptyText { field: usize },
    #[error("field {field}: {error}")]
    Text { field: usize, error: PlaceholderError },
    #[error("file name: {0}")]
    FileName(PlaceholderError),
    #[error("email {part}: {error}")]
    Email { part: &'static str, error: PlaceholderError },
    #[error("the recipient column \"{0}\" is not in the table")]
    RecipientColumn(String),
}

impl MergeSetup {
    /// A setup read from JSON.
    pub fn from_json(bytes: &[u8]) -> Result<Self, SetupError> {
        if bytes.len() > MAX_SETUP {
            return Err(SetupError::TooLarge { max: MAX_SETUP });
        }
        // Read the version first, so a newer setup says so rather than naming a field.
        let v: serde_json::Value = serde_json::from_slice(bytes).map_err(|e| SetupError::Malformed(e.to_string()))?;
        if v.get("format").and_then(|f| f.as_str()) != Some(FORMAT) {
            return Err(SetupError::Malformed(format!("\"format\" must be \"{FORMAT}\"")));
        }
        match v.get("version").and_then(|n| n.as_u64()) {
            Some(n) if n == u64::from(VERSION) => {}
            Some(n) => return Err(SetupError::Version { found: u32::try_from(n).unwrap_or(u32::MAX) }),
            None => return Err(SetupError::Malformed("\"version\" is missing".into())),
        }
        let s: Self = serde_json::from_value(v).map_err(|e| SetupError::Malformed(e.to_string()))?;
        if s.fields.len() > MAX_FIELDS {
            return Err(SetupError::TooManyFields { max: MAX_FIELDS });
        }
        Ok(s)
    }

    /// The setup as pretty JSON.
    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_default()
    }

    /// Check the setup against a template with `pages` pages (the shape of every field) and,
    /// when given, a table's columns (every placeholder). Returns the first problem.
    pub fn check(&self, pages: usize, columns: Option<&[String]>) -> Result<(), SetupError> {
        if self.fields.len() > MAX_FIELDS {
            return Err(SetupError::TooManyFields { max: MAX_FIELDS });
        }
        let cols = columns.map(with_row_column);
        for (i, f) in self.fields.iter().enumerate() {
            let field = i + 1;
            if f.page == 0 || f.page > pages {
                return Err(SetupError::Page { field, page: f.page, pages });
            }
            if !f.rect.iter().all(|v| v.is_finite()) || f.width() < 1.0 {
                return Err(SetupError::Rect { field });
            }
            let fit_ok = match f.fit {
                Fit::Wrap => true,
                Fit::Shrink { min_size } => SIZE_RANGE.contains(&min_size),
            };
            let sizes_ok = SIZE_RANGE.contains(&f.style.size) && fit_ok;
            if !sizes_ok {
                return Err(SetupError::Size { field });
            }
            if !f.style.color.iter().all(|c| (0.0..=1.0).contains(c)) {
                return Err(SetupError::Color { field });
            }
            if f.text.trim().is_empty() {
                return Err(SetupError::EmptyText { field });
            }
            check_pattern(&f.text, cols.as_deref()).map_err(|error| SetupError::Text { field, error })?;
        }
        check_pattern(&self.output.file_name, cols.as_deref()).map_err(SetupError::FileName)?;
        if let Some(e) = &self.email {
            check_pattern(&e.subject, cols.as_deref()).map_err(|error| SetupError::Email { part: "subject", error })?;
            check_pattern(&e.body, cols.as_deref()).map_err(|error| SetupError::Email { part: "body", error })?;
            check_pattern(&e.attachment_name, cols.as_deref()).map_err(|error| SetupError::Email { part: "attachment name", error })?;
            if let Some(cols) = columns
                && crate::table::find_column(cols, &e.recipient_column).is_none()
            {
                return Err(SetupError::RecipientColumn(e.recipient_column.clone()));
            }
        }
        Ok(())
    }

    /// Every column name the setup's patterns use that `columns` lacks, each once.
    pub fn unknown_columns(&self, columns: &[String]) -> Vec<String> {
        let cols = with_row_column(columns);
        let mut texts: Vec<&str> = self.fields.iter().map(|f| f.text.as_str()).collect();
        texts.push(&self.output.file_name);
        if let Some(e) = &self.email {
            texts.extend([e.subject.as_str(), e.body.as_str(), e.attachment_name.as_str()]);
        }
        let mut out: Vec<String> = Vec::new();
        for t in texts {
            for n in placeholder::names(t) {
                if crate::table::find_column(&cols, &n).is_none() && !out.contains(&n) {
                    out.push(n);
                }
            }
        }
        out
    }
}

fn check_pattern(p: &str, columns: Option<&[String]>) -> Result<(), PlaceholderError> {
    match columns {
        Some(c) => Pattern::compile(p, c).map(|_| ()),
        None => placeholder::parse(p).map(|_| ()),
    }
}

/// `columns` with [`ROW_COLUMN`] at the end unless the table has a column of that name. Patterns
/// are compiled against this list and rendered against [`with_row_value`] rows.
pub fn with_row_column(columns: &[String]) -> Vec<String> {
    let mut c = columns.to_vec();
    if crate::table::find_column(columns, ROW_COLUMN).is_none() {
        c.push(ROW_COLUMN.into());
    }
    c
}

/// Row `cells` (row number `index`, counting from 0) with the [`ROW_COLUMN`] value at the end when
/// [`with_row_column`] added that column.
pub fn with_row_value(columns: &[String], cells: &[String], index: usize) -> Vec<String> {
    let mut r = cells.to_vec();
    if crate::table::find_column(columns, ROW_COLUMN).is_none() {
        r.resize(columns.len(), String::new());
        r.push((index + 1).to_string());
    }
    r
}
