//! `{column}` placeholders in field text, file names and email text. `{{` and `}}` stand for a
//! literal brace. A value is put in once and never read for placeholders itself, so a cell that
//! holds `{x}` shows `{x}`.

use thiserror::Error;

use crate::table::find_column;

/// Why a pattern could not be read or matched to the columns. Positions count characters from 1.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum PlaceholderError {
    #[error("\"{{\" at character {at} is never closed with \"}}\"")]
    Unclosed { at: usize },
    #[error("\"}}\" at character {at} has no \"{{\"; write \"}}}}\" for a brace")]
    StrayClose { at: usize },
    #[error("\"{{}}\" at character {at} names no column")]
    EmptyName { at: usize },
    #[error("there is no column \"{name}\"")]
    UnknownColumn { name: String },
}

/// A piece of a pattern before it is matched to the columns.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Piece {
    Text(String),
    Column(String),
}

/// The pieces of `pattern`.
pub fn parse(pattern: &str) -> Result<Vec<Piece>, PlaceholderError> {
    let mut out = Vec::new();
    let mut text = String::new();
    let mut chars = pattern.chars().enumerate().peekable();
    while let Some((i, c)) = chars.next() {
        match c {
            '{' if chars.peek().is_some_and(|(_, n)| *n == '{') => {
                chars.next();
                text.push('{');
            }
            '}' if chars.peek().is_some_and(|(_, n)| *n == '}') => {
                chars.next();
                text.push('}');
            }
            '}' => return Err(PlaceholderError::StrayClose { at: i + 1 }),
            '{' => {
                let mut name = String::new();
                loop {
                    match chars.next() {
                        Some((_, '}')) => break,
                        Some((_, '{')) | None => return Err(PlaceholderError::Unclosed { at: i + 1 }),
                        Some((_, ch)) => name.push(ch),
                    }
                }
                let name = name.trim();
                if name.is_empty() {
                    return Err(PlaceholderError::EmptyName { at: i + 1 });
                }
                if !text.is_empty() {
                    out.push(Piece::Text(std::mem::take(&mut text)));
                }
                out.push(Piece::Column(name.to_string()));
            }
            c => text.push(c),
        }
    }
    if !text.is_empty() {
        out.push(Piece::Text(text));
    }
    Ok(out)
}

/// The column names `pattern` uses, in order, each once. Empty when it cannot be read.
pub fn names(pattern: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for p in parse(pattern).unwrap_or_default() {
        if let Piece::Column(n) = p
            && !out.contains(&n)
        {
            out.push(n);
        }
    }
    out
}

/// A pattern matched to a table's columns.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pattern {
    pieces: Vec<Resolved>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Resolved {
    Text(String),
    Column(usize),
}

impl Pattern {
    /// `pattern` matched to `columns` (see [`find_column`]); a name no column has is an error,
    /// never an empty value.
    pub fn compile(pattern: &str, columns: &[String]) -> Result<Self, PlaceholderError> {
        let pieces = parse(pattern)?
            .into_iter()
            .map(|p| match p {
                Piece::Text(t) => Ok(Resolved::Text(t)),
                Piece::Column(n) => find_column(columns, &n).map(Resolved::Column).ok_or(PlaceholderError::UnknownColumn { name: n }),
            })
            .collect::<Result<_, _>>()?;
        Ok(Self { pieces })
    }

    /// The column indices the pattern uses, in order (with repeats).
    pub fn columns(&self) -> impl Iterator<Item = usize> + '_ {
        self.pieces.iter().filter_map(|p| match p {
            Resolved::Column(c) => Some(*c),
            Resolved::Text(_) => None,
        })
    }

    /// The text for `row`. A cell missing from a short row counts as empty.
    pub fn render(&self, row: &[String]) -> String {
        let mut s = String::new();
        for p in &self.pieces {
            match p {
                Resolved::Text(t) => s.push_str(t),
                Resolved::Column(c) => s.push_str(row.get(*c).map(String::as_str).unwrap_or("")),
            }
        }
        s
    }

    /// [`Pattern::render`] on one line: line breaks and other control characters become spaces,
    /// so a value cannot start a new email header.
    pub fn render_line(&self, row: &[String]) -> String {
        self.render(row).chars().map(|c| if c.is_control() { ' ' } else { c }).collect()
    }
}
