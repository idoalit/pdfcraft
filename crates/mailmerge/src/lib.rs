//! Mail merge without PDFs: read a recipient table, fill `{column}` placeholders, keep a merge
//! setup, name output files safely and compose email. The engine turns a setup and a row into a
//! PDF (`pdfcraft_engine::mailmerge`); `pdfcraft-smtp` sends the messages.

pub mod file_name;
pub mod mailer;
pub mod mime;
pub mod placeholder;
pub mod table;
pub mod template;

pub use file_name::{Unique, sanitize};
pub use mailer::{Mailer, SendError, plausible_address};
pub use mime::{Attachment, Date, Mailbox, Message, compose, date_at};
pub use placeholder::{Pattern, PlaceholderError};
pub use table::{Table, TableError, find_column, read};
pub use template::{
    Align, EmailSpec, Family, Fingerprint, Fit, MergeField, MergeSetup, OutputSpec, ROW_COLUMN, SIDECAR_SUFFIX, SetupError, TextStyle,
    with_row_column, with_row_value,
};

/// Rows chosen by a range list such as `1-5,8` (counting from 1, inclusive), as 0-based indices
/// below `count`, in order and each once. An empty list means every row.
pub fn parse_rows(list: &str, count: usize) -> Result<Vec<usize>, String> {
    let list = list.trim();
    if list.is_empty() || list.eq_ignore_ascii_case("all") {
        return Ok((0..count).collect());
    }
    let mut picked = vec![false; count];
    for part in list.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let num = |s: &str| s.trim().parse::<usize>().map_err(|_| format!("\"{part}\" is not a row number or range"));
        let (a, b) = match part.split_once('-') {
            Some((a, b)) => (num(a)?, if b.trim().is_empty() { count } else { num(b)? }),
            None => {
                let n = num(part)?;
                (n, n)
            }
        };
        if a == 0 || b < a || b > count {
            return Err(format!("rows {part} are not within 1-{count}"));
        }
        for p in &mut picked[a - 1..b] {
            *p = true;
        }
    }
    Ok(picked.iter().enumerate().filter(|(_, p)| **p).map(|(i, _)| i).collect())
}
