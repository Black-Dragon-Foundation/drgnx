//! STUB
use crate::runners::disk::DiskSource;
use forseti::disk::DiskItem;
use std::path::{Path, PathBuf};

pub(crate) struct RecordsSource {}

impl RecordsSource {
    pub(crate) fn new(_hub: PathBuf, _backup: PathBuf) -> RecordsSource {
        RecordsSource {}
    }
}

impl DiskSource for RecordsSource {
    fn name(&self) -> &'static str {
        "records"
    }
    fn items(&self, _now: u64) -> villa::Result<Vec<DiskItem>> {
        unimplemented!()
    }
    fn live(&self, _id: &str) -> bool {
        unimplemented!()
    }
    fn remove(&self, _id: &str) -> villa::Result<u64> {
        unimplemented!()
    }
}

type Probe = Box<dyn Fn() -> Option<PathBuf> + Send + Sync>;

pub(crate) struct RecordingsSource {}

pub(crate) struct Listing {
    pub name: String,
    pub status: String,
    pub provenance: String,
    pub started: String,
    pub bytes: u64,
    pub state: &'static str,
}

impl RecordingsSource {
    pub(crate) fn new(_root: Probe, _writing: Probe, _pins: PathBuf) -> RecordingsSource {
        RecordingsSource {}
    }
    pub(crate) fn list(&self, _now: u64) -> villa::Result<Vec<Listing>> {
        unimplemented!()
    }
}

impl DiskSource for RecordingsSource {
    fn name(&self) -> &'static str {
        "recordings"
    }
    fn items(&self, _now: u64) -> villa::Result<Vec<DiskItem>> {
        unimplemented!()
    }
    fn live(&self, _id: &str) -> bool {
        unimplemented!()
    }
    fn remove(&self, _id: &str) -> villa::Result<u64> {
        unimplemented!()
    }
}

pub(crate) fn set_pin(_pins: &Path, _name: &str, _on: bool) -> villa::Result<()> {
    unimplemented!()
}

#[cfg(test)]
mod tests;
