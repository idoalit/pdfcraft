//! Mail merge through the session: one PDF per row from a template that stays as it was.

use std::cell::RefCell;
use std::sync::Arc;
use std::time::Duration;

use pdfcraft_engine::mailmerge::data::{EmailSpec, Fit, Mailbox, Mailer, MergeField, MergeSetup, SendError, Table, TextStyle, parse_rows};
use pdfcraft_engine::mailmerge::{Issue, MergeError, OutputSink, RowError, RowStatus, RunPlan, SendPlan, SinkError, Stage, run};
use pdfcraft_engine::{AddedContent, DocId, Session};

fn template() -> (Session, DocId) {
    let mut s = Session::new();
    let bytes = s.create_blank(842.0, 595.0, 1).expect("a blank page");
    let id = s.open("sertifikat.pdf", None, bytes, None).expect("opens");
    (s, id)
}

fn table() -> Table {
    let csv = "nama,email\nAni Wijaya,ani@example.org\nNguyễn Văn An,an@example.org\nBudi,budi@example\n";
    pdfcraft_engine::mailmerge::data::read(csv.as_bytes()).unwrap()
}

fn setup() -> MergeSetup {
    let mut s = MergeSetup::default();
    s.fields.push(MergeField::column(1, [100.0, 250.0], 640.0, "nama", TextStyle::default()));
    s.output.file_name = "Sertifikat {nama}".into();
    s
}

/// The text of every item added to `bytes`' pages.
fn added_text(bytes: Arc<Vec<u8>>) -> Vec<String> {
    let mut s = Session::new();
    let id = s.open("out.pdf", None, bytes, None).expect("the row's PDF opens");
    s.get(id)
        .unwrap()
        .added()
        .iter()
        .filter_map(|a| match &a.content {
            AddedContent::Text(t) => Some(t.text.clone()),
            AddedContent::Image(_) => None,
        })
        .collect()
}

#[test]
fn each_row_gets_its_own_value_and_the_template_is_untouched() {
    let (s, id) = template();
    let t = table();
    let m = s.merger(id, &setup(), &t.columns).expect("a merger");
    let pdf = m.render(0, &t.rows[0]).expect("row 1");
    assert_eq!(added_text(pdf), ["Ani Wijaya"]);
    let doc = s.get(id).unwrap();
    assert!(doc.can_undo().is_none());
    assert!(doc.added().is_empty());
}

#[test]
fn a_name_the_standard_fonts_cannot_draw_fails_only_its_row() {
    let (s, id) = template();
    let t = table();
    let m = s.merger(id, &setup(), &t.columns).unwrap();
    let err = m.render(1, &t.rows[1]).unwrap_err();
    assert!(matches!(&err, RowError::Undrawable { column: Some(c), .. } if c == "nama"), "{err:?}");
    assert!(m.issues(1, &t.rows[1]).iter().any(Issue::blocks));
    assert!(m.render(2, &t.rows[2]).is_ok());
}

#[test]
fn shrink_keeps_a_long_name_on_one_line() {
    let (s, id) = template();
    let mut setup = setup();
    setup.fields[0].rect[2] = setup.fields[0].rect[0] + 120.0;
    setup.fields[0].style.size = 40.0;
    let t = table();
    let wraps = s.merger(id, &setup, &t.columns).unwrap();
    assert!(wraps.issues(0, &t.rows[0]).contains(&Issue::Wraps { field: 1 }));
    setup.fields[0].fit = Fit::Shrink { min_size: 6.0 };
    let shrinks = s.merger(id, &setup, &t.columns).unwrap();
    assert!(!shrinks.issues(0, &t.rows[0]).iter().any(|i| matches!(i, Issue::Wraps { .. })));
}

#[test]
fn fields_off_the_template_or_naming_missing_columns_are_refused() {
    let (s, id) = template();
    let t = table();
    let mut off = setup();
    off.fields[0].page = 2;
    assert!(matches!(s.merger(id, &off, &t.columns), Err(MergeError::Setup(_))));
    let mut unknown = setup();
    unknown.fields[0].text = "{nmaa}".into();
    assert!(matches!(s.merger(id, &unknown, &t.columns), Err(MergeError::Setup(_))));
    assert!(matches!(s.merger(id, &MergeSetup::default(), &t.columns), Err(MergeError::NoFields)));
}

#[derive(Default)]
struct Folder {
    files: Vec<(String, usize)>,
    taken: Vec<String>,
}

impl OutputSink for Folder {
    fn write(&mut self, name: &str, bytes: &[u8]) -> Result<String, SinkError> {
        if self.taken.iter().any(|t| t == name) {
            return Err(SinkError::Exists(name.into()));
        }
        self.files.push((name.into(), bytes.len()));
        Ok(name.into())
    }
}

#[derive(Default)]
struct Outbox {
    sent: Vec<(String, String)>,
    refuse: Option<String>,
}

impl Mailer for Outbox {
    fn send(&mut self, _from: &str, to: &str, message: &[u8]) -> Result<(), SendError> {
        if self.refuse.as_deref() == Some(to) {
            return Err(SendError::Rejected { permanent: true, reply: "550 no such user".into() });
        }
        self.sent.push((to.into(), String::from_utf8_lossy(message).into_owned()));
        Ok(())
    }
}

fn now() -> pdfcraft_engine::mailmerge::data::Date {
    chrono::DateTime::parse_from_rfc3339("2026-11-27T09:00:00+07:00").unwrap()
}

#[test]
fn a_run_reports_every_row_and_never_counts_a_failure_as_done() {
    let (s, id) = template();
    let t = table();
    let m = s.merger(id, &setup(), &t.columns).unwrap();
    let mut folder = Folder { taken: vec!["Sertifikat Budi.pdf".into()], ..Folder::default() };
    let mut heard = 0;
    let plan = RunPlan { rows: parse_rows("", t.rows.len()).unwrap(), write: true, send: None, stop_on_error: false };
    let report = run(&m, &t, plan, &mut folder, &|| false, &|_| true, &mut |_| heard += 1);
    assert_eq!(heard, t.rows.len());
    assert_eq!(report.rows.len(), t.rows.len());
    assert_eq!((report.done(), report.failed(), report.skipped()), (1, 1, 1));
    assert_eq!(folder.files.len(), report.done());
    assert!(matches!(report.rows[1].status, RowStatus::Failed { stage: Stage::Render, .. }));
}

#[test]
fn sending_mails_each_row_its_own_pdf_and_reports_refusals() {
    let (s, id) = template();
    let mut setup = setup();
    setup.email = Some(EmailSpec { subject: "Sertifikat untuk {nama}".into(), body: "Halo {nama},\nterlampir.".into(), ..EmailSpec::default() });
    let t = pdfcraft_engine::mailmerge::data::read(b"nama,email\nAni,ani@example.org\nCici,cici@example.org\nDodi,dodi@example.org\n").unwrap();
    let m = s.merger(id, &setup, &t.columns).unwrap();
    let mut outbox = Outbox { refuse: Some("cici@example.org".into()), ..Outbox::default() };
    let pauses = RefCell::new(0);
    let report = {
        let send = SendPlan { mailer: &mut outbox, from: Mailbox::new("Panitia", "panitia@example.org"), delay: Duration::from_millis(5), now: &now };
        let plan = RunPlan { rows: vec![0, 1, 2], write: false, send: Some(send), stop_on_error: false };
        run(
            &m,
            &t,
            plan,
            &mut Folder::default(),
            &|| false,
            &|_| {
                *pauses.borrow_mut() += 1;
                true
            },
            &mut |_| {},
        )
    };
    assert_eq!((report.done(), report.failed()), (2, 1));
    assert!(matches!(report.rows[1].status, RowStatus::Failed { stage: Stage::Send, .. }));
    let to: Vec<&str> = outbox.sent.iter().map(|(to, _)| to.as_str()).collect();
    assert_eq!(to, ["ani@example.org", "dodi@example.org"]);
    assert!(outbox.sent.iter().all(|(_, raw)| raw.contains("application/pdf")));
    // A pause between messages, none after the last.
    assert!(*pauses.borrow() < report.rows.len());
}

#[test]
fn cancelling_stops_before_the_next_row() {
    let (s, id) = template();
    let t = table();
    let m = s.merger(id, &setup(), &t.columns).unwrap();
    let done = RefCell::new(0);
    let plan = RunPlan { rows: vec![0, 2], write: true, send: None, stop_on_error: false };
    let report = run(&m, &t, plan, &mut Folder::default(), &|| *done.borrow() >= 1, &|_| true, &mut |_| *done.borrow_mut() += 1);
    assert!(report.stopped);
    assert_eq!(report.rows.len(), 1);
}
