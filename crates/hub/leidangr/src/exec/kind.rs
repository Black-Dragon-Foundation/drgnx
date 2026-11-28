//! The names of a local job's kind, as `meta.json` keeps them and as the wire says them (`runstav`'s `ExecKind`). The kind
//! chooses how a job's log is read for failing names ([`super::summary`]); one of the names is a tool's. This file is a
//! named plugin of the agnosticism lint (`vordr/tests/agnostic.rs`), so no other file of the layer names a tool.

use runstav::methods::exec::ExecKind;

use super::CheckKind;

impl CheckKind {
    pub(super) fn name(self) -> &'static str {
        match self {
            CheckKind::Cargo => "cargo",
            CheckKind::Ert => "ert",
            CheckKind::Domr => "domr",
            CheckKind::Other => "other",
            CheckKind::Container => "container",
        }
    }

    pub(super) fn from_name(s: &str) -> CheckKind {
        match s {
            "cargo" => CheckKind::Cargo,
            "ert" => CheckKind::Ert,
            "container" => CheckKind::Container,
            "domr" => CheckKind::Domr,
            _ => CheckKind::Other,
        }
    }
}

/// The wire's kind of the job whose `meta.json` names it NAME.
pub(super) fn exec_kind(name: &str) -> ExecKind {
    match name {
        "cargo" => ExecKind::Cargo,
        "ert" => ExecKind::Ert,
        "domr" => ExecKind::Domr,
        "container" => ExecKind::Container,
        _ => ExecKind::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// [D] every kind keeps its name through `meta.json`, and the wire's kind is the one its name says.
    #[test]
    fn a_kind_keeps_its_name_and_its_wire_kind() {
        for k in [
            CheckKind::Cargo,
            CheckKind::Ert,
            CheckKind::Domr,
            CheckKind::Other,
            CheckKind::Container,
        ] {
            assert_eq!(CheckKind::from_name(k.name()), k);
        }
        assert_eq!(exec_kind("cargo"), ExecKind::Cargo);
        assert_eq!(exec_kind("container"), ExecKind::Container);
        assert_eq!(exec_kind("anything else"), ExecKind::Other);
    }
}
