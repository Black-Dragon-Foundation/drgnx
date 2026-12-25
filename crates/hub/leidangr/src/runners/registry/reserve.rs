//! The reserves of a machine as the registry handles them: the machine's `jobs.sizing` keys `reserve-mib`,
//! `reserve-threads`, `away-reserve-mib`, `dedicated-reserve-mib` and `dedicated-reserve-threads` are their one place. The
//! registry reads them ([`Reserve`]) and its flags write them ([`ReserveEdit`]); a machine of either role may have them.

use super::{RegError, Registry, failed, owner, refused};
use runstav::methods::runners::Role;
use std::sync::Arc;

/// The reserves of a machine, as its `jobs.sizing` keys say: none is the role's own.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Reserve {
    /// A shared machine's, memory, while its user is present (`reserve-mib`).
    pub mib: Option<u64>,
    /// A shared machine's, threads (`reserve-threads`).
    pub threads: Option<u32>,
    /// A shared machine's, memory, while its user is away (`away-reserve-mib`).
    pub away_mib: Option<u64>,
    /// A dedicated machine's, memory (`dedicated-reserve-mib`).
    pub dedicated_mib: Option<u64>,
    /// A dedicated machine's, threads (`dedicated-reserve-threads`).
    pub dedicated_threads: Option<u32>,
}

impl Reserve {
    /// The reserves SETTINGS (a machine's, resolved) say.
    pub(super) fn of(s: &forseti::SizingSettings) -> Reserve {
        let set = forseti::SizingSettings::default();
        let moved = |now: u64, was: u64| (now != was).then_some(now);
        Reserve {
            mib: s.reserve_mib,
            threads: s.reserve_threads,
            away_mib: moved(s.away_reserve_mib, set.away_reserve_mib),
            dedicated_mib: moved(s.dedicated_reserve_mib, set.dedicated_reserve_mib),
            dedicated_threads: (s.dedicated_reserve_threads != set.dedicated_reserve_threads)
                .then_some(s.dedicated_reserve_threads),
        }
    }
}

/// How one key of a machine's reserves changes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Edit<T> {
    /// It stays as it is.
    #[default]
    Keep,
    Set(T),
    /// The key is taken out: the role's own value holds again.
    Clear,
}

impl<T: Copy> Edit<T> {
    /// The value after this edit of BEFORE.
    pub fn after(self, before: Option<T>) -> Option<T> {
        match self {
            Edit::Keep => before,
            Edit::Set(v) => Some(v),
            Edit::Clear => None,
        }
    }

    /// `Set` of V when it is given, else `Keep`.
    pub fn set_or_keep(v: Option<T>) -> Edit<T> {
        v.map_or(Edit::Keep, Edit::Set)
    }
}

/// What the registry changes of a machine's reserves: written by the one owner of the setting
/// ([`super::Registry::with_reserve_writer`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ReserveEdit {
    pub mib: Edit<u64>,
    pub threads: Edit<u32>,
    pub away_mib: Edit<u64>,
    pub dedicated_mib: Edit<u64>,
    pub dedicated_threads: Edit<u32>,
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
            away_mib: back(&self.away_mib),
            dedicated_mib: back(&self.dedicated_mib),
            dedicated_threads: back(&self.dedicated_threads),
        }
    }

    /// The reserves after this edit of BEFORE.
    pub fn apply_to(self, before: Reserve) -> Reserve {
        Reserve {
            mib: self.mib.after(before.mib),
            threads: self.threads.after(before.threads),
            away_mib: self.away_mib.after(before.away_mib),
            dedicated_mib: self.dedicated_mib.after(before.dedicated_mib),
            dedicated_threads: self.dedicated_threads.after(before.dedicated_threads),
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
    put(mine, "away-reserve-mib", edit.away_mib);
    put(mine, "dedicated-reserve-mib", edit.dedicated_mib);
    put(mine, "dedicated-reserve-threads", edit.dedicated_threads);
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

/// The reserves of a machine: memory of at least [`forseti::MIN_RESERVE_MIB`] (or 0), for either role. Every key is held
/// to the rule, so a key of the other role cannot wait to fail a later change of role.
pub(super) fn check_reserve(reserve: Reserve) -> Result<(), RegError> {
    let min = forseti::MIN_RESERVE_MIB;
    for n in [reserve.mib, reserve.dedicated_mib, reserve.away_mib]
        .into_iter()
        .flatten()
    {
        if n != 0 && n < min {
            return Err(refused(format!(
                "a reserve is at least {min} MiB (or 0 for none), not {n}"
            )));
        }
    }
    Ok(())
}

/// Below this much memory for jobs, hardly a job fits: the runner list says the runner has no room.
const ROOM_MIB: i64 = 512;

/// What the runner list says of runner NAME (of ROLE) when its controller's last state says TERMS leave no room for jobs
/// (`available − floor − reserve`, the terms of its free for jobs: one formula, the controller's): the numbers, and the
/// ways out (dedicated, or a smaller reserve while the reserve is above the minimum). None while there is room, and for
/// an available of 0 (the runner couldn't read its memory).
pub(super) fn no_room(
    name: &str,
    role: Role,
    terms: forseti::control::FreeTerms,
) -> Option<String> {
    if terms.avail_mib == 0 {
        return None;
    }
    let room = terms.avail_mib as i64 - terms.floor_mib as i64 - terms.reserve_mib as i64;
    if room >= ROOM_MIB {
        return None;
    }
    let mut m = format!(
        "{name} has no room for jobs: {} MiB available, less the floor of {} MiB",
        terms.avail_mib, terms.floor_mib
    );
    if role == Role::Dedicated {
        if terms.reserve_mib > 0 {
            m.push_str(&format!(" and its reserve of {} MiB", terms.reserve_mib));
        }
        m.push_str(&format!(
            ", leaves {room} MiB; it takes jobs once more memory is free"
        ));
        return Some(m);
    }
    m.push_str(&format!(
        " and your reserve of {} MiB, leaves {room} MiB. If nobody works at it, make it dedicated \
         (ratatoskr runner profile {name} --role dedicated: no reserve for a user)",
        terms.reserve_mib
    ));
    let min = forseti::MIN_RESERVE_MIB;
    if terms.reserve_mib > min {
        m.push_str(&format!(
            "; or keep a smaller reserve (ratatoskr runner profile {name} --role shared --reserve-mib {min} leaves {} MiB)",
            room + (terms.reserve_mib - min) as i64
        ));
    }
    m.push('.');
    Some(m)
}

impl Registry {
    /// This registry with WRITER as the owner of the reserve keys (`runner add --reserve-mib`, `runner profile
    /// --dedicated-reserve-mib`: the flags write the setting, the one value).
    pub fn with_reserve_writer(mut self, writer: ReserveWriter) -> Registry {
        self.reserve_writer = Some(writer);
        self
    }

    /// Machine NAME's reserves as the settings say now.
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
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mib(n: u64) -> Reserve {
        Reserve {
            mib: Some(n),
            ..Default::default()
        }
    }

    fn dedicated_mib(n: u64) -> Reserve {
        Reserve {
            dedicated_mib: Some(n),
            ..Default::default()
        }
    }

    // [D] pure: a reserve is of at least 1024 MiB, or 0, on either role; below that it is refused at add and set
    #[test]
    fn a_reserve_below_1024_is_refused_and_either_role_may_keep_one() {
        assert!(check_reserve(mib(1024)).is_ok());
        assert!(check_reserve(mib(2048)).is_ok());
        assert!(check_reserve(mib(0)).is_ok());
        assert!(check_reserve(dedicated_mib(2048)).is_ok());
        assert!(check_reserve(Reserve::default()).is_ok());
        for bad in [
            mib(1023),
            dedicated_mib(1023),
            Reserve {
                away_mib: Some(1023),
                ..Default::default()
            },
        ] {
            assert!(
                matches!(check_reserve(bad), Err(RegError::Refused(_))),
                "{bad:?}"
            );
        }
    }

    fn terms(avail: u64, floor: u64, reserve: u64) -> forseti::control::FreeTerms {
        forseti::control::FreeTerms {
            avail_mib: avail,
            floor_mib: floor,
            reserve_mib: reserve,
            owed_mib: 0,
        }
    }

    // [D] pure: a runner whose floor and reserve (its controller's terms) leave no memory for jobs says so with the
    // numbers and both ways out (dedicated, or a smaller reserve and what it would leave); one with room says nothing; a
    // dedicated runner under its floor says only that
    #[test]
    fn no_room_for_jobs_is_said_with_the_numbers_and_the_ways_out() {
        // the CI Mac of round 17: 5376 MiB available, a shared machine's 4096 + 1536
        let m = no_room("mac", Role::Shared, terms(5376, 1536, 4096)).unwrap();
        for want in [
            "5376 MiB",
            "4096 MiB",
            "1536 MiB",
            "-256 MiB",
            "ratatoskr runner profile mac --role dedicated",
            "ratatoskr runner profile mac --role shared --reserve-mib 1024",
            "2816 MiB",
        ] {
            assert!(m.contains(want), "{want}: {m}");
        }
        assert_eq!(no_room("mac", Role::Shared, terms(16000, 1536, 4096)), None);
        assert_eq!(no_room("mac", Role::Shared, terms(5376, 1536, 1024)), None);
        // 0 is a runner that couldn't read its memory: nothing is said from a read error
        assert_eq!(no_room("mac", Role::Shared, terms(0, 1536, 4096)), None);
        let d = no_room("box", Role::Dedicated, terms(1500, 2048, 0)).unwrap();
        assert!(
            d.contains("2048 MiB") && !d.contains("--reserve-mib"),
            "{d}"
        );
        // a reserve on a dedicated runner lowers its room by exactly that much, and the text says the numbers
        let kept = no_room("box", Role::Dedicated, terms(4000, 2048, 2048)).unwrap();
        assert!(kept.contains("leaves -96 MiB"), "{kept}");
    }

    // [D] pure: reserves are put into the user's `jobs.sizing` table under the machine's name, and taken out again, with
    // every other key left as the user wrote it; the keys are the ones the sizing decoder reads (one value, the setting's)
    #[test]
    fn a_reserve_is_written_under_the_machine_and_only_there() {
        use serde_json::json;
        let mut t = json!({"owed-share": 1.3, "machine": {"mac": {"evict-max": 2}}});
        let set = ReserveEdit {
            mib: Edit::Set(2048),
            threads: Edit::Set(2),
            dedicated_mib: Edit::Set(4096),
            ..Default::default()
        };
        apply_reserve(&mut t, "desktop", set).unwrap();
        assert_eq!(
            t,
            json!({"owed-share": 1.3, "machine": {"mac": {"evict-max": 2},
                "desktop": {"reserve-mib": 2048, "reserve-threads": 2, "dedicated-reserve-mib": 4096}}})
        );
        let got = crate::runners::sizing_table::for_machine(&t, "desktop").unwrap();
        assert_eq!(
            (
                got.reserve_mib,
                got.reserve_threads,
                got.dedicated_reserve_mib
            ),
            (Some(2048), Some(2), 4096)
        );
        let other = crate::runners::sizing_table::for_machine(&t, "mac").unwrap();
        assert_eq!((other.reserve_mib, other.reserve_threads), (None, None));
        // a key kept, a key taken out; an emptied machine table and an emptied `machine` table go
        let one = ReserveEdit {
            mib: Edit::Keep,
            threads: Edit::Clear,
            dedicated_mib: Edit::Clear,
            ..Default::default()
        };
        apply_reserve(&mut t, "desktop", one).unwrap();
        assert_eq!(t["machine"]["desktop"], json!({"reserve-mib": 2048}));
        let none = ReserveEdit {
            mib: Edit::Clear,
            threads: Edit::Clear,
            ..Default::default()
        };
        apply_reserve(&mut t, "desktop", none).unwrap();
        assert_eq!(
            t,
            json!({"owed-share": 1.3, "machine": {"mac": {"evict-max": 2}}})
        );
        // nothing set yet: a null table becomes one
        let mut n = serde_json::Value::Null;
        apply_reserve(&mut n, "m", set).unwrap();
        assert_eq!(n["machine"]["m"]["reserve-mib"], 2048);
        let mut bad = json!(["not a table"]);
        assert!(apply_reserve(&mut bad, "m", set).is_err());
    }
}
