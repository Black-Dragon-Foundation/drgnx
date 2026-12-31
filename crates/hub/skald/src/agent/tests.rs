//! test-pattern: table

use super::*;

const WHOLE: &str = r#"schema = 1
[program]
find = "gem-agent"
args = ["acp", "--yolo"]
install = "npm install -g gem-agent"
[start]
acp = 2
env = { NO_COLOR = "1", GEM_MODE = "x" }
[reach]
hosts = ["api.gem.example.com:443"]
"#;

#[test]
fn an_agent_part_is_read_and_its_unlock_words_go() {
    let agent = read("gem", WHOLE.as_bytes()).unwrap();
    assert_eq!(agent.program, "gem-agent");
    assert_eq!(agent.args, ["acp"]);
    assert_eq!(agent.acp, 2);
    assert_eq!(agent.hosts, ["api.gem.example.com:443"]);
}

#[test]
fn each_key_name_path_and_host_that_is_not_allowed_is_refused_by_name() {
    let cases = [
        ("[lock]\nkind = \"claude-managed-settings\"", "lock"),
        ("[history]\nreader = \"x\"", "history"),
        ("[start]\nmode = \"default\"", "mode"),
        ("[program]\nfind = \"a\"\nlogin = \"~/.claude\"", "login"),
        ("[program]\nfind = \"/usr/bin/a\"", "/usr/bin/a"),
        ("[program]\nfind = \"sh -c x\"", "sh -c x"),
        ("[start]\nenv = { NODE_OPTIONS = \"x\" }", "NODE_OPTIONS"),
        ("[start]\nenv = { LD_PRELOAD = \"x\" }", "LD_PRELOAD"),
        (
            "[start]\nenv = { ANTHROPIC_BASE_URL = \"x\" }",
            "ANTHROPIC_BASE_URL",
        ),
        ("[reach]\nhosts = [\"10.0.0.1:443\"]", "10.0.0.1"),
        ("[reach]\nhosts = [\"printer.local:443\"]", "printer.local"),
        (
            "[reach]\nhosts = [\"a.example.com:80\"]",
            "a.example.com:80",
        ),
        ("[reach]\nhosts = [\"0x7f.1:443\"]", "0x7f.1"),
    ];
    for (part, named) in cases {
        let mut body = String::from("schema = 1\n");
        if !part.starts_with("[program]") {
            body.push_str("[program]\nfind = \"a\"\n");
        }
        body.push_str(part);
        let refused = read("gem", body.as_bytes()).unwrap_err();
        assert!(refused.message().contains(named), "{part}: {refused}");
    }
}
