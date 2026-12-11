//! The CPU path against the reference vectors. It must agree with the GPU path, because vectors from both land in one
//! index: that's the fallback's premise, and `cpu_and_gpu_agree` in `parity_gpu.rs` holds it.
//!
//! A debug build on macOS ignores every row: unoptimised they took over a minute of the macOS tests job's 45, so
//! runtime.yml's `macos-perf` job runs them there in release (`--release`) instead.

use hrafn_embed::{Device, LocalEmbedder, MODELS, ModelSpec, Tuning};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, OnceLock};

const GTE: &str = "gte-modernbert-base";
const GRANITE: &str = "granite-embedding-small-english-r2";
const CPU: Device = Device::Cpu { threads: 4 };

fn fixture(id: &str) -> Value {
    let text = match id {
        GTE => include_str!("fixtures/gte-modernbert-base.json"),
        GRANITE => include_str!("fixtures/granite-embedding-small-english-r2.json"),
        other => panic!("{other}"),
    };
    serde_json::from_str(text).unwrap()
}

fn vector(v: &Value) -> Vec<f32> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_f64().unwrap() as f32)
        .collect()
}

fn sweep(id: &str) -> Vec<(Vec<u32>, Vec<f32>)> {
    let rows = fixture(id)["sweep"].as_array().unwrap().clone();
    let ids = |v: &Value| {
        v["ids"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x.as_u64().unwrap() as u32)
            .collect()
    };
    rows.iter()
        .map(|v| (ids(v), vector(&v["vector"])))
        .collect()
}

fn spec(id: &str) -> &'static ModelSpec {
    MODELS.iter().find(|m| m.id == id).unwrap()
}

fn dir(id: &str) -> PathBuf {
    PathBuf::from(
        std::env::var("DRGNX_TEST_MODELS").expect("DRGNX_TEST_MODELS names the model volume"),
    )
    .join(id)
}

fn embedder(
    b: &saman::Blocking,
    cell: &'static OnceLock<Mutex<LocalEmbedder>>,
    id: &str,
) -> MutexGuard<'static, LocalEmbedder> {
    let held =
        cell.get_or_init(|| Mutex::new(LocalEmbedder::load(b, spec(id), &dir(id), &CPU).unwrap()));
    saman::lock(held)
}

fn gte(b: &saman::Blocking) -> MutexGuard<'static, LocalEmbedder> {
    static CELL: OnceLock<Mutex<LocalEmbedder>> = OnceLock::new();
    embedder(b, &CELL, GTE)
}

fn granite(b: &saman::Blocking) -> MutexGuard<'static, LocalEmbedder> {
    static CELL: OnceLock<Mutex<LocalEmbedder>> = OnceLock::new();
    embedder(b, &CELL, GRANITE)
}

fn cos(a: &[f32], b: &[f32]) -> f32 {
    let (x, y): (f32, f32) = (a.iter().map(|v| v * v).sum(), b.iter().map(|v| v * v).sum());
    a.iter().zip(b).map(|(p, q)| p * q).sum::<f32>() / (x * y).sqrt()
}

fn length_sweep(model: &mut LocalEmbedder, id: &str) {
    for (ids, want) in sweep(id) {
        let got = model.embed_ids(std::slice::from_ref(&ids)).unwrap();
        let c = cos(&got.vectors[0], &want);
        annall::cli_out(&format!(
            "PARITY {id} cpu length {} cosine {c:.6}",
            ids.len()
        ))
        .unwrap();
        assert!(c >= 0.999, "{id} at {} tokens: {c}", ids.len());
        assert!(got.worst_submit.is_zero());
    }
}

#[test]
#[cfg_attr(
    all(target_os = "macos", debug_assertions),
    ignore = "release only on macOS: runtime.yml's macos-perf runs it"
)]
fn length_sweep_gte() {
    saman::entry(|b| {
        length_sweep(&mut gte(b), GTE);
    })
    .unwrap();
}

#[test]
#[cfg_attr(
    all(target_os = "macos", debug_assertions),
    ignore = "release only on macOS: runtime.yml's macos-perf runs it"
)]
fn length_sweep_granite() {
    saman::entry(|b| {
        length_sweep(&mut granite(b), GRANITE);
    })
    .unwrap();
}

#[test]
#[cfg_attr(
    all(target_os = "macos", debug_assertions),
    ignore = "release only on macOS: runtime.yml's macos-perf runs it"
)]
fn reference_chunks_and_queries_gte() {
    saman::entry(|b| {
        let mut model = gte(b);
        let f = fixture(GTE);
        for row in f["chunks"].as_array().unwrap() {
            let got = model
                .embed_docs(&[row["text"].as_str().unwrap().to_string()])
                .unwrap();
            let c = cos(&got[0], &vector(&row["vector"]));
            annall::cli_out(&format!("PARITY {GTE} cpu chunk cosine {c:.6}")).unwrap();
            assert!(c >= 0.999, "{c}");
        }
        for row in f["queries"].as_array().unwrap() {
            let got = model
                .embed_query(row["text"].as_str().unwrap(), None)
                .unwrap();
            let c = cos(&got, &vector(&row["vector"]));
            annall::cli_out(&format!("PARITY {GTE} cpu query cosine {c:.6}")).unwrap();
            assert!(c >= 0.999, "{c}");
        }
    })
    .unwrap();
}

#[test]
#[cfg_attr(
    all(target_os = "macos", debug_assertions),
    ignore = "release only on macOS: runtime.yml's macos-perf runs it"
)]
fn batched_equals_alone() {
    saman::entry(|b| {
        let mut model = gte(b);
        let batch: Vec<Vec<u32>> = sweep(GTE)
            .into_iter()
            .map(|(ids, _)| ids)
            .filter(|ids| ids.len() <= 130)
            .collect();
        let together = model.embed_ids(&batch).unwrap().vectors;
        for (ids, got) in batch.iter().zip(&together) {
            let alone = model.embed_ids(std::slice::from_ref(ids)).unwrap().vectors;
            let c = cos(&alone[0], got);
            annall::cli_out(&format!(
                "PARITY cpu batched length {} cosine {c:.6}",
                ids.len()
            ))
            .unwrap();
            assert!(c >= 0.99999, "{} tokens: {c}", ids.len());
        }
    })
    .unwrap();
}

#[test]
#[cfg_attr(
    all(target_os = "macos", debug_assertions),
    ignore = "release only on macOS: runtime.yml's macos-perf runs it"
)]
fn baseline_matches_avx2() {
    saman::entry(|b2| {
        let tuning = Tuning {
            baseline_cpu: true,
            ..Default::default()
        };
        let mut plain =
            LocalEmbedder::load_tuned(b2, spec(GRANITE), &dir(GRANITE), &CPU, tuning).unwrap();
        let mut model = granite(b2);
        for (ids, _) in sweep(GRANITE).iter().filter(|(ids, _)| ids.len() <= 130) {
            let a = plain.embed_ids(std::slice::from_ref(ids)).unwrap().vectors;
            let b = model.embed_ids(std::slice::from_ref(ids)).unwrap().vectors;
            let c = cos(&a[0], &b[0]);
            annall::cli_out(&format!(
                "PARITY baseline against dispatched length {} cosine {c:.6}",
                ids.len()
            ))
            .unwrap();
            assert!(c >= 0.99999, "{} tokens: {c}", ids.len());
        }
    })
    .unwrap();
}

#[test]
#[cfg_attr(
    all(target_os = "macos", debug_assertions),
    ignore = "release only on macOS: runtime.yml's macos-perf runs it"
)]
fn normalised() {
    saman::entry(|b| {
        let mut model = granite(b);
        let query = model
            .embed_query("where is the timer removed", None)
            .unwrap();
        assert_eq!(query.len(), 384);
        assert!((query.iter().map(|x| x * x).sum::<f32>() - 1.0).abs() < 1e-5);
    })
    .unwrap();
}
