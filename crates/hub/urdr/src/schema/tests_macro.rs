//! `schema_tests!`: the tests every file owner gets from its `Schema` (design §4.8 points 1 and 2).

/// For schema `$s` (a path to a `urdr::Schema` const): `the_committed_dump_is_what_the_code_makes`,
/// `migrated_equals_fresh_from_every_dump` and `a_second_open_is_current`. The dumps are the files
/// `schema/<file>/<N>.sql` of the invoking crate; `UPDATE_SCHEMA_DUMPS=1` writes the one at the target. The invoking
/// crate has `tempfile` as a dev-dependency.
#[macro_export]
macro_rules! schema_tests {
    ($s:path) => {
        #[test]
        fn the_committed_dump_is_what_the_code_makes() {
            $crate::schema::testing::with_token(|b| {
                $crate::schema::testing::dump_matches(b, &$s, env!("CARGO_MANIFEST_DIR"))
            });
        }

        #[test]
        fn migrated_equals_fresh_from_every_dump() {
            let tmp = tempfile::tempdir().expect("a temp folder");
            $crate::schema::testing::with_token(|b| {
                $crate::schema::testing::migrated_equals_fresh(
                    b,
                    &$s,
                    env!("CARGO_MANIFEST_DIR"),
                    tmp.path(),
                )
            });
        }

        #[test]
        fn a_second_open_is_current() {
            let tmp = tempfile::tempdir().expect("a temp folder");
            $crate::schema::testing::with_token(|b| {
                $crate::schema::testing::second_open_is_current(b, &$s, tmp.path())
            });
        }
    };
}
