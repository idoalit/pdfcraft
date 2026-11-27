use pdfcraft_mailmerge::{EmailSpec, MergeField, MergeSetup, SetupError, TextStyle, parse_rows, with_row_column};

fn cols(c: &[&str]) -> Vec<String> {
    c.iter().map(|s| s.to_string()).collect()
}

fn setup() -> MergeSetup {
    let mut s = MergeSetup::default();
    s.fields.push(MergeField::column(1, [100.0, 300.0], 400.0, "nama", TextStyle::default()));
    s.output.file_name = "{nama}.pdf".into();
    s
}

#[test]
fn a_setup_survives_a_json_round_trip() {
    let mut s = setup();
    s.email = Some(EmailSpec { subject: "Sertifikat {nama}".into(), ..EmailSpec::default() });
    assert_eq!(MergeSetup::from_json(s.to_json().as_bytes()).unwrap(), s);
}

#[test]
fn a_newer_or_foreign_file_says_so() {
    let newer = setup().to_json().replace("\"version\": 1", "\"version\": 9");
    assert_eq!(MergeSetup::from_json(newer.as_bytes()), Err(SetupError::Version { found: 9 }));
    assert!(matches!(MergeSetup::from_json(b"{\"fields\":[]}"), Err(SetupError::Malformed(_))));
    let extra = setup().to_json().replacen('{', "{\"surprise\": 1,", 1);
    assert!(matches!(MergeSetup::from_json(extra.as_bytes()), Err(SetupError::Malformed(_))));
}

#[test]
fn check_finds_fields_off_the_template_and_unknown_columns() {
    let s = setup();
    assert!(s.check(1, Some(&cols(&["nama"]))).is_ok());
    assert!(matches!(s.check(0, None), Err(SetupError::Page { field: 1, .. })));
    assert!(matches!(s.check(1, Some(&cols(&["email"]))), Err(SetupError::Text { field: 1, .. })));
    assert_eq!(s.unknown_columns(&cols(&["email"])), ["nama"]);
}

#[test]
fn the_row_number_is_a_column_unless_the_table_has_one() {
    let mut s = setup();
    s.output.file_name = "sertifikat-{row}.pdf".into();
    assert!(s.check(1, Some(&cols(&["nama"]))).is_ok());
    assert_eq!(with_row_column(&cols(&["row"])).len(), 1);
}

#[test]
fn an_email_needs_its_recipient_column() {
    let mut s = setup();
    s.email = Some(EmailSpec { recipient_column: "surel".into(), ..EmailSpec::default() });
    assert_eq!(s.check(1, Some(&cols(&["nama"]))), Err(SetupError::RecipientColumn("surel".into())));
}

#[test]
fn row_ranges_pick_each_row_once_in_order() {
    assert_eq!(parse_rows("3,1-2,2", 5).unwrap(), [0, 1, 2]);
    assert_eq!(parse_rows("4-", 5).unwrap(), [3, 4]);
    assert_eq!(parse_rows("", 3).unwrap(), [0, 1, 2]);
    assert!(parse_rows("0", 3).is_err());
    assert!(parse_rows("2-9", 3).is_err());
    assert!(parse_rows("x", 3).is_err());
}
