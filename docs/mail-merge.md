# Mail merge

Make one PDF per row of a recipient table from a template, such as a certificate, and
optionally email each PDF to the row's address.

## Pieces

| Piece | Where |
|---|---|
| Recipient table, placeholders, setup format, file names, MIME | `crates/mailmerge` (L4, no PDF, UI or network code) |
| Row → PDF, run loop, issues | `crates/engine/src/mailmerge.rs` |
| SMTP client | `crates/smtp` (L7) behind the `Mailer` trait |
| Tools | `merge_preview`, `merge_generate`, `merge_send` in `crates/automation/src/mailmerge.rs` |
| App | the Mail merge tool group: columns dragged onto the page, preview, Generate and email dialogs |

## Setup file

A setup is saved next to its template as `<template>.mailmerge.json` and never inside the PDF:

```json
{
  "format": "pdfcraft-mail-merge",
  "version": 1,
  "data": "peserta.csv",
  "fields": [
    { "page": 1, "rect": [120, 260, 720, 300], "text": "{nama}",
      "style": { "family": "times", "bold": true, "size": 32, "color": [0.1, 0.1, 0.4], "align": "center" },
      "fit": { "mode": "shrink", "min_size": 14 } },
    { "page": 1, "rect": [120, 320, 720, 340], "text": "atas partisipasinya sebagai {peran}" }
  ],
  "output": { "file_name": "Sertifikat {nama}.pdf" },
  "email": {
    "recipient_column": "email",
    "subject": "Sertifikat {nama}",
    "body": "Yth. {nama},\n\nTerlampir sertifikat Anda.\n",
    "attach": true,
    "attachment_name": ""
  }
}
```

- `rect` is `[x0, y0, x1, y1]` in points from the top-left of the displayed page, like every tool.
  The text wraps at the box's width and starts at its top; the height follows the text.
- `{column}` placeholders, `{row}` for the row number, `{{` and `}}` for braces. A placeholder
  naming no column is an error, never an empty value. Columns match exactly, else ignoring case.
- `data` is relative to the setup file.

## Table

CSV, semicolon-separated (as spreadsheet programs write it in locales that use a decimal comma) or
tab-delimited, chosen from the header row. UTF-8 (with or without BOM), UTF-16 with BOM, or
Windows-1252. Cells are trimmed, blank lines skipped. Duplicate or empty column names and rows with
the wrong number of cells are refused with their line number. At most 10,000 rows.

## Fonts

Fields use the standard 14 fonts (Helvetica, Times, Courier; bold and italic), which cover
WinAnsiEncoding: Latin text including Indonesian, Western European accents and common symbols. A
row whose text has a character outside that set (Vietnamese, Cyrillic, CJK…) fails with the
character and column named, and the other rows go on. Embedded custom fonts are not supported yet.

## Running

Each `pdfcraft-cli run` is its own session, so open the template and run the merge in one script:

```json
[
  { "tool": "doc_open", "args": { "path": "sertifikat.pdf" } },
  { "tool": "merge_preview", "args": { "doc": 1, "setup": "sertifikat.mailmerge.json", "check_all": true } },
  { "tool": "merge_generate", "args": { "doc": 1, "setup": "sertifikat.mailmerge.json", "out_dir": "out" } }
]
```

```
pdfcraft-cli run --root . --script merge.json
pdfcraft-cli run --root . --script send.json --smtp-config smtp.json --smtp-password-file smtp-password.txt
```

`merge_send` with `eml_dir` (and `from`) writes `.eml` files instead of sending, which needs no
mail server; `dry_run` lists recipients and subjects without sending.

- No output file is ever replaced: `merge_generate` refuses the run before writing anything when one
  exists; the app skips that row and says so.
- The open template is never changed (no undo step, no unsaved changes).
- A run reports each row as ok, failed (render, write or send) or skipped. A failed row is never
  counted as done.

## Email

Messages go out one at a time through the configured SMTP server, with a pause between them
(default 2 seconds) to stay inside rate limits. Sending again sends again: retry only the failed
rows (`rows=2,7`). The password is never saved in `config.toml` and never taken as a tool argument:

- App: Email settings keeps it for the session only.
- CLI: `--smtp-config smtp.json` (host, port, security, username, from) with the password in
  `PDFCRAFT_SMTP_PASSWORD` or an owner-only `--smtp-password-file`.

Gmail and Google Workspace need an app password; Microsoft 365 accounts that only allow OAuth2
sign-in are not supported.
