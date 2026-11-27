use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use pdfcraft_mailmerge::{Attachment, Mailbox, Message, compose};

fn message(subject: &str, to_name: &str) -> Message {
    Message {
        from: Mailbox::new("Panitia Seminar", "panitia@example.org"),
        to: Mailbox::new(to_name, "ani@example.org"),
        subject: subject.into(),
        body: "Halo,\nterlampir sertifikat Anda.\n".into(),
        attachment: Some(Attachment {
            name: "Sertifikat Ani – 2026.pdf".into(), content_type: "application/pdf".into(), bytes: (0..=255).collect()
        }),
    }
}

fn date() -> chrono::DateTime<chrono::FixedOffset> {
    chrono::DateTime::parse_from_rfc3339("2026-11-27T09:00:00+07:00").unwrap()
}

fn headers(raw: &str) -> Vec<&str> {
    raw.split("\r\n\r\n").next().unwrap().split("\r\n").collect()
}

#[test]
fn every_line_is_ascii_crlf_and_short() {
    let raw = String::from_utf8(compose(&message("Sertifikat untuk Ani Wijayakusuma — terima kasih 🎉", "Ani Ñ"), date(), "t1")).unwrap();
    assert!(raw.is_ascii());
    assert!(!raw.replace("\r\n", "").contains(['\r', '\n']));
    assert!(raw.split("\r\n").all(|l| l.len() <= 998));
}

#[test]
fn a_line_break_in_a_value_adds_no_header() {
    let raw = String::from_utf8(compose(&message("Hi\r\nBcc: victim@example.net", "Ani\nCc: x@y.z"), date(), "t2")).unwrap();
    let names: Vec<&str> = headers(&raw).iter().filter(|l| !l.starts_with(' ')).filter_map(|l| l.split(':').next()).collect();
    assert!(!names.iter().any(|n| n.eq_ignore_ascii_case("bcc") || n.eq_ignore_ascii_case("cc")));
}

#[test]
fn the_attachment_decodes_to_the_same_bytes() {
    let m = message("Sertifikat", "Ani");
    let raw = String::from_utf8(compose(&m, date(), "t3")).unwrap();
    let part = raw.split("Content-Disposition: attachment").nth(1).unwrap();
    let b64: String = part.split("\r\n\r\n").nth(1).unwrap().split("--").next().unwrap().replace("\r\n", "");
    assert_eq!(STANDARD.decode(b64).unwrap(), m.attachment.unwrap().bytes);
}
