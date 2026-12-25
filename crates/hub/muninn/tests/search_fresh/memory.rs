//! MEASUREMENT (2026-12-25, not to be kept as it is): what one project's search holds: after the index, after its
//! vectors, at rest, what a trim gives back, after the close; and the first question after the memory was pushed out.
//! Two sizes, to part the fixed memory from the memory per vector.

use super::*;

const FUNCTIONS: usize = 50;
const WIDE: usize = 1024;

/// A vector of WIDE numbers from the text, so no two texts share one.
fn wide(text: &str) -> Vec<f32> {
    let mut x = text.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    });
    let mut v: Vec<f32> = (0..WIDE)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x % 2001) as f32 / 1000.0 - 1.0
        })
        .collect();
    let norm = v.iter().map(|n| n * n).sum::<f32>().sqrt();
    v.iter_mut().for_each(|n| *n /= norm);
    v
}

fn wide_ident() -> Identity {
    let mut r = builtin_record(&TEST_TINY, EMBED_TEXT_VERSION);
    r.model_id = "wide".into();
    r.dims = WIDE as u32;
    Identity::new(r, "wide")
}

/// Gives every chunk and path of P its vector, written straight into CACHE: no engine and no tier 2, so the numbers are
/// those of the data. How many it wrote.
async fn fill(p: &Project, cache: &hrafn::VectorCache) -> usize {
    let mut written = 0;
    loop {
        let todo = hrafn::missing(p.store(), cache, 500).await.unwrap();
        if todo.is_empty() {
            return written;
        }
        written += todo.len();
        for kind in [KeyKind::Chunk, KeyKind::Path] {
            let rows: Vec<([u8; 32], Vec<f32>)> = todo
                .iter()
                .filter(|(k, ..)| *k == kind)
                .map(|(_, key, text)| (*key, wide(text)))
                .collect();
            cache.put(kind, WIDE as u32, &rows).await.unwrap();
        }
    }
}

fn proc_file(b: &saman::Blocking, name: &str) -> String {
    let path = format!("/proc/{}/{name}", std::process::id());
    eitri::read_string(b, Path::new(&path), eitri::SMALL_FILE).unwrap()
}

/// A field of this process's status, in MiB.
fn status_mib(b: &saman::Blocking, field: &str) -> u64 {
    let text = proc_file(b, "status");
    let line = text.lines().find(|l| l.starts_with(field)).unwrap();
    line.split_whitespace()
        .nth(1)
        .and_then(|n| n.parse::<u64>().ok())
        .unwrap()
        / 1024
}

/// `RssAnon` and `VmSwap`, in MiB.
fn held(b: &saman::Blocking) -> (u64, u64) {
    (status_mib(b, "RssAnon:"), status_mib(b, "VmSwap:"))
}

fn trim() {
    // SAFETY: it only gives the allocator's free pages back.
    unsafe { libc::malloc_trim(0) };
}

/// Asks the kernel to push every private writable mapping with no file behind it out to swap.
fn push_out(b: &saman::Blocking) {
    for line in proc_file(b, "maps").lines() {
        let mut parts = line.split_whitespace();
        let (Some(range), Some(perms)) = (parts.next(), parts.next()) else {
            continue;
        };
        let name = parts.nth(3).unwrap_or("");
        if !perms.starts_with("rw")
            || !perms.ends_with('p')
            || !(name.is_empty() || name == "[heap]")
        {
            continue;
        }
        let Some((from, to)) = range.split_once('-') else {
            continue;
        };
        let (Ok(from), Ok(to)) = (
            usize::from_str_radix(from, 16),
            usize::from_str_radix(to, 16),
        ) else {
            continue;
        };
        // SAFETY: MADV_PAGEOUT changes no byte: the pages come back as they were at the next touch.
        unsafe { libc::madvise(from as *mut libc::c_void, to - from, libc::MADV_PAGEOUT) };
    }
}

async fn timed_ask(p: &Project, id: &Identity) -> (Duration, usize) {
    let cache = p.cache(id).await.unwrap();
    let q = Query {
        text: "where is the luggage packed".into(),
        scope: Scope::Code,
        k: 10,
        path_weight: hrafn::query::PATH_WEIGHT,
        dir_weight: hrafn::query::DIR_WEIGHT,
    };
    let vector = wide("where is the luggage packed");
    let from = stund::real::instant();
    let answer = hrafn::search(
        p.store(),
        &q,
        hrafn::View::Base,
        Some((&cache, vector.as_slice())),
        &hrafn::now_with(|_, _| None),
    )
    .await
    .unwrap();
    (from.elapsed(), answer.hits.len())
}

/// Writes one step's line at once, so that a run that is stopped still gives its numbers.
fn step(at: Duration, line: String) {
    annall::cli_err(&format!("STEP at {at:?}: {line}")).unwrap();
}

#[test]
fn what_one_projects_search_holds_at_20000_vectors_as_now() {
    measure(4000, None);
}

#[test]
fn what_one_projects_search_holds_at_20000_vectors_2_arenas() {
    measure(4000, Some(2));
}

#[test]
fn what_one_projects_search_holds_at_20000_vectors_4_arenas() {
    measure(4000, Some(4));
}

#[test]
fn what_one_projects_search_holds_at_5000_vectors_as_now() {
    measure(1000, None);
}

#[test]
fn what_one_projects_search_holds_at_5000_vectors_2_arenas() {
    measure(1000, Some(2));
}

#[test]
fn what_one_projects_search_holds_at_5000_vectors_4_arenas() {
    measure(1000, Some(4));
}

fn measure(files: usize, arenas: Option<i32>) {
    // before the first thread of the hub's runtime, as a process would at its start
    if let Some(n) = arenas {
        // SAFETY: it only sets how many arenas the allocator makes from now on.
        assert_eq!(unsafe { libc::mallopt(libc::M_ARENA_MAX, n) }, 1);
    }
    saman::entry(|b| {
        on_hub_runtime(async {
            let since = stund::real::instant();
            let sysfs = power(b, true);
            let start = held(b);
            let never = Some(urdr::pressure::Limits::never_moved());
            let (home, state) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let root = home.path().join("src/p");
            eitri::fs::create_dir_all_async(root.join("core")).await.unwrap();
            git(b, &root, &["init", "-q", "-b", "main"]);
            for f in 0..files {
                let text: String = (0..FUNCTIONS)
                    .map(|n| {
                        format!(
                            "(defun module{f}-step{n} (input)\n  \"Handle step {n} of module {f} for INPUT.\"\n  (let ((value (+ input {n})))\n    (message \"module {f} step {n}: %s\" value)\n    value))\n\n"
                        )
                    })
                    .collect();
                eitri::fs::write_async(root.join(format!("core/m{f}.el")), text)
                    .await
                    .unwrap();
            }
            git(b, &root, &["add", "-A"]);
            git(b, &root, &["commit", "-q", "-m", "many files"]);
            step(since.elapsed(), format!("{files} files of {FUNCTIONS} definitions written; start {start:?}"));
            let p = open_at(b, (home.path(), state.path()), (sysfs.path(), 1), never, hrafn::Config::default()).await;
            let from = stund::real::instant();
            p.refresh_now().await.unwrap();
            step(since.elapsed(), format!("after the index, which took {:?}: {:?}", from.elapsed(), held(b)));
            let id = wide_ident();
            let from = stund::real::instant();
            let written = fill(&p, &p.cache(&id).await.unwrap()).await;
            assert!(written > 0, "no key wants a vector: {:?}", p.status().borrow().clone());
            step(since.elapsed(), format!("{written} vectors written in {:?}: {:?}", from.elapsed(), held(b)));
            let (first, hits) = timed_ask(&p, &id).await;
            step(since.elapsed(), format!("first question {first:?} ({hits} hits): {:?}", held(b)));
            let (second, _) = timed_ask(&p, &id).await;
            step(since.elapsed(), format!("second question {second:?}: {:?}", held(b)));
            let from = stund::real::instant();
            trim();
            step(since.elapsed(), format!("after a trim, which took {:?}: {:?}", from.elapsed(), held(b)));
            push_out(b);
            let out = held(b);
            let (cold, _) = timed_ask(&p, &id).await;
            step(since.elapsed(), format!("pushed out {out:?}, then a question {cold:?}: {:?}", held(b)));
            let (warm, _) = timed_ask(&p, &id).await;
            step(since.elapsed(), format!("the next question {warm:?}: {:?}", held(b)));
            p.close().await;
            drop(p);
            trim();
            step(since.elapsed(), format!("after the close and a trim {:?}; peak {}", held(b), status_mib(b, "VmHWM:")));
        });
        panic!("MEASURED (RssAnon, VmSwap) MiB: the STEP lines above");
    })
    .unwrap();
}
