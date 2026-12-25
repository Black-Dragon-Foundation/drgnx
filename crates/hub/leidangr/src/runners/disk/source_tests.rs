//! A source of the hub that does not answer.

use super::*;

struct Silent;

impl DiskSource for Silent {
    fn name(&self) -> &'static str {
        "recordings"
    }
    fn items(&self, _: &saman::Blocking, _: u64) -> villa::Result<Vec<DiskItem>> {
        Err(villa::Error::unavailable("the hub does not answer"))
    }
    fn live(&self, _: &saman::Blocking, _: &str) -> bool {
        true
    }
    fn remove(&self, _: &saman::Blocking, _: &str) -> villa::Result<u64> {
        panic!("removed an item of a source that did not answer")
    }
}

// not known is not 0: the hub's machine shows which source did not answer
#[test]
fn a_source_that_does_not_answer_is_shown_as_not_known() {
    saman::entry(|b| {
        let mut reg = DiskRegister::new();
        reg.add_source(std::sync::Arc::new(Silent));
        let df = Df {
            total: 1 << 40,
            avail: 1 << 30,
        };
        let policy = reg.hub_policy(df.total, None);
        let done = reg.run_sources(b, df, &policy, &BTreeSet::new(), 1000);
        assert!(done.is_empty(), "{done:?}");
        let view = reg.view(Some(HUB_MACHINE), 1000);
        assert_eq!(view.len(), 1, "the hub's machine");
        assert_eq!(view[0].unknown, ["recordings"]);
    })
    .unwrap();
}
