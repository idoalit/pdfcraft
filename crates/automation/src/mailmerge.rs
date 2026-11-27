//! Mail merge tools: preview a row, generate one PDF per row, and generate and email them.
//! Setups are `<template>.mailmerge.json` files (or inline JSON); tables are CSV or
//! tab-delimited text. Sending needs a mailer from the host ([`Automation::with_mailer`]): the
//! SMTP settings and password never come from tool arguments.

use std::collections::HashMap;
use std::time::Duration;

use pdfcraft_engine::DocId;
use pdfcraft_engine::mailmerge::data::{self, EmailSpec, Mailbox, Mailer, MergeSetup, SendError, Table};
use pdfcraft_engine::mailmerge::{self as merge, Merger, OutputSink, RowStatus, RunPlan, RunReport, SendPlan, SinkError, Stage};
use serde_json::{Value, json};

use super::bates::{check_unique_outputs, publish_new};
use super::error::{Result, ToolError, failed};
use super::json::Args;
use super::paths::read_input;
use super::{Automation, PathBuf};

/// The most bytes one run writes.
const MAX_OUTPUT_BYTES: u64 = 1024 * 1024 * 1024;
/// The longest pause between messages.
const MAX_DELAY_MS: i64 = 600_000;
/// The most rows listed with issues by `check_all`.
const MAX_LISTED: usize = 200;

/// How a host sends mail: a sender and a way to connect. Made once per `merge_send` call.
pub struct MailHost {
    /// The From address and name.
    pub from: Mailbox,
    /// Where messages go, for results (`smtp.example.org:587`); never a password.
    pub server: String,
    pub connect: Box<dyn FnMut() -> std::result::Result<Box<dyn Mailer>, SendError> + Send>,
}

fn bad(m: impl Into<String>) -> ToolError {
    ToolError::InvalidArgs(m.into())
}

/// The table, setup and merger a call works on.
struct Job {
    table: Table,
    setup: MergeSetup,
    merger: Merger,
    rows: Vec<usize>,
}

impl Automation {
    /// Install the host's mailer for `merge_send`. Without one, `merge_send` refuses to send.
    pub fn with_mailer(mut self, host: MailHost) -> Self {
        self.mail = Some(host);
        self
    }

    fn merge_job(&self, a: &Args, email_args: bool) -> Result<Job> {
        let id = DocId(u64::try_from(a.int("doc")?).map_err(|_| bad("doc must be positive"))?);
        let (mut setup, base) = match (a.opt_str("setup")?, a.get("setup_json")) {
            (Some(_), Some(_)) => return Err(bad("pass setup or setup_json, not both")),
            (Some(p), None) => {
                let path = self.resolve(p, false)?;
                let bytes = read_input(&path)?;
                (MergeSetup::from_json(&bytes).map_err(|e| failed(format!("{p}: {e}")))?, path.parent().map(PathBuf::from))
            }
            (None, Some(v)) => {
                let bytes = serde_json::to_vec(v).map_err(failed)?;
                (MergeSetup::from_json(&bytes).map_err(|e| bad(format!("setup_json: {e}")))?, None)
            }
            (None, None) => return Err(bad("pass setup (a .mailmerge.json path) or setup_json")),
        };
        let data_path = match (a.opt_str("data")?, &setup.data) {
            (Some(d), _) => self.resolve(d, false)?,
            (None, Some(d)) => {
                let p = std::path::Path::new(d);
                let joined = match &base {
                    Some(b) if p.is_relative() => b.join(p),
                    _ => p.to_path_buf(),
                };
                self.resolve(&joined.to_string_lossy(), false)?
            }
            (None, None) => return Err(bad("pass data (a CSV file); the setup names none")),
        };
        let table = data::read(&read_input(&data_path)?).map_err(|e| failed(format!("{}: {e}", data_path.display())))?;
        if email_args {
            let e = setup.email.get_or_insert_with(EmailSpec::default);
            if let Some(v) = a.opt_str("recipient_column")? {
                e.recipient_column = v.into();
            }
            if let Some(v) = a.opt_str("subject")? {
                e.subject = v.into();
            }
            if let Some(v) = a.opt_str("body")? {
                e.body = v.into();
            }
            if let Some(v) = a.opt_bool("attach")? {
                e.attach = v;
            }
            if let Some(v) = a.opt_str("attachment_name")? {
                e.attachment_name = v.into();
            }
            if e.subject.trim().is_empty() {
                return Err(bad("the email needs a subject (subject, or email.subject in the setup)"));
            }
        }
        if let Some(v) = a.opt_str("file_name")? {
            setup.output.file_name = v.into();
        }
        let merger = self.session.merger(id, &setup, &table.columns).map_err(failed)?;
        let rows = data::parse_rows(a.opt_str("rows")?.unwrap_or(""), table.rows.len()).map_err(bad)?;
        Ok(Job { table, setup, merger, rows })
    }

    pub(crate) fn merge_preview(&mut self, a: &Args) -> Result<Value> {
        let job = self.merge_job(a, false)?;
        let n = job.table.rows.len();
        let row = a.opt_int("row")?.unwrap_or(1);
        let index = usize::try_from(row).ok().filter(|r| (1..=n).contains(r)).ok_or_else(|| bad(format!("row must be from 1 to {n}")))? - 1;
        let cells = &job.table.rows[index];
        let issues: Vec<Value> = job.merger.issues(index, cells).iter().map(|i| json!({ "issue": i.to_string(), "blocks": i.blocks() })).collect();
        let values: serde_json::Map<String, Value> = job.table.columns.iter().cloned().zip(cells.iter().map(|c| json!(c))).collect();
        let mut out = json!({
            "columns": job.table.columns,
            "rows": n,
            "row": index + 1,
            "values": values,
            "file_name": job.merger.file_name(index, cells),
            "fields": job.setup.fields.len(),
            "issues": issues,
        });
        if job.merger.has_email() {
            let from = self.mail.as_ref().map_or_else(|| Mailbox::new("", "sender@example.invalid"), |m| m.from.clone());
            out["email"] = match job.merger.message(index, cells, &from, None) {
                Ok((to, m)) => json!({ "to": to, "subject": m.subject, "body": m.body, "attach": job.merger.attaches() }),
                Err(e) => json!({ "error": e.to_string() }),
            };
        }
        if a.opt_bool("check_all")?.unwrap_or(false) {
            let mut blocked = Vec::new();
            let mut warned = 0usize;
            for (i, cells) in job.table.rows.iter().enumerate() {
                let issues = job.merger.issues(i, cells);
                if issues.iter().any(|x| x.blocks()) {
                    if blocked.len() < MAX_LISTED {
                        blocked.push(json!({ "row": i + 1, "issues": issues.iter().map(ToString::to_string).collect::<Vec<_>>() }));
                    }
                } else if !issues.is_empty() {
                    warned += 1;
                }
            }
            out["blocked_rows"] = json!(blocked);
            out["rows_with_warnings"] = json!(warned);
        }
        Ok(out)
    }

    /// Resolve every row's output path in `out_dir` and refuse the run when any exists or two
    /// collide, before anything is written. The names follow the order [`merge::run`] claims them.
    fn merge_targets(&self, job: &Job, out_dir: &str, dry_run: bool) -> Result<HashMap<String, PathBuf>> {
        let dir = self.resolve(out_dir, true)?;
        if !dir.is_dir() {
            return Err(failed(format!("the output folder does not exist: {out_dir}")));
        }
        let mut names = data::Unique::new();
        let mut targets = Vec::with_capacity(job.rows.len());
        for &i in &job.rows {
            let name = names.claim(&job.merger.file_name(i, &job.table.rows[i]));
            let rel = std::path::Path::new(out_dir).join(&name);
            let target = self.resolve(&rel.to_string_lossy(), true)?;
            if target.exists() {
                return Err(failed(format!("output already exists; refusing to replace it: {}", rel.display())));
            }
            targets.push((name, target));
        }
        check_unique_outputs(&targets, dry_run)?;
        Ok(targets.into_iter().collect())
    }

    pub(crate) fn merge_generate(&mut self, a: &Args) -> Result<Value> {
        let job = self.merge_job(a, false)?;
        let out_dir = a.str("out_dir")?;
        let dry_run = a.opt_bool("dry_run")?.unwrap_or(false);
        let targets = self.merge_targets(&job, out_dir, dry_run)?;
        if dry_run {
            return Ok(dry_listing(&job, &targets, false));
        }
        let mut sink = Folder { targets, written: 0 };
        let plan = RunPlan { rows: job.rows.clone(), write: true, send: None, stop_on_error: a.opt_bool("stop_on_error")?.unwrap_or(false) };
        let report = merge::run(&job.merger, &job.table, plan, &mut sink, &|| false, &|_| true, &mut |_| {});
        Ok(report_json(&report, None))
    }

    pub(crate) fn merge_send(&mut self, a: &Args) -> Result<Value> {
        let job = self.merge_job(a, true)?;
        let dry_run = a.opt_bool("dry_run")?.unwrap_or(false);
        let delay_ms = a.opt_int("delay_ms")?.unwrap_or(2000);
        if !(0..=MAX_DELAY_MS).contains(&delay_ms) {
            return Err(bad(format!("delay_ms must be from 0 to {MAX_DELAY_MS}")));
        }
        let targets = match a.opt_str("out_dir")? {
            Some(d) => Some(self.merge_targets(&job, d, dry_run)?),
            None => None,
        };
        let eml_dir = match a.opt_str("eml_dir")? {
            Some(d) => {
                let dir = self.resolve(d, true)?;
                if !dir.is_dir() {
                    return Err(failed(format!("the eml folder does not exist: {d}")));
                }
                Some(dir)
            }
            None => None,
        };
        let from = match (a.opt_str("from")?, &self.mail) {
            (Some(f), _) if eml_dir.is_some() || dry_run => Mailbox::new(a.opt_str("from_name")?.unwrap_or(""), f),
            (_, Some(m)) => m.from.clone(),
            (Some(_), None) => {
                return Err(failed("email sending is not configured (start pdfcraft-cli with --smtp-config); use eml_dir to write messages instead"));
            }
            (None, None) if eml_dir.is_some() || dry_run => return Err(bad("pass from (the sender's address)")),
            (None, None) => {
                return Err(failed("email sending is not configured (start pdfcraft-cli with --smtp-config); use eml_dir to write messages instead"));
            }
        };
        if !data::plausible_address(&from.address) {
            return Err(bad(format!("the sender address \"{}\" is not valid", from.address)));
        }
        if dry_run {
            let mut out = dry_listing(&job, &targets.unwrap_or_default(), true);
            out["from"] = json!(from.address);
            return Ok(out);
        }
        let mut mailer: Box<dyn Mailer> = match &eml_dir {
            Some(dir) => Box::new(EmlFolder { dir: dir.clone(), names: data::Unique::new() }),
            None => {
                let host = self.mail.as_mut().ok_or_else(|| failed("email sending is not configured"))?;
                (host.connect)().map_err(|e| failed(format!("{}: {e}", host.server)))?
            }
        };
        let server = if eml_dir.is_some() { None } else { self.mail.as_ref().map(|m| m.server.clone()) };
        let write = targets.is_some();
        let mut sink: Box<dyn OutputSink> = match targets {
            Some(targets) => Box::new(Folder { targets, written: 0 }),
            None => Box::new(Discard),
        };
        let now = merge::local_now;
        let send = SendPlan { mailer: mailer.as_mut(), from, delay: Duration::from_millis(delay_ms.unsigned_abs()), now: &now };
        let plan = RunPlan { rows: job.rows.clone(), write, send: Some(send), stop_on_error: a.opt_bool("stop_on_error")?.unwrap_or(false) };
        let wait = |d: Duration| {
            std::thread::sleep(d);
            true
        };
        let report = merge::run(&job.merger, &job.table, plan, sink.as_mut(), &|| false, &wait, &mut |_| {});
        let mut out = report_json(&report, Some(eml_dir.is_some()));
        if let Some(s) = server {
            out["server"] = json!(s);
        }
        Ok(out)
    }
}

fn dry_listing(job: &Job, targets: &HashMap<String, PathBuf>, email: bool) -> Value {
    let mut names = data::Unique::new();
    let from = Mailbox::new("", "sender@example.invalid");
    let rows: Vec<Value> = job
        .rows
        .iter()
        .map(|&i| {
            let cells = &job.table.rows[i];
            let name = names.claim(&job.merger.file_name(i, cells));
            let issues = job.merger.issues(i, cells);
            let mut r = json!({
                "row": i + 1,
                "file": targets.get(&name).map_or_else(|| name.clone(), |p| p.display().to_string()),
                "blocked": issues.iter().any(|x| x.blocks()),
                "issues": issues.iter().map(ToString::to_string).collect::<Vec<_>>(),
            });
            if email && let Ok((to, m)) = job.merger.message(i, cells, &from, None) {
                r["to"] = json!(to);
                r["subject"] = json!(m.subject);
            }
            r
        })
        .collect();
    let blocked = rows.iter().filter(|r| r["blocked"] == json!(true)).count();
    json!({ "dry_run": true, "rows": rows.len(), "blocked": blocked, "files": rows })
}

fn report_json(report: &RunReport, email: Option<bool>) -> Value {
    let rows: Vec<Value> = report
        .rows
        .iter()
        .map(|r| {
            let mut v = json!({ "row": r.row });
            if let Some(f) = &r.file {
                v["file"] = json!(f);
            }
            if let Some(t) = &r.to {
                v["to"] = json!(t);
            }
            match &r.status {
                RowStatus::Done => v["status"] = json!("ok"),
                RowStatus::Failed { stage, error } => {
                    v["status"] = json!("error");
                    v["stage"] = json!(match stage {
                        Stage::Render => "render",
                        Stage::Write => "write",
                        Stage::Send => "send",
                    });
                    v["error"] = json!(error);
                }
                RowStatus::Skipped { reason } => {
                    v["status"] = json!("skipped");
                    v["reason"] = json!(reason);
                }
            }
            v
        })
        .collect();
    let mut out = json!({
        "dry_run": false,
        "completed": report.done(),
        "failed": report.failed(),
        "skipped": report.skipped(),
        "stopped": report.stopped,
        "files": rows,
    });
    if let Some(eml) = email {
        out["sent"] = json!(if eml { 0 } else { report.done() });
        if eml {
            out["written_messages"] = json!(report.done());
        }
    }
    out
}

/// Row PDFs into paths [`Automation::merge_targets`] resolved and checked.
struct Folder {
    targets: HashMap<String, PathBuf>,
    written: u64,
}

impl OutputSink for Folder {
    fn write(&mut self, name: &str, bytes: &[u8]) -> std::result::Result<String, SinkError> {
        let path = self.targets.get(name).ok_or_else(|| SinkError::Failed(format!("{name}: no output path was reserved")))?;
        let total = self.written.saturating_add(bytes.len() as u64);
        if total > MAX_OUTPUT_BYTES {
            return Err(SinkError::Failed("the run's output exceeds the 1 GiB safety limit".into()));
        }
        if path.exists() {
            return Err(SinkError::Exists(path.display().to_string()));
        }
        publish_new(path, bytes).map_err(|e| SinkError::Failed(e.to_string()))?;
        self.written = total;
        Ok(path.display().to_string())
    }
}

/// Keeps no files (sending without `out_dir`).
struct Discard;

impl OutputSink for Discard {
    fn write(&mut self, name: &str, _bytes: &[u8]) -> std::result::Result<String, SinkError> {
        Ok(name.into())
    }
}

/// Writes each message as an `.eml` file instead of sending it.
struct EmlFolder {
    dir: PathBuf,
    names: data::Unique,
}

impl Mailer for EmlFolder {
    fn send(&mut self, _from: &str, to: &str, message: &[u8]) -> std::result::Result<(), SendError> {
        let name = self.names.claim(&data::sanitize(&format!("{to}.eml"), "message.eml"));
        let path = self.dir.join(name);
        if path.exists() {
            return Err(SendError::Other(format!("{} already exists", path.display())));
        }
        publish_new(&path, message).map_err(|e| SendError::Other(e.to_string()))
    }
}
