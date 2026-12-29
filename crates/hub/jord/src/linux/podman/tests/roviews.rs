//! What a `nested-containers` job gets for each read-only mount: a view of the runner's own, never a bind of the folder.

use super::*;
use crate::linux::ownmount::OwnMount;

/// A job with every read-only mount the builder knows, on a runner that allows NESTED for it or not.
fn everything(nested: bool) -> (Vec<String>, Vec<OwnMount>) {
    let mut r = with_runner(|m| {
        m.overlay = Some(Overlay {
            upper: "/r/jobs/j.1/tree.upper".into(),
            work: "/r/jobs/j.1/tree.work".into(),
            below: vec![],
        });
        m.git_ro = Some(crate::gitro::GitRo {
            dir: "/r/jobs/j.1/git".into(),
            objects: "/r/jobs/j.1/git-objects".into(),
        });
        m.caches = vec![CacheMount {
            host: "/r/cache/p/author/sccache".into(),
            inside: "/cache/sccache".into(),
            gate_ro: Some(("/r/cache/p/gate/sccache".into(), "sccache".into())),
        }];
        m.uses = vec![
            UseMount::Dir {
                host: "/r/artifacts/base".into(),
                name: "base".into(),
            },
            UseMount::At {
                host: "/r/artifacts/deps".into(),
                name: "deps".into(),
                at: "vendor".into(),
            },
        ];
    });
    r.features = vec![Feature::InstalledBundle];
    r.keys = Some(KeyMounts {
        helper: "/r/jobs/j.1/drgnx-key".into(),
        vars: vec![],
    });
    let mut ra = RunnerArgs::runner("drgnx-run", "hub1", "drgnx-runner-work-x1a.slice");
    ra.installed_bundle = Some("/r/bin/1".into());
    ra.view = Some(ViewMounts {
        helper: "/r/jobs/j.1/drgnx-view".into(),
        table: "/r/jobs/j.1/view.d".into(),
        failures: "/r/jobs/j.1/view.fail".into(),
        seen: "/r/jobs/j.1/view.seen".into(),
    });
    if nested {
        r.features.push(Feature::NestedContainers);
        ra.allowed = vec![Feature::NestedContainers];
        ra.views = Some("/r/jobs/j.1/ro".into());
    }
    let (args, mounts) = built(&r, &rcaps(), &ra).unwrap();
    (strs(args), mounts)
}

fn volumes(a: &[String]) -> Vec<String> {
    a.windows(2)
        .filter(|w| w[0] == "-v")
        .map(|w| w[1].clone())
        .collect()
}

/// [D] pure (row 9b, 2026-12-22: a job with `nested-containers` took the read-only flag off each bind mount it had, of
/// folders that other jobs read): each read-only mount of such a job is the mount point of an overlay with no upper
/// folder, over the folder that a plain job gets as a bind; no bind of a folder itself is read-only.
#[test]
fn a_nested_jobs_read_only_mounts_are_views_with_no_upper_folder() {
    let (plain, _) = everything(false);
    let (nested, mounts) = everything(true);
    assert_eq!(nested.first().map(String::as_str), Some("create"));
    // what the plain job has read-only: (host, inside)
    let want: Vec<(String, String)> = volumes(&plain)
        .iter()
        .filter_map(|v| {
            let mut w = v.split(':');
            let (host, inside, options) = (w.next()?, w.next()?, w.next()?);
            (options.starts_with("ro") && !inside.starts_with(GATE_CACHE_INSIDE))
                .then(|| (host.into(), inside.into()))
        })
        .collect();
    assert_eq!(want.len(), 8, "every read-only kind: {want:?}");
    let views: Vec<&OwnMount> = mounts.iter().filter(|m| m.upper.is_none()).collect();
    assert_eq!(views.len(), want.len(), "{views:?}");
    let volumes = volumes(&nested);
    for (host, inside) in &want {
        let v = volumes
            .iter()
            .find(|v| v.split(':').nth(1) == Some(inside))
            .unwrap_or_else(|| panic!("no {inside} in {volumes:?}"));
        let source = v.split(':').next().unwrap();
        assert_ne!(source, host, "{inside} is the folder itself");
        let view = views
            .iter()
            .find(|m| Path::new(source).starts_with(crate::linux::ownmount::point(&m.work)))
            .unwrap_or_else(|| panic!("{v} is no view of {views:?}"));
        let shows = view.file.as_ref().unwrap_or(&view.lowers[0]);
        assert_eq!(shows, Path::new(host), "{inside}");
        assert!(view.work.starts_with("/r/jobs/j.1/ro"), "{view:?}");
    }
    // the views come after the layers, each with a work folder of its own
    assert_eq!(mounts.len(), views.len() + 1);
    let mut works: Vec<&PathBuf> = mounts.iter().map(|m| &m.work).collect();
    works.sort();
    works.dedup();
    assert_eq!(works.len(), mounts.len());
}

/// [D] pure: the gate's partition of a cache changes while such a job runs, so no view can show it: the job has none.
#[test]
fn a_nested_job_does_not_see_the_gates_cache() {
    let (plain, _) = everything(false);
    let (nested, mounts) = everything(true);
    let gate = |a: &[String]| a.iter().any(|s| s.contains(GATE_CACHE_INSIDE));
    assert!(gate(&plain) && !gate(&nested), "{nested:?}");
    assert!(
        !mounts
            .iter()
            .any(|m| m.lowers.iter().any(|l| l.starts_with("/r/cache"))),
        "{mounts:?}"
    );
}

/// [D] pure: with no folder for its views a job with `nested-containers` is refused, never given plain binds.
#[test]
fn a_nested_job_with_no_folder_for_its_views_is_refused() {
    let mut r = with_runner(|_| {});
    r.features = vec![Feature::NestedContainers];
    let mut ra = RunnerArgs::runner("drgnx-run", "hub1", "drgnx-runner-work-x1a.slice");
    ra.allowed = vec![Feature::NestedContainers];
    let e = argv(&r, &rcaps(), &ra).unwrap_err();
    assert!(e.message.contains("views"), "{e:?}");
}
