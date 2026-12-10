use super::*;

fn defs(b: &saman::Blocking, path: &str, text: &str) -> Option<Defs> {
    super::defs(b, &crate::parse_worker::test_set(b), path, text)
}

const RUST: &str = "use std::fmt;\n\
\n\
struct P {\n\
    x: i32,\n\
}\n\
\n\
impl P {\n\
    fn new() -> P {\n\
        P { x: 0 }\n\
    }\n\
\n\
    fn get(&self) -> i32 {\n\
        self.x\n\
    }\n\
}\n\
\n\
const TOP: i32 = 1;\n";

fn name_at(d: &Defs, line: u32) -> Option<(String, Vec<String>)> {
    d.at(line).map(|d| (d.name.clone(), d.path.clone()))
}

#[test]
fn a_match_gets_the_innermost_definition_and_the_names_around_it() {
    saman::entry(|b| {
        let d = defs(b, "src/p.rs", RUST).expect("rust has definitions");
        let (name, path) = name_at(&d, 13).unwrap();
        assert_eq!(name, "get");
        assert_eq!(path.last().map(String::as_str), Some("get"));
        assert!(path.len() >= 2, "the impl around it: {path:?}");
        assert_eq!(name_at(&d, 9).unwrap().0, "new");
        // a struct's field is a definition of its own (kind `field`), inside the struct
        let (name, path) = name_at(&d, 4).unwrap();
        assert_eq!(name, "x");
        assert!(
            path.iter().any(|p| p == "P"),
            "the struct around it: {path:?}"
        );
        assert_eq!(name_at(&d, 3).unwrap().0, "P");
    })
    .unwrap();
}

#[test]
fn a_top_level_line_has_no_context() {
    saman::entry(|b| {
        let d = defs(b, "src/p.rs", RUST).unwrap();
        assert_eq!(d.at(1), None);
        assert_eq!(d.at(2), None);
        assert_eq!(d.at(500), None);
    })
    .unwrap();
}

#[test]
fn elisp_definitions_are_found() {
    saman::entry(|b| {
    let src = ";;; x.el\n(defun drgnx-gateway--queue (p)\n  \"Queue P.\"\n  (push p drgnx-gateway--pending))\n\n(defvar drgnx-x 1)\n";
    let d = defs(b, "lisp/x.el", src).unwrap();
    assert_eq!(name_at(&d, 4).unwrap().0, "drgnx-gateway--queue");
    assert_eq!(d.at(1), None);
}).unwrap();
}

#[test]
fn text_org_and_markdown_have_no_context() {
    saman::entry(|b| {
        assert!(defs(b, "notes.txt", "fn x() {}\n").is_none());
        assert!(defs(b, "README.md", "# Title\n\ntext\n").is_none());
        assert!(defs(b, "notes.org", "* Heading\ntext\n").is_none());
    })
    .unwrap();
}

#[test]
fn a_file_over_two_megabytes_has_no_context() {
    saman::entry(|b| {
        let mut big = String::from("fn f() {\n");
        while big.len() <= MAX_BYTES {
            big.push_str("    let x = 1;\n");
        }
        big.push_str("}\n");
        assert!(defs(b, "big.rs", &big).is_none());
    })
    .unwrap();
}
