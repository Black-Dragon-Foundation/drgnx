//! Memory and research files adopted once, rendered from their records after, and `MEMORY.md` as the index.
//! test-pattern: D (a temp org folder and work.db; the records as the hub reads them).

use super::*;
use crate::records::adopt::tests::{backdate, one, put};
use crate::records::fixture::{Fix, fixed};
use crate::records::{adopt::adopt, adopt::mirror_refusal};
use serde_json::json;

const RULE: &str = "---\nname: merge-after-green\ndescription: \"Fast-forward main after every green check, without asking\"\nmetadata:\n  node_type: memory\n  type: feedback\n  originSessionId: 00000000-0000-4000-8000-000000000001\n  modified: 2026-11-23T14:02:48.826Z\n---\n\nThe user said: \"merge things into main\".\n\nRelated: [[no-ci-yet]].\n";
const FACT: &str = "---\nname: desktop-builder\ndescription: The desktop builds and tests; the laptop never does\nmetadata:\n  node_type: memory\n  type: reference\n---\nThe desktop is reached over a slow link. Checks run there through the slot queue.\n";
const RESEARCH_A: &str = "# Memory systems: a short survey\n\n## Lessons\n\n1. **Keep memory small** [S1, S2]. Retrieve it on demand.\n2. **Rules outrank memories** [S3].\n3. An uncited point stays in the text.\n\n## Sources\n\n- S1 https://example.org/shared-paper\n- S2 https://example.org/other (snippets)\n- S3 docs/specs/example.md@abc1234\n\nClosing note.\n";
const RESEARCH_B: &str = "# A second study\n\n1. The shared paper shows keyword search wins on names [S1].\n\n## Sources\n\n- S1 https://example.org/shared-paper\n";

async fn adopt_one(f: &Fix, rel: &str, text: &str) -> (PathBuf, AdoptReport) {
    let p = put(f, rel, text).await;
    let r = adopt(
        f.mirrors.lane(),
        &f.db,
        &f.root,
        std::slice::from_ref(&p),
        false,
        false,
    )
    .await
    .unwrap();
    (p, r)
}

use crate::records::adopt::AdoptReport;

async fn count(f: &Fix, kind: &str) -> String {
    one(
        f,
        "select cast(count(*) as text) from entity where kind = ?1 and retired_tx is null",
        vec![kind.to_owned()],
    )
    .await
}

#[test]
fn adopting_the_memory_fixture_gives_one_record_per_file_and_no_mirror() {
    saman::block_on_current(async move {
        let f = fixed().await;
        for (rel, text) in [
            ("kb/memory/merge-after-green.md", RULE),
            ("kb/memory/desktop-builder.md", FACT),
        ] {
            let (p, r) = adopt_one(&f, rel, text).await;
            assert!(r.problems.is_empty(), "{:?}", r.problems);
            assert_eq!(r.adopted.len(), 1);
            // the file is left as it is, and it is no mirror of its record: the records are the one store
            assert_eq!(
                eitri::fs::read_to_string_async(&p).await.unwrap(),
                text,
                "{rel}"
            );
            assert!(
                !super::super::mirror::live(&f.db)
                    .await
                    .unwrap()
                    .contains(&p),
                "{rel} is a mirror"
            );
        }
        assert_eq!(count(&f, "memory").await, "2");
        let id = norn::write::memory::memory_id(&Scope::Org, "merge-after-green");
        let m =
            f.db.read(move |c| Ok(mem::read(c, &id).unwrap().unwrap()))
                .await
                .unwrap();
        assert_eq!(m.fields.authority, Authority::Rule);
        let norn::lifecycle::validity::State::Active { confirmed_at, .. } = m.state else {
            panic!("{:?}", m.state);
        };
        assert_eq!(confirmed_at, parse_iso("2026-11-23T14:02:48.826Z"));
    })
}

#[test]
fn the_file_of_a_research_that_was_written_as_a_record_has_its_headings() {
    let fields = ResearchFields {
        title: "A study".into(),
        question: Some("What holds?".into()),
        method: None,
        head: "1. It holds [S1].".into(),
        sources: vec![SourceLine {
            n: 1,
            rest: "https://example.org/a".into(),
            locator: "https://example.org/a".into(),
        }],
        tail: String::new(),
        no_final_newline: false,
        scope: Scope::Org,
        path: None,
        for_ids: Vec::new(),
        asked_words: None,
        read_how: ReadHow::FirstHand,
    };
    let text = research_text(&Research {
        id: "research:a".into(),
        fields,
        source_ids: Vec::new(),
        modified: 0.0,
    });
    assert_eq!(
        text,
        "# A study\n\n## Question\n\nWhat holds?\n\n## Findings\n\n1. It holds [S1].\n\n## Sources\n\n- S1 https://example.org/a\n"
    );
    let parsed = saga::research::parse_research(&text, "a.md").unwrap();
    assert_eq!(
        (parsed.title.as_str(), parsed.sources.len()),
        ("A study", 1)
    );
}

#[test]
fn adopting_a_memory_file_without_frontmatter_fails_naming_it() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let (p, r) = adopt_one(&f, "kb/memory/plain.md", "just some text\n").await;
        assert!(r.adopted.is_empty());
        assert_eq!(r.problems.len(), 1, "{:?}", r.problems);
        assert_eq!(r.problems[0].file, p.to_string_lossy());
        assert_eq!(count(&f, "memory").await, "0");
    })
}

#[test]
fn adopting_a_dangling_wikilink_becomes_a_wanted_name() {
    saman::block_on_current(async move {
        let f = fixed().await;
        adopt_one(&f, "kb/memory/merge-after-green.md", RULE).await;
        let id = norn::write::memory::memory_id(&Scope::Org, "merge-after-green");
        let wanted =
            f.db.read(move |c| Ok(mem::read(c, &id).unwrap().unwrap().wanted))
                .await
                .unwrap();
        assert_eq!(wanted, ["no-ci-yet"]);
    })
}

#[test]
fn adopting_the_research_fixture_rerenders_each_and_the_survey_gives_41_sources() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let (p, r) = adopt_one(&f, "docs/research/drgnx/2026-11-28-a.md", RESEARCH_A).await;
        assert!(r.problems.is_empty(), "{:?}", r.problems);
        assert_eq!(
            eitri::fs::read_to_string_async(&p).await.unwrap(),
            RESEARCH_A
        );
        assert_eq!(count(&f, "source").await, "3");
        assert_eq!(
            count(&f, "finding").await,
            "2",
            "only cited numbered claims"
        );
        let mut survey = String::from("# Survey\n\n## Sources\n\n");
        for i in 1..=41 {
            survey.push_str(&format!("- S{i} https://example.org/s{i}\n"));
        }
        let (p, r) = adopt_one(&f, "docs/research/drgnx/2026-11-28-survey.md", &survey).await;
        assert!(r.problems.is_empty(), "{:?}", r.problems);
        assert_eq!(eitri::fs::read_to_string_async(&p).await.unwrap(), survey);
        assert_eq!(count(&f, "source").await, "44");
    })
}

#[test]
fn a_dry_run_of_a_research_names_its_sources_and_findings() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let p = put(&f, "docs/research/drgnx/2026-11-28-a.md", RESEARCH_A).await;
        let mut runs = Vec::new();
        for dry in [true, false] {
            let lane = f.mirrors.lane();
            let paths = std::slice::from_ref(&p);
            let r = adopt(lane, &f.db, &f.root, paths, dry, false)
                .await
                .unwrap();
            assert!(r.problems.is_empty(), "{:?}", r.problems);
            runs.push(r.adopted[0].created.clone());
        }
        // the research, its 3 sources and 2 findings
        assert_eq!(runs[1].len(), 6, "{:?}", runs[1]);
        assert_eq!(runs[0], runs[1]);
    })
}

#[test]
fn two_research_records_citing_one_url_share_one_source() {
    saman::block_on_current(async move {
        let f = fixed().await;
        adopt_one(&f, "docs/research/drgnx/2026-11-28-a.md", RESEARCH_A).await;
        adopt_one(&f, "docs/research/drgnx/2026-11-29-b.md", RESEARCH_B).await;
        assert_eq!(count(&f, "research").await, "2");
        assert_eq!(
            count(&f, "source").await,
            "3",
            "the shared paper is one source"
        );
        let n = one(
            &f,
            "select cast(count(*) as text) from link l join entity d on d.n = l.dst where l.kind = 'cites' \
             and d.id = ?1 and l.tx_to = ?2",
            vec![
                norn::write::research::source_id("https://example.org/shared-paper"),
                urdr::graph::schema::SENTINEL.to_string(),
            ],
        )
        .await;
        assert_eq!(n, "2", "both findings cite it");
    })
}

#[test]
fn an_adopted_memory_file_is_not_imported_again_by_the_walker() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let (p, _) = adopt_one(&f, "kb/memory/desktop-builder.md", FACT).await;
        eitri::fs::write_async(&p, FACT.replace("slow link", "fast link"))
            .await
            .unwrap();
        let r = f.import(None, false).await;
        assert!(
            r.files.iter().all(|x| Path::new(&x.path) != p),
            "the walker does not read memory files: {:?}",
            r.files
        );
        let id = norn::write::memory::memory_id(&Scope::Org, "desktop-builder");
        let body =
            f.db.read(move |c| Ok(mem::read(c, &id).unwrap().unwrap().fields.body))
                .await
                .unwrap();
        assert!(
            body.contains("slow link"),
            "the record did not take the edit"
        );
    })
}

#[test]
fn no_pass_makes_a_memory_mirror_or_a_memory_index_file() {
    saman::block_on_current(async move {
        let f = fixed().await;
        adopt_one(&f, "kb/memory/desktop-builder.md", FACT).await;
        adopt_one(&f, "kb/memory/merge-after-green.md", RULE).await;
        // a research mirror gives the pass an org folder to work in
        adopt_one(&f, "docs/research/drgnx/2026-11-28-a.md", RESEARCH_A).await;
        render_all(f.mirrors.lane(), &f.db).await.unwrap();
        assert!(
            eitri::fs::read_to_string_async(f.root.join("kb/memory/MEMORY.md"))
                .await
                .is_err(),
            "a MEMORY.md was written"
        );
        let live = super::super::mirror::live(&f.db).await.unwrap();
        assert!(
            live.iter()
                .all(|p| !p.starts_with(f.root.join("kb/memory"))),
            "{live:?}"
        );
        let (_, r) = adopt_one(&f, "kb/memory/desktop-builder.md", FACT).await;
        assert!(r.problems.is_empty());
        assert!(
            mirror_refusal(&f.db, &f.root.join("kb/memory/desktop-builder.md"))
                .await
                .unwrap()
                .is_none(),
            "a memory file is no mirror"
        );
    })
}

#[test]
fn a_second_adoption_of_the_same_files_changes_nothing() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let read = |f: &Fix| {
            let id = norn::write::memory::memory_id(&Scope::Org, "merge-after-green");
            let db = f.db.clone();
            async move {
                db.read(move |c| Ok(mem::read(c, &id).unwrap().unwrap()))
                    .await
                    .unwrap()
            }
        };
        adopt_one(&f, "kb/memory/merge-after-green.md", RULE).await;
        let before = read(&f).await;
        let id = norn::write::memory::memory_id(&Scope::Org, "merge-after-green");
        async fn version(f: &Fix, id: &str) -> String {
            one(
                f,
                "select cast(ver as text) from entity where id = ?1",
                vec![id.to_owned()],
            )
            .await
        }
        let tx_before = version(&f, &id).await;
        adopt_one(&f, "kb/memory/merge-after-green.md", RULE).await;
        let after = read(&f).await;
        assert_eq!(before.modified, after.modified);
        assert_eq!(before.state, after.state);
        assert_eq!(
            tx_before,
            version(&f, &id).await,
            "the second run wrote a row"
        );
        assert_eq!(count(&f, "memory").await, "1");
    })
}

#[test]
fn an_adopted_memory_has_the_time_of_its_file_never_the_time_of_the_import() {
    saman::block_on_current(async move {
        let f = fixed().await;
        adopt_one(&f, "kb/memory/merge-after-green.md", RULE).await;
        let id = norn::write::memory::memory_id(&Scope::Org, "merge-after-green");
        let m =
            f.db.read(move |c| Ok(mem::read(c, &id).unwrap().unwrap()))
                .await
                .unwrap();
        assert_eq!(Some(m.modified), parse_iso("2026-11-23T14:02:48.826Z"));
    })
}

/// A live research whose file the user keeps out: its mirror ends, and no later pass makes it a mirror again.
#[test]
fn a_research_with_a_denied_file_is_not_attached_again() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let f = fixed().await;
            let (p, _) = adopt_one(&f, "docs/research/drgnx/2026-11-28-a.md", RESEARCH_A).await;
            // another mirror, so the pass has an org folder to render under
            adopt_one(
                &f,
                "docs/plans/drgnx/w.md",
                crate::records::adopt::tests::SMALL,
            )
            .await;
            let entries = json!([{"kind": "file", "path": p}]);
            f.deny_file(b, &json!({"version": 1, "entries": entries}).to_string());
            let writer = f.db.graph_writer().unwrap();
            super::super::mirror::apply_privacy(
                f.mirrors.lane(),
                &f.db,
                writer,
                f.deny.held().now(),
            )
            .await
            .unwrap();
            assert_eq!(count(&f, "research").await, "1", "the record itself stays");
            assert_eq!(render_all(f.mirrors.lane(), &f.db).await.unwrap(), 0);
            let live = super::super::mirror::live(&f.db).await.unwrap();
            assert!(!live.contains(&p), "{live:?}");
            assert_eq!(
                eitri::fs::read_to_string_async(&p).await.unwrap(),
                RESEARCH_A
            );
        })
    })
    .unwrap();
}

#[test]
fn a_memory_mirror_an_older_hub_made_is_ended_and_its_file_kept() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let (p, _) = adopt_one(&f, "kb/memory/desktop-builder.md", FACT).await;
        // the row an older hub left for the memory's file
        let id = norn::write::memory::memory_id(&Scope::Org, "desktop-builder");
        super::super::mirror::attach(f.mirrors.lane(), &f.db, &p, &id, MEMORY, Some(&f.root))
            .await
            .unwrap();
        assert!(
            super::super::mirror::live(&f.db)
                .await
                .unwrap()
                .contains(&p)
        );
        let index = put(&f, "kb/memory/MEMORY.md", "# index\n").await;
        super::super::mirror::attach(f.mirrors.lane(), &f.db, &index, &id, MEMORY, Some(&f.root))
            .await
            .unwrap();
        let index_before = eitri::fs::read_to_string_async(&index).await.unwrap();
        render_all(f.mirrors.lane(), &f.db).await.unwrap();
        let live = super::super::mirror::live(&f.db).await.unwrap();
        assert!(!live.contains(&p), "{live:?}");
        for path in [&p, &index] {
            assert!(
                matches!(
                    super::super::mirror::state(&f.db, path).await.unwrap(),
                    Some(super::super::mirror::State::Detached {
                        why: super::super::mirror::DetachWhy::RecordOnly,
                        ..
                    })
                ),
                "{path:?}"
            );
        }
        assert!(
            eitri::fs::read_to_string_async(&p).await.is_ok(),
            "the file stays"
        );
        assert_eq!(
            eitri::fs::read_to_string_async(&index).await.unwrap(),
            index_before,
            "MEMORY.md keeps its bytes"
        );
    })
}

#[test]
fn the_import_makes_one_record_per_file_and_names_each_refusal() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let mut paths = Vec::new();
        for i in 0..5 {
            let text = FACT.replace("desktop-builder", &format!("fact-{i}"));
            paths.push(put(&f, &format!("kb/memory/fact-{i}.md"), &text).await);
        }
        let bad = put(&f, "kb/memory/bad.md", "no front matter here\n").await;
        paths.push(bad.clone());
        let r = adopt(f.mirrors.lane(), &f.db, &f.root, &paths, false, false)
            .await
            .unwrap();
        assert_eq!(r.adopted.len(), 5);
        assert_eq!(r.problems.len(), 1, "{:?}", r.problems);
        assert!(
            r.problems[0].to_string().contains("bad.md"),
            "{:?}",
            r.problems
        );
        assert_eq!(r.adopted.len() + r.problems.len(), paths.len());
        assert_eq!(count(&f, "memory").await, "5");
    })
}

#[test]
fn an_iso_time_is_seconds_since_the_epoch() {
    assert_eq!(parse_iso("1970-01-02T00:00:00.000Z"), Some(86_400.0));
    assert_eq!(parse_iso("2000-03-01T00:00:00Z"), Some(951_868_800.0));
    assert_eq!(parse_iso("yesterday"), None);
}

#[test]
fn a_memorys_header_gives_its_date_and_names_what_is_not_kept() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let text = FACT.replace(
            "  type: reference\n",
            "  type: reference\n  originSessionId: s\n  modified: 2026-11-23T14:02:48.826Z\nupdated: 2026-12-01\nscope: here\n",
        );
        let p = put(&f, "kb/memory/desktop-builder.md", &text).await;
        let dry = adopt(
            f.mirrors.lane(),
            &f.db,
            &f.root,
            std::slice::from_ref(&p),
            true,
            false,
        )
        .await
        .unwrap();
        assert_eq!(dry.adopted[0].not_kept, ["scope"]);
        let (_, r) = adopt_one(&f, "kb/memory/desktop-builder.md", &text).await;
        assert_eq!(r.adopted[0].not_kept, ["scope"]);
        let id = norn::write::memory::memory_id(&Scope::Org, "desktop-builder");
        let m =
            f.db.read(move |c| Ok(mem::read(c, &id).unwrap().unwrap()))
                .await
                .unwrap();
        let norn::lifecycle::validity::State::Active { confirmed_at, .. } = m.state else {
            panic!("{:?}", m.state);
        };
        // the later of the two dates
        assert_eq!(confirmed_at, parse_iso("2026-12-01T00:00:00Z"));
    })
}

/// The files a report adopts and the files it leaves out, by name, each with the reason.
fn outcome(r: &AdoptReport) -> (Vec<String>, Vec<(String, String)>) {
    let name = |p: &str| p.rsplit('/').next().unwrap_or_default().to_owned();
    (
        r.adopted
            .iter()
            .map(|a| name(&a.path.to_string_lossy()))
            .collect(),
        r.problems
            .iter()
            .map(|p| (name(&p.file), p.message.clone()))
            .collect(),
    )
}

#[test]
fn a_dry_run_names_each_file_the_real_run_leaves_out_and_why() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let mut paths = Vec::new();
        for name in ["kept", "forgotten", "deleted"] {
            let text = FACT.replace("desktop-builder", name);
            paths.push(put(&f, &format!("kb/memory/{name}.md"), &text).await);
        }
        let run = |dry: bool, paths: &[PathBuf]| {
            let (lane, db, root) = (f.mirrors.lane().clone(), f.db.clone(), f.root.clone());
            let paths = paths.to_vec();
            async move {
                adopt(&lane, &db, &root, &paths, dry, false)
                    .await
                    .map_err(|e| e.to_string())
            }
        };
        assert_eq!(run(false, &paths[1..]).await.unwrap().adopted.len(), 2);
        let forgotten = norn::write::memory::memory_id(&Scope::Org, "forgotten");
        let deleted = norn::write::memory::memory_id(&Scope::Org, "deleted");
        f.db.write(crate::records::adopt::user_meta("test"), move |tx| {
            let caller = norn::lifecycle::caller_of(tx);
            mem::forget(tx, &forgotten, "the user asked", &caller).map_err(co)?;
            let n = urdr::graph::entity::by_id(tx.sql(), &deleted)?
                .ok_or_else(|| CoordError::Refused("no memory".into()))?
                .n;
            norn::recorded::retire(tx, n)?;
            Ok(())
        })
        .await
        .unwrap();
        let writes = one(&f, "select cast(count(*) as text) from tx", vec![]).await;

        let dry = run(true, &paths).await.unwrap();
        let (adopted, left_out) = outcome(&dry);
        assert_eq!(adopted, ["kept.md"], "{:?}", dry.problems);
        assert_eq!(
            left_out.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(),
            ["forgotten.md", "deleted.md"]
        );
        assert!(
            left_out[0].1.contains("forgotten: the user asked"),
            "{left_out:?}"
        );
        assert!(left_out[1].1.contains("deleted"), "{left_out:?}");
        assert_eq!(
            writes,
            one(&f, "select cast(count(*) as text) from tx", vec![]).await,
            "a dry run wrote"
        );
        assert_eq!(count(&f, "memory").await, "1");

        let real = run(false, &paths).await;
        assert_eq!(real.as_ref().map(outcome), Ok((adopted, left_out)));
        assert_eq!(count(&f, "memory").await, "2");
    })
}

#[test]
fn a_memory_record_newer_than_its_file_is_not_overwritten() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let rel = "kb/memory/desktop-builder.md";
        let newer = FACT.replace("slow link", "fast link");
        let (p, r) = adopt_one(&f, rel, &newer).await;
        assert_eq!(r.adopted.len(), 1, "{r:?}");
        let old = put(&f, rel, FACT).await;
        backdate(&old).await;
        for dry in [true, false] {
            let r = adopt(
                f.mirrors.lane(),
                &f.db,
                &f.root,
                std::slice::from_ref(&p),
                dry,
                false,
            )
            .await
            .unwrap();
            assert!(r.adopted.is_empty(), "dry {dry}: {:?}", r.adopted);
            assert!(r.problems[0].message.contains("newer"), "{:?}", r.problems);
        }
        let body = one(&f, "select body from entity where kind = 'memory'", vec![]).await;
        assert!(body.contains("fast link"), "{body}");
    })
}
