//! Mail merge ▸ Generate PDFs and Generate and email: a dialog that says what will happen, runs it
//! row by row on the host's job queue, shows each row as it ends and sums up what failed. Email
//! settings: the SMTP server, sender and pause, saved without the password, which is kept for this
//! session only.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use craft::host::queue::{Cancel, JobQueue, QueueOptions};
use craft::host::{PickRequest, Wake};
use craft::theme::variant::Tone;
use craft::ui::buttons::Button;
use craft::ui::choice::Segmented;
use craft::ui::contract::{Bind, Entry, Props as _, Show as _, ShowContainer as _};
use craft::ui::dialog::{DialogId, DialogResult, DialogStack, StackDialog, dialog_id};
use craft::ui::display::{Shade, Spinner, Text};
use craft::ui::form::Field;
use craft::ui::layout_components::Row;
use craft::ui::notices::{Notice, NoticeLayout};
use craft::ui::patterns::form_dialogs::FormDialog;
use craft::ui::text::{NumberField, TextField};
use egui::Ui;
use pdfcraft_engine::mailmerge::data::{Mailbox, Table};
use pdfcraft_engine::mailmerge::{self as merge, Merger, OutputSink, RowReport, RowStatus, RunPlan, RunReport, SendPlan, SinkError, Stage};
use pdfcraft_smtp::{Password, Security, SmtpConfig};

use crate::PdfCraftApp;

/// The most row results the dialog lists; the summary counts them all.
const MAX_LISTED: usize = 500;

/// What the dialog's form edits before the run: which rows.
#[derive(Clone, Debug, Default, PartialEq)]
struct RunForm {
    rows: String,
}

/// What a run needs, until it starts.
struct Pending {
    merger: Merger,
    table: Arc<Table>,
    out_dir: Option<PathBuf>,
    mail: Option<(SmtpConfig, Option<Password>, Duration)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Ready,
    Running,
    Done,
}

/// Row results the job hands the dialog as they end, and the job's cancel switch.
#[derive(Default)]
struct Progress {
    rows: Vec<RowReport>,
}

pub(crate) struct MergeRunDialog {
    id: DialogId,
    send: bool,
    form: RunForm,
    /// What the run will do, in sentences.
    summary: Vec<String>,
    total: usize,
    pending: Option<Pending>,
    phase: Phase,
    queue: JobQueue<u64, RunReport>,
    wake: Wake,
    progress: Arc<Mutex<Progress>>,
    report: Option<RunReport>,
    error: Option<String>,
}

/// PDFs into a folder; a file of the same name is never replaced.
struct Folder(PathBuf);

impl OutputSink for Folder {
    fn write(&mut self, name: &str, bytes: &[u8]) -> Result<String, SinkError> {
        use std::io::Write as _;
        let path = self.0.join(name);
        let shown = path.display().to_string();
        let mut file = match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return Err(SinkError::Exists(shown)),
            Err(e) => return Err(SinkError::Failed(format!("{shown}: {e}"))),
        };
        if let Err(e) = file.write_all(bytes).and_then(|()| file.sync_all()) {
            drop(file);
            let _ = std::fs::remove_file(&path);
            return Err(SinkError::Failed(format!("{shown}: {e}")));
        }
        Ok(shown)
    }
}

/// Keeps nothing: email only.
struct Discard;

impl OutputSink for Discard {
    fn write(&mut self, name: &str, _: &[u8]) -> Result<String, SinkError> {
        Ok(name.into())
    }
}

/// Wait `d`, a slice at a time; `false` once `cancel` is set.
fn pause(d: Duration, cancel: &Cancel) -> bool {
    let slice = Duration::from_millis(100);
    let mut left = d;
    while !left.is_zero() {
        if cancel.is_cancelled() {
            return false;
        }
        let step = left.min(slice);
        std::thread::sleep(step);
        left = left.saturating_sub(step);
    }
    !cancel.is_cancelled()
}

impl MergeRunDialog {
    fn start(&mut self, wake: &Wake) {
        let Some(p) = self.pending.take() else { return };
        let rows = match pdfcraft_engine::mailmerge::data::parse_rows(&self.form.rows, p.table.rows.len()) {
            Ok(r) => r,
            Err(e) => {
                self.error = Some(e);
                self.pending = Some(p);
                return;
            }
        };
        self.total = rows.len();
        self.phase = Phase::Running;
        self.error = None;
        let progress = self.progress.clone();
        let wake = wake.clone();
        self.queue.submit(0, craft::host::queue::Priority::VISIBLE, move |cancel: &Cancel| {
            let Pending { merger, table, out_dir, mail } = p;
            let mut folder: Box<dyn OutputSink> = match &out_dir {
                Some(dir) => Box::new(Folder(dir.clone())),
                None => Box::new(Discard),
            };
            let mut record = |r: &RowReport| {
                if let Ok(mut p) = progress.lock() {
                    p.rows.push(r.clone());
                }
                wake.wake();
            };
            let wait = |d: Duration| pause(d, cancel);
            let cancelled = || cancel.is_cancelled();
            match mail {
                None => {
                    let plan = RunPlan { rows, write: true, send: None, stop_on_error: false };
                    merge::run(&merger, &table, plan, folder.as_mut(), &cancelled, &wait, &mut record)
                }
                Some((config, password, delay)) => match pdfcraft_smtp::SmtpMailer::new(&config, password.as_ref()) {
                    Err(e) => {
                        let failed = rows
                            .iter()
                            .map(|&i| RowReport {
                                row: i + 1,
                                file: None,
                                to: None,
                                status: RowStatus::Failed { stage: Stage::Send, error: e.to_string() },
                            })
                            .collect();
                        RunReport { rows: failed, stopped: true }
                    }
                    Ok(mut mailer) => {
                        let from = Mailbox::new(config.from_name.trim(), config.from_address.trim());
                        let send = SendPlan { mailer: &mut mailer, from, delay, now: &merge::local_now };
                        let plan = RunPlan { rows, write: out_dir.is_some(), send: Some(send), stop_on_error: false };
                        merge::run(&merger, &table, plan, folder.as_mut(), &cancelled, &wait, &mut record)
                    }
                },
            }
        });
    }

    fn poll(&mut self) {
        while let Some(done) = self.queue.try_recv() {
            self.report = Some(done.result);
            self.phase = Phase::Done;
        }
    }

    fn rows_so_far(&self) -> Vec<RowReport> {
        self.progress.lock().map(|p| p.rows.clone()).unwrap_or_default()
    }
}

fn status_line(r: &RowReport) -> (Tone, String) {
    let who =
        r.to.clone()
            .or_else(|| r.file.as_deref().map(|f| Path::new(f).file_name().map_or(f.to_string(), |n| n.to_string_lossy().into_owned())))
            .unwrap_or_default();
    let n = r.row.to_string();
    match &r.status {
        RowStatus::Done => (Tone::Good, crate::i18n::fmt(tl!("Row {n}: done — {who}"), &[("n", &n), ("who", &who)])),
        RowStatus::Skipped { reason } => (Tone::Warn, crate::i18n::fmt(tl!("Row {n}: skipped — {reason}"), &[("n", &n), ("reason", reason)])),
        RowStatus::Failed { error, .. } => (Tone::Bad, crate::i18n::fmt(tl!("Row {n}: failed — {error}"), &[("n", &n), ("error", error)])),
    }
}

impl StackDialog for MergeRunDialog {
    type Result = ();

    fn id(&self) -> DialogId {
        self.id
    }

    fn show(&mut self, ui: &mut Ui, _: &DialogStack) -> Option<DialogResult<()>> {
        self.poll();
        let title = if self.send { tl!("Generate and email") } else { tl!("Generate PDFs") };
        let phase = self.phase;
        let ok = match phase {
            Phase::Ready if self.send => tl!("Send"),
            Phase::Ready => tl!("Generate"),
            Phase::Running | Phase::Done => tl!("Close"),
        };
        let cancel = match phase {
            Phase::Running => tl!("Stop"),
            _ => tl!("Cancel"),
        };
        let rows = self.rows_so_far();
        let total = self.total;
        let summary = self.summary.clone();
        let report = self.report.clone();
        let error = self.error.clone();
        let out = FormDialog::new(title.to_string(), Bind::bound(&mut self.form))
            .ok_label(ok.to_string())
            .accept_stays_open(phase == Phase::Ready)
            .cancel_label(cancel.to_string())
            .show(ui, |ui, _, f| {
                match phase {
                    Phase::Ready => {
                        for line in &summary {
                            Text::new(line.clone()).show(ui);
                        }
                        Field::new(tl!("Rows")).show(ui, |ui, _| {
                            TextField::new(tl!("Rows"), Bind::bound(&mut f.rows)).placeholder(tl!("All, or such as 1-5,8")).show(ui);
                        });
                        if let Some(e) = &error {
                            Notice::new(Tone::Bad, e.clone()).layout(NoticeLayout::Inline).show(ui);
                        }
                    }
                    Phase::Running => {
                        Row::new().show(ui, |ui, _| {
                            Spinner::new().show(ui);
                            Text::new(crate::i18n::fmt(
                                tl!("{done} of {total}"),
                                &[("done", &rows.len().to_string()), ("total", &total.to_string())],
                            ))
                            .show(ui);
                        });
                    }
                    Phase::Done => {
                        if let Some(r) = &report {
                            let (done, failed, skipped) = (r.done(), r.failed(), r.skipped());
                            let text = crate::i18n::fmt(
                                tl!("{done} done, {failed} failed, {skipped} skipped"),
                                &[("done", &done.to_string()), ("failed", &failed.to_string()), ("skipped", &skipped.to_string())],
                            );
                            let tone = if failed > 0 {
                                Tone::Bad
                            } else if skipped > 0 || r.stopped {
                                Tone::Warn
                            } else {
                                Tone::Good
                            };
                            let mut lines = Vec::new();
                            if r.stopped {
                                lines.push(tl!("The run stopped before the last row.").to_string());
                            }
                            if failed > 0 {
                                lines.push(tl!("Run again with only the failed rows: sending again sends again.").to_string());
                            }
                            Notice::new(tone, text).lines(lines).show(ui);
                        }
                    }
                }
                for r in rows.iter().rev().take(MAX_LISTED) {
                    let (tone, line) = status_line(r);
                    let shade = if tone == Tone::Good { Shade::Muted } else { Shade::Normal };
                    Text::new(line).shade(shade).show(ui);
                }
                true
            });
        if out.accepted.is_some() {
            match phase {
                Phase::Ready => {
                    let wake = self.wake.clone();
                    self.start(&wake);
                    None
                }
                Phase::Running | Phase::Done => Some(DialogResult::Cancel),
            }
        } else if out.closed.is_some() {
            // Stop cancels the job between rows; a message being sent finishes.
            self.queue.reprioritize(|_, _| None);
            if phase == Phase::Running {
                self.phase = Phase::Done;
                None
            } else {
                Some(DialogResult::Cancel)
            }
        } else {
            None
        }
    }
}

/// Generate PDFs (`send` false) or Generate and email for the active document: checks the setup,
/// asks for the folder, then opens the dialog.
pub(crate) fn start(app: &mut PdfCraftApp, send: bool) {
    let Some((index, id)) = app.active_ids() else { return };
    let m = &app.views[index].session.mailmerge;
    let Some(table) = m.table.clone() else {
        app.notify(tl!("Load recipient data first."));
        return;
    };
    let merger = match app.session.merger(id, &m.setup, &table.columns) {
        Ok(merger) => merger,
        Err(e) => {
            app.notify(e.to_string());
            return;
        }
    };
    let mail = if send {
        if !merger.has_email() {
            app.notify(tl!("Turn on the email in the Mail merge panel first."));
            return;
        }
        let config = app.mail_config.clone();
        let password = app.mail_password.clone();
        if let Err(e) = pdfcraft_smtp::check(&config, password.as_ref()) {
            app.notify(crate::i18n::fmt(tl!("Email settings: {e}"), &[("e", &e.to_string())]));
            open_settings(app);
            return;
        }
        Some((config, password, Duration::from_millis(app.mail_delay_ms)))
    } else {
        None
    };
    let folder = app.session.get(id).and_then(|d| d.path.as_deref().and_then(|p| Path::new(p).parent().map(Path::to_path_buf)));
    let mut request = PickRequest::folder("mailmerge.out").title(if send { tl!("Also keep the PDFs in…") } else { tl!("Save the PDFs in…") });
    if let Some(dir) = folder {
        request = request.default_directory(dir);
    }
    let rows = table.rows.len();
    app.pick_file(request, None, move |app, _, picked| {
        let out_dir = picked.first_path();
        if out_dir.is_none() && !send {
            return;
        }
        let mut summary = Vec::new();
        let n = rows.to_string();
        match &mail {
            Some((config, _, delay)) => {
                summary.push(crate::i18n::fmt(
                    tl!("Send up to {n} messages from {from} through {server}, one every {secs} seconds."),
                    &[
                        ("n", &n),
                        ("from", config.from_address.trim()),
                        ("server", &pdfcraft_smtp::describe(config)),
                        ("secs", &format!("{:.1}", delay.as_secs_f64())),
                    ],
                ));
                summary.push(tl!("Messages that were sent can't be taken back.").to_string());
            }
            None => summary.push(crate::i18n::fmt(tl!("Make up to {n} PDFs."), &[("n", &n)])),
        }
        if let Some(dir) = &out_dir {
            summary.push(crate::i18n::fmt(
                tl!("PDFs go to {dir}; existing files are kept and their rows skipped."),
                &[("dir", &dir.display().to_string())],
            ));
        }
        let wake = app.wake.clone();
        let queue =
            JobQueue::new(app.host.jobs_shared().clone(), wake.clone(), QueueOptions { lanes: 1, name: "mail-merge", ..QueueOptions::default() });
        let dialog = MergeRunDialog {
            id: dialog_id("mail-merge-run"),
            send,
            form: RunForm::default(),
            summary,
            total: rows,
            pending: Some(Pending { merger, table, out_dir, mail }),
            phase: Phase::Ready,
            queue,
            wake,
            progress: Arc::default(),
            report: None,
            error: None,
        };
        crate::dialogs::host::open(app, dialog);
    });
}

/// The email settings being edited.
#[derive(Clone, Debug, Default, PartialEq)]
struct SettingsForm {
    config: SmtpConfig,
    password: String,
    delay_secs: f64,
}

pub(crate) struct MailSettingsDialog {
    id: DialogId,
    form: SettingsForm,
    /// The connection test: running, or its answer.
    test: Option<Result<(), String>>,
    testing: bool,
    queue: JobQueue<u64, Result<(), String>>,
    saved: Option<SettingsForm>,
}

impl StackDialog for MailSettingsDialog {
    type Result = ();

    fn id(&self) -> DialogId {
        self.id
    }

    fn show(&mut self, ui: &mut Ui, _: &DialogStack) -> Option<DialogResult<()>> {
        while let Some(done) = self.queue.try_recv() {
            self.test = Some(done.result);
            self.testing = false;
        }
        let test = self.test.clone();
        let testing = self.testing;
        let mut run_test = false;
        let out =
            FormDialog::new(tl!("Email settings").to_string(), Bind::bound(&mut self.form)).ok_label(tl!("Save").to_string()).show(ui, |ui, _, f| {
                let c = &mut f.config;
                Field::new(tl!("Mail server")).show(ui, |ui, _| {
                    TextField::new(tl!("Mail server"), Bind::bound(&mut c.host)).placeholder("smtp.gmail.com").show(ui);
                });
                let modes = [
                    Entry::new(Security::StartTls, "STARTTLS"),
                    Entry::new(Security::Tls, "TLS"),
                    Entry::new(Security::None, tl!("None (this computer only)")),
                ];
                if let Some(s) = Segmented::new(tl!("Security"), Bind::given(c.security), &modes).show(ui).value().copied()
                    && s != c.security
                {
                    c.security = s;
                    c.port = s.default_port();
                }
                let mut port = Some(f64::from(c.port));
                Field::new(tl!("Port")).show(ui, |ui, _| {
                    NumberField::new(tl!("Port"), Bind::bound(&mut port)).range(1.0..=65535.0).step(1.0).show(ui);
                });
                c.port = port.map_or(c.port, |p| p.round().clamp(1.0, 65535.0) as u16);
                Field::new(tl!("User name")).show(ui, |ui, _| {
                    TextField::new(tl!("User name"), Bind::bound(&mut c.username)).show(ui);
                });
                Field::new(tl!("Password")).show(ui, |ui, _| {
                    TextField::new(tl!("Password"), Bind::bound(&mut f.password)).masked().show(ui);
                });
                Text::new(tl!("The password is kept until PdfCraft closes and is never saved. Gmail needs an app password.").to_string())
                    .shade(Shade::Muted)
                    .show(ui);
                Field::new(tl!("Sender name")).show(ui, |ui, _| {
                    TextField::new(tl!("Sender name"), Bind::bound(&mut c.from_name)).show(ui);
                });
                Field::new(tl!("Sender address")).show(ui, |ui, _| {
                    TextField::new(tl!("Sender address"), Bind::bound(&mut c.from_address)).placeholder("panitia@example.org").show(ui);
                });
                let mut delay = Some(f.delay_secs);
                Field::new(tl!("Pause between messages (seconds)")).show(ui, |ui, _| {
                    NumberField::new(tl!("Pause between messages (seconds)"), Bind::bound(&mut delay)).range(0.0..=600.0).show(ui);
                });
                f.delay_secs = delay.unwrap_or(f.delay_secs).clamp(0.0, 600.0);
                if Button::new(tl!("Test connection")).enabled(!testing).show(ui).clicked() {
                    run_test = true;
                }
                match (&test, testing) {
                    (_, true) => {
                        Row::new().show(ui, |ui, _| {
                            Spinner::new().show(ui);
                            Text::new(tl!("Connecting…").to_string()).show(ui);
                        });
                    }
                    (Some(Ok(())), _) => {
                        Notice::new(Tone::Good, tl!("Signed in to the mail server.")).layout(NoticeLayout::Inline).show(ui);
                    }
                    (Some(Err(e)), _) => {
                        Notice::new(Tone::Bad, e.clone()).layout(NoticeLayout::Inline).show(ui);
                    }
                    (None, false) => {}
                }
                true
            });
        if run_test {
            let config = self.form.config.clone();
            let password = (!self.form.password.is_empty()).then(|| Password::new(self.form.password.clone()));
            self.testing = true;
            self.test = None;
            self.queue.submit(1, craft::host::queue::Priority::VISIBLE, move |_: &Cancel| {
                pdfcraft_smtp::SmtpMailer::new(&config, password.as_ref()).and_then(|m| m.test()).map_err(|e| e.to_string())
            });
        }
        if out.accepted.is_some() {
            self.saved = Some(self.form.clone());
            return Some(DialogResult::Cancel);
        }
        out.closed.map(|_| DialogResult::Cancel)
    }
}

/// Opens Email settings on the saved settings and this session's password.
pub(crate) fn open_settings(app: &mut PdfCraftApp) {
    let wake = app.wake.clone();
    let queue = JobQueue::new(app.host.jobs_shared().clone(), wake, QueueOptions { lanes: 1, name: "mail-test", ..QueueOptions::default() });
    let form = SettingsForm { config: app.mail_config.clone(), password: String::new(), delay_secs: app.mail_delay_ms as f64 / 1000.0 };
    let dialog = MailSettingsDialog { id: dialog_id("mail-settings"), form, test: None, testing: false, queue, saved: None };
    crate::dialogs::host::open(app, dialog);
}

impl PdfCraftApp {
    /// Takes what Email settings saved: the settings into `config.toml`, the password (when one
    /// was typed) into memory only.
    pub(crate) fn mail_settings_pass(&mut self) {
        let Some(saved) = self.dialogs.get_mut::<MailSettingsDialog>().and_then(|d| d.saved.take()) else { return };
        self.mail_config = saved.config;
        if !saved.password.is_empty() {
            self.mail_password = Some(Password::new(saved.password));
        }
        self.mail_delay_ms = (saved.delay_secs * 1000.0).round() as u64;
        self.save_settings();
    }
}
