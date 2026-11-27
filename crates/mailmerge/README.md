# pdfcraft-mailmerge

Layer L4: mail merge without PDFs, UI or network code.

```rust
let table = pdfcraft_mailmerge::read(&csv_bytes)?;              // CSV / ; / tab, UTF-8, UTF-16, Windows-1252
let setup = MergeSetup::from_json(&json)?;                      // `<template>.mailmerge.json`
setup.check(pages, Some(&table.columns))?;                      // every field and placeholder
let p = Pattern::compile("Diberikan kepada {nama}", &with_row_column(&table.columns))?;
let text = p.render(&with_row_value(&table.columns, &table.rows[0], 0));
let name = Unique::new().claim(&sanitize(&file_name, "row-1"));
let raw = compose(&Message { .. }, date, "unique");             // RFC 5322 bytes for an SMTP server
```

- `{column}` placeholders, `{{`/`}}` for braces, `{row}` for the row number. An unknown column is an
  error, never an empty value; a value is never read for placeholders itself.
- The PDF side is `pdfcraft_engine::mailmerge`; sending is `pdfcraft-smtp` behind the `Mailer` trait.
- Candidate for storytold/craft-libs (`craft-csv` reads no tables yet).
