//! What sends a composed message. This crate has no network code: the SMTP client lives in
//! `pdfcraft-smtp`, and tests use their own [`Mailer`].

use thiserror::Error;

/// Why a message was not sent. No variant carries a password.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum SendError {
    #[error("could not reach the mail server: {0}")]
    Connect(String),
    #[error("secure connection failed: {0}")]
    Tls(String),
    #[error("the mail server refused the sign-in: {0}")]
    Auth(String),
    /// The server refused the message; `permanent` when it said not to try again (5xx).
    #[error("the mail server refused the message: {reply}")]
    Rejected { permanent: bool, reply: String },
    #[error("sending email is not available here")]
    Unsupported,
    #[error("{0}")]
    Other(String),
}

/// Sends composed messages ([`crate::mime::compose`]) one at a time.
pub trait Mailer: Send {
    /// Send `message` from `from` to `to` (bare addresses, the SMTP envelope).
    fn send(&mut self, from: &str, to: &str, message: &[u8]) -> Result<(), SendError>;
}

/// Whether `address` looks like `name@domain.tld`: one `@`, no spaces or angle brackets, a dot in
/// the domain. The mail server makes the final decision.
pub fn plausible_address(address: &str) -> bool {
    let Some((local, domain)) = address.split_once('@') else { return false };
    let ok = |s: &str| !s.is_empty() && s.chars().all(|c| !c.is_whitespace() && !c.is_control() && !"<>()[]\\,;:\"@".contains(c));
    ok(local)
        && ok(domain)
        && address.len() <= 254
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
        && !domain.contains("..")
}
