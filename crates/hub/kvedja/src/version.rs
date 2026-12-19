//! What the binary is: `version` and `version --json`.  The commit and the checkout are the binary's stamp ([`crate::stamp`]:
//! written after the build, `unknown` when nobody stamped it).  The build id is the stamp's, else `ratatoskr`'s own.

use serde_json::{Value, json};

/// The drgnx commit this binary was built from (its stamp); `unknown` when nobody stamped it.
pub fn commit() -> &'static str {
    crate::stamp::commit()
}

/// The checkout it was built in (empty when the stamp says none).
pub fn checkout() -> &'static str {
    crate::stamp::checkout()
}

/// The hub protocol version served.
pub const PROTO: u32 = 1;

/// The records format served (records 2: JSON objects).
pub const RECORDS: u32 = 2;

/// The linked SQLite as "3.53.0".
pub fn sqlite() -> String {
    let n = urdr::sqlite_version_number();
    format!("{}.{}.{}", n / 1_000_000, n / 1000 % 1000, n % 1000)
}

/// The schema number each store file kind has in this build.
pub fn schemas() -> std::collections::BTreeMap<String, u32> {
    urdr::schema::all()
        .map(|s| (s.file.to_string(), s.target()))
        .collect()
}

/// `version --json`. BUILD_ID is when the binary was compiled (unix seconds): what tells two builds of one commit
/// apart (`unknown`, the same `HEAD-dirty` while developing). It is the binary crate's own (`ratatoskr::version`), so a
/// change in its sources alone changes it; the caller passes it in.
pub fn json(build_id: &str) -> Value {
    json!({
        "version": env!("CARGO_PKG_VERSION"),
        "commit": commit(),
        "build_id": crate::stamp::build_id().unwrap_or(build_id),
        "proto": PROTO,
        "records": RECORDS,
        "runner_proto": sleipnir::proto::PROTO_VERSION,
        "schemas": schemas(),
        "sqlite": sqlite(),
        "test_hooks": cfg!(feature = "test-hooks"),
    })
}

/// `version`.
pub fn text() -> String {
    format!("ratatoskr {} ({})", env!("CARGO_PKG_VERSION"), commit())
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_json_has_every_key() {
        let v = super::json("1");
        for k in [
            "version",
            "commit",
            "build_id",
            "proto",
            "records",
            "runner_proto",
            "schemas",
            "sqlite",
            "test_hooks",
        ] {
            assert!(v.get(k).is_some(), "{k} missing: {v}");
        }
        assert_eq!(v["proto"], 1);
        assert_eq!(v["records"], 2);
        assert!(v["sqlite"].as_str().unwrap().starts_with("3."), "{v}");
        assert_eq!(v["test_hooks"], cfg!(feature = "test-hooks"));
    }
}
