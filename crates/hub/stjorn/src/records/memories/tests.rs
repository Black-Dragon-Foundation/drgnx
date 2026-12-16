//! Memory and research files adopted once, rendered from their records after, and `MEMORY.md` as the index.
//! test-pattern: D (a temp org folder and work.db; the records as the hub reads them).

use super::*;
use crate::records::adopt::tests::{one, put};
use crate::records::fixture::{Fix, fixed};
use crate::records::{adopt::adopt, adopt::mirror_refusal};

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
fn adopting_the_memory_fixture_gives_one_record_per_file_and_rerenders_each() {
    saman::block_on_current(async move {
        let f = fixed().await;
        for (rel, text) in [
            ("kb/memory/merge-after-green.md", RULE),
            ("kb/memory/desktop-builder.md", FACT),
        ] {
            let (p, r) = adopt_one(&f, rel, text).await;
            assert!(r.problems.is_empty(), "{:?}", r.problems);
            assert_eq!(r.adopted.len(), 1);
            assert_eq!(
                eitri::fs::read_to_string_async(&p).await.unwrap(),
                text,
                "{rel}"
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
fn an_adopted_memory_renders_the_index_with_rules_first() {
    saman::block_on_current(async move {
        let f = fixed().await;
        adopt_one(&f, "kb/memory/desktop-builder.md", FACT).await;
        adopt_one(&f, "kb/memory/merge-after-green.md", RULE).await;
        let n = render_all(f.mirrors.lane(), &f.db).await.unwrap();
        assert_eq!(n, 1, "the index is the one new mirror");
        let text = eitri::fs::read_to_string_async(f.root.join("kb/memory/MEMORY.md"))
            .await
            .unwrap();
        let at = |s: &str| text.find(s).unwrap_or_else(|| panic!("{s} in {text}"));
        assert!(
            at("[merge-after-green]") < at("[desktop-builder]"),
            "{text}"
        );
        assert!(text.contains("## Rules"), "{text}");
        assert_eq!(
            render_all(f.mirrors.lane(), &f.db).await.unwrap(),
            0,
            "unchanged"
        );
    })
}

#[test]
fn adopting_a_memory_makes_its_file_read_only_for_an_agent_and_names_the_tool() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let (p, _) = adopt_one(&f, "kb/memory/desktop-builder.md", FACT).await;
        let why = mirror_refusal(&f.db, &p).await.unwrap().expect("a mirror");
        assert!(why.contains("memory_write"), "{why}");
    })
}

#[test]
fn a_forgotten_memory_loses_its_mirror_and_the_next_pass_does_not_bring_it_back() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let (p, _) = adopt_one(&f, "kb/memory/desktop-builder.md", FACT).await;
        render_all(f.mirrors.lane(), &f.db).await.unwrap();
        assert!(
            super::super::mirror::live(&f.db)
                .await
                .unwrap()
                .contains(&p)
        );
        let id = norn::write::memory::memory_id(&Scope::Org, "desktop-builder");
        f.db.write(
            urdr::graph::TxMeta::new("user", urdr::graph::Class::User, "memory/write"),
            move |tx| {
                let caller = norn::lifecycle::caller_of(tx);
                mem::forget(tx, &id, "it is wrong", &caller).map_err(co)?;
                Ok(())
            },
        )
        .await
        .unwrap();
        render_all(f.mirrors.lane(), &f.db).await.unwrap();
        let live = super::super::mirror::live(&f.db).await.unwrap();
        assert!(
            !live.contains(&p),
            "a forgotten memory keeps its mirror: {live:?}"
        );
        // the index no longer lists it, and a second pass attaches nothing
        let index = eitri::fs::read_to_string_async(f.root.join("kb/memory/MEMORY.md"))
            .await
            .unwrap();
        assert!(!index.contains("desktop-builder"), "{index}");
        assert!(
            !super::super::mirror::live(&f.db)
                .await
                .unwrap()
                .contains(&p)
        );
        assert_eq!(render_all(f.mirrors.lane(), &f.db).await.unwrap(), 0);
    })
}

#[test]
fn an_iso_time_is_seconds_since_the_epoch() {
    assert_eq!(parse_iso("1970-01-02T00:00:00.000Z"), Some(86_400.0));
    assert_eq!(parse_iso("2000-03-01T00:00:00Z"), Some(951_868_800.0));
    assert_eq!(parse_iso("yesterday"), None);
}
