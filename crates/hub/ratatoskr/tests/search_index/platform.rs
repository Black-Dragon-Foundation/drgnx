//! The GPU rows: CI's Mac has no GPU, so they are ignored there.

use super::*;

/// Pattern C. `gpu:NAME` (test-hooks) runs on that adapter and destroys its device after the first batch; the next
/// batch runs again on the CPU path, says so first, and its vectors are interchangeable with the GPU's.
#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "a GPU row: CI's Mac has no GPU, Metal is a real Mac's"
)]
fn device_loss_requeues_on_cpu() {
    saman::entry(|b| {
        let mut w = Worker::start(b, &format!("gpu:{}", adapter()), &[]);
        let first = w.line(b).unwrap();
        assert_eq!(first["ready"]["device"], "gpu", "{first}");
        let text = "(defun drgnx-hub-call (method params) \"Send METHOD to the hub.\" (ignore method params))";
        w.send(doc(1, &[text]));
        let on_gpu = vectors(&w.line(b).unwrap()).remove(0);
        assert_eq!(on_gpu.len(), DIMS);
        w.send(doc(2, &[text]));
        let fallback = w.line(b).unwrap();
        assert_eq!(fallback["fallback"]["from"], "gpu", "{fallback}");
        assert!(
            fallback["fallback"]["reason"].as_str().is_some(),
            "{fallback}"
        );
        let answer = w.line(b).unwrap();
        assert_eq!(answer["id"], 2, "{answer}");
        let on_cpu = vectors(&answer).remove(0);
        assert!(
            cosine(&on_gpu, &on_cpu) >= 0.999,
            "{}",
            cosine(&on_gpu, &on_cpu)
        );
    })
    .unwrap();
}

/// Pattern C. The GPU path has no address-space cap (a Vulkan driver maps far more than it uses), so the worker reads
/// its peak resident memory between batches. `--test-rss-cap-mb 1` stands for the 1.5 GiB cap, which any worker is
/// over: before a batch it answers the request with the reason (and `exit`) and exits, by itself and cleanly.
#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "a GPU row: CI's Mac has no GPU, Metal is a real Mac's"
)]
fn gpu_worker_exits_over_its_rss_cap() {
    saman::entry(|b| {
        let mut w = Worker::start(
            b,
            &format!("gpu:{}", adapter()),
            &["--test-rss-cap-mb", "1"],
        );
        let first = w.line(b).unwrap();
        assert_eq!(first["ready"]["device"], "gpu", "{first}");
        let long = "word ".repeat(900);
        w.send(doc(1, &[&long, &long, &long]));
        let answer = w.line(b).unwrap();
        assert_eq!(answer["id"], 1, "{answer}");
        let why = answer["error"]
            .as_str()
            .unwrap_or_else(|| panic!("{answer}"));
        assert!(why.contains("memory") && why.contains("cap"), "{why}");
        assert!(w.exit(b).success());
        assert_eq!(w.line(b), None);
    })
    .unwrap();
}

/// Pattern C. The hub sees that exit as the worker's answer, not a crash: no retry, no crash counted, and the next
/// request starts a fresh worker.
#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "a GPU row: CI's Mac has no GPU, Metal is a real Mac's"
)]
fn rss_exit_is_not_a_crash_loop() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (cache, ac) = (tempfile::tempdir().unwrap(), power(b, true));
            let dev = format!("gpu:{}", adapter());
            let e = WorkerEmbedder::new(spec(
                cache.path(),
                ac.path(),
                &["--device", &dev, "--test-rss-cap-mb", "1"],
            ));
            let long = "word ".repeat(900);
            let texts = vec![long.clone(), long.clone(), long];
            let err = e.embed_docs(&texts, false, &gate()).await.unwrap_err();
            assert!(err.0.contains("memory"), "{err:?}");
            let facts = e.facts();
            assert_eq!((facts.crashes, facts.spawns), (0, 1), "{facts:?}");
            let err = e.embed_docs(&texts, false, &gate()).await.unwrap_err();
            assert!(err.0.contains("memory"), "{err:?}");
            let facts = e.facts();
            assert_eq!((facts.crashes, facts.spawns), (0, 2), "{facts:?}");
        })
    })
    .unwrap()
}
