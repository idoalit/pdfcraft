//! The SMTP client against a scripted server on this computer: what reaches the server, what is
//! refused before connecting, and that the password never shows.

use pdfcraft_mailmerge::{Mailer, SendError};
use pdfcraft_smtp::{Password, Security, SmtpConfig, SmtpMailer, check};
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

const SECRET: &str = "correct-horse-battery";

/// What the server saw on one connection.
#[derive(Debug, Default)]
struct Seen {
    from: Vec<String>,
    to: Vec<String>,
    data: Vec<String>,
    auth: Vec<String>,
}

/// A one-thread SMTP server on 127.0.0.1 that takes `connections` connections, advertises
/// `AUTH PLAIN` when `auth` is set and refuses every sign-in.
fn server(connections: usize, auth: bool) -> (u16, mpsc::Receiver<Seen>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        for _ in 0..connections {
            let Ok((stream, _)) = listener.accept() else { return };
            let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
            if tx.send(session(stream, auth)).is_err() {
                return;
            }
        }
    });
    (port, rx)
}

fn session(stream: TcpStream, auth: bool) -> Seen {
    let mut seen = Seen::default();
    let Ok(read) = stream.try_clone() else { return seen };
    let mut lines = BufReader::new(read);
    let mut out = stream;
    let mut say = |s: &str| {
        let _ = out.write_all(s.as_bytes());
        let _ = out.flush();
    };
    say("220 test ready\r\n");
    let mut line = String::new();
    loop {
        line.clear();
        if lines.read_line(&mut line).unwrap_or(0) == 0 {
            return seen;
        }
        let cmd = line.trim_end().to_string();
        let upper = cmd.to_ascii_uppercase();
        if upper.starts_with("EHLO") {
            say(if auth { "250-test\r\n250 AUTH PLAIN\r\n" } else { "250 test\r\n" });
        } else if upper.starts_with("AUTH") {
            seen.auth.push(cmd);
            say("535 5.7.8 authentication failed\r\n");
        } else if upper.starts_with("MAIL FROM:") {
            seen.from.push(cmd[10..].to_string());
            say("250 ok\r\n");
        } else if upper.starts_with("RCPT TO:") {
            seen.to.push(cmd[8..].to_string());
            say("250 ok\r\n");
        } else if upper == "DATA" {
            say("354 go on\r\n");
            let mut body = String::new();
            loop {
                line.clear();
                if lines.read_line(&mut line).unwrap_or(0) == 0 {
                    return seen;
                }
                if line == ".\r\n" {
                    break;
                }
                body.push_str(&line);
            }
            seen.data.push(body);
            say("250 queued\r\n");
        } else if upper == "QUIT" {
            say("221 bye\r\n");
            return seen;
        } else {
            say("250 ok\r\n");
        }
    }
}

fn local(port: u16) -> SmtpConfig {
    SmtpConfig {
        host: "127.0.0.1".into(),
        port,
        security: Security::None,
        from_address: "sender@example.test".into(),
        timeout_secs: 10,
        ..SmtpConfig::default()
    }
}

#[test]
fn every_message_reaches_the_server_with_its_envelope_and_bytes() {
    let (port, rx) = server(2, false);
    let mut mailer = SmtpMailer::new(&local(port), None).expect("loopback without sign-in is allowed");
    for to in ["a@example.test", "b@example.test"] {
        let message = format!("Subject: hello {to}\r\n\r\nBody for {to}\r\n");
        mailer.send("sender@example.test", to, message.as_bytes()).expect("sent");
    }
    let seen: Vec<Seen> = rx.iter().take(2).collect();
    for (s, to) in seen.iter().zip(["a@example.test", "b@example.test"]) {
        assert!(s.from.iter().any(|f| f.contains("sender@example.test")), "{s:?}");
        assert!(s.to.iter().any(|t| t.contains(to)), "{s:?}");
        assert!(s.data.iter().any(|d| d.contains(&format!("Body for {to}"))), "{s:?}");
    }
}

#[test]
fn a_refused_sign_in_is_an_auth_error_that_never_shows_the_password() {
    let (port, rx) = server(1, true);
    let config = SmtpConfig { username: "user@example.test".into(), ..local(port) };
    let password = Password::new(SECRET);
    let mailer = SmtpMailer::new(&config, Some(&password)).expect("built");
    let err = mailer.test().expect_err("the server refuses every sign-in");
    assert!(matches!(err, SendError::Auth(_)), "{err:?}");
    let shown = format!("{err} {err:?} {password:?} {config:?}");
    assert!(!shown.contains(SECRET), "{shown}");
    // The password did go to the server, and only there.
    let seen = rx.recv_timeout(Duration::from_secs(10)).expect("a connection");
    assert!(!seen.auth.is_empty());
}

#[test]
fn nothing_unencrypted_goes_to_another_computer() {
    let remote = SmtpConfig { host: "mail.example.test".into(), ..local(25) };
    assert!(matches!(check(&remote, None), Err(SendError::Tls(_))));
    let password = Password::new(SECRET);
    let signing_in = SmtpConfig { username: "user".into(), ..remote };
    let err = SmtpMailer::new(&signing_in, Some(&password)).err().expect("refused before connecting");
    assert!(matches!(err, SendError::Tls(_)), "{err:?}");
    assert!(!format!("{err} {err:?}").contains(SECRET));
    // The same server on this computer is fine.
    assert!(check(&SmtpConfig { host: "localhost".into(), ..signing_in }, Some(&password)).is_ok());
}

#[test]
fn a_user_name_without_a_password_is_refused() {
    let config = SmtpConfig { username: "user".into(), security: Security::StartTls, host: "mail.example.test".into(), ..local(587) };
    assert!(matches!(check(&config, None), Err(SendError::Auth(_))));
    assert!(matches!(check(&config, Some(&Password::new(""))), Err(SendError::Auth(_))));
    assert!(check(&config, Some(&Password::new(SECRET))).is_ok());
}
