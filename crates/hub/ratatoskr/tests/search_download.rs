//! The model download against `ratatoskr-mock hf`, the stand-in for the model host (`runtime/conformance/src/bin/`). The mock
//! is found at `RATATOSKR_MOCK`, else beside this test's binary: build it first (`cargo build -p domr --bin ratatoskr-mock`).
//! The engine's rows serve a llama.cpp release archive from the same host; `no_download_on_an_idle_path` runs the real
//! hub with the built-in model of the model volume (`DRGNX_TEST_MODELS`).

#[cfg(feature = "test-hooks")]
use crate::support::FAILED_AFTER;
use crate::support::{self, SETTLED_AFTER, wait_with_hub};
use bifrost::Uri;
use draugr::StdChild as Child;
use holl::proc::{Command, Io};
use holl::settings;
use hrafn_embed::cache::{self, ModelState, model_dir};
use hrafn_embed::{Arch, EngineAsset, ModelFile, ModelSpec, download_bytes};
use muninn::search::engine_install;
use muninn::search::{Consent, DownloadError, download, model_base};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::io::{BufRead, BufReader};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use tempfile::TempDir;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;

const FILES: [(&str, usize); 4] = [
    ("model.safetensors", 300_000),
    ("tokenizer.json", 2_000),
    ("config.json", 100),
    ("1_Pooling/config.json", 50),
];
const CUT_AT: usize = 100_000;

fn mock_bin(b: &saman::Blocking) -> PathBuf {
    let bin = skuld::workspace_bin("ratatoskr-mock", None, Some("RATATOSKR_MOCK"));
    assert!(
        eitri::fs::present(b, &bin),
        "{} is missing: build it first (cargo build -p domr --bin ratatoskr-mock) or name it in RATATOSKR_MOCK",
        bin.display()
    );
    bin
}

fn bytes_of(name: &str, size: usize) -> Vec<u8> {
    let seed = name.len();
    (0..size).map(|i| ((i * 7 + seed) % 251) as u8).collect()
}

/// A model row of leaked strings, whose files sit in the mock's directory beside one that is not in the row.
struct Rig {
    spec: &'static ModelSpec,
    root: TempDir,
    served: TempDir,
    mock: Child,
    base: Uri,
    log: PathBuf,
}

impl Drop for Rig {
    fn drop(&mut self) {
        annall::done(self.mock.kill(), "search_download");
        annall::done(self.mock.wait(), "search_download");
    }
}

fn rig(b2: &saman::Blocking, flags: &[&str]) -> Rig {
    let (root, served) = (TempDir::new().unwrap(), TempDir::new().unwrap());
    let mut files = Vec::new();
    for (name, size) in FILES {
        let (path, bytes) = (served.path().join(name), bytes_of(name, size));
        eitri::fs::create_dir_all(b2, path.parent().unwrap()).unwrap();
        eitri::fs::write(b2, &path, &bytes).unwrap();
        let sum: String = Sha256::digest(&bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        files.push(ModelFile {
            name,
            sha256: Box::leak(sum.into_boxed_str()),
            bytes: size as u64,
        });
    }
    eitri::fs::write(b2, served.path().join("model.onnx"), b"not ours").unwrap();
    let spec = Box::leak(Box::new(ModelSpec {
        id: "tiny",
        repo: "org/tiny",
        revision: "0123456789abcdef0123456789abcdef01234567",
        files: Box::leak(files.into_boxed_slice()),
        dims: 8,
        max_tokens: 16,
        query_prefix: "",
        doc_prefix: "",
        arch: Arch::ModernBert,
        licence: "Apache-2.0",
    }));
    let log = root.path().join("mock.log");
    let mut mock = Command::new(mock_bin(b2))
        .arg("hf")
        .arg("--dir")
        .arg(served.path())
        .arg("--log")
        .arg(&log)
        .args(flags)
        .spawn(b2, Io::Inherit, Io::Pipe, Io::Inherit)
        .unwrap();
    let mut lines = BufReader::new(mock.stdout.take().unwrap()).lines();
    let first = lines.next().unwrap().unwrap();
    let port = first.strip_prefix("MOCK-HF-PORT ").unwrap();
    assert!(
        lines
            .next()
            .unwrap()
            .unwrap()
            .starts_with("MOCK-HF-CDN-PORT")
    );
    let base = format!("http://127.0.0.1:{port}").parse().unwrap();
    Rig {
        spec,
        root,
        served,
        mock,
        base,
        log,
    }
}

impl Rig {
    fn consent(&self) -> Consent {
        Consent {
            model: self.spec.id.to_string(),
            bytes: download_bytes(self.spec),
            at: 1.0,
        }
    }

    async fn run(&self) -> Result<(), DownloadError> {
        self.run_from(&self.base).await
    }

    async fn run_from(&self, base: &Uri) -> Result<(), DownloadError> {
        let root = self.root.path();
        download(self.spec, root, base, &self.consent(), &|_, _| {}).await
    }

    fn dir(&self) -> PathBuf {
        model_dir(self.root.path(), self.spec)
    }

    fn state(&self, b: &saman::Blocking) -> ModelState {
        cache::state(b, self.spec, &self.dir())
    }

    fn requests(&self, b: &saman::Blocking, server: &str) -> Vec<Value> {
        eitri::fs::read_to_string(b, &self.log)
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str::<Value>(l).unwrap())
            .filter(|v| v["server"] == server)
            .collect()
    }
}

#[test]
fn no_consent_never_connects() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let r = rig(b, &[]);
            let root = r.root.path();
            let wrong_size = Consent {
                bytes: 1,
                ..r.consent()
            };
            let wrong_model = Consent {
                model: "other".into(),
                ..r.consent()
            };
            for consent in [wrong_size, wrong_model] {
                let got = download(r.spec, root, &r.base, &consent, &|_, _| {}).await;
                assert_eq!(got, Err(DownloadError::NoConsent));
            }
            assert!(r.requests(b, "resolve").is_empty());
            assert_eq!(r.state(b), ModelState::Missing);
        })
    })
    .unwrap()
}

#[test]
fn download_verifies_and_renames() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let r = rig(b, &[]);
            let seen = Mutex::new(Vec::new());
            let progress = |have, total| saman::lock(&seen).push((have, total));
            let root = r.root.path();
            download(r.spec, root, &r.base, &r.consent(), &progress)
                .await
                .unwrap();
            assert_eq!(r.state(b), ModelState::Ready);
            for (name, _) in FILES {
                assert!(
                    !eitri::fs::present_async(&r.dir().join(format!("{name}.part"))).await,
                    "{name}"
                );
            }
            let seen = seen.into_inner().unwrap();
            let total = download_bytes(r.spec);
            assert!(seen.iter().all(|(_, t)| *t == total));
            assert!(seen.windows(2).all(|w| w[0].0 <= w[1].0), "only forward");
            assert_eq!(seen.last().unwrap().0, total);

            // a second run has nothing to do
            r.run().await.unwrap();
            assert_eq!(r.requests(b, "resolve").len(), FILES.len());
        })
    })
    .unwrap()
}

#[test]
fn fetches_only_the_tables_files() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let r = rig(b, &[]);
            r.run().await.unwrap();
            let mut got: Vec<String> = r
                .requests(b, "resolve")
                .iter()
                .map(|v| v["path"].as_str().unwrap().to_string())
                .collect();
            got.sort();
            let mut want: Vec<String> = FILES
                .iter()
                .map(|(name, _)| format!("/{}/resolve/{}/{name}", r.spec.repo, r.spec.revision))
                .collect();
            want.sort();
            assert_eq!(got, want);
        })
    })
    .unwrap()
}

#[test]
fn follows_the_redirect_to_another_host() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let r = rig(b, &[]);
            r.run().await.unwrap();
            let cdn = r.requests(b, "cdn");
            assert_eq!(
                cdn.len(),
                FILES.len(),
                "each file came from the second host"
            );
            assert!(
                cdn.iter()
                    .all(|v| v["path"].as_str().unwrap().contains("?sig=1"))
            );
            for row in r.requests(b, "resolve").iter().chain(&cdn) {
                assert_eq!(row["credentials"], false, "{row}");
            }
        })
    })
    .unwrap()
}

#[test]
fn refuses_a_redirect_to_plain_http() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let r = rig(b, &["--location", "http://cdn.invalid/f"]);
            assert_eq!(r.run().await, Err(DownloadError::Http(302)));
            assert_eq!(r.state(b), ModelState::Missing);
        })
    })
    .unwrap()
}

#[test]
fn gives_up_after_three_redirects() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let r = rig(b, &["--location", "/again"]);
            assert_eq!(r.run().await, Err(DownloadError::Http(302)));
            assert_eq!(
                r.requests(b, "resolve").len(),
                4,
                "the request and 3 redirects"
            );
        })
    })
    .unwrap()
}

#[test]
fn a_missing_file_is_the_hosts_answer() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let r = rig(b, &[]);
            eitri::fs::remove_file_async(r.served.path().join("config.json"))
                .await
                .unwrap();
            assert_eq!(r.run().await, Err(DownloadError::Http(404)));
        })
    })
    .unwrap()
}

#[test]
fn resume_after_cut() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let cut_at = CUT_AT.to_string();
            let r = rig(b, &["--cut", "model.safetensors", &cut_at]);
            assert_eq!(r.run().await, Err(DownloadError::Offline));
            assert!(matches!(r.state(b), ModelState::Partial { .. }));
            let part = r.dir().join("model.safetensors.part");
            let kept = eitri::fs::metadata_async(&part).await.unwrap().len();
            assert!(kept > 0 && kept <= CUT_AT as u64, "{kept}");

            r.run().await.unwrap();
            assert_eq!(r.state(b), ModelState::Ready);
            let asked = |server: &str, name: &str| {
                let rows = r.requests(b, server);
                let hits = rows
                    .iter()
                    .filter(|v| v["path"].as_str().unwrap().contains(name));
                hits.cloned().collect::<Vec<_>>()
            };
            assert_eq!(
                asked("resolve", "model.safetensors").len(),
                2,
                "a fresh target"
            );
            let cdn = asked("cdn", "model.safetensors");
            assert_eq!(cdn.len(), 2);
            assert_eq!(cdn[0]["range"], Value::Null);
            assert_eq!(cdn[1]["range"], format!("bytes={kept}-"));
        })
    })
    .unwrap()
}

#[test]
fn a_host_that_ignores_range_starts_the_file_over() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let cut_at = CUT_AT.to_string();
            let r = rig(b, &["--cut", "model.safetensors", &cut_at, "--no-range"]);
            assert_eq!(r.run().await, Err(DownloadError::Offline));
            r.run().await.unwrap();
            assert_eq!(r.state(b), ModelState::Ready);
        })
    })
    .unwrap()
}

#[test]
fn a_part_past_the_files_size_is_thrown_away() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let r = rig(b, &[]);
            eitri::fs::create_dir_all_async(r.dir()).await.unwrap();
            eitri::fs::write_async(r.dir().join("config.json.part"), vec![0u8; 500])
                .await
                .unwrap();
            r.run().await.unwrap();
            assert_eq!(r.state(b), ModelState::Ready);
        })
    })
    .unwrap()
}

#[test]
fn bad_sum_never_loads() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let r = rig(b, &["--bad", "config.json"]);
            let got = r.run().await;
            assert_eq!(got, Err(DownloadError::Corrupt("config.json".into())));
            assert_ne!(r.state(b), ModelState::Ready);
            assert!(!eitri::fs::present_async(&r.dir().join("config.json")).await);
            assert!(
                !eitri::fs::present_async(&r.dir().join("config.json.part")).await,
                "not resumed from"
            );
        })
    })
    .unwrap()
}

#[test]
fn offline_is_reported_once() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let r = rig(b, &[]);
            // nothing listens here, and no other socket can be given the port: it is held for the whole test
            let down = eitri::socket::refused_port().unwrap();
            let port = down.port();
            let dead: Uri = format!("http://127.0.0.1:{port}").parse().unwrap();
            assert_eq!(r.run_from(&dead).await, Err(DownloadError::Offline));

            // a host that hangs up: one connection, no second try
            let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = l.local_addr().unwrap().port();
            static SEEN: AtomicUsize = AtomicUsize::new(0);
            saman::spawn("hang-up-host", async move {
                while let Ok((mut s, _)) = l.accept().await {
                    SEEN.fetch_add(1, Ordering::SeqCst);
                    annall::done(s.shutdown().await, "search_download");
                }
            })
            .detach("the host lives as long as the test");
            let hangs_up: Uri = format!("http://127.0.0.1:{port}").parse().unwrap();
            assert_eq!(r.run_from(&hangs_up).await, Err(DownloadError::Offline));
            assert_eq!(SEEN.load(Ordering::SeqCst), 1);
        })
    })
    .unwrap()
}

#[test]
fn mirror_setting_used() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let r = rig(b, &[]);
            let config = TempDir::new().unwrap();
            let file = config.path().join("settings.toml");
            eitri::fs::write_async(&file, format!("search.model-mirror = \"{}\"\n", r.base))
                .await
                .unwrap();
            eitri::fs::set_permissions_async(&file, std::fs::Permissions::from_mode(0o600))
                .await
                .unwrap();
            let loaded = settings::load::load(b, config.path(), &Default::default());
            assert_eq!(loaded.problems, []);
            let mirror = loaded.values.search_model_mirror.as_deref();
            let base = model_base(mirror).unwrap();
            assert_eq!(base.to_string(), r.base.to_string());
            r.run_from(&base).await.unwrap();
            assert_eq!(r.state(b), ModelState::Ready);
        })
    })
    .unwrap()
}

#[test]
fn import_dir_counts_as_ready() {
    saman::entry(|b| {
        let r = rig(b, &[]);
        cache::import(b, r.spec, r.served.path(), &r.dir()).unwrap();
        assert_eq!(r.state(b), ModelState::Ready);
    })
    .unwrap();
}

// ------------------------------------------------------------------------------------------ the engine's asset

/// A tar.gz of ENTRIES (name, bytes, mode), each name written as given: `..` too, which `tar::Header::set_path` refuses.
fn tgz(entries: &[(&str, &[u8], u32)]) -> Vec<u8> {
    let gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    let mut b = tar::Builder::new(gz);
    for (name, data, mode) in entries {
        let mut h = tar::Header::new_old();
        h.as_old_mut().name[..name.len()].copy_from_slice(name.as_bytes());
        h.set_size(data.len() as u64);
        h.set_mode(*mode);
        h.set_entry_type(tar::EntryType::Regular);
        h.set_cksum();
        b.append(&h, *data).unwrap();
    }
    b.into_inner().unwrap().finish().unwrap()
}

const SERVER: &[u8] = b"#!/bin/sh\nexit 0\n";

/// A release archive as llama.cpp's Linux assets are: one folder, the server in it.
fn release() -> Vec<u8> {
    tgz(&[
        ("llama-b1/llama-server", SERVER, 0o755),
        ("llama-b1/libllama.so", b"lib", 0o755),
    ])
}

/// The archive ARCHIVE served by R's host as `engine.tar.gz`, and an asset row for it (leaked) at its sum.
fn asset(b2: &saman::Blocking, r: &Rig, archive: &[u8]) -> &'static EngineAsset {
    eitri::fs::write(b2, r.served.path().join("engine.tar.gz"), archive).unwrap();
    let sum: String = Sha256::digest(archive)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let base = r.base.to_string();
    let url = format!(
        "{}/ggml-org/llama.cpp/resolve/b1/engine.tar.gz",
        base.trim_end_matches('/')
    );
    Box::leak(Box::new(EngineAsset {
        tag: "b1",
        os: "linux",
        arch: "x86_64",
        backend: "vulkan",
        variant: "",
        min_driver: 0,
        runtime: None,
        url: Box::leak(url.into_boxed_str()),
        sha256: Box::leak(sum.into_boxed_str()),
        bytes: archive.len() as u64,
        binary: "llama-b1/llama-server",
    }))
}

fn engine_consent(a: &EngineAsset) -> Consent {
    Consent {
        model: a.id(),
        bytes: a.total_bytes(),
        at: 1.0,
    }
}

#[test]
fn engine_download_needs_consent_for_its_bytes() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let r = rig(b, &[]);
            let a = asset(b, &r, &release());
            let dir = r.root.path().join("engines").join(a.id());
            let short = Consent {
                bytes: a.bytes - 1,
                ..engine_consent(a)
            };
            let other = Consent {
                model: "llama.cpp-b0-linux-x86_64-vulkan".into(),
                ..engine_consent(a)
            };
            for consent in [short, other] {
                let got = engine_install::install(a, &consent, &dir).await;
                assert_eq!(got, Err(DownloadError::NoConsent));
            }
            assert!(r.requests(b, "resolve").is_empty(), "nothing asked");
            assert_eq!(engine_install::installed(b, a, &dir), None);

            let exe = engine_install::install(a, &engine_consent(a), &dir)
                .await
                .unwrap();
            assert_eq!(eitri::fs::read_async(&exe).await.unwrap(), SERVER);
            let mode = eitri::fs::metadata_async(&exe)
                .await
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o111, 0o111, "llama-server runs: {mode:o}");
            assert_eq!(engine_install::installed(b, a, &dir), Some(exe));
            assert!(eitri::fs::is_file_async(&dir.join("bin/llama-b1/libllama.so")).await);
            assert!(
                !eitri::fs::present_async(&dir.join("engine.tar.gz")).await
                    && !eitri::fs::present_async(&dir.join("engine.tar.gz.part")).await,
                "the archive goes once unpacked"
            );
        })
    })
    .unwrap()
}

#[test]
fn archive_entry_outside_dir_is_refused() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let r = rig(b, &[]);
            let a = asset(
                b,
                &r,
                &tgz(&[
                    ("llama-b1/llama-server", SERVER, 0o755),
                    ("../evil", b"escaped", 0o644),
                ]),
            );
            let engines = r.root.path().join("engines");
            let dir = engines.join(a.id());
            let got = engine_install::install(a, &engine_consent(a), &dir).await;
            assert!(
                matches!(&got, Err(DownloadError::Archive(why)) if why.contains("../evil")),
                "{got:?}"
            );
            let mut landed = Vec::new();
            for d in [r.root.path(), &engines, &dir, &dir.join("bin")] {
                if eitri::fs::present_async(&d.join("evil")).await {
                    landed.push(d.display().to_string());
                }
            }
            assert_eq!(landed, Vec::<String>::new(), "nothing outside its folder");
            assert_eq!(engine_install::installed(b, a, &dir), None);
        })
    })
    .unwrap()
}

#[test]
fn wrong_sum_keeps_part_and_says_so() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let r = rig(b, &["--bad", "engine.tar.gz"]);
            let a = asset(b, &r, &release());
            let dir = r.root.path().join("engines").join(a.id());
            let got = engine_install::install(a, &engine_consent(a), &dir).await;
            let part = dir.join("engine.tar.gz.part");
            match &got {
                Err(DownloadError::Corrupt(why)) => {
                    assert!(
                        why.contains("engine.tar.gz") && why.contains(&part.display().to_string()),
                        "it names the file and where it is kept: {why}"
                    );
                }
                other => panic!("{other:?}"),
            }
            assert_eq!(
                eitri::fs::metadata_async(&part).await.unwrap().len(),
                a.bytes,
                "kept whole"
            );
            assert_eq!(engine_install::installed(b, a, &dir), None);
            assert!(
                !eitri::fs::present_async(&dir.join("bin")).await,
                "nothing unpacked"
            );
        })
    })
    .unwrap()
}

/// Pattern C. With the shipped `embed` role (the engine) and no engine installed, tier 2 runs on the built-in model and
/// settles: nothing is fetched from the model host (the mirror is the test host) and no engine folder appears.
#[test]
fn no_download_on_an_idle_path() {
    saman::entry(|b| {
        let r = rig(b, &[]);
        let root = support::Root::new(b);
        let conf = root.dir.path().join("h/c");
        eitri::fs::create_dir_all(b, &conf).unwrap();
        let file = conf.join("settings.toml");
        eitri::fs::write(b, &file, format!("search.model-mirror = \"{}\"\n", r.base)).unwrap();
        eitri::fs::set_permissions(b, &file, std::fs::Permissions::from_mode(0o600)).unwrap();
        let proj = root.dir.path().join("h/proj");
        eitri::fs::create_dir_all(b, &proj).unwrap();
        eitri::fs::write(
            b,
            proj.join("a.el"),
            "(defun a-thing ()\n  \"Do a thing.\")\n",
        )
        .unwrap();
        for args in [
            &["init", "-q"][..],
            &["add", "-A"],
            &["commit", "-q", "-m", "one"],
        ] {
            let st = holl::proc::Command::new("git")
                .arg("-C")
                .arg(&proj)
                .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
                .args(args)
                .status(b)
                .unwrap();
            assert!(st.success(), "git {args:?}");
        }
        let mut hub = support::Hub::start(b, &root, 1);
        let socket = root.socket(b);
        hub.wait_ready(b, &socket);
        let mut c = support::Client::open(b, &socket);
        c.hello(b, &socket);
        c.import_builtin(800);
        let mut id = 1;
        c.send(json!({"id": id, "method": "search/index", "params": {"root": proj}}));
        assert_eq!(c.answer(id).0["result"]["started"], true);
        let s = wait_with_hub(
            &hub,
            b,
            "every chunk has its vector and tier 2 has settled",
            SETTLED_AFTER,
            |last| {
                id += 1;
                c.send(json!({"id": id, "method": "search/status", "params": {"root": proj}}));
                let s = c.answer(id).0["result"].clone();
                *last = s.to_string();
                (s["lag"]["chunks_behind"] == 0
                    && s["lag"]["chunks_total"].as_u64() > Some(0)
                    && (s["tier2"] == "idle" || s["tier2"] == "failed"))
                    .then_some(s)
            },
        );
        assert_eq!(s["tier2"], "idle", "{s}");
        assert_eq!(r.requests(b, "resolve"), Vec::<Value>::new(), "no transfer");
        assert!(
            !eitri::fs::present(b, root.dir.path().join("h/xk/drgnx/engines")),
            "no engine folder"
        );
        hub.end(b);
    })
    .unwrap();
}

/// Pattern C. An install's end reopens the open projects at once: the download drops them (their embedders are
/// formed again) and nothing but the reopen starts them again, since no call names the root afterwards. The model
/// is `test-tiny`, served by `ratatoskr-mock` from its fixtures; `search/list` reads the open flag without opening
/// anything, so the root stays open for more samples than the drop and the reopen take.
#[cfg(feature = "test-hooks")]
#[test]
fn an_install_end_reopens_the_open_projects() {
    saman::entry(|b| {
        let served = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../test/fixtures/test-tiny");
        let tiny = &muninn::search::TEST_TINY;
        let mut mock = Command::new(support::mock_binary(b))
            .arg("hf")
            .arg("--dir")
            .arg(&served)
            .spawn(b, Io::Inherit, Io::Pipe, Io::Inherit)
            .unwrap();
        let mut lines = BufReader::new(mock.stdout.take().unwrap()).lines();
        let first = lines.next().unwrap().unwrap();
        let port = first.strip_prefix("MOCK-HF-PORT ").unwrap().to_owned();
        let _mock = Kill(mock);
        let root = support::Root::new(b);
        let conf = root.dir.path().join("h/c");
        eitri::fs::create_dir_all(b, &conf).unwrap();
        let file = conf.join("settings.toml");
        eitri::fs::write(
            b,
            &file,
            format!("search.model-mirror = \"http://127.0.0.1:{port}\"\n"),
        )
        .unwrap();
        eitri::fs::set_permissions(b, &file, std::fs::Permissions::from_mode(0o600)).unwrap();
        let proj = root.dir.path().join("h/proj");
        eitri::fs::create_dir_all(b, &proj).unwrap();
        eitri::fs::write(
            b,
            proj.join("a.el"),
            "(defun a-thing ()\n  \"Do a thing.\")\n",
        )
        .unwrap();
        for args in [
            &["init", "-q"][..],
            &["add", "-A"],
            &["commit", "-q", "-m", "one"],
        ] {
            let st = Command::new("git")
                .arg("-C")
                .arg(&proj)
                .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
                .args(args)
                .status(b)
                .unwrap();
            assert!(st.success(), "git {args:?}");
        }
        let mut hub = support::Hub::start(b, &root, 1);
        let socket = root.socket(b);
        hub.wait_ready(b, &socket);
        let mut c = support::Client::open(b, &socket);
        c.hello(b, &socket);
        let mut id = 1u64;
        c.send(json!({"id": id, "method": "search/index", "params": {"root": proj}}));
        assert_eq!(c.answer(id).0["result"]["started"], true);
        let open = |c: &mut support::Client, id: &mut u64| {
            *id += 1;
            c.send(json!({"id": *id, "method": "search/list", "params": {}}));
            c.answer(*id).0["result"]["roots"][0]["open"] == true
        };
        assert!(
            open(&mut c, &mut id),
            "the project is open before the install"
        );
        id += 1;
        c.send(
            json!({"id": id, "method": "search/model-download", "params": {
        "model": tiny.id, "consent": {"bytes": download_bytes(tiny)}}}),
        );
        assert_eq!(c.answer(id).0["result"]["started"], true);
        let models = model_dir(&root.dir.path().join("h/xk/drgnx/models"), tiny);
        wait_with_hub(&hub, b, "the model is installed", SETTLED_AFTER, |_| {
            (cache::state(b, tiny, &models) == ModelState::Ready).then_some(())
        });
        // the install row's end comes after the files are in place, and the reopen after the row: the order is forced
        // here, so no sample of the open flag is taken before the reopen has begun (a root read as open then is the
        // old project, not a reopened one)
        let ended = |c: &mut support::Client, id: &mut u64| {
            *id += 1;
            c.send(json!({"id": *id, "method": "__test_projects_ended"}));
            c.answer(*id).0["result"]["ended"].as_u64().unwrap_or(0)
        };
        wait_with_hub(
            &hub,
            b,
            "the reopen ended the old project",
            SETTLED_AFTER,
            |_| (ended(&mut c, &mut id) >= 1).then_some(()),
        );
        let mut streak = 0;
        wait_with_hub(
            &hub,
            b,
            "the project stays open after the install",
            SETTLED_AFTER,
            |_| {
                streak = if open(&mut c, &mut id) { streak + 1 } else { 0 };
                (streak >= 30).then_some(())
            },
        );
        // the reopen ended the old project (its store closed and awaited) before it opened the root again, and once
        assert_eq!(ended(&mut c, &mut id), 1, "one project ended");
        hub.end(b);
    })
    .unwrap();
}

/// Pattern D. One install of a model at a time, through its row: while a download of `test-tiny` runs (its host takes
/// the connection and never answers), a second download joins it (`started: false`) and an import is refused, typed;
/// nothing is installed twice.
#[cfg(feature = "test-hooks")]
#[test]
fn an_import_while_a_download_runs_is_refused_and_a_second_download_joins() {
    saman::entry(|b| {
        let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = silent.local_addr().unwrap().port();
        let (held_tx, held) = std::sync::mpsc::channel();
        saman::spawn_thread("silent-host", move |_b| {
            for sock in silent.incoming().flatten() {
                // kept open, never answered
                if held_tx.send(sock).is_err() {
                    return;
                }
            }
        })
        .unwrap();
        let root = support::Root::new(b);
        let conf = root.dir.path().join("h/c");
        eitri::fs::create_dir_all(b, &conf).unwrap();
        let file = conf.join("settings.toml");
        eitri::fs::write(
            b,
            &file,
            format!("search.model-mirror = \"http://127.0.0.1:{port}\"\n"),
        )
        .unwrap();
        eitri::fs::set_permissions(b, &file, std::fs::Permissions::from_mode(0o600)).unwrap();
        let mut hub = support::Hub::start(b, &root, 1);
        let socket = root.socket(b);
        hub.wait_ready(b, &socket);
        let mut c = support::Client::open(b, &socket);
        c.hello(b, &socket);
        let tiny = &muninn::search::TEST_TINY;
        let download = json!({"model": tiny.id, "consent": {"bytes": download_bytes(tiny)}});
        c.send(json!({"id": 1, "method": "search/model-download", "params": download}));
        assert_eq!(c.answer(1).0["result"]["started"], true);
        // the download has reached the host: it runs
        let _first =
            saman::recv_timeout(b, &held, FAILED_AFTER).expect("the download connects to its host");
        c.send(json!({"id": 2, "method": "search/model-download", "params": download}));
        assert_eq!(c.answer(2).0["result"]["started"], false, "joined");
        let served = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../test/fixtures/test-tiny");
        c.send(json!({"id": 3, "method": "search/model-import", "params": {
        "model": tiny.id, "from": served}}));
        let (a, _) = c.answer(3);
        assert_eq!(a["error"]["code"], "not-allowed", "{a}");
        assert_eq!(a["error"]["path"], "model", "{a}");
        assert!(
            a["error"]["message"]
                .as_str()
                .is_some_and(|m| m.contains("its download runs")),
            "{a}"
        );
        assert!(
            !eitri::fs::present(
                b,
                model_dir(&root.dir.path().join("h/xk/drgnx/models"), tiny)
                    .join("model.safetensors")
            ),
            "nothing imported beside the download"
        );
        hub.end(b);
    })
    .unwrap();
}

/// What happens to one model's install in the proptest.
#[derive(Clone, Debug)]
enum InstallEv {
    Start(muninn::search::install::By),
    Done,
    Fail,
    /// The hub ends and starts again: a new owner (a new run) over the same `runtime.db`, its start story run once or
    /// twice.
    Restart {
        twice: bool,
    },
    /// A restart whose update made runtime.db again (a schema change): the install rows must not go with it.
    Update,
    /// The installed file is deleted, and a reader looks.
    Delete,
    /// The file is put back (by hand: no install).
    PutBack,
}

fn install_ev() -> impl proptest::strategy::Strategy<Value = InstallEv> {
    use muninn::search::install::By;
    proptest::prop_oneof![
        proptest::strategy::Just(InstallEv::Start(By::Download)),
        proptest::strategy::Just(InstallEv::Start(By::Import)),
        proptest::strategy::Just(InstallEv::Done),
        proptest::strategy::Just(InstallEv::Fail),
        proptest::bool::ANY.prop_map(|twice| InstallEv::Restart { twice }),
        proptest::strategy::Just(InstallEv::Update),
        proptest::strategy::Just(InstallEv::Delete),
        proptest::strategy::Just(InstallEv::PutBack),
    ]
}

use proptest::strategy::Strategy as _;

proptest::proptest! {
    #![proptest_config(proptest::prelude::ProptestConfig { cases: 64, ..Default::default() })]

    /// The install's state over random events, restarts included (the State rule's property): every state but
    /// `Installed` has its typed reason; a restart ends every install of the run before it (nothing stays running
    /// across the hub's end: everything ends, and the hub's end stops any install), and its start story run twice is
    /// run once; one install runs at a time; a reader never finds a model ready whose file is gone, and a file put back
    /// by hand is no install. The row is checked against a model of it.
    #[test]
    fn an_install_ends_and_restarts_idempotently(evs in proptest::collection::vec(install_ev(), 1..24)) {
        urdr::schema::testing::as_the_update();
        saman::entry(|b| run_installs(b, evs)).unwrap();
    }
}

/// Pattern D. The proptest's seed of 2026-11-29 (`proptest-regressions/search_download.txt`), replayed by name: an
/// install interrupted by restarts, failed and done while nothing runs, started again, its file deleted while it runs
/// and put back by hand.
#[test]
fn an_install_started_after_restarts_and_its_file_deleted_mid_run() {
    use muninn::search::install::By;
    let evs = vec![
        InstallEv::Restart { twice: false },
        InstallEv::Fail,
        InstallEv::Start(By::Download),
        InstallEv::PutBack,
        InstallEv::Restart { twice: true },
        InstallEv::Restart { twice: true },
        InstallEv::PutBack,
        InstallEv::Fail,
        InstallEv::Restart { twice: true },
        InstallEv::Done,
        InstallEv::Start(By::Download),
        InstallEv::Delete,
        InstallEv::PutBack,
    ];
    saman::entry(|b| run_installs(b, evs)).unwrap();
}

/// Pattern D. An installed model, then an update that makes runtime.db again: the row, and so the install, stay.
#[test]
fn an_installed_model_stays_installed_across_an_update_that_rebuilds_runtime_db() {
    urdr::schema::testing::as_the_update();
    use muninn::search::install::By;
    let evs = vec![
        InstallEv::Start(By::Download),
        InstallEv::Done,
        InstallEv::Update,
        InstallEv::PutBack,
        InstallEv::Update,
        InstallEv::Delete,
    ];
    saman::entry(|b| run_installs(b, evs)).unwrap();
}

/// The hub's end for STORE: its thread stopped and joined, so its connection is closed (on a blocking thread, never a
/// blocking stop on the runtime).
async fn end(stores: (urdr::Store, urdr::Store)) {
    for store in [stores.0, stores.1] {
        saman::spawn_blocking("test: a store ends", move |_b| store.shutdown())
            .await
            .unwrap();
    }
}

/// An update that changes runtime.db's schema: the file is left at a number below the chain's base, so the next open,
/// through the schema manager, backs it up and makes it again, empty.
fn rebuild_runtime_db(hub: &std::path::Path) {
    let c = urdr::open_fixture(&hub.join("runtime.db")).unwrap();
    c.execute("update meta set value = '6' where key = 'schema'", [])
        .unwrap();
}

/// The install property's run of EVS against its model (see `an_install_ends_and_restarts_idempotently`).
fn run_installs(b: &saman::Blocking, evs: Vec<InstallEv>) {
    {
        use muninn::search::install::{By, Event, Install, InstallFailure, Installs, Refused};
        // the body's token steps (the stores' opens) run on this thread, between its awaits (form 5)
        saman::Executor::new(1).unwrap().drive(async move {
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("weights");
            eitri::fs::write_async(&file, b"w").await.unwrap();
            let files = |_: &[String]| vec![(file.clone(), Some(1))];
            // runtime.db (the hub's recovery state) and the file the installs' rows are in
            let open = || {
                let (runtime, _) = vitni::runtime_db::open(b, dir.path()).unwrap();
                let (kept, db) = muninn::search::kept::spawn(b, dir.path()).unwrap();
                ((runtime, kept), Installs::new(db))
            };
            let (mut store, mut i) = open();
            // the model: whether an install of this run runs (and by what), and what the row says otherwise
            let mut model: Option<Install> = None;
            for ev in evs {
                let before = i.row("m").await;
                assert_eq!(before, model, "the row is the model's");
                match ev {
                    InstallEv::Start(by) => {
                        let got = i.apply("m", Event::Start(by)).await;
                        match &model {
                            Some(Install::Installing { by: running, .. }) => {
                                assert_eq!(got, Err(Refused::Running(*running)), "one at a time");
                            }
                            _ => {
                                let Ok(Some(Install::Installing { by: b, .. })) = &got else {
                                    panic!("{got:?}")
                                };
                                assert_eq!(*b, by);
                                model = got.unwrap();
                            }
                        }
                    }
                    InstallEv::Done | InstallEv::Fail => {
                        let e = if matches!(ev, InstallEv::Done) {
                            Event::Done {
                                sha: "s".into(),
                                assets: Vec::new(),
                            }
                        } else {
                            Event::Fail {
                                detail: "cut".into(),
                            }
                        };
                        let got = i.apply("m", e).await;
                        match &model {
                            Some(Install::Installing { .. }) => model = got.unwrap(),
                            _ => assert_eq!(got, Err(Refused::NotRunning)),
                        }
                    }
                    InstallEv::Restart { twice } => {
                        // the old hub has ended (its connection closed) before the new one opens, as a process's end
                        // does: an open racing the old close found the file locked (mrg-h6, the 2026-11-29 seed)
                        drop(i);
                        end(store).await;
                        (store, i) = open();
                        i.at_start(&["m"]).await;
                        let once = i.row("m").await;
                        if twice {
                            i.at_start(&["m"]).await;
                            assert_eq!(i.row("m").await, once, "the start story is idempotent");
                        }
                        if let Some(Install::Installing { .. }) = model {
                            model = Some(Install::Failed {
                                reason: InstallFailure::Interrupted,
                            });
                        }
                    }
                    InstallEv::Update => {
                        // an update that changes runtime.db's schema: the hub ends, runtime.db is made again (empty), the
                        // new hub starts; the row is the file's own and does not move
                        drop(i);
                        end(store).await;
                        rebuild_runtime_db(dir.path());
                        (store, i) = open();
                        i.at_start(&["m"]).await;
                        if let Some(Install::Installing { .. }) = model {
                            model = Some(Install::Failed {
                                reason: InstallFailure::Interrupted,
                            });
                        }
                    }
                    InstallEv::Delete => {
                        annall::done(eitri::fs::remove_file_async(&file).await, "remove");
                        assert_eq!(i.ready("m", files).await, None, "a gone file is no install");
                        if let Some(Install::Installed { .. }) = model {
                            let Some(Install::NotInstalled { .. }) = i.row("m").await else {
                                panic!("an installed row whose file is gone moves")
                            };
                            model = i.row("m").await;
                        }
                    }
                    InstallEv::PutBack => {
                        eitri::fs::write_async(&file, b"w").await.unwrap();
                        let ready = i.ready("m", files).await.is_some();
                        assert_eq!(
                            ready,
                            matches!(model, Some(Install::Installed { .. })),
                            "ready is the row's"
                        );
                    }
                }
                // every state but installed has its reason, typed
                let row = i.row("m").await;
                match &row {
                    Some(Install::Installing { run, by, .. }) => {
                        assert!(!run.is_empty() && matches!(by, By::Download | By::Import))
                    }
                    Some(r @ (Install::Failed { .. } | Install::NotInstalled { .. })) => {
                        assert!(!r.text().is_empty())
                    }
                    Some(Install::Installed { .. }) | None => {}
                }
            }
            // stop from every state: the hub's end ends whatever runs
            drop(i);
            end(store).await;
            let (store, i) = open();
            i.at_start(&["m"]).await;
            assert!(
                !matches!(i.row("m").await, Some(Install::Installing { .. })),
                "nothing runs across the hub's end"
            );
            drop(i);
            end(store).await;
        });
    }
}

/// A mock process that ends with the test, however it ends.
#[cfg(feature = "test-hooks")]
struct Kill(Child);

#[cfg(feature = "test-hooks")]
impl Drop for Kill {
    fn drop(&mut self) {
        annall::done(self.0.kill(), "kill the mock");
        annall::done(self.0.wait(), "reap the mock");
    }
}
