//! The hook engine through the plugin host: `hooks::run` with `PluginHooks` over real fixture plugins
//! (`runtime/plugins/fixtures`, built at test time). Pattern C (handshake): each run's records are the only wait.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use brokkr::test_support::fixture;
use brokkr::{BoxFuture, Host, HostIo, HttpReq, HttpResp, Kv, Level, Limits, Plugin, scan};
use norn::hooks::{HookInput, PluginHooks, Point, Verdict, run};
use serde_json::json;

struct NoKv;

impl Kv for NoKv {
    fn get<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Option<Vec<u8>>> {
        Box::pin(async { None })
    }
    fn put<'a>(&'a self, _: &'a str, _: &'a [u8]) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async { Err("no store".into()) })
    }
    fn delete<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async { Err("no store".into()) })
    }
}

/// A step with no session or job: no HTTP, no store.
struct NoIo;

impl HostIo for NoIo {
    fn http(&self, _: &str, _: HttpReq) -> BoxFuture<'_, Result<HttpResp, String>> {
        Box::pin(async { Err("no network here".to_string()) })
    }
    fn denied(&self, _: &str, _: &str, _: &str) -> BoxFuture<'_, ()> {
        Box::pin(async {})
    }
    fn kv(&self, _: &str) -> &dyn Kv {
        &NoKv
    }
    fn log(&self, _: &str, _: Level, _: &str) {}
}

fn load(b: &saman::Blocking, host: &Host, name: &str) -> Arc<Plugin> {
    let root = fixture(b, name).parent().unwrap().to_path_buf();
    let i = scan(b, &root)
        .into_iter()
        .filter_map(Result::ok)
        .find(|i| i.manifest.name.as_str() == name)
        .unwrap();
    Arc::new(host.load(b, &i, i.hash).unwrap())
}

fn step(point: Point, detail: serde_json::Value) -> HookInput {
    HookInput {
        point,
        session: Some("s-1".into()),
        step: Some(3),
        tool_kind: Some("execute".into()),
        tool: Some("Bash".into()),
        paths: Vec::<PathBuf>::new(),
        command: None,
        detail,
    }
}

#[test]
fn a_spinning_plugin_hook_fails_timed_out_within_the_points_budget() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async {
            let host = Host::new(Limits::default()).unwrap();
            let plugins = [load(b, &host, "slow-hook")];
            let hooks = PluginHooks {
                host: &host,
                io: Arc::new(NoIo),
                refresh: |_: &mut HookInput| {},
            };
            let input = step(
                Point::BeforeTool,
                json!({"tool": {"kind": "execute", "input": {}}}),
            );
            let records = run(
                &input,
                Duration::from_millis(300),
                true,
                &[],
                &plugins,
                &hooks,
            )
            .await;
            assert_eq!(records.len(), 1);
            // the deadline is what is left of the budget when the hook starts, a little under 300 ms on a real clock
            let error = records[0].error.as_deref().unwrap_or("");
            assert!(
                error.starts_with("hook slow-hook failed: timed out (") && error.ends_with(" ms)"),
                "{records:?}"
            );
        })
    })
    .unwrap()
}

#[test]
fn a_plugin_change_is_refused_where_the_site_takes_none_and_refreshed_where_it_does() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async {
            let host = Host::new(Limits::default()).unwrap();
            let plugins = [load(b, &host, "rewrite-commit-msg")];
            let refreshed = AtomicUsize::new(0);
            let hooks = PluginHooks {
                host: &host,
                io: Arc::new(NoIo),
                refresh: |_: &mut HookInput| {
                    refreshed.fetch_add(1, Ordering::SeqCst);
                },
            };
            let input = step(Point::BeforeCommit, json!({"commit": {"message": "merge"}}));
            let budget = Duration::from_secs(10);
            let refused = run(&input, budget, false, &[], &plugins, &hooks).await;
            assert_eq!(
                refused[0].error.as_deref(),
                Some("hook rewrite-commit-msg failed: change is not accepted here")
            );
            assert_eq!(refreshed.load(Ordering::SeqCst), 0);
            let taken = run(&input, budget, true, &[], &plugins, &hooks).await;
            assert_eq!(
                taken[0].verdict,
                Some(Verdict::Change(json!({"message": "merge [checked]"})))
            );
            assert_eq!(refreshed.load(Ordering::SeqCst), 1);
        })
    })
    .unwrap()
}

/// The cost a `before-tool` point adds to one tool call, as the seam pays it: the rules parsed from the setting's
/// value (the hub reads them at every step), the fast path, `run` and `combine`. Three shapes: nothing subscribed,
/// one rule, one rule and one trivial WASM hook (deny-rm-hook, answering allow). Prints p50/p95/max in µs; asserts
/// the hook shape's p95 under 5 ms (design addendum §4.10, `perf/hook-overhead`).
#[test]
#[ignore = "timing: the per-call cost of a before-tool point (run with --ignored --nocapture)"]
fn timing_before_tool_cost_per_call() {
    saman::entry(|b| saman::Executor::new(2).unwrap().drive(async {
    use norn::hooks::{combine, parse_rules, subscribed};
    const N: usize = 2000;
    let host = Host::new(Limits::default()).unwrap();
    let hooked = [load(b, &host, "deny-rm-hook")];
    let none: [Arc<Plugin>; 0] = [];
    let hooks = PluginHooks {
        host: &host,
        io: Arc::new(NoIo),
        refresh: |_: &mut HookInput| {},
    };
    let setting = json!([{"id": "no-rm", "point": "before-tool", "tool_kinds": ["execute"],
                          "command": "^rm\\s+-rf\\s+/", "verdict": "deny", "reason": "no rm -rf /"}]);
    let mut input = step(
        Point::BeforeTool,
        json!({"tool": {"kind": "execute", "name": "Bash", "command": "make all", "input": {"command": "make all"}}}),
    );
    input.command = Some("make all".into());
    let cell = Some(norn::matrix::Cell {
        verdict: norn::matrix::Verdict::Allow,
        limit: None,
    });
    for (shape, with_rules, plugins) in [
        ("nothing subscribed", false, &none[..]),
        ("one rule", true, &none[..]),
        ("one rule + one WASM hook", true, &hooked[..]),
    ] {
        let mut us: Vec<u128> = Vec::with_capacity(N);
        for i in 0..N + 50 {
            let t0 = stund::Instant::now();
            let rules = if with_rules {
                parse_rules(&setting).unwrap()
            } else {
                Vec::new()
            };
            if subscribed(&input, &rules, plugins) {
                let records = run(
                    &input,
                    Duration::from_secs(2),
                    false,
                    &rules,
                    plugins,
                    &hooks,
                )
                .await;
                let out = combine(cell, false, &records);
                assert!(!matches!(out.decision, norn::hooks::Decision::Deny(_)));
            }
            if i >= 50 {
                us.push(t0.elapsed().as_micros());
            }
        }
        us.sort_unstable();
        let (p50, p95, max) = (us[N / 2], us[N * 95 / 100], us[N - 1]);
        annall::cli_out(&format!(
            "before-tool cost, {shape}: p50 {p50} µs, p95 {p95} µs, max {max} µs ({N} calls)"
        ))
        .unwrap();
        if !plugins.is_empty() {
            assert!(p95 < 5_000, "p95 {p95} µs");
        }
    }
})).unwrap()
}
