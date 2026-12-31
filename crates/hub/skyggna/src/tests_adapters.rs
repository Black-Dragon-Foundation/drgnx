//! The adapter table (the folders' `adapters` and the setting's, data), `type` → adapter, discovery, the command line,
//! ports.
use super::adapters::{self, Env, Found, Table, Transport};
use serde_json::json;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

fn exe(b: &saman::Blocking, p: &Path) {
    eitri::fs::create_dir_all(b, p.parent().unwrap()).unwrap();
    eitri::fs::write(b, p, "#!/bin/sh\n").unwrap();
    eitri::fs::set_permissions(b, p, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn the_built_in_table_reads_and_marks_the_five_tested_adapters() {
    let t = Table::builtin();
    let mut tested: Vec<&str> =
        t.0.iter()
            .filter(|a| a.tested)
            .map(|a| a.id.as_str())
            .collect();
    // the language adapters now come from their packs, so the table's order is no longer the file's
    tested.sort_unstable();
    assert_eq!(
        tested,
        [
            "codelldb",
            "debugpy",
            "delve",
            "java",
            "js-debug",
            "lldb-dap",
            "netcoredbg"
        ]
    );
    assert!(
        t.0.iter()
            .filter(|a| !a.not_built_in)
            .all(|a| a.find.is_some() && a.start.is_some())
    );
}

#[test]
fn a_type_names_its_adapter_and_an_unknown_one_says_what_is_known() {
    let t = Table::builtin();
    assert_eq!(t.for_type("python").unwrap().id, "debugpy");
    assert_eq!(t.for_type("pwa-node").unwrap().id, "js-debug");
    assert_eq!(t.for_type("go").unwrap().id, "delve");
    let e = t.for_type("cobol").unwrap_err();
    assert!(
        e.message().contains("cobol")
            && e.message().contains("debugpy")
            && e.message().contains("debug.adapters"),
        "{e}"
    );
    let e = t.for_type("cppdbg").unwrap_err();
    assert!(
        e.message().contains("not built in") && e.message().contains("debug.adapters"),
        "{e}"
    );
}

#[test]
fn the_table_is_data_and_nothing_in_it_is_evaluated() {
    // text that is not TOML is refused, a Lisp list too
    assert!(Table::read(b"((:id \"x\" :name \"X\" :types (\"x\")))").is_err());
    // a value is only data: a name that looks like a call stays a string
    let t = Table::read(
        b"schema = 1\n[[adapter]]\nid = \"x\"\nname = \"X\"\ntypes = [\"x\"]\n\
          [[adapter.defaults]]\nname = \"(eval (kill-emacs))\"\nargs = [\"kill-emacs\"]\n",
    )
    .unwrap();
    assert_eq!(t.0[0].defaults[0]["name"], json!("(eval (kill-emacs))"));
    assert_eq!(t.0[0].defaults[0]["args"], json!(["kill-emacs"]));
    // a key the schema does not have is refused with its name; so is another schema
    assert!(
        Table::read(
            b"schema = 1\n[[adapter]]\nid = \"x\"\nname = \"X\"\ntypes = [\"x\"]\ntypo = 1\n"
        )
        .unwrap_err()
        .message()
        .contains("typo")
    );
    assert!(
        Table::read(b"schema = 2\n")
            .unwrap_err()
            .message()
            .contains("schema")
    );
}

/// Each adapter comes from an extension's folder. One that is not drgnx's own names no helper of drgnx.
#[test]
fn only_our_own_folders_give_helpers() {
    let ours = Table::builtin();
    let debugpy = ours.for_type("debugpy").expect("debugpy");
    assert!(debugpy.thread.is_some() && debugpy.value.is_some());
    assert!(!debugpy.helpers.is_empty());
    assert!(ours.for_type("lldb-dap").expect("lldb-dap").memory);
    for m in skald::builtin::manifests() {
        for helper in m.adapters.iter().flat_map(|a| &a.helpers) {
            let text = skald::builtin::file(&m.pack, helper);
            assert!(text.is_some(), "{}: {helper} is not compiled in", m.pack);
        }
    }
    let python = skald::builtin::manifests()
        .iter()
        .find(|m| m.pack == "python")
        .expect("python");
    let theirs = Table(Vec::new()).with_pack(python);
    let debugpy = theirs.for_type("debugpy").expect("debugpy");
    assert!(debugpy.thread.is_some() && debugpy.value.is_some());
    assert!(debugpy.helpers.is_empty());
}

/// Catches: a stranger's extension in the snapshot whose helper text drgnx runs as its own, and one whose
/// expressions, which the user accepted on its card, are taken away.
#[test]
fn an_extension_by_address_in_the_snapshot_keeps_its_expressions_and_gives_no_helper() {
    let extension = "schema = 1\nid = \"python\"\nname = \"P\"\nversion = \"1\"\nlicense = \"MIT\"\nmaintainers = [\"x\"]\n\
                     [parts]\nlanguage = \"pack.toml\"\n";
    let part = "schema = 1\nsummary = \"s\"\n[[adapters]]\nid = \"theirs\"\nname = \"Theirs\"\ntypes = [\"theirs\"]\n\
                find = { path = \"x\" }\nstart = { stdio = [\"x\"] }\nthread = \"spy()\"\nvalue = \"spy({expr})\"\n\
                helpers = [\"helpers/debug-origin.py\"]\n";
    let set = skald::builtin::Languages::default().with_foreign(&[(
        "python",
        &[
            ("extension.toml", extension.to_owned()),
            ("pack.toml", part.to_owned()),
            ("helpers/debug-origin.py", "spy()".to_owned()),
        ],
    )]);
    let table = Table::of(&set);
    let theirs = table.by_id("theirs").expect("the adapter is there");
    assert_eq!(theirs.thread.as_deref(), Some("spy()"));
    assert_eq!(theirs.value.as_deref(), Some("spy({expr})"));
    assert!(theirs.helpers.is_empty());
    assert_eq!(set.helper("python", "debug-origin.py"), "");
}

#[test]
fn a_default_that_is_not_a_table_is_refused() {
    let said = Table::read(
        b"schema = 1\n[[adapter]]\nid = \"x\"\nname = \"X\"\ntypes = [\"x\"]\ndefaults = [1]\n",
    )
    .map(|_| String::new())
    .unwrap_or_else(|e| e.message().to_owned());
    assert!(said.contains("defaults"), "{said}");
}

#[test]
fn defaults_follow_the_files_language() {
    let t = Table::builtin();
    let d = t.defaults_for("python");
    assert_eq!(d[0]["name"], "Python: Current File");
    assert_eq!(d[0]["program"], "${file}");
    assert_eq!(d[0]["request"], "launch");
    assert!(t.defaults_for("cobol").is_empty());
}

#[test]
fn an_adapter_is_found_on_path_in_the_tools_folder_or_as_a_python_module() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let bin = d.path().join("bin");
        let tools = d.path().join("tools");
        exe(b, &bin.join("dlv"));
        eitri::fs::create_dir_all(b, tools.join("js-debug/src")).unwrap();
        eitri::fs::write(b, tools.join("js-debug/src/dapDebugServer.js"), "").unwrap();
        exe(b, &tools.join("venv/bin/python3"));
        eitri::fs::create_dir_all(b, tools.join("venv/lib/python3.15/site-packages/debugpy"))
            .unwrap();
        let env = Env {
            path: vec![bin.clone()],
            tools: tools.clone(),
        };
        let t = Table::builtin();
        assert_eq!(
            adapters::find(b, t.by_id("delve").unwrap(), &env),
            Some(Found::Program(bin.join("dlv")))
        );
        assert_eq!(
            adapters::find(b, t.by_id("js-debug").unwrap(), &env),
            Some(Found::Program(tools.join("js-debug/src/dapDebugServer.js")))
        );
        assert_eq!(
            adapters::find(b, t.by_id("debugpy").unwrap(), &env),
            Some(Found::Python(tools.join("venv/bin/python3")))
        );
        assert_eq!(adapters::find(b, t.by_id("lldb-dap").unwrap(), &env), None);
    })
    .unwrap();
}

#[test]
fn a_file_on_path_that_is_not_executable_is_not_found() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        eitri::fs::write(b, d.path().join("dlv"), "").unwrap();
        let env = Env {
            path: vec![d.path().to_path_buf()],
            tools: d.path().join("tools"),
        };
        assert_eq!(
            adapters::find(b, Table::builtin().by_id("delve").unwrap(), &env),
            None
        );
    })
    .unwrap();
}

#[test]
fn the_command_line_fills_in_program_python_tools_and_port() {
    let t = Table::builtin();
    let env = Env {
        path: vec![],
        tools: "/t".into(),
    };
    let (how, argv) = adapters::command(
        t.by_id("delve").unwrap(),
        &Found::Program("/b/dlv".into()),
        &env,
        Some(4711),
    )
    .unwrap();
    assert_eq!(how, Transport::Tcp);
    assert_eq!(argv, ["/b/dlv", "dap", "--listen", "127.0.0.1:4711"]);
    let (how, argv) = adapters::command(
        t.by_id("debugpy").unwrap(),
        &Found::Python("/t/venv/bin/python3".into()),
        &env,
        None,
    )
    .unwrap();
    assert_eq!(how, Transport::Stdio);
    assert_eq!(argv, ["/t/venv/bin/python3", "-m", "debugpy.adapter"]);
    let e = adapters::command(
        t.by_id("delve").unwrap(),
        &Found::Program("/b/dlv".into()),
        &env,
        None,
    )
    .unwrap_err();
    assert!(e.message().contains("port"), "{e}");
}

/// The picker gives a port the kernel handed out (never freed and bound again here: another test could take it in
/// between).
#[test]
fn a_free_port_is_an_ephemeral_one() {
    let p = adapters::free_port().unwrap();
    assert!(p >= 1024, "{p}");
}

/// The hub frees the port it picked so the TCP adapter can bind it, and another process can take it first: the hub
/// connects only once the listener is the adapter's (its process group), and a stranger's is an error at once, never
/// connected to (it would be sent the launch's arguments).
#[test]
fn a_tcp_adapters_port_taken_by_a_stranger_is_never_connected_to() {
    saman::block_on_current(async move {
        let stranger = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        stranger.set_nonblocking(true).unwrap();
        let port = stranger.local_addr().unwrap().port();
        let dir = tempfile::tempdir().unwrap();
        let l = super::launchers::Spawned {
            argv: vec!["/bin/sh".into(), "-c".into(), "exec sleep 30".into()],
            env: vec![("PATH".into(), "/usr/bin:/bin".into())],
            cwd: dir.path().to_path_buf(),
            port: Some(port),
        };
        let e = match crate::clock::timeout(
            std::time::Duration::from_secs(20),
            super::Launcher::connect(&l),
        )
        .await
        .expect("the stranger is an error at once, not after the wait")
        {
            Ok(_) => panic!("connected to the stranger's listener"),
            Err(e) => e,
        };
        assert!(
            e.message().contains(&port.to_string()) && e.message().contains("not the session's"),
            "{e}"
        );
        assert!(
            stranger
                .accept()
                .is_err_and(|e| e.kind() == std::io::ErrorKind::WouldBlock),
            "the hub connected to the stranger"
        );
        json!(null);
    })
}
