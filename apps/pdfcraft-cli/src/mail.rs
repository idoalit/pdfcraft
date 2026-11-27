//! `--smtp-config FILE` for `run` and `mcp`: the mail server `merge_send` sends through. The file
//! is JSON (`host`, `port`, `security`, `username`, `from_name`, `from_address`, `helo`,
//! `timeout_secs`) and holds no password. The password comes from `PDFCRAFT_SMTP_PASSWORD` or from
//! `--smtp-password-file FILE`, which, like a control token file, must be readable by its owner
//! only. Neither is ever printed.

use std::path::Path;

use pdfcraft_engine::mailmerge::data::Mailbox;
use pdfcraft_smtp::{Password, SmtpConfig};

use super::options::flag;

/// The environment variable a password may come from.
const PASSWORD_ENV: &str = "PDFCRAFT_SMTP_PASSWORD";

/// The largest password file read, in bytes.
const MAX_PASSWORD_FILE: u64 = 4096;

/// A password file's first line, refused when others can read the file.
fn read_password_file(path: &Path) -> Result<Password, String> {
    let shown = path.display();
    let meta = std::fs::metadata(path).map_err(|e| format!("{shown}: {e}"))?;
    if !meta.is_file() {
        return Err(format!("{shown}: the password file is not a regular file"));
    }
    if meta.len() > MAX_PASSWORD_FILE {
        return Err(format!("{shown}: the password file is larger than {MAX_PASSWORD_FILE} bytes"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.mode() & 0o077 != 0 {
            return Err(format!("{shown}: the password file is readable by group or others; restrict it to its owner (chmod 600)"));
        }
    }
    #[cfg(windows)]
    let bytes = {
        use craft::platform::owner_only;
        let me = owner_only::current_user_sid().map_err(|e| format!("{shown}: {e}"))?;
        let (sddl, bytes) = owner_only::read_with_sddl(path, MAX_PASSWORD_FILE).map_err(|e| format!("{shown}: {e}"))?;
        if let Some(problem) = owner_only::foreign_access(&sddl, &me) {
            return Err(format!("{shown}: the password file can be reached by others: {problem}; restrict it to its owner"));
        }
        bytes
    };
    #[cfg(not(windows))]
    let bytes = std::fs::read(path).map_err(|e| format!("{shown}: {e}"))?;
    let text = zeroize::Zeroizing::new(String::from_utf8(bytes).map_err(|_| format!("{shown}: the password file is not UTF-8 text"))?);
    let line = text.lines().next().unwrap_or("").trim_end_matches('\r');
    Ok(Password::new(line))
}

/// The mail host `args` configure, if they name `--smtp-config`.
pub(crate) fn host(args: &[String]) -> Result<Option<pdfcraft_automation::MailHost>, String> {
    let Some(config_path) = flag(args, "--smtp-config") else {
        if flag(args, "--smtp-password-file").is_some() {
            return Err("--smtp-password-file needs --smtp-config".into());
        }
        return Ok(None);
    };
    let bytes = std::fs::read(config_path).map_err(|e| format!("--smtp-config {config_path}: {e}"))?;
    let config: SmtpConfig = serde_json::from_slice(&bytes).map_err(|e| format!("--smtp-config {config_path}: {e}"))?;
    let password = match (flag(args, "--smtp-password-file"), std::env::var(PASSWORD_ENV).ok().filter(|v| !v.is_empty())) {
        (Some(file), _) => Some(read_password_file(Path::new(file)).map_err(|e| format!("--smtp-password-file: {e}"))?),
        (None, Some(v)) => Some(Password::new(v)),
        (None, None) => None,
    };
    pdfcraft_smtp::check(&config, password.as_ref()).map_err(|e| format!("--smtp-config {config_path}: {e}"))?;
    let from = Mailbox::new(config.from_name.trim(), config.from_address.trim());
    let server = pdfcraft_smtp::describe(&config);
    Ok(Some(pdfcraft_automation::MailHost { from, server, connect: Box::new(move || pdfcraft_smtp::mailer(&config, password.as_ref())) }))
}
