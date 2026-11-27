use pdfcraft_mailmerge::placeholder::names;
use pdfcraft_mailmerge::{Pattern, PlaceholderError};

fn cols(c: &[&str]) -> Vec<String> {
    c.iter().map(|s| s.to_string()).collect()
}

#[test]
fn placeholders_are_filled_and_escaped_braces_stay() {
    let p = Pattern::compile("Diberikan kepada {nama} ({{peserta}})", &cols(&["nama"])).unwrap();
    assert_eq!(p.render(&cols(&["Ani"])), "Diberikan kepada Ani ({peserta})");
}

#[test]
fn a_value_that_looks_like_a_placeholder_is_not_expanded() {
    let c = cols(&["nama", "email"]);
    let p = Pattern::compile("{nama}", &c).unwrap();
    assert_eq!(p.render(&cols(&["{email}", "x@y.z"])), "{email}");
}

#[test]
fn an_unknown_column_is_an_error_naming_it() {
    let e = Pattern::compile("Halo {nmaa}", &cols(&["nama"])).unwrap_err();
    assert_eq!(e, PlaceholderError::UnknownColumn { name: "nmaa".into() });
}

#[test]
fn unbalanced_braces_are_errors() {
    let c = cols(&["nama"]);
    assert!(matches!(Pattern::compile("{nama", &c), Err(PlaceholderError::Unclosed { at: 1 })));
    assert!(matches!(Pattern::compile("nama}", &c), Err(PlaceholderError::StrayClose { at: 5 })));
    assert!(matches!(Pattern::compile("{ }", &c), Err(PlaceholderError::EmptyName { .. })));
}

#[test]
fn a_single_line_render_cannot_hold_a_line_break() {
    let p = Pattern::compile("Sertifikat {nama}", &cols(&["nama"])).unwrap();
    let line = p.render_line(&cols(&["Ani\r\nBcc: x@evil.test"]));
    assert!(!line.contains('\r') && !line.contains('\n'));
}

#[test]
fn names_lists_each_column_once() {
    assert_eq!(names("{a} {b} {a} {{c}}"), ["a", "b"]);
}
