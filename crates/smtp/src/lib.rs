//! Sending mail merge messages through an SMTP server (submission on 587 with STARTTLS, or TLS
//! from the start on 465), as a [`Mailer`]. Certificates are checked against the system's trust
//! store; there is no switch to skip that. A password goes only to the configured server and never
//! into an error, a log or `Debug` output.
//!
//! This is the only crate in the workspace that opens mail connections. The engine and the
//! automation tools take a [`Mailer`] from the host (`pdfcraft-cli`, the app) and stay offline.

use pdfcraft_mailmerge::{Mailer, SendError};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

/// How the connection is secured.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Security {
    /// Plain connection upgraded with STARTTLS before signing in (port 587). Refused when the
    /// server doesn't offer it.
    #[default]
    StartTls,
    /// TLS from the start (port 465).
    Tls,
    /// No encryption: only for a server on this computer (a local relay or a test server).
    None,
}

impl Security {
    /// The usual port for this security.
    pub fn default_port(self) -> u16 {
        match self {
            Security::StartTls => 587,
            Security::Tls => 465,
            Security::None => 25,
        }
    }
}

/// Where and as whom to send. Holds no password.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct SmtpConfig {
    pub host: String,
    pub port: u16,
    pub security: Security,
    /// The sign-in name; empty to send without signing in.
    pub username: String,
    pub from_name: String,
    pub from_address: String,
    /// The name this computer gives the server (EHLO); empty for the default.
    pub helo: String,
    /// Seconds to wait for the server.
    pub timeout_secs: u64,
}

impl Default for SmtpConfig {
    fn default() -> Self {
        Self {
            host: String::new(),
            port: Security::StartTls.default_port(),
            security: Security::StartTls,
            username: String::new(),
            from_name: String::new(),
            from_address: String::new(),
            helo: String::new(),
            timeout_secs: 30,
        }
    }
}

/// A sign-in password, wiped from memory when dropped and never shown.
#[derive(Clone)]
pub struct Password(Zeroizing<String>);

impl Password {
    pub fn new(s: impl Into<String>) -> Self {
        Self(Zeroizing::new(s.into()))
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl std::fmt::Debug for Password {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Password(…)")
    }
}

/// Why a configuration can't be used, before any connection.
pub fn check(config: &SmtpConfig, password: Option<&Password>) -> Result<(), SendError> {
    let host = config.host.trim();
    if host.is_empty() || host.contains(|c: char| c.is_whitespace() || c == '/' || c == '@') {
        return Err(SendError::Other("the mail server name is not valid".into()));
    }
    if config.port == 0 {
        return Err(SendError::Other("the port must be from 1 to 65535".into()));
    }
    if !pdfcraft_mailmerge::plausible_address(config.from_address.trim()) {
        return Err(SendError::Other(format!("the sender address \"{}\" is not valid", config.from_address.trim())));
    }
    let signs_in = !config.username.trim().is_empty() || password.is_some_and(|p| !p.is_empty());
    if config.security == Security::None && !is_loopback(host) {
        return Err(SendError::Tls(if signs_in {
            "a password is never sent without encryption; choose STARTTLS or TLS".into()
        } else {
            "an unencrypted connection is only allowed to a server on this computer; choose STARTTLS or TLS".into()
        }));
    }
    if !config.username.trim().is_empty() && password.is_none_or(Password::is_empty) {
        return Err(SendError::Auth("a password is needed for this user name".into()));
    }
    Ok(())
}

/// Whether `host` names this computer.
fn is_loopback(host: &str) -> bool {
    let h = host.trim_start_matches('[').trim_end_matches(']');
    h.eq_ignore_ascii_case("localhost") || h.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// `config.host:port`, for messages.
pub fn describe(config: &SmtpConfig) -> String {
    format!("{}:{}", config.host.trim(), config.port)
}

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use super::{Password, Security, SmtpConfig, check, is_loopback};
    use lettre::Transport as _;
    use lettre::transport::smtp::SmtpTransport;
    use lettre::transport::smtp::authentication::Credentials;
    use lettre::transport::smtp::client::{Tls, TlsParameters};
    use lettre::transport::smtp::extension::ClientId;
    use pdfcraft_mailmerge::{Mailer, SendError};

    /// An SMTP connection used for one run's messages.
    pub struct SmtpMailer {
        transport: SmtpTransport,
    }

    fn classify(e: &lettre::transport::smtp::Error) -> SendError {
        // lettre's own message names the server's reply or the failure; it never holds the password.
        let text = e.to_string();
        if e.is_tls() {
            SendError::Tls(text)
        } else if e.is_permanent() || e.is_transient() {
            let code = e.status().map(|c| c.to_string());
            match code.as_deref() {
                Some(c) if c.starts_with("53") => SendError::Auth(text),
                _ => SendError::Rejected { permanent: e.is_permanent(), reply: text },
            }
        } else if e.is_timeout() || e.is_client() {
            SendError::Connect(text)
        } else {
            SendError::Other(text)
        }
    }

    impl SmtpMailer {
        /// A mailer for `config`, signing in with `password` when it has a user name. Nothing is
        /// sent and no connection is opened until the first message (or [`SmtpMailer::test`]).
        pub fn new(config: &SmtpConfig, password: Option<&Password>) -> Result<Self, SendError> {
            check(config, password)?;
            let host = config.host.trim().to_string();
            let tls = || TlsParameters::new(host.clone()).map_err(|e| SendError::Tls(e.to_string()));
            let mode = match config.security {
                Security::StartTls => Tls::Required(tls()?),
                Security::Tls => Tls::Wrapper(tls()?),
                Security::None if is_loopback(&host) => Tls::None,
                Security::None => return Err(SendError::Tls("an unencrypted connection is only allowed to this computer".into())),
            };
            let mut builder = SmtpTransport::builder_dangerous(host.as_str())
                .port(config.port)
                .tls(mode)
                .timeout(Some(std::time::Duration::from_secs(config.timeout_secs.clamp(5, 300))));
            if !config.helo.trim().is_empty() {
                builder = builder.hello_name(ClientId::Domain(config.helo.trim().to_string()));
            }
            if let (false, Some(p)) = (config.username.trim().is_empty(), password) {
                builder = builder.credentials(Credentials::new(config.username.trim().to_string(), p.0.to_string()));
            }
            Ok(Self { transport: builder.build() })
        }

        /// Connect, secure the connection and sign in, without sending anything.
        pub fn test(&self) -> Result<(), SendError> {
            match self.transport.test_connection() {
                Ok(true) => Ok(()),
                Ok(false) => Err(SendError::Connect("the server did not answer".into())),
                Err(e) => Err(classify(&e)),
            }
        }
    }

    impl Mailer for SmtpMailer {
        fn send(&mut self, from: &str, to: &str, message: &[u8]) -> Result<(), SendError> {
            let addr = |a: &str| a.parse::<lettre::Address>().map_err(|e| SendError::Rejected { permanent: true, reply: format!("{a}: {e}") });
            let envelope = lettre::address::Envelope::new(Some(addr(from)?), vec![addr(to)?]).map_err(|e| SendError::Other(e.to_string()))?;
            self.transport.send_raw(&envelope, message).map(|_| ()).map_err(|e| classify(&e))
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub use native::SmtpMailer;

/// On the web there is no SMTP: every call says so.
#[cfg(target_arch = "wasm32")]
pub struct SmtpMailer;

#[cfg(target_arch = "wasm32")]
impl SmtpMailer {
    pub fn new(_: &SmtpConfig, _: Option<&Password>) -> Result<Self, SendError> {
        Err(SendError::Unsupported)
    }

    pub fn test(&self) -> Result<(), SendError> {
        Err(SendError::Unsupported)
    }
}

#[cfg(target_arch = "wasm32")]
impl Mailer for SmtpMailer {
    fn send(&mut self, _: &str, _: &str, _: &[u8]) -> Result<(), SendError> {
        Err(SendError::Unsupported)
    }
}

/// A [`Mailer`] for `config` as a boxed trait object, for hosts that keep one.
pub fn mailer(config: &SmtpConfig, password: Option<&Password>) -> Result<Box<dyn Mailer>, SendError> {
    Ok(Box::new(SmtpMailer::new(config, password)?))
}
