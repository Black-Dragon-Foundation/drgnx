//! The shapes that `jobs.db` keeps as JSON, as a later build reads them (audit A3, 2026-12-18: the hub of the next build
//! read a `job` row of the build before and refused: "runners: down: the job store: missing field `whole_tree`").
//!
//! One test per type that the store writes through `store::encode` and reads through `store::decode`: the fields that a
//! row of an older build cannot be read without. A field that a change adds without `#[serde(default)]` makes its list
//! grow, and its test fail naming the field; a field that is only added to a type that these rows hold must carry a
//! default, so the store of the build before still reads.
//!
//! A field with a default hides what is inside its type (a row that has the field and lacks a field of its type fails
//! the same way): such a type has its own test below (`Extras` inside `KeyCfg`, `Derived` and `ArtifactUse` inside a job
//! spec, `Kept` inside a phase).
//!
//! test-pattern: pure (D): [`skuld::shape`] reads the type, no store is opened.

use super::super::artifact::state::CopyState;
use super::super::attempts::{Attempt, StopSent};
use super::super::fitness::Fitness;
use super::super::sync::Frozen;
use super::check::Held;
use super::passes::Listed;
use super::phase::{Job, Kept, Phase};
use super::publish::Outcome;
use super::transition::Effect;
use skuld::shape::{assert_paths, assert_required, lines, required_paths_with};

/// A wait reason names a pressure by one word of a set (`forseti::model::PRESSURE_NAMES`), which no kind of text that the
/// probe tries is.
const PRESSURE: &[&str] = &["cpu"];

/// `job.body`: the whole job (its spec, its placement, its phase and what it carries), the row that every start reads.
/// What is inside its phase is pinned by the test of the phase.
#[test]
fn the_job_row_needs_only_its_identity() {
    let mut now = required_paths_with::<Job>(PRESSURE);
    now.retain(|p| !p.starts_with("phase."));
    assert_paths(
        "job.body",
        now,
        &[
            "attempt",
            "id",
            "kind",
            "own",
            "phase",
            "place",
            "spec",
            "spec.command",
            "spec.cores",
            "spec.cores.max",
            "spec.cores.min",
            "spec.cwd",
            "spec.disk_gib",
            "spec.expect",
            "spec.features",
            "spec.fresh",
            "spec.inputs_extra",
            "spec.inputs_outside",
            "spec.keys",
            "spec.kind",
            "spec.lane",
            "spec.local_only",
            "spec.mem_mib",
            "spec.mem_mib.max",
            "spec.mem_mib.min",
            "spec.name",
            "spec.needs",
            "spec.outputs",
            "spec.project",
            "spec.restartable",
            "spec.state",
            "spec.stop_on_red",
            "spec.timeout_s",
            "spec.tree",
            "spec.trust",
            "spec.weight",
            "spec.writes",
            "spec.writes_tree",
            "submitted",
        ],
    );
}

/// What a job spec holds under a default: its derived facts, its artifacts (and their keys).
#[test]
fn the_derived_facts_of_a_spec_need_nothing() {
    assert_required::<forseti::model::Derived>("job.body.spec.derived", &[]);
}

#[test]
fn an_artifact_use_of_a_spec_needs_only_its_identity() {
    assert_required::<forseti::model::ArtifactUse>(
        "job.body.spec.artifacts",
        &["key", "kind", "name", "use_"],
    );
}

#[test]
fn an_artifact_key_needs_only_its_identity() {
    assert_required::<forseti::artifact::ArtifactKey>("job.body.spec.artifacts.key", &[]);
}

/// `job_event.phase`, and the phase inside the job.
#[test]
fn the_phase_row_needs_only_its_kind() {
    assert_paths(
        "job_event.phase",
        required_paths_with::<Phase>(PRESSURE),
        &lines(include_str!("shape/phase.txt")),
    );
}

/// The freeze a detached phase keeps (under a default).
#[test]
fn the_kept_freeze_needs_only_its_identity() {
    assert_required::<Kept>(
        "job.body.phase.Detached.kept",
        &[
            "deadline",
            "since",
            "why",
            "why.Control.need_mib",
            "why.Control.pct",
            "why.Priority.for_prio",
            "why.Priority.need_mib",
            "why.User.by",
        ],
    );
}

/// `attempt.body`.
#[test]
fn the_attempt_row_needs_only_its_runner_and_state() {
    assert_required::<Attempt>(
        "attempt.body",
        &[
            "grace_s",
            "log_offset",
            "nonce",
            "runner",
            "state",
            "state.grace_until",
            "state.since",
            "state.state",
        ],
    );
}

/// The stop that an attempt keeps (under a default).
#[test]
fn the_kept_stop_needs_only_its_limit() {
    assert_required::<StopSent>("attempt.body.stop", &["Waits.until"]);
}

/// `runner_health.fitness`: the health of the bundle and the strikes, bench, unknown checks and link losses beside it.
/// jobs.db's step 11 writes every field into the rows of the build before, so each field is required.
#[test]
fn the_fitness_row_needs_each_of_its_fields() {
    assert_required::<Fitness>(
        "runner_health.fitness",
        &[
            "health",
            "health.Healthy.at",
            "in_a_row",
            "lost",
            "strikes",
            "unknown",
            "unknown.count",
            "unknown.since",
            "unknown.words",
        ],
    );
}

/// `job_input.body`: what a stage froze of its tree.
#[test]
fn the_frozen_input_row_needs_only_its_identity() {
    assert_required::<Frozen>(
        "job_input.body",
        &[
            "blobs",
            "commit",
            "extras",
            "extras[].k",
            "extras[].mode",
            "extras[].path",
            "extras[].sha256",
            "extras[].size",
            "input_key",
            "manifest",
            "manifest[].k",
            "manifest[].mode",
            "manifest[].path",
            "manifest[].sha256",
            "manifest[].size",
            "not_on_origin",
            "repo",
            "shared_overlay",
            "tree",
            "visibility",
            "worktree",
        ],
    );
}

/// `job_listing.body`: what a stage's job listed and planned.
#[test]
fn the_listing_row_needs_only_its_units() {
    assert_required::<Listed>(
        "job_listing.body",
        &[
            "record",
            "units",
            "units[].deps",
            "units[].dir",
            "units[].name",
        ],
    );
}

/// `job_units.body`: a unit-keyed stage's file listing (a row is a pair or a triple, so no field is named).
#[test]
fn the_unit_files_row_needs_only_its_files() {
    assert_required::<Vec<forseti::passkey::TreeFile>>("job_units.body", &[]);
}

/// The outcome of a command, kept by its `(actor, req)`.
#[test]
fn the_kept_outcome_needs_only_its_kind() {
    assert_required::<Outcome>(
        "req.body",
        &[
            "effects",
            "effects[][].Cancel.attempt",
            "effects[][].Cancel.runner",
            "effects[][].Forget.attempt",
            "effects[][].Freeze.attempt",
            "effects[][].FreezeAsk.attempt",
            "effects[][].FreezeAsk.by",
            "effects[][].FreezeAsk.runner",
            "effects[][].Thaw.attempt",
            "effects[][].Thaw.site",
            "version",
        ],
    );
}

/// The outbox rows: a job's effect.
#[test]
fn the_outbox_effect_needs_only_its_kind() {
    assert_required::<(String, Effect)>(
        "outbox.payload",
        &[
            "[].Cancel.attempt",
            "[].Cancel.runner",
            "[].Forget.attempt",
            "[].Freeze.attempt",
            "[].FreezeAsk.attempt",
            "[].FreezeAsk.by",
            "[].FreezeAsk.runner",
            "[].Thaw.attempt",
            "[].Thaw.site",
        ],
    );
}

/// The outbox rows: the start's `(job, attempt, site)`.
#[test]
fn the_outbox_start_is_its_three_places() {
    assert_required::<(String, u32, String)>("outbox.start", &[]);
}

/// `job_check.rec`.
#[test]
fn the_check_record_needs_only_its_identity() {
    assert_required::<Held>(
        "job_check.rec",
        &[
            "rec",
            "rec.artifacts",
            "rec.check",
            "rec.project",
            "rec.role",
            "rec.stages",
            "rec.stages[].job",
            "rec.stages[].stage",
            "rec.tree",
            "reused",
        ],
    );
}

/// `job_check.ended`.
#[test]
fn the_check_end_needs_only_its_identity() {
    assert_required::<runstav::methods::runners::CheckEnded>(
        "job_check.ended",
        &["check", "project", "role", "tree", "verdict"],
    );
}

/// `artifact_copy.body`: an enum with an internal tag (`state`) and enums inside its variants, which a probe from `{}` cannot
/// follow (an error inside such a variant names no place). Each state is read from a seed that holds its tag, so the fields
/// of the state are the ones that the reading names. `GoneWhy` is seeded with its first unit variant: its other variants
/// are not read here.
fn copy_state(state: &str) -> Vec<String> {
    let mut seed = serde_json::json!({ "state": state });
    if state == "gone" {
        seed["why"] = serde_json::json!("unwanted");
    }
    skuld::shape::required_paths_from::<CopyState>(&seed)
}

#[test]
fn the_wanted_copy_needs_only_its_consumers() {
    assert_eq!(copy_state("wanted"), ["by", "state"]);
}

#[test]
fn the_building_copy_needs_only_its_maker() {
    assert_eq!(copy_state("building"), ["by", "job", "state"]);
}

#[test]
fn the_copying_copy_needs_only_its_maker() {
    assert_eq!(
        copy_state("copying"),
        ["by", "digest", "from", "job", "offset", "state", "total"]
    );
}

#[test]
fn the_busy_copy_needs_only_its_maker() {
    assert_eq!(copy_state("busy"), ["by", "item", "job", "runner", "state"]);
}

#[test]
fn the_present_copy_needs_only_its_digest() {
    assert_eq!(
        copy_state("present"),
        ["digest", "since", "state", "verified"]
    );
}

#[test]
fn the_evicting_copy_needs_only_its_reason() {
    assert_eq!(
        copy_state("evicting"),
        ["digest", "since", "state", "wanted", "why"]
    );
}

#[test]
fn the_stopping_copy_needs_only_its_reason() {
    assert_eq!(copy_state("stopping"), ["job", "state", "wanted"]);
}

#[test]
fn the_gone_copy_needs_only_its_reason() {
    assert_eq!(copy_state("gone"), ["at", "state", "why"]);
}

/// `job_compile_verdict.verdict`.
#[test]
fn the_compile_verdict_needs_only_its_kind() {
    assert_required::<forseti::recorded::Verdict>(
        "job_compile_verdict.verdict",
        &["Untrusted.path"],
    );
}

/// `job_unit_manifest.body`.
#[test]
fn the_unit_manifest_row_needs_only_its_entries() {
    assert_required::<Vec<forseti::recorded::Entry>>(
        "job_unit_manifest.body",
        &[
            "[].Absent.path",
            "[].Dir.digest",
            "[].Dir.path",
            "[].File.blob",
            "[].File.mode",
            "[].File.path",
            "[].IsDir.path",
        ],
    );
}

/// `job_unit_reads.body`.
#[test]
fn the_unit_reads_row_needs_only_its_identity() {
    assert_required::<forseti::recorded::UnitReport>(
        "job_unit_reads.body",
        &[
            "aborted",
            "entries",
            "losses",
            "losses[].reason",
            "recorded",
        ],
    );
}

/// `job_unit_reads.body` of the stage's own row (the unit is empty): what the whole recording says. `passed` and `unread`
/// came later and carry a default.
#[test]
fn the_stage_reads_row_needs_only_its_words_and_counts() {
    assert_required::<super::recorded::StageStats>(
        "job_unit_reads.body of the stage row",
        &["answer_ns", "counts", "outcome", "stage"],
    );
}

/// What a stage's keys read besides its identity, held in a stage's identity.
#[test]
fn the_key_config_needs_only_its_identity() {
    assert_required::<forseti::stage::KeyCfg>(
        "key config",
        &["extras", "inputs", "key_ignore", "lists"],
    );
}

/// The extras of a stage's keys: the type whose missing fields took the c24 runners down (2026-12-18).
#[test]
fn the_key_extras_need_nothing() {
    assert_required::<forseti::passkey::Extras>("key extras", &[]);
}
