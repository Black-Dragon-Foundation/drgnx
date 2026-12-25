//! The real sizes of the runner's items ([`forseti::disk::real`]): the one place where `serve` reads them. The disk report, the
//! reason of a pass, its plan and its removals take their sizes from [`Ctx::rates`].

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;
use std::time::Duration;

use forseti::disk::DiskItem;
use forseti::disk::freed::freed;
use forseti::disk::real::{Rates, Volume};

use super::work::Ctx;
use crate::sync::register::Register;

/// How long a file system may still count what a pass removed: btrfs frees it at its next commit, each 30 s.
// fixed: unit — the kernel's commit interval and a margin
const LATE: Duration = Duration::from_secs(35);

/// What the last passes removed and the file systems still count, by [`Volume::key`]: the bytes and when.
#[derive(Debug, Default)]
pub(super) struct Settling(Mutex<BTreeMap<String, (Duration, u64)>>);

impl Settling {
    /// The bytes still owed on KEY.
    fn owed(&self, key: &str) -> u64 {
        let now = stund::now();
        saman::lock(&self.0)
            .get(key)
            .filter(|(at, _)| now.saturating_sub(*at) < LATE)
            .map_or(0, |(_, bytes)| *bytes)
    }

    /// VOLUMES with the used bytes that stay when the disk has freed all that was removed. For [`LATE`] after a pass it can
    /// take off too much, so a pass removes too little then, and not too much.
    pub(super) fn settled(&self, mut volumes: Vec<Volume>) -> Vec<Volume> {
        for v in &mut volumes {
            let owed = self.owed(&v.key);
            v.used = v.used.map(|u| u.saturating_sub(owed));
        }
        volumes
    }

    /// A pass removed GONE of ITEMS (their real sizes): what AFTER does not show against BEFORE is owed.
    pub(super) fn removed(
        &self,
        before: &[Volume],
        after: &[Volume],
        items: &[DiskItem],
        gone: &BTreeSet<&str>,
    ) {
        for v in before {
            let here: BTreeSet<&str> = gone
                .iter()
                .copied()
                .filter(|g| v.ids.contains(*g))
                .collect();
            let bytes = freed(items, &here);
            let now = after.iter().find(|a| a.key == v.key).and_then(|a| a.used);
            let (Some(then), Some(now)) = (v.used, now) else {
                continue;
            };
            if bytes > 0 {
                let owed = (self.owed(&v.key) + bytes).saturating_sub(then.saturating_sub(now));
                saman::lock(&self.0).insert(v.key.clone(), (stund::now(), owed));
            }
        }
    }
}

impl Ctx {
    /// The file systems of REG's items, as they say it now.
    pub(super) fn volumes(&self, b: &saman::Blocking, reg: &Register) -> Vec<Volume> {
        self.platform.volumes(b, &self.cfg.root, &reg.folders())
    }

    /// The rates of REG's items now.
    pub(super) fn rates(&self, b: &saman::Blocking, reg: &Register) -> Rates {
        Rates::of(&reg.items(), &self.settling.settled(self.volumes(b, reg)))
    }

    /// REG's items with their real sizes.
    pub(super) fn real_items(&self, b: &saman::Blocking, reg: &Register) -> Vec<DiskItem> {
        self.rates(b, reg).items(reg.items())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn volume(used: u64) -> Vec<Volume> {
        vec![Volume {
            key: "/dev/a".into(),
            used: Some(used),
            ids: ["x".to_string()].into(),
        }]
    }

    fn item(bytes: u64) -> DiskItem {
        DiskItem {
            id: "x".into(),
            kind: forseti::disk::ItemKind::JobFolder,
            owner: String::new(),
            machine: String::new(),
            bytes,
            last_used: 0,
            created: 0,
            name: None,
            budget_bytes: None,
            shared: 0,
            family: None,
            sizing: Default::default(),
            trust: forseti::JobTrust::Private,
        }
    }

    // [D] pure, test clock (measured on btrfs: 28 % of a removed file was still counted after its removal): what the disk
    // still counts of a removal is taken off until its next commit, and not after that
    #[test]
    fn what_a_pass_removed_counts_no_more_before_the_disk_shows_it() {
        let clock = stund::Manual::default();
        let _on = clock.on_this_thread();
        let owed = Settling::default();
        owed.removed(&volume(500), &volume(428), &[item(100)], &["x"].into());
        assert_eq!(owed.settled(volume(428)), volume(400));
        // the disk shows it all before the time is over: a pass then removes too little, not too much
        assert_eq!(owed.settled(volume(400)), volume(372));
        clock.advance(LATE);
        assert_eq!(owed.settled(volume(400)), volume(400));
    }
}
