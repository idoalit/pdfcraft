//! Recipient tables: a header row of column names and one row per recipient, read from CSV or
//! tab-delimited text as spreadsheet programs save it.

use thiserror::Error;

/// The most rows a table may have.
pub const MAX_ROWS: usize = 10_000;
/// The most columns a table may have.
pub const MAX_COLUMNS: usize = 256;
/// The longest a cell may be, in bytes.
pub const MAX_CELL: usize = 64 * 1024;
/// The largest input accepted, in bytes.
pub const MAX_INPUT: usize = 32 * 1024 * 1024;

/// A header row and the rows under it. Every row has one cell per column.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Table {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<String>>,
}

impl Table {
    /// The index of column `name`: an exact match, else the only one that matches ignoring case.
    pub fn column(&self, name: &str) -> Option<usize> {
        find_column(&self.columns, name)
    }

    /// Row `row`'s cell in column `name`.
    pub fn cell(&self, row: usize, name: &str) -> Option<&str> {
        let c = self.column(name)?;
        self.rows.get(row).and_then(|r| r.get(c)).map(String::as_str)
    }
}

/// The index of column `name` in `columns`: an exact match, else the only one that matches
/// ignoring case and surrounding spaces.
pub fn find_column(columns: &[String], name: &str) -> Option<usize> {
    if let Some(i) = columns.iter().position(|c| c == name) {
        return Some(i);
    }
    let want = name.trim().to_lowercase();
    let mut found = columns.iter().enumerate().filter(|(_, c)| c.trim().to_lowercase() == want).map(|(i, _)| i);
    match (found.next(), found.next()) {
        (Some(i), None) => Some(i),
        _ => None,
    }
}

/// Why a table could not be read. Line numbers count from 1, as a text editor shows them.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum TableError {
    #[error("the file is empty")]
    Empty,
    #[error("the file has a header row but no rows under it")]
    NoRows,
    #[error("the file is larger than {max} bytes")]
    TooLarge { max: usize },
    #[error("the text is not valid UTF-16")]
    Encoding,
    #[error("column {index} has no name")]
    EmptyColumn { index: usize },
    #[error("column \"{name}\" appears more than once")]
    DuplicateColumn { name: String },
    #[error("the file has more than {max} columns")]
    TooManyColumns { max: usize },
    #[error("the file has more than {max} rows")]
    TooManyRows { max: usize },
    #[error("line {line}: a cell is longer than {max} bytes")]
    CellTooLarge { line: usize, max: usize },
    #[error("line {line}: a quoted cell is never closed")]
    UnclosedQuote { line: usize },
    #[error("line {line}: {found} cells, but the header has {expected}")]
    Ragged { line: usize, expected: usize, found: usize },
}

/// Read a table from `bytes`: UTF-8 (with or without a byte-order mark), UTF-16 with a byte-order
/// mark, or Windows-1252 when the bytes are not UTF-8 (a spreadsheet program's "CSV" in a Western
/// code page). The delimiter is the one of comma, semicolon and tab that the header row uses most.
/// Quoted cells may hold delimiters, doubled quotes and line breaks. Cells and column names are
/// trimmed of surrounding spaces; blank lines are skipped. A row with more cells than the header
/// is accepted only when the extra cells are empty.
pub fn read(bytes: &[u8]) -> Result<Table, TableError> {
    if bytes.len() > MAX_INPUT {
        return Err(TableError::TooLarge { max: MAX_INPUT });
    }
    let text = decode(bytes)?;
    parse(&text, delimiter(&text))
}

fn decode(bytes: &[u8]) -> Result<String, TableError> {
    if let Some(rest) = bytes.strip_prefix(b"\xEF\xBB\xBF") {
        return Ok(String::from_utf8_lossy(rest).into_owned());
    }
    for (bom, enc) in [(&b"\xFF\xFE"[..], encoding_rs::UTF_16LE), (&b"\xFE\xFF"[..], encoding_rs::UTF_16BE)] {
        if let Some(rest) = bytes.strip_prefix(bom) {
            return enc.decode_without_bom_handling_and_without_replacement(rest).map(|s| s.into_owned()).ok_or(TableError::Encoding);
        }
    }
    match std::str::from_utf8(bytes) {
        Ok(s) => Ok(s.to_string()),
        Err(_) => Ok(encoding_rs::WINDOWS_1252.decode_without_bom_handling(bytes).0.into_owned()),
    }
}

/// The delimiter the first record uses most (outside quotes), comma when it uses none.
fn delimiter(text: &str) -> char {
    let mut counts = [(',', 0usize), (';', 0), ('\t', 0)];
    let mut quoted = false;
    for c in text.chars() {
        match c {
            '"' => quoted = !quoted,
            '\n' | '\r' if !quoted => break,
            c if !quoted => {
                if let Some(e) = counts.iter_mut().find(|(d, _)| *d == c) {
                    e.1 += 1;
                }
            }
            _ => {}
        }
    }
    // Ties go to the earlier entry: comma, then semicolon.
    counts.iter().fold((',', 0), |best, &(d, n)| if n > best.1 { (d, n) } else { best }).0
}

/// One record: its cells and the line it starts on.
struct Record {
    cells: Vec<String>,
    line: usize,
    /// Whether any cell was quoted: `""` alone on a line is a record with one empty cell.
    quoted: bool,
}

fn records(text: &str, delim: char) -> Result<Vec<Record>, TableError> {
    let mut out = Vec::new();
    let mut cells = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut any_quote = false;
    let mut line = 1;
    let mut start = 1;
    let mut quote_line = 1;
    let mut chars = text.chars().peekable();
    let push_cell = |cells: &mut Vec<String>, cur: &mut String, line: usize| {
        if cur.len() > MAX_CELL {
            return Err(TableError::CellTooLarge { line, max: MAX_CELL });
        }
        cells.push(std::mem::take(cur));
        Ok(())
    };
    while let Some(c) = chars.next() {
        if cur.len() > MAX_CELL {
            return Err(TableError::CellTooLarge { line: start, max: MAX_CELL });
        }
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                cur.push('"');
                chars.next();
            }
            '"' => {
                if !quoted {
                    quote_line = line;
                }
                quoted = !quoted;
                any_quote = true;
            }
            c if c == delim && !quoted => push_cell(&mut cells, &mut cur, start)?,
            '\r' | '\n' if !quoted => {
                if c == '\r' && chars.peek() == Some(&'\n') {
                    chars.next();
                }
                push_cell(&mut cells, &mut cur, start)?;
                out.push(Record { cells: std::mem::take(&mut cells), line: start, quoted: std::mem::take(&mut any_quote) });
                line += 1;
                start = line;
                if out.len() > MAX_ROWS + 1 {
                    return Err(TableError::TooManyRows { max: MAX_ROWS });
                }
            }
            c => {
                if c == '\n' || (c == '\r' && chars.peek() != Some(&'\n')) {
                    line += 1;
                }
                cur.push(c);
            }
        }
    }
    if quoted {
        return Err(TableError::UnclosedQuote { line: quote_line });
    }
    push_cell(&mut cells, &mut cur, start)?;
    out.push(Record { cells, line: start, quoted: any_quote });
    // Blank lines are not records.
    out.retain(|r| r.quoted || r.cells.iter().any(|c| !c.trim().is_empty()));
    Ok(out)
}

fn parse(text: &str, delim: char) -> Result<Table, TableError> {
    let mut recs = records(text, delim)?.into_iter();
    let head = recs.next().ok_or(TableError::Empty)?;
    let mut columns: Vec<String> = head.cells.iter().map(|c| c.trim().to_string()).collect();
    // Trailing empty header cells (a spreadsheet's unused columns) are not columns.
    while columns.len() > 1 && columns.last().is_some_and(String::is_empty) {
        columns.pop();
    }
    if columns.len() > MAX_COLUMNS {
        return Err(TableError::TooManyColumns { max: MAX_COLUMNS });
    }
    for (i, c) in columns.iter().enumerate() {
        if c.is_empty() {
            return Err(TableError::EmptyColumn { index: i + 1 });
        }
        if columns[..i].iter().any(|p| p.to_lowercase() == c.to_lowercase()) {
            return Err(TableError::DuplicateColumn { name: c.clone() });
        }
    }
    let mut rows = Vec::new();
    for r in recs {
        let mut cells: Vec<String> = r.cells.into_iter().map(|c| c.trim().to_string()).collect();
        while cells.len() > columns.len() && cells.last().is_some_and(String::is_empty) {
            cells.pop();
        }
        if cells.len() != columns.len() {
            return Err(TableError::Ragged { line: r.line, expected: columns.len(), found: cells.len() });
        }
        rows.push(cells);
        if rows.len() > MAX_ROWS {
            return Err(TableError::TooManyRows { max: MAX_ROWS });
        }
    }
    if rows.is_empty() {
        return Err(TableError::NoRows);
    }
    Ok(Table { columns, rows })
}
