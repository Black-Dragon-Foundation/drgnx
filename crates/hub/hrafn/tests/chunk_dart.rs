//! Dart: the grammar has a function's signature and its body side by side; a symbol's span holds both.
//!
//! test-pattern: pure (D).

use hrafn::Lang;
use hrafn::chunk::{BUDGET, chunk_file};

const TEXT: &str = "int twice(int a) {
  return a * 2;
}

abstract class Shape {
  double area();

  String get name => 'shape';

  void draw() {
    print(name);
  }
}
";

/// Proves: a top-level function, a method, a getter with `=>` and an abstract method each have the lines that are
/// theirs, so that reading, replacing and moving one by name takes its body with it.
#[test]
fn a_dart_symbol_holds_the_body_beside_its_signature() {
    saman::entry(|b| {
        let (_, symbols) = chunk_file(
            b,
            crate::set(b),
            "a.dart",
            Lang::parse("dart"),
            false,
            TEXT,
            BUDGET,
        );
        let lines = |name: &str| {
            let found = symbols.iter().find(|s| s.name == name);
            let s = found.unwrap_or_else(|| panic!("no {name} in {symbols:?}"));
            (s.line_start, s.line_end)
        };
        assert_eq!(lines("twice"), (1, 3));
        assert_eq!(lines("Shape"), (5, 13));
        assert_eq!(lines("area"), (6, 6));
        assert_eq!(lines("name"), (8, 8));
        assert_eq!(lines("draw"), (10, 12));
    })
    .unwrap();
}
