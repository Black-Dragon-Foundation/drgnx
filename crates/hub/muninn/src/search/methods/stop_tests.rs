//! The stop of the download of the model of the AI text, against a mirror of this machine.
//!
//! test-pattern: plain (A): the real search, the real download and a small model that a loopback server gives.

use super::kit_tests::{FakeHost, rig};
use super::{Hub, w};
use crate::search::install::{Gone, Install};
use serde_json::json;
use std::path::Path;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

fn run(f: impl AsyncFnOnce(&saman::Blocking)) {
    saman::entry(|b| saman::Executor::new(2).unwrap().block_on(f(b))).unwrap();
}

/// The `Range` of each request, by where it starts.
type Ranges = Arc<Mutex<Vec<Option<usize>>>>;

/// One request: a whole file is given to its half and then nothing more comes; a range is given to its end.
async fn give(mut to: TcpStream, body: Arc<Vec<u8>>, ranges: Ranges) {
    let mut asked = Vec::new();
    let mut piece = [0u8; 1024];
    while !asked.windows(4).any(|w| w == b"\r\n\r\n") {
        match crate::clock::real(to.read(&mut piece)).await {
            Ok(n) if n > 0 => asked.extend_from_slice(&piece[..n]),
            _ => return,
        }
    }
    let asked = String::from_utf8_lossy(&asked).to_lowercase();
    let from: Option<usize> = asked
        .split("range: bytes=")
        .nth(1)
        .and_then(|r| r.split('-').next())
        .and_then(|n| n.parse().ok());
    saman::lock(&ranges).push(from);
    let all = body.len();
    let (head, part) = match from {
        Some(from) => (
            format!(
                "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {from}-{}/{all}\r\nContent-Length: {}\r\n\r\n",
                all - 1,
                all - from
            ),
            &body[from..],
        ),
        None => (
            format!("HTTP/1.1 200 OK\r\nContent-Length: {all}\r\n\r\n"),
            &body[..all / 2],
        ),
    };
    if crate::clock::real(to.write_all(head.as_bytes()))
        .await
        .is_err()
        || crate::clock::real(to.write_all(part)).await.is_err()
    {
        return;
    }
    // the connection stays open until the other side closes it
    let _closed = crate::clock::real(to.read(&mut piece)).await;
}

/// A small model that the mirror at the port gives, in the place of the model of the AI text.
async fn stand_in(
    b: &saman::Blocking,
    dir: &Path,
    hub: &Hub,
    host: &FakeHost,
) -> (Arc<Vec<u8>>, Ranges) {
    let body: Arc<Vec<u8>> = Arc::new((0..64 * 1024u32).map(|i| (i % 251) as u8).collect());
    let whole = dir.join("whole");
    eitri::replace_file(b, &whole, &body).unwrap();
    let sum = hrafn_embed::cache::sha256_file(b, &whole).unwrap();
    let pin = hrafn_embed::Pin {
        id: hrafn_embed::TEXT_MODEL.id,
        repo: "stand/in",
        revision: "r1",
        file: "stand-in.gguf",
        sha256: Box::leak(sum.into_boxed_str()),
        bytes: body.len() as u64,
        licence: "Apache-2.0",
    };
    hub.stand.set(pin).unwrap();
    let listener = crate::clock::real(TcpListener::bind("127.0.0.1:0"))
        .await
        .unwrap();
    let port = listener.local_addr().unwrap().port();
    let ranges = Ranges::default();
    let (given, seen) = (body.clone(), ranges.clone());
    crate::clock::spawn("test:mirror", async move {
        while let Ok((to, _)) = crate::clock::real(listener.accept()).await {
            crate::clock::spawn("test:mirror-answer", give(to, given.clone(), seen.clone()));
        }
    });
    let line = format!("search.model-mirror = \"http://127.0.0.1:{port}\"\n");
    eitri::replace_file(b, &dir.join("settings.toml"), line.as_bytes()).unwrap();
    host.settings.refresh().await;
    (body, ranges)
}

async fn row(hub: &Hub) -> Option<Install> {
    let search = hub.search.get().unwrap();
    search.installs().row(hrafn_embed::TEXT_MODEL.id).await
}

/// A stop keeps the part that came and is no failure; the next start goes on from it to the file of the right sum;
/// a stop when nothing runs says so; no stop writes a setting.
#[test]
fn a_stopped_download_keeps_its_part_and_the_next_one_goes_on_from_it() {
    run(async |b| {
        let dir = tempfile::tempdir().unwrap();
        let (hub, host, _runtime, _kept) = rig(dir.path()).await;
        let (body, ranges) = stand_in(b, dir.path(), &hub, &host).await;
        let half = body.len() as u64 / 2;
        let id = hrafn_embed::TEXT_MODEL.id;
        let models = crate::search::models_root(&hub.dirs().unwrap().env).join(id);
        let pin = *hub.stand.get().unwrap();
        let whole = models.join(pin.file);
        let part = hrafn_embed::cache::part_path(&models, &pin.model_file());
        let size = |p: &Path| eitri::fs::metadata(b, p).map_or(0, |m| m.len());
        let download = || -> w::DownloadParams {
            serde_json::from_value(json!({"model": id, "consent": {"bytes": body.len()}})).unwrap()
        };
        let stop: w::StopDownloadParams = serde_json::from_value(json!({"model": id})).unwrap();
        assert!(!hub.model_download_stop(&stop), "nothing runs yet");
        let written = eitri::fs::read(b, dir.path().join("settings.toml")).unwrap();

        let mut moved = hub.moved.subscribe();
        assert!(
            hub.model_download(&*host, download())
                .await
                .unwrap()
                .started
        );
        while size(&part) < half {
            tokio::task::yield_now().await;
        }
        assert!(hub.model_download_stop(&stop));
        while matches!(row(&hub).await, Some(Install::Installing { .. })) {
            moved.changed().await.unwrap();
        }
        assert_eq!(
            row(&hub).await,
            Some(Install::NotInstalled {
                reason: Gone::Stopped
            })
        );
        assert_eq!(size(&part), half, "the part that came stays");
        let ask = serde_json::from_value(json!({})).unwrap();
        let said = hub.text_model(&*host, ask).await.unwrap();
        assert_eq!(
            (said.here, said.have, said.error, said.installed),
            (Some(half), None, None, false)
        );
        assert!(!hub.model_download_stop(&stop), "nothing runs any more");
        assert_eq!(
            eitri::fs::read(b, dir.path().join("settings.toml")).unwrap(),
            written,
            "a stop writes no setting"
        );

        assert!(
            hub.model_download(&*host, download())
                .await
                .unwrap()
                .started
        );
        while size(&whole) < body.len() as u64 {
            moved.changed().await.unwrap();
        }
        assert_eq!(
            hrafn_embed::cache::sha256_file(b, &whole).unwrap(),
            pin.sha256
        );
        assert_eq!(*saman::lock(&ranges), [None, Some(body.len() / 2)]);
        hub.close_projects().await;
        host.end().await;
    });
}
