//! The provider's own readings of a cloud volume (its size and throughput, burst credits, a resize through the
//! provider's API under a user grant) need the cloud runner itself (after launch). Its adapter interface is defined
//! here with a fake for the tests; the cloud runner's task fills it.

use forseti::disk::{DiskNote, FsLevel};

/// What a provider says of the volume the runner works on.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Volume {
    /// The volume's size, bytes.
    pub size: u64,
    /// The throughput the provider grants, MiB/s.
    pub throughput_mbps: f64,
    /// Burst credits left, percent (none: the volume has no burst model).
    pub burst_credits_pct: Option<f64>,
}

/// A provider's view of the work disk. The runner never resizes by itself: a resize is the user's, through a grant.
pub trait ProviderDisk {
    /// The volume now; none when the provider can't say.
    fn volume(&self) -> Option<Volume>;
}

/// The findings the provider's readings give, as notes beside the adapters'.
pub fn notes(p: &dyn ProviderDisk) -> Vec<DiskNote> {
    let Some(v) = p.volume() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    if let Some(c) = v.burst_credits_pct {
        let level = if c < 5.0 {
            FsLevel::Alarm
        } else if c < 20.0 {
            FsLevel::Warn
        } else {
            return out;
        };
        out.push(DiskNote {
            level,
            text: format!(
                "the volume's burst credits are at {c:.0} % (it is held to its {:.0} MiB/s baseline when they run out)",
                v.throughput_mbps
            ),
            command: None,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use forseti::disk::FsLevel;

    struct Fake(Option<Volume>);
    impl ProviderDisk for Fake {
        fn volume(&self) -> Option<Volume> {
            self.0
        }
    }

    /// [D] a fake provider feeds the levels: spent burst credits alarm, low ones warn, a plain volume is quiet, and a
    /// provider that cannot say adds nothing.
    #[test]
    fn provider_disk_fake_feeds_the_levels() {
        let vol = |credits| {
            Fake(Some(Volume {
                size: 500 << 30,
                throughput_mbps: 125.0,
                burst_credits_pct: credits,
            }))
        };
        let spent = notes(&vol(Some(2.0)));
        assert!(
            spent
                .iter()
                .any(|n| n.level == FsLevel::Alarm && n.text.contains("burst credits")),
            "{spent:?}"
        );
        let low = notes(&vol(Some(15.0)));
        assert!(low.iter().any(|n| n.level == FsLevel::Warn), "{low:?}");
        assert!(notes(&vol(None)).iter().all(|n| n.level == FsLevel::Ok));
        assert!(
            notes(&vol(Some(90.0)))
                .iter()
                .all(|n| n.level == FsLevel::Ok)
        );
        assert!(notes(&Fake(None)).is_empty());
        // no note ever tells the runner to resize: the user's grant does
        assert!(spent.iter().all(|n| n.command.is_none()));
    }
}
