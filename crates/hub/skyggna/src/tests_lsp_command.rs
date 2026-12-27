//! The data side of the `lsp-command` start kind: the brace words of a server's command line, `{glob:…}`, file URIs and the
//! values a server's answer may put into the launch arguments.
use super::lsp_command::{Vars, expand, file_uri, plain, ready_rule};
use serde_json::json;
use std::path::{Path, PathBuf};
use tulkr::notices::Notice;
use tulkr::ready::{Readiness, State, step};

#[test]
fn the_debuggers_server_is_ready_at_service_ready() {
    let start = State::new(&ready_rule());
    let said = |word: &str| {
        let notice = Notice {
            method: "language/status".into(),
            params: json!({"type": word}),
        };
        step(&start, &notice).readiness()
    };
    assert_eq!(said("Starting"), Readiness::Loading);
    assert_eq!(said("ServiceReady"), Readiness::Ready { proved: true });
    assert_eq!(said("Started"), Readiness::Ready { proved: true });
}

fn vars(tools: &Path) -> Vars {
    Vars {
        tools: tools.to_path_buf(),
        root: PathBuf::from("/work/my project"),
        session: PathBuf::from("/tmp/s1"),
        file: Some(PathBuf::from("/work/my project/A.java")),
    }
}

#[test]
fn brace_words_are_filled_in_and_another_word_is_an_error_naming_it() {
    saman::entry(|b| {
        let v = vars(Path::new("/opt/tools"));
        assert_eq!(
            expand(b, "{tools}/jdk/bin/java", &v).unwrap(),
            "/opt/tools/jdk/bin/java"
        );
        assert_eq!(
            expand(b, "-data={session}/ws", &v).unwrap(),
            "-data=/tmp/s1/ws"
        );
        assert_eq!(
            expand(b, "{root-uri}", &v).unwrap(),
            "file:///work/my%20project"
        );
        assert!(
            expand(b, "config_{os}{arch-suffix}", &v)
                .unwrap()
                .starts_with("config_")
        );
        assert_eq!(expand(b, "no braces", &v).unwrap(), "no braces");
        let e = expand(b, "{nope}", &v).unwrap_err();
        assert!(e.message().contains("unknown {nope}"), "{e}");
        assert!(expand(b, "a { b", &v).is_err());
        assert_eq!(file_uri(Path::new("/a/ü b")), "file:///a/%C3%BC%20b");
    })
    .unwrap();
}

#[test]
fn a_glob_names_exactly_one_file_under_the_tools_folder() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let plugins = dir.path().join("jdtls/plugins");
        eitri::fs::create_dir_all(b, &plugins).unwrap();
        eitri::fs::write(
            b,
            plugins.join("org.eclipse.equinox.launcher_1.6.900.v2024.jar"),
            "",
        )
        .unwrap();
        eitri::fs::write(b, plugins.join("other.jar"), "").unwrap();
        let v = vars(dir.path());
        let got = expand(
            b,
            "{glob:jdtls/plugins/org.eclipse.equinox.launcher_*.jar}",
            &v,
        )
        .unwrap();
        assert!(
            got.ends_with("org.eclipse.equinox.launcher_1.6.900.v2024.jar"),
            "{got}"
        );
        // none, two, no star, a path that leaves the folder
        assert!(
            expand(b, "{glob:jdtls/plugins/nothing_*.jar}", &v)
                .unwrap_err()
                .message()
                .contains("matches nothing")
        );
        eitri::fs::write(b, plugins.join("org.eclipse.equinox.launcher_2.jar"), "").unwrap();
        assert!(
            expand(
                b,
                "{glob:jdtls/plugins/org.eclipse.equinox.launcher_*.jar}",
                &v
            )
            .unwrap_err()
            .message()
            .contains("matches 2 files")
        );
        assert!(expand(b, "{glob:jdtls/plugins/other.jar}", &v).is_err());
        assert!(expand(b, "{glob:../x_*}", &v).is_err());
        assert!(expand(b, "{glob:/etc/p*}", &v).is_err());
    })
    .unwrap();
}

#[test]
fn an_answer_is_a_plain_string_or_a_list_of_plain_strings_and_nothing_else() {
    assert_eq!(plain("k", &json!("a/b")).unwrap(), json!("a/b"));
    assert_eq!(plain("k", &json!(["a", "b"])).unwrap(), json!(["a", "b"]));
    assert_eq!(plain("k", &json!([])).unwrap(), json!([]));
    for hostile in [
        json!({"a": "b"}),
        json!([{"a": "b"}]),
        json!([["x"]]),
        json!(5),
        json!(true),
        json!(null),
        json!("${env:HOME}/x"),
        json!(["fine", "bad ${config:mainClass}"]),
        json!("a".repeat(5000)),
    ] {
        assert!(plain("k", &hostile).is_err(), "{hostile}");
    }
    let many: Vec<String> = (0..9000).map(|i| i.to_string()).collect();
    assert!(plain("k", &json!(many)).is_err());
}
