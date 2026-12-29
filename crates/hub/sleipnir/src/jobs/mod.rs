//! What a job and its run leave, whatever machine ran it: the job's `result.json` ([`result`]), the row parsers
//! ([`parse`]), the attempt's phases ([`phases`]), the start-up sweep's removals ([`sweep`]), a compiler cache's hits
//! ([`cachestats`]) and the test tool's progress ([`testrun`]). None of them asks the machine anything: they read
//! text, JSON and files, so they build on every target, and the Linux side ([`crate::linux`]) and the Mac side
//! ([`crate::darwin`]) of a runner share them (`docs/develop/sleipnir.md`, "Platforms").

pub mod cachestats;
pub mod parse;
pub mod phases;
pub mod result;
pub mod sweep;
pub mod testrun;
