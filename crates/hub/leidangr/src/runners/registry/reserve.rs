//! The reserve for the user as the registry handles it: the machine's `jobs.sizing` keys `reserve-mib` and
//! `reserve-threads` are its one place. The registry reads them ([`Reserve`]) and its flags write them ([`ReserveEdit`]).

use super::{Record, RegError, Registry, failed, owner, refused};
use runstav::methods::runners::Profile;
use std::sync::Arc;

/// A reserve for the user, memory and threads, as a machine's `jobs.sizing` keys `reserve-mib` and `reserve-threads` say:
/// none is the profile's own.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Reserve {
    pub mib: Option<u64>,
    pub threads: Option<u32>,
}

impl Reserve {
    /// The reserve SETTINGS (a machine's, resolved) say.
    pub(super) fn of(s: &forseti::SizingSettings) -> Reserve {
        Reserve {
            mib: s.reserve_mib,
            threads: s.reserve_threads,
        }
    }
}

/// How one key of a machine's reserve changes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Edit<T> {
    /// It stays as it is.
    #[default]
    Keep,
    Set(T),
    /// The key is taken out: the profile's own value holds again.
    Clear,
}

/// What the registry changes of a machine's reserve: written by the one owner of the setting
/// ([`super::Registry::with_reserve_writer`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReserveEdit {
    pub mib: Edit<u64>,
    pub threads: Edit<u32>,
}

impl ReserveEdit {
    /// The edit that takes back what this one set: each key it set is taken out, the others stay.
    pub fn undo(self) -> ReserveEdit {
        fn back<T>(e: &Edit<T>) -> Edit<T> {
            if matches!(e, Edit::Set(_)) {
                Edit::Clear
            } else {
                Edit::Keep
            }
        }
        ReserveEdit {
            mib: back(&self.mib),
            threads: back(&self.threads),
        }
    }
}

/// EDIT put into TABLE, the user's own `jobs.sizing` table (null: none yet), under `machine.<MACHINE>`: a key set, or
/// taken out (an emptied table of the machine goes with it). Every other key stays as the user wrote it.
pub fn apply_reserve(
    table: &mut serde_json::Value,
    machine: &str,
    edit: ReserveEdit,
) -> villa::Result<()> {
    use serde_json::{Map, Value};
    if table.is_null() {
        *table = Value::Object(Map::new());
    }
    let bad = || villa::Error::invalid("`jobs.sizing` is a table, and so is its `machine` table");
    let root = table.as_object_mut().ok_or_else(bad)?;
    let machines = root
        .entry("machine")
        .or_insert_with(|| Value::Object(Map::new()))
        .as_object_mut()
        .ok_or_else(bad)?;
    let mine = machines
        .entry(machine)
        .or_insert_with(|| Value::Object(Map::new()))
        .as_object_mut()
        .ok_or_else(bad)?;
    fn put<T: Into<serde_json::Value>>(m: &mut Map<String, Value>, key: &str, e: Edit<T>) {
        match e {
            Edit::Keep => {}
            Edit::Set(v) => {
                m.insert(key.into(), v.into());
            }
            Edit::Clear => {
                m.remove(key);
            }
        }
    }
    put(mine, "reserve-mib", edit.mib);
    put(mine, "reserve-threads", edit.threads);
    if mine.is_empty() {
        machines.remove(machine);
    }
    if machines.is_empty() {
        root.remove("machine");
    }
    Ok(())
}

/// The writer of a machine's reserve keys into the user's `jobs.sizing` setting.
pub type ReserveWriter =
    Arc<dyn Fn(String, ReserveEdit) -> mimir::BoxFuture<'static, villa::Result<()>> + Send + Sync>;

/// The scheduler's limits for PROFILE with the reserve RESERVE (memory and threads; refused as
/// [`forseti::Limits::with_reserve`] refuses).
fn limits(profile: Profile, reserve: Reserve) -> villa::Result<forseti::Limits> {
    let p = match profile {
        Profile::Dedicated => forseti::Profile::Dedicated,
        Profile::Workstation => forseti::Profile::Workstation,
    };
    forseti::Limits::for_profile(p, 0, 1)
        .with_reserve(reserve.mib, reserve.threads)
        .map_err(|e| villa::Error::invalid(e.to_string()))
}

/// A reserve for the user: memory of at least [`forseti::MIN_RESERVE_MIB`] (or 0), for any profile.
pub(super) fn check_reserve(profile: Profile, reserve: Reserve) -> Result<(), RegError> {
    limits(profile, reserve)
        .map(|_| ())
        .map_err(|e| refused(e.message()))
}

/// Below this much memory for jobs, hardly a job fits: the runner list says the runner has no room.
const ROOM_MIB: i64 = 512;

/// What the runner list says of runner NAME when its floor and reserve leave no room for jobs in AVAILABLE_MIB: the
/// numbers, and the ways out (dedicated, or a smaller reserve while the reserve is above the minimum), each with what it
/// would leave. None while there is room, and for 0 (the runner couldn't read its memory).
pub(super) fn no_room(
    name: &str,
    profile: Profile,
    reserve: Reserve,
    available_mib: u64,
) -> Option<String> {
    if available_mib == 0 {
        return None;
    }
    let l = limits(profile, reserve).ok()?;
    let left =
        |l: &forseti::Limits| available_mib as i64 - l.floor_mib as i64 - l.reserve_user_mib as i64;
    let room = left(&l);
    if room >= ROOM_MIB {
        return None;
    }
    let mut m = format!(
        "{name} has no room for jobs: {available_mib} MiB available, less the floor of {} MiB",
        l.floor_mib
    );
    if profile == Profile::Dedicated {
        m.push_str(&format!(
            ", leaves {room} MiB; it takes jobs once more memory is free"
        ));
        return Some(m);
    }
    let d = limits(Profile::Dedicated, Reserve::default()).ok()?;
    m.push_str(&format!(
        " and your reserve of {} MiB, leaves {room} MiB. If nobody works at it, make it dedicated \
         (ratatoskr runner profile {name} dedicated: floor {} MiB, no reserve, leaves {} MiB)",
        l.reserve_user_mib,
        d.floor_mib,
        left(&d)
    ));
    let min = forseti::MIN_RESERVE_MIB;
    if l.reserve_user_mib > min {
        let small = limits(
            profile,
            Reserve {
                mib: Some(min),
                ..reserve
            },
        )
        .ok()?;
        m.push_str(&format!(
            "; or keep a smaller reserve (ratatoskr runner profile {name} workstation --reserve-mib {min} leaves {} MiB)",
            left(&small)
        ));
    }
    m.push('.');
    Some(m)
}

impl Registry {
    /// This registry with WRITER as the owner of the reserve keys (`runner add --reserve-mib`, `runner profile
    /// --reserve-threads`: the flags write the setting, the one value).
    pub fn with_reserve_writer(mut self, writer: ReserveWriter) -> Registry {
        self.reserve_writer = Some(writer);
        self
    }

    /// Machine NAME's reserve as the settings say now.
    pub(super) async fn reserve_of(&self, name: &str) -> Result<Reserve, RegError> {
        let s = self.cfg.queue.machine_settings(name).await.map_err(owner)?;
        Ok(Reserve::of(&s))
    }

    /// EDIT written into machine NAME's reserve keys.
    pub(super) async fn write_reserve(
        &self,
        name: &str,
        edit: ReserveEdit,
    ) -> Result<(), RegError> {
        if edit == ReserveEdit::default() {
            return Ok(());
        }
        let Some(write) = &self.reserve_writer else {
            return Err(failed("this hub keeps no settings: the reserve is not set"));
        };
        write(name.to_string(), edit).await.map_err(owner)
    }

    /// RECS with the reserve an older hub kept in a record moved into the machine's `jobs.sizing` key `reserve-mib` (when
    /// the setting has none: a value the user set there wins), and taken out of the record. Nothing is lost: a value that
    /// cannot be written stays in its record, and the next start tries again.
    pub(super) async fn move_reserves(&self, recs: Vec<Record>) -> Vec<Record> {
        let mut out = Vec::with_capacity(recs.len());
        for mut rec in recs {
            let Some(n) = rec.reserve_mib else {
                out.push(rec);
                continue;
            };
            let moved = async {
                if self.reserve_of(&rec.name).await?.mib.is_none() {
                    let edit = ReserveEdit {
                        mib: Edit::Set(n),
                        threads: Edit::Keep,
                    };
                    self.write_reserve(&rec.name, edit).await?;
                }
                let mut cleared = rec.clone();
                cleared.reserve_mib = None;
                self.cfg.store.put(&cleared).await.map_err(failed)
            }
            .await;
            match moved {
                Ok(()) => rec.reserve_mib = None,
                Err(e) => tracing::warn!(
                    "runners: {}: its reserve of {n} MiB stays in its record: {e}",
                    rec.name
                ),
            }
            out.push(rec);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mib(n: u64) -> Reserve {
        Reserve {
            mib: Some(n),
            threads: None,
        }
    }

    // [D] pure: a reserve is of at least 1024 MiB, or 0, on any profile; below that it is refused at add and set
    #[test]
    fn a_reserve_below_1024_is_refused_and_any_profile_may_keep_one() {
        for p in [Profile::Workstation, Profile::Dedicated] {
            assert!(check_reserve(p, mib(1024)).is_ok());
            assert!(check_reserve(p, mib(2048)).is_ok());
            assert!(check_reserve(p, mib(0)).is_ok());
            assert!(check_reserve(p, Reserve::default()).is_ok());
            assert!(
                matches!(check_reserve(p, mib(1023)), Err(RegError::Refused(_))),
                "{p:?}"
            );
        }
    }

    // [D] pure: a runner whose floor and reserve leave no memory for jobs says so with the numbers and both ways out
    // (dedicated, or a smaller reserve and what it would leave); one with room says nothing; a dedicated runner under
    // its floor says only that
    #[test]
    fn no_room_for_jobs_is_said_with_the_numbers_and_the_ways_out() {
        // the CI Mac of round 17: 5376 MiB available, a workstation's 4096 + 1536
        let m = no_room("mac", Profile::Workstation, Reserve::default(), 5376).unwrap();
        for want in [
            "5376 MiB",
            "4096 MiB",
            "1536 MiB",
            "-256 MiB",
            "ratatoskr runner profile mac dedicated",
            "ratatoskr runner profile mac workstation --reserve-mib 1024",
            "--reserve-mib",
            "2816 MiB",
        ] {
            assert!(m.contains(want), "{want}: {m}");
        }
        let none = Reserve::default();
        assert_eq!(no_room("mac", Profile::Workstation, none, 16000), None);
        assert_eq!(no_room("mac", Profile::Workstation, mib(1024), 5376), None);
        // 0 is a runner that couldn't read its memory: nothing is said from a read error
        assert_eq!(no_room("mac", Profile::Workstation, none, 0), None);
        let d = no_room("box", Profile::Dedicated, none, 1500).unwrap();
        assert!(
            d.contains("2048 MiB") && !d.contains("--reserve-mib"),
            "{d}"
        );
        // a reserve on a dedicated runner lowers its room by exactly that much, and the text says the numbers
        let kept = no_room("box", Profile::Dedicated, mib(2048), 4000).unwrap();
        assert!(
            kept.contains("-96 MiB") || kept.contains("leaves -96"),
            "{kept}"
        );
    }

    // [D] pure: a reserve is put into the user's `jobs.sizing` table under the machine's name, and taken out again, with
    // every other key left as the user wrote it; the keys are the ones the sizing decoder reads (one value, the setting's)
    #[test]
    fn a_reserve_is_written_under_the_machine_and_only_there() {
        use serde_json::json;
        let mut t = json!({"cap-margin": 1.3, "machine": {"mac": {"probes": 2}}});
        let set = ReserveEdit {
            mib: Edit::Set(2048),
            threads: Edit::Set(2),
        };
        apply_reserve(&mut t, "desktop", set).unwrap();
        assert_eq!(
            t,
            json!({"cap-margin": 1.3, "machine": {"mac": {"probes": 2},
                "desktop": {"reserve-mib": 2048, "reserve-threads": 2}}})
        );
        let got = crate::runners::sizing_table::for_machine(&t, "desktop").unwrap();
        assert_eq!(
            (got.reserve_mib, got.reserve_threads),
            (Some(2048), Some(2))
        );
        let other = crate::runners::sizing_table::for_machine(&t, "mac").unwrap();
        assert_eq!((other.reserve_mib, other.reserve_threads), (None, None));
        // a key kept, a key taken out; an emptied machine table and an emptied `machine` table go
        let one = ReserveEdit {
            mib: Edit::Keep,
            threads: Edit::Clear,
        };
        apply_reserve(&mut t, "desktop", one).unwrap();
        assert_eq!(t["machine"]["desktop"], json!({"reserve-mib": 2048}));
        let none = ReserveEdit {
            mib: Edit::Clear,
            threads: Edit::Clear,
        };
        apply_reserve(&mut t, "desktop", none).unwrap();
        assert_eq!(
            t,
            json!({"cap-margin": 1.3, "machine": {"mac": {"probes": 2}}})
        );
        // nothing set yet: a null table becomes one
        let mut n = serde_json::Value::Null;
        apply_reserve(&mut n, "m", set).unwrap();
        assert_eq!(n["machine"]["m"]["reserve-mib"], 2048);
        let mut bad = json!(["not a table"]);
        assert!(apply_reserve(&mut bad, "m", set).is_err());
    }
}
