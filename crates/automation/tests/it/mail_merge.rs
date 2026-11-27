//! Mail merge tools end to end: preview, generate one file per row, and send through a host
//! mailer or to .eml files.

use std::sync::{Arc, Mutex};

use pdfcraft_automation::{Automation, Content, MailHost, ToolError};
use pdfcraft_engine::Session;
use pdfcraft_engine::mailmerge::data::{Mailbox, Mailer, SendError};
use serde_json::{Value, json};

fn tool(a: &mut Automation, name: &str, args: Value) -> Result<Value, ToolError> {
    match a.call(name, &args)?.remove(0) {
        Content::Json(v) => Ok(v),
        other => panic!("expected JSON: {other:?}"),
    }
}

/// A folder with a one-page template, a three-row table (one name the standard fonts can't
/// draw) and a setup that shows the name.
fn folder() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let s = Session::new();
    std::fs::write(dir.path().join("sertifikat.pdf"), &*s.create_blank(842.0, 595.0, 1).unwrap()).unwrap();
    std::fs::write(dir.path().join("peserta.csv"), "nama;email\nAni Wijaya;ani@example.org\nTrần Thị;tran@example.org\nBudi;budi@example.org\n")
        .unwrap();
    let setup = json!({
        "format": "pdfcraft-mail-merge", "version": 1, "data": "peserta.csv",
        "fields": [{ "page": 1, "rect": [100, 250, 740, 290], "text": "Diberikan kepada {nama}" }],
        "output": { "file_name": "Sertifikat {nama}" },
        "email": { "recipient_column": "email", "subject": "Sertifikat {nama}", "body": "Halo {nama}" }
    });
    std::fs::write(dir.path().join("sertifikat.mailmerge.json"), serde_json::to_vec(&setup).unwrap()).unwrap();
    std::fs::create_dir(dir.path().join("out")).unwrap();
    dir
}

fn open(dir: &tempfile::TempDir) -> (Automation, i64) {
    let mut a = Automation::new().with_root(dir.path()).unwrap();
    let doc = tool(&mut a, "doc_open", json!({ "path": "sertifikat.pdf" })).unwrap()["doc"].as_i64().unwrap();
    (a, doc)
}

fn files(dir: &std::path::Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    v.sort();
    v
}

#[test]
fn preview_shows_the_row_and_flags_names_that_cannot_be_drawn() {
    let dir = folder();
    let (mut a, doc) = open(&dir);
    let p = tool(&mut a, "merge_preview", json!({ "doc": doc, "setup": "sertifikat.mailmerge.json", "row": 1, "check_all": true })).unwrap();
    assert_eq!(p["values"]["nama"], "Ani Wijaya");
    assert_eq!(p["email"]["subject"], "Sertifikat Ani Wijaya");
    assert_eq!(p["blocked_rows"].as_array().unwrap().iter().map(|r| r["row"].as_u64().unwrap()).collect::<Vec<_>>(), [2]);
}

#[test]
fn generate_writes_one_file_per_good_row_and_reports_the_rest() {
    let dir = folder();
    let (mut a, doc) = open(&dir);
    let r = tool(&mut a, "merge_generate", json!({ "doc": doc, "setup": "sertifikat.mailmerge.json", "out_dir": "out" })).unwrap();
    assert_eq!((r["completed"].as_u64(), r["failed"].as_u64()), (Some(2), Some(1)));
    assert_eq!(files(&dir.path().join("out")), ["Sertifikat Ani Wijaya.pdf", "Sertifikat Budi.pdf"]);
    // The open template is not changed by a run.
    let template = a.session().get(pdfcraft_engine::DocId(doc as u64)).unwrap();
    assert!(template.can_undo().is_none() && template.added().is_empty());
}

#[test]
fn an_existing_output_refuses_the_whole_run_and_dry_run_writes_nothing() {
    let dir = folder();
    let (mut a, doc) = open(&dir);
    let dry = tool(&mut a, "merge_generate", json!({ "doc": doc, "setup": "sertifikat.mailmerge.json", "out_dir": "out", "dry_run": true })).unwrap();
    assert_eq!(dry["rows"], 3);
    assert!(files(&dir.path().join("out")).is_empty());
    std::fs::write(dir.path().join("out/Sertifikat Budi.pdf"), b"mine").unwrap();
    let err = tool(&mut a, "merge_generate", json!({ "doc": doc, "setup": "sertifikat.mailmerge.json", "out_dir": "out" }));
    assert!(err.is_err());
    assert_eq!(files(&dir.path().join("out")), ["Sertifikat Budi.pdf"]);
    assert_eq!(std::fs::read(dir.path().join("out/Sertifikat Budi.pdf")).unwrap(), b"mine");
}

#[test]
fn send_without_a_configured_mailer_refuses_and_eml_dir_works_offline() {
    let dir = folder();
    let (mut a, doc) = open(&dir);
    let refused = tool(&mut a, "merge_send", json!({ "doc": doc, "setup": "sertifikat.mailmerge.json" }));
    assert!(refused.unwrap_err().to_string().contains("not configured"));
    let r = tool(
        &mut a,
        "merge_send",
        json!({ "doc": doc, "setup": "sertifikat.mailmerge.json", "eml_dir": "out", "from": "panitia@example.org", "delay_ms": 0 }),
    )
    .unwrap();
    assert_eq!(r["sent"], 0);
    assert_eq!(r["written_messages"], 2);
    let eml = files(&dir.path().join("out"));
    assert_eq!(eml.len(), 2);
    assert!(eml.iter().all(|f| f.ends_with(".eml")));
}

#[derive(Clone, Default)]
struct Outbox(Arc<Mutex<Vec<String>>>);

impl Mailer for Outbox {
    fn send(&mut self, _from: &str, to: &str, _message: &[u8]) -> Result<(), SendError> {
        if to.starts_with("budi") {
            return Err(SendError::Rejected { permanent: true, reply: "550 mailbox unavailable".into() });
        }
        self.0.lock().unwrap().push(to.into());
        Ok(())
    }
}

#[test]
fn send_reports_a_refused_message_as_failed_not_sent() {
    let dir = folder();
    let outbox = Outbox::default();
    let host_box = outbox.clone();
    let mut a = Automation::new().with_root(dir.path()).unwrap().with_mailer(MailHost {
        from: Mailbox::new("Panitia", "panitia@example.org"),
        server: "smtp.example.org:587".into(),
        connect: Box::new(move || Ok(Box::new(host_box.clone()) as Box<dyn Mailer>)),
    });
    let doc = tool(&mut a, "doc_open", json!({ "path": "sertifikat.pdf" })).unwrap()["doc"].as_i64().unwrap();
    let r = tool(&mut a, "merge_send", json!({ "doc": doc, "setup": "sertifikat.mailmerge.json", "delay_ms": 0 })).unwrap();
    assert_eq!((r["sent"].as_u64(), r["failed"].as_u64()), (Some(1), Some(2)));
    assert_eq!(*outbox.0.lock().unwrap(), ["ani@example.org"]);
    assert!(r["files"].as_array().unwrap().iter().any(|f| f["stage"] == "send"));
}
