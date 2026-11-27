//! Email messages (RFC 5322) with a plain-text body and an optional attachment (RFC 2045–2047,
//! RFC 2231), ready for an SMTP server. Every header value is one line: line breaks and other
//! control characters in it become spaces, so a row value cannot add a header.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;

/// A message's Date header time.
pub type Date = chrono::DateTime<chrono::FixedOffset>;

/// `secs` after the Unix epoch, `offset` seconds east of UTC (UTC when out of range).
pub fn date_at(secs: i64, offset: i32) -> Date {
    let utc = chrono::DateTime::from_timestamp(secs, 0).unwrap_or_default();
    match chrono::FixedOffset::east_opt(offset) {
        Some(tz) => utc.with_timezone(&tz),
        None => utc.fixed_offset(),
    }
}

/// One person: an optional display name and an address.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mailbox {
    pub name: String,
    pub address: String,
}

impl Mailbox {
    pub fn new(name: impl Into<String>, address: impl Into<String>) -> Self {
        Self { name: name.into(), address: address.into() }
    }
}

/// A file attached to a message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attachment {
    pub name: String,
    pub content_type: String,
    pub bytes: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    pub from: Mailbox,
    pub to: Mailbox,
    pub subject: String,
    pub body: String,
    pub attachment: Option<Attachment>,
}

/// `s` as one header line: control characters become spaces.
fn one_line(s: &str) -> String {
    s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect()
}

/// `s` as RFC 2047 encoded words when it is not plain printable ASCII, folded so no line of the
/// header passes 78 characters.
fn encode_words(s: &str) -> String {
    let s = one_line(s);
    if s.chars().all(|c| c.is_ascii() && !c.is_ascii_control()) && s.len() <= 900 {
        return s;
    }
    // Each word carries at most 45 bytes of UTF-8 (60 base64 characters), split at characters.
    let mut words = Vec::new();
    let mut chunk = String::new();
    for c in s.chars() {
        if chunk.len() + c.len_utf8() > 45 {
            words.push(format!("=?UTF-8?B?{}?=", STANDARD.encode(chunk.as_bytes())));
            chunk.clear();
        }
        chunk.push(c);
    }
    if !chunk.is_empty() {
        words.push(format!("=?UTF-8?B?{}?=", STANDARD.encode(chunk.as_bytes())));
    }
    words.join("\r\n ")
}

/// A mailbox for a header: `"Name" <address>` or `<address>`.
fn mailbox(m: &Mailbox) -> String {
    let address = one_line(&m.address).replace(['<', '>', ' '], "");
    let name = one_line(&m.name);
    if name.trim().is_empty() {
        return format!("<{address}>");
    }
    if name.chars().all(|c| c.is_ascii() && !c.is_ascii_control()) {
        let quoted = name.replace('\\', "\\\\").replace('"', "\\\"");
        format!("\"{quoted}\" <{address}>")
    } else {
        format!("{} <{address}>", encode_words(&name))
    }
}

/// RFC 2231 `filename*` (UTF-8, percent-encoded) plus a plain `filename` for older readers.
fn file_name_params(name: &str) -> String {
    let name = one_line(name);
    let ascii: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || " .-_()".contains(c) { c } else { '_' }).collect();
    let mut pct = String::new();
    for b in name.bytes() {
        if b.is_ascii_alphanumeric() || b"-._".contains(&b) {
            pct.push(b as char);
        } else {
            pct.push_str(&format!("%{b:02X}"));
        }
    }
    format!("filename=\"{ascii}\";\r\n filename*=UTF-8''{pct}")
}

/// Base64 in lines of 76 characters.
fn base64_lines(bytes: &[u8]) -> String {
    let b = STANDARD.encode(bytes);
    let mut out = String::with_capacity(b.len() + b.len() / 76 * 2 + 2);
    for chunk in b.as_bytes().chunks(76) {
        out.push_str(std::str::from_utf8(chunk).unwrap_or_default());
        out.push_str("\r\n");
    }
    out
}

/// The domain of `address`, for the Message-ID; `localhost` when it has none.
fn domain(address: &str) -> &str {
    address.rsplit_once('@').map(|(_, d)| d).filter(|d| !d.is_empty()).unwrap_or("localhost")
}

/// `message` as the bytes an SMTP server takes (CRLF line ends). `date` is the Date header's time;
/// `unique` makes the Message-ID and the part boundary (any text, such as a time and a row number).
pub fn compose(message: &Message, date: Date, unique: &str) -> Vec<u8> {
    let token: String = unique.chars().filter(|c| c.is_ascii_alphanumeric()).take(40).collect();
    let boundary = format!("=_pdfcraft_{token}_part");
    let mut h = String::new();
    h.push_str(&format!("Date: {}\r\n", date.to_rfc2822()));
    h.push_str(&format!("From: {}\r\n", mailbox(&message.from)));
    h.push_str(&format!("To: {}\r\n", mailbox(&message.to)));
    h.push_str(&format!("Subject: {}\r\n", encode_words(&message.subject)));
    h.push_str(&format!("Message-ID: <{token}.pdfcraft@{}>\r\n", one_line(domain(&message.from.address)).replace(['<', '>', ' '], "")));
    h.push_str("MIME-Version: 1.0\r\n");
    let body = base64_lines(message.body.replace("\r\n", "\n").replace('\n', "\r\n").as_bytes());
    match &message.attachment {
        None => {
            h.push_str("Content-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: base64\r\n\r\n");
            h.push_str(&body);
        }
        Some(a) => {
            h.push_str(&format!("Content-Type: multipart/mixed;\r\n boundary=\"{boundary}\"\r\n\r\n"));
            h.push_str("This is a message in MIME format.\r\n");
            h.push_str(&format!("--{boundary}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: base64\r\n\r\n"));
            h.push_str(&body);
            let ct: String = one_line(&a.content_type).chars().filter(|c| c.is_ascii_graphic()).collect();
            h.push_str(&format!(
                "--{boundary}\r\nContent-Type: {ct}\r\nContent-Transfer-Encoding: base64\r\nContent-Disposition: attachment;\r\n {}\r\n\r\n",
                file_name_params(&a.name)
            ));
            h.push_str(&base64_lines(&a.bytes));
            h.push_str(&format!("--{boundary}--\r\n"));
        }
    }
    h.into_bytes()
}
