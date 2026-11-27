//! Output file names made from row values: safe on Windows, macOS and Linux, and unique in one run.

use std::collections::HashSet;

/// The longest name kept, in bytes (every common file system allows 255).
pub const MAX_NAME: usize = 255;

const RESERVED: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8", "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5",
    "LPT6", "LPT7", "LPT8", "LPT9",
];

/// `name` as one file name: path separators, characters Windows refuses and control characters
/// become `_`; leading and trailing spaces and dots go; a Windows device name gets a leading `_`;
/// it is cut to [`MAX_NAME`] bytes keeping its extension. An empty result becomes `fallback`.
pub fn sanitize(name: &str, fallback: &str) -> String {
    let mut s: String =
        name.chars().map(|c| if c.is_control() || matches!(c, '/' | '\\' | '<' | '>' | ':' | '"' | '|' | '?' | '*') { '_' } else { c }).collect();
    s = s.trim_matches(|c: char| c.is_whitespace() || c == '.').to_string();
    // Runs of `_` and spaces left by replacements read as one.
    let mut collapsed = String::with_capacity(s.len());
    for c in s.chars() {
        if c == '_' && collapsed.ends_with('_') {
            continue;
        }
        collapsed.push(c);
    }
    s = collapsed;
    if s.is_empty() || s.chars().all(|c| c == '_') {
        s = fallback.to_string();
    }
    let stem = s.split('.').next().unwrap_or("").trim_end();
    if RESERVED.iter().any(|r| r.eq_ignore_ascii_case(stem)) {
        s.insert(0, '_');
    }
    shorten(&s)
}

/// `s` cut to [`MAX_NAME`] bytes at a character boundary, keeping a short extension.
fn shorten(s: &str) -> String {
    if s.len() <= MAX_NAME {
        return s.to_string();
    }
    let (stem, ext) = match s.rfind('.') {
        Some(i) if s.len() - i <= 16 && i > 0 => (&s[..i], &s[i..]),
        _ => (s, ""),
    };
    format!("{}{ext}", cut(stem, MAX_NAME - ext.len()))
}

/// `s` cut to at most `max` bytes at a character boundary, without trailing dots or spaces.
fn cut(s: &str, max: usize) -> &str {
    let mut end = max.min(s.len());
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].trim_end_matches(['.', ' '])
}

/// Names handed out in one run, so two rows never share a file: a repeat (ignoring case, as
/// Windows and macOS do) gets ` (2)`, ` (3)` and so on before its extension.
#[derive(Debug, Default)]
pub struct Unique {
    taken: HashSet<String>,
}

impl Unique {
    pub fn new() -> Self {
        Self::default()
    }

    /// `name`, or the first numbered form of it not handed out yet.
    pub fn claim(&mut self, name: &str) -> String {
        if self.taken.insert(name.to_lowercase()) {
            return name.to_string();
        }
        let (stem, ext) = match name.rfind('.') {
            Some(i) if i > 0 => (&name[..i], &name[i..]),
            _ => (name, ""),
        };
        let mut n: u64 = 2;
        loop {
            let suffix = format!(" ({n})");
            let candidate = format!("{}{suffix}{ext}", cut(stem, MAX_NAME.saturating_sub(suffix.len() + ext.len())));
            if self.taken.insert(candidate.to_lowercase()) {
                return candidate;
            }
            n = n.saturating_add(1);
        }
    }
}
