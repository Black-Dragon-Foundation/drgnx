//! The store's file upkeep (`urdr::open_owned`): the store's thread is the file's only writer; urdr's sync thread
//! checkpoints, and its read lane reads. Run with the hub's `Disks`, the pressure is the disk's one state.

use super::common::{bus, key, open, writer};
use urdr::pressure::Pressure;

// the store's reads on the lane see its commits and cannot write; the owner's call after a job reads the pressure
#[test]
fn the_lane_reads_the_stores_commits_and_the_pressure_is_calm() {
    saman::entry(|b| {
        let d = tempfile::tempdir().expect("a folder");
        let mut st = open(b, d.path(), &bus());
        writer(&mut st, "someone");
        st.upkeep();
        assert_eq!(st.pressure().pressure, Pressure::Normal);
        let lane = st.lane();
        saman::block_on_current(async {
            let rows = lane
                .read(|c| {
                    Ok(c.query_row("select count(*) from writers", [], |r| r.get::<_, i64>(0))?)
                })
                .await
                .expect("a read");
            assert!(
                rows >= 2,
                "the hub's writer and the new one are in the lane's view"
            );
            let wrote = lane
                .read(|c| Ok(c.execute("delete from writers", [])))
                .await
                .expect("a read");
            assert!(wrote.is_err(), "the lane's connection is read-only");
        });
        st.close(b);
    })
    .unwrap();
}

// a store opened on the hub's disks joins them
#[test]
fn a_store_opened_on_disks_joins_them() {
    saman::entry(|b| {
        let d = tempfile::tempdir().expect("a folder");
        let disks = urdr::disk::Disks::default();
        let st = spor::Store::open_on(b, d.path(), key(), bus(), &disks).expect("the store opens");
        assert_eq!(
            st.checkpoints(),
            0,
            "a store with nothing in its log asks for no checkpoint"
        );
        st.close(b);
    })
    .unwrap();
}
