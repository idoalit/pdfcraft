use pdfcraft_mailmerge::file_name::MAX_NAME;
use pdfcraft_mailmerge::{Unique, sanitize};
use proptest::prelude::*;

#[test]
fn separators_and_device_names_cannot_escape_the_folder() {
    let s = sanitize("../../etc/passwd", "row-1");
    assert!(!s.contains('/') && !s.starts_with('.'));
    assert!(!sanitize("CON.pdf", "row-1").eq_ignore_ascii_case("CON.pdf"));
    assert_eq!(sanitize("  ...  ", "row-7"), "row-7");
}

#[test]
fn repeated_names_get_distinct_numbered_forms() {
    let mut u = Unique::new();
    let a = u.claim("Ani.pdf");
    let b = u.claim("ani.pdf");
    let c = u.claim("ANI.pdf");
    assert_ne!(a.to_lowercase(), b.to_lowercase());
    assert_ne!(b.to_lowercase(), c.to_lowercase());
    assert!(b.ends_with(".pdf") && c.ends_with(".pdf"));
}

proptest! {
    #[test]
    fn sanitized_names_are_one_safe_component(name in "\\PC{0,400}") {
        let s = sanitize(&name, "row-1");
        prop_assert!(!s.is_empty());
        prop_assert!(s.len() <= MAX_NAME);
        prop_assert!(!s.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|']));
        prop_assert!(!s.chars().any(char::is_control));
        prop_assert!(s != "." && s != "..");
    }

    #[test]
    fn claimed_names_stay_unique_and_short(names in proptest::collection::vec("[a-zA-Z]{0,3}(\\.pdf)?", 1..40), long in "a{250,260}") {
        let mut u = Unique::new();
        let mut seen = std::collections::HashSet::new();
        for n in names.iter().map(String::as_str).chain([long.as_str(), long.as_str()]) {
            let c = u.claim(&sanitize(n, "row"));
            prop_assert!(c.len() <= MAX_NAME);
            prop_assert!(seen.insert(c.to_lowercase()));
        }
    }
}
