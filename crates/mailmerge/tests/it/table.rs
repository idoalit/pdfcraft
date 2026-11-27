use pdfcraft_mailmerge::{TableError, read};

#[test]
fn quoted_cells_keep_delimiters_quotes_and_line_breaks() {
    let t = read(b"nama,alamat\r\n\"Budi, S.Kom\",\"Jl. \"\"Mawar\"\"\nNo. 5\"\r\n").unwrap();
    assert_eq!(t.columns, ["nama", "alamat"]);
    assert_eq!(t.rows, [["Budi, S.Kom", "Jl. \"Mawar\"\nNo. 5"]]);
}

#[test]
fn semicolon_and_tab_tables_are_split_on_their_own_delimiter() {
    // A semicolon table whose values hold commas, as Excel in an Indonesian locale writes it.
    let semi = read("\u{feff}nama;nilai\nSiti;8,5\n".as_bytes()).unwrap();
    assert_eq!(semi.columns, ["nama", "nilai"]);
    assert_eq!(semi.rows[0][1], "8,5");
    let tab = read(b"nama\temail\nAni\tani@example.org\n").unwrap();
    assert_eq!(tab.cell(0, "email"), Some("ani@example.org"));
}

#[test]
fn non_utf8_text_is_read_as_windows_1252_and_utf16_by_its_mark() {
    let t = read(b"nama\nJos\xe9\n").unwrap();
    assert_eq!(t.rows[0][0], "José");
    let mut utf16 = vec![0xFF, 0xFE];
    utf16.extend("nama\nRén\n".encode_utf16().flat_map(u16::to_le_bytes));
    assert_eq!(read(&utf16).unwrap().rows[0][0], "Rén");
}

#[test]
fn blank_lines_and_trailing_empty_cells_are_not_data() {
    let t = read(b"nama,email,,\n\nAni,a@x.id,,\n\n").unwrap();
    assert_eq!(t.columns.len(), 2);
    assert_eq!(t.rows.len(), 1);
}

#[test]
fn a_short_row_is_refused_with_its_line() {
    let e = read(b"nama,email\nAni,a@x.id\n\"Budi\nSantoso\"\nCici,c@x.id\n").unwrap_err();
    // The quoted line break moves the bad record to line 3.
    assert_eq!(e, TableError::Ragged { line: 3, expected: 2, found: 1 });
}

#[test]
fn unusable_headers_are_refused() {
    assert!(matches!(read(b"nama,Nama\nA,B\n"), Err(TableError::DuplicateColumn { .. })));
    assert!(matches!(read(b"nama,,email\nA,B,C\n"), Err(TableError::EmptyColumn { index: 2 })));
    assert_eq!(read(b"nama\n"), Err(TableError::NoRows));
    assert_eq!(read(b""), Err(TableError::Empty));
    assert!(matches!(read(b"nama\n\"open\n"), Err(TableError::UnclosedQuote { line: 2 })));
}

#[test]
fn columns_match_ignoring_case_only_when_unambiguous() {
    let t = read(b"Nama,EMAIL\nA,b@c.de\n").unwrap();
    assert_eq!(t.column("nama"), Some(0));
    assert_eq!(t.column("email"), Some(1));
    assert_eq!(t.column("alamat"), None);
}

proptest::proptest! {
    #[test]
    fn hostile_bytes_never_panic(bytes in proptest::collection::vec(proptest::prelude::any::<u8>(), 0..512)) {
        let _ = read(&bytes);
    }
}
