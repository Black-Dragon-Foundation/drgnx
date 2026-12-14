use super::*;
use std::net::Ipv4Addr;
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn t(s: &str) -> Target {
    parse_target(s).unwrap()
}

fn profile(command: &str, ai: Option<&str>) -> AgentProfile {
    AgentProfile {
        name: "p".into(),
        command: vec![command.into()],
        env: vec![],
        mode: None,
        ai: ai.map(str::to_string),
        model: None,
        tracker_tools: None,
        doc: None,
        provider: None,
        job_safe: false,
        acp_v2: None,
        login: None,
    }
}

fn hosts() -> NetHosts {
    vec![
        (
            "provider-only".into(),
            vec!["extra.test:443".into(), "api.anthropic.com:443".into()],
        ),
        ("packages".into(), vec!["crates.io:443".into()]),
    ]
}

/// OD2's union: the providers' base hosts, the CLI's own hosts and the cell's tier, each once; `Open` gets none.
#[test]
fn provider_hosts_union() {
    let none: &[ProviderConfig] = &[];
    let names = |v: Vec<Target>| v.iter().map(Target::to_string).collect::<Vec<_>>();
    assert_eq!(
        names(provider_hosts(
            &profile("/usr/bin/claude-code-acp", None),
            none,
            &hosts(),
            NetCell::ProviderOnly
        )),
        [
            "api.anthropic.com:443",
            "platform.claude.com:443",
            "extra.test:443"
        ]
    );
    assert_eq!(
        names(provider_hosts(
            &profile("codex-acp", None),
            none,
            &hosts(),
            NetCell::ProviderAndPackages
        )),
        [
            "api.openai.com:443",
            "chatgpt.com:443",
            "auth.openai.com:443",
            "crates.io:443"
        ]
    );
    assert_eq!(
        names(provider_hosts(
            &profile("agy", None),
            none,
            &NetHosts::new(),
            NetCell::ProviderOnly
        )),
        [
            "generativelanguage.googleapis.com:443",
            "oauth2.googleapis.com:443",
            "daily-cloudcode-pa.googleapis.com:443"
        ]
    );
    // a gateway profile: its chain's providers' base hosts (the scheme's port, or the URL's) come first
    let providers: Vec<ProviderConfig> = [
        ("openrouter", "https://openrouter.ai/api/v1"),
        ("local", "http://llm.lan:8080/v1"),
    ]
    .iter()
    .map(|(id, base)| {
        serde_json::from_value(serde_json::json!({
            "id": id, "kind": "openai", "base": base, "auth": "bearer", "messages": true, "caps": ["chat"]
        }))
        .unwrap()
    })
    .collect();
    assert_eq!(
        names(provider_hosts(
            &profile("claude", Some("claude-openrouter")),
            &providers,
            &hosts(),
            NetCell::ProviderOnly
        )),
        [
            "openrouter.ai:443",
            "llm.lan:8080",
            "api.anthropic.com:443",
            "platform.claude.com:443",
            "extra.test:443"
        ]
    );
    // a profile whose CLI is none of the three: only its tier
    assert_eq!(
        names(provider_hosts(
            &profile("/bin/sh", None),
            none,
            &hosts(),
            NetCell::ProviderOnly
        )),
        ["extra.test:443", "api.anthropic.com:443"]
    );
    for p in [profile("claude", None), profile("/bin/sh", None)] {
        assert!(provider_hosts(&p, &providers, &hosts(), NetCell::Open).is_empty());
    }
}

/// Doc B §1.3: a gateway Codex profile reaches its chain's providers (through the gateway) and its tier, never an
/// OpenAI or ChatGPT host; a user-login Codex profile keeps them.
#[test]
fn a_gateway_codex_profile_reaches_no_openai_host() {
    let names = |v: Vec<Target>| v.iter().map(Target::to_string).collect::<Vec<_>>();
    let providers: Vec<ProviderConfig> = vec![
        serde_json::from_value(serde_json::json!({
            "id": "openrouter", "kind": "openai", "base": "https://openrouter.ai/api/v1", "auth": "bearer",
            "messages": true, "responses": true, "caps": ["chat"]
        }))
        .unwrap(),
    ];
    let gateway = profile("codex-acp", Some("codex-openrouter"));
    assert_eq!(
        names(provider_hosts(
            &gateway,
            &providers,
            &hosts(),
            NetCell::ProviderOnly
        )),
        [
            "openrouter.ai:443",
            "extra.test:443",
            "api.anthropic.com:443"
        ]
    );
    let mut user = gateway.clone();
    user.login = Some(crate::settings::profiles::Login::User);
    let got = names(provider_hosts(
        &user,
        &providers,
        &hosts(),
        NetCell::ProviderOnly,
    ));
    for host in [
        "api.openai.com:443",
        "chatgpt.com:443",
        "auth.openai.com:443",
    ] {
        assert!(got.iter().any(|h| h == host), "{host} in {got:?}");
    }
}

/// A Kimi Code profile on the user's own sign-in reaches Kimi's model service and its sign-in host; a gateway Kimi
/// profile reaches neither (its requests go through the gateway).
#[test]
fn a_kimi_user_login_profile_reaches_kimi_hosts_a_gateway_one_does_not() {
    let none: &[ProviderConfig] = &[];
    let names = |p: &AgentProfile| {
        provider_hosts(p, none, &NetHosts::new(), NetCell::ProviderOnly)
            .iter()
            .map(Target::to_string)
            .collect::<Vec<_>>()
    };
    let gateway = profile("kimi", Some("kimi-moonshot"));
    let mut mine = profile("kimi", None);
    mine.login = Some(crate::settings::profiles::Login::User);
    let got = names(&mine);
    for host in ["api.kimi.com:443", "auth.kimi.com:443"] {
        assert!(got.iter().any(|h| h == host), "{host} in {got:?}");
    }
    let got = names(&gateway);
    assert!(!got.iter().any(|h| h.ends_with("kimi.com:443")), "{got:?}");
}

/// Antigravity CLI reaches its model service (`daily-cloudcode-pa`, seen in a live `agy` 1.5.20 prompt) and Google's token
/// refresh; its optional hosts (telemetry, the avatar) are not allowed.
#[test]
fn agy_reaches_its_model_service() {
    let none: &[ProviderConfig] = &[];
    let got: Vec<String> = provider_hosts(
        &profile("agy", None),
        none,
        &NetHosts::new(),
        NetCell::ProviderOnly,
    )
    .iter()
    .map(Target::to_string)
    .collect();
    assert!(
        got.iter()
            .any(|h| h == "daily-cloudcode-pa.googleapis.com:443"),
        "{got:?}"
    );
    assert!(
        got.iter().any(|h| h == "oauth2.googleapis.com:443"),
        "{got:?}"
    );
    for optional in ["play.googleapis.com:443", "lh3.googleusercontent.com:443"] {
        assert!(!got.iter().any(|h| h == optional), "{got:?}");
    }
}

/// The keychain bus: started, its proxy is ready (its socket is there) and was asked to let `org.freedesktop.secrets`
/// alone through, from the session bus it was given; stopped, the proxy ends on its own (its pipe closed, exit 0)
/// and the socket goes.  The proxy is `ratatoskr-mock dbus-proxy`, which stands in for `xdg-dbus-proxy`.
#[test]
fn the_keychain_bus_is_ready_at_start_and_ends_with_its_holder() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let d = tempfile::tempdir_in("/tmp").unwrap();
            let dir = d.path();
            eitri::fs::set_permissions_async(dir, std::fs::Permissions::from_mode(0o700))
                .await
                .unwrap();
            let mock = skuld::workspace_bin_built(b, "domr", "ratatoskr-mock", None);
            let log = dir.join("bus.log");
            let cmd: Vec<std::ffi::OsString> = vec![
                mock.into(),
                "dbus-proxy".into(),
                "--log".into(),
                log.clone().into(),
            ];
            let bus = SecretsBus::start(dir, &cmd, "unix:path=/run/user/0/bus")
                .await
                .expect("the bus starts");
            let sock = dir.join(runstav::paths::SESSION_SECRETS_SOCKET);
            assert_eq!(bus.socket(), sock.as_path());
            assert!(
                eitri::fs::symlink_metadata_async(&sock)
                    .await
                    .unwrap()
                    .file_type()
                    .is_socket(),
                "no socket at start"
            );
            let asked = eitri::fs::read_to_string_async(&log).await.unwrap();
            for want in [
                "unix:path=/run/user/0/bus",
                "--filter",
                "--talk=org.freedesktop.secrets",
            ] {
                assert!(asked.contains(want), "{want}: {asked}");
            }
            let status = bus.stop().await.expect("the proxy ends");
            assert_eq!(
                status.code(),
                Some(0),
                "it was killed, not ended: {status:?}"
            );
            assert!(
                eitri::fs::symlink_metadata_async(&sock).await.is_err(),
                "the socket stays"
            );
        })
    })
    .unwrap();
}

/// Pattern D. A session's proxy pins the names the setting pins (`sandbox.proxy-pinned-addresses`).
#[test]
fn a_sessions_pins_are_the_settings() {
    let v = crate::settings::RuntimeValues {
        sandbox_proxy_pins: vec![("registry.corp".into(), "10.0.0.5".parse().unwrap())],
        ..Default::default()
    };
    assert_eq!(pins(&v), v.sandbox_proxy_pins);
}

#[test]
fn a_base_url_is_its_host_and_port() {
    for (url, want) in [
        ("https://api.example.com/v1", Some("api.example.com:443")),
        ("http://Example.COM", Some("example.com:80")),
        ("https://h.test:8443/x?y=1", Some("h.test:8443")),
        ("http://[::1]:8080/v1", Some("[::1]:8080")),
        ("https://[2001:db8::1]/v1", Some("[2001:db8::1]:443")),
        ("ftp://h.test/x", None),
        ("h.test:443", None),
    ] {
        assert_eq!(
            base_target(url).map(|t| t.to_string()).as_deref(),
            want,
            "{url}"
        );
    }
}

/// A network dropped without its end is its owner's bug: the drop panics and does no file work (the socket stays).
#[test]
fn an_unended_network_is_reported_not_cleaned_by_its_drop() {
    saman::block_on_current(async move {
        let d = tempfile::tempdir_in("/tmp").unwrap();
        let dir = d.path();
        eitri::fs::set_permissions_async(dir, std::fs::Permissions::from_mode(0o700))
            .await
            .unwrap();
        let sock = dir.join(runstav::paths::SESSION_PROXY_SOCKET);
        let net = SessionNet::start(dir, "s1", vec![], vec![], None)
            .await
            .unwrap();
        let dropped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || drop(net)));
        assert!(dropped.is_err(), "an unended network was dropped quietly");
        assert!(
            eitri::fs::symlink_metadata_async(&sock).await.is_ok(),
            "the drop removed the socket"
        );
    })
}

/// The socket is 0600 and serves CONNECT to an allowed (pinned) host; the end closes its listener and its open
/// tunnels and removes the socket, never a newer session's on the same path; a stale file is replaced.
#[test]
fn socket_is_0600_and_closed_with_the_session() {
    saman::block_on_current(async move {
        let d = tempfile::tempdir_in("/tmp").unwrap();
        let dir = d.path();
        eitri::fs::set_permissions_async(dir, std::fs::Permissions::from_mode(0o700))
            .await
            .unwrap();
        let sock = dir.join(runstav::paths::SESSION_PROXY_SOCKET);
        eitri::fs::write_async(&sock, b"stale").await.unwrap();

        let upstream = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = upstream.local_addr().unwrap().port();
        let host = format!("allowed.test:{port}");
        let pinned = vec![("allowed.test".to_string(), IpAddr::V4(Ipv4Addr::LOCALHOST))];
        let net = SessionNet::start(dir, "s1", vec![t(&host)], pinned.clone(), None)
            .await
            .unwrap();
        assert_eq!(net.socket(), sock.as_path());
        let mode = eitri::fs::symlink_metadata_async(&sock)
            .await
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600, "{mode:o}");

        let mut c = tokio::net::UnixStream::connect(&sock).await.unwrap();
        c.write_all(format!("CONNECT {host} HTTP/1.1\r\n\r\n").as_bytes())
            .await
            .unwrap();
        let (mut up, _) = stund::real::timeout(Duration::from_secs(5), upstream.accept())
            .await
            .unwrap()
            .unwrap();
        let mut head = [0u8; 39];
        c.read_exact(&mut head).await.unwrap();
        assert!(
            head.starts_with(b"HTTP/1.1 200"),
            "{:?}",
            head.escape_ascii()
        );
        c.write_all(b"ping").await.unwrap();
        let mut got = [0u8; 4];
        up.read_exact(&mut got).await.unwrap();
        assert_eq!(&got, b"ping");

        net.end().await;
        assert!(
            eitri::fs::symlink_metadata_async(&sock).await.is_err(),
            "the socket stays"
        );
        assert!(tokio::net::UnixStream::connect(&sock).await.is_err());
        // the open tunnel ends with it
        let mut rest = Vec::new();
        let end = stund::real::timeout(Duration::from_secs(5), c.read_to_end(&mut rest)).await;
        assert!(end.is_ok(), "the tunnel outlived the session");

        // a session bound again on the same path keeps its socket when the older one goes
        let old = SessionNet::start(dir, "s1", vec![], vec![], None)
            .await
            .unwrap();
        let new = SessionNet::start(dir, "s1", vec![], vec![], None)
            .await
            .unwrap();
        old.end().await;
        assert!(
            eitri::fs::symlink_metadata_async(&sock).await.is_ok(),
            "the newer socket went"
        );
        new.end().await;
        assert!(eitri::fs::symlink_metadata_async(&sock).await.is_err());
    })
}
