//! The ladder's triggers (`jobs.sizing.triggers.*`, design §5.5): for each signal its bar, its window, how long it must
//! hold, and the highest level it may cause. The defaults are provisional; each is a setting per machine.

use serde::{Deserialize, Serialize};

use crate::safety::Level;

/// How long a memory fact must hold before it may evict: two reads at least this far apart, so no single sample evicts.
pub const FACT_FOR_S: u64 = 1;

/// The signals the ladder reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Signal {
    /// `MemAvailable` against the floor.
    MemAvailable,
    /// `MemAvailable` falls fast: it reaches the floor within one `settle`.
    MemFall,
    /// Our slice's memory PSI `full`.
    PsiFull,
    /// The system's memory PSI `some`.
    PsiSome,
    /// The user's apps' memory PSI `some` (a workstation).
    AppPsi,
}

impl Signal {
    pub const ALL: [Signal; 5] = [
        Signal::MemAvailable,
        Signal::MemFall,
        Signal::PsiFull,
        Signal::PsiSome,
        Signal::AppPsi,
    ];

    /// Whether the signal is a memory fact (`MemAvailable` itself, or its fall): it passes the restart window and
    /// settles by `danger-settle`. A PSI signal lags, so it always waits the full `settle`.
    pub fn is_fact(self) -> bool {
        matches!(self, Signal::MemAvailable | Signal::MemFall)
    }

    pub fn name(self) -> &'static str {
        match self {
            Signal::MemAvailable => "mem-available",
            Signal::MemFall => "mem-fall",
            Signal::PsiFull => "psi-full",
            Signal::PsiSome => "psi-some",
            Signal::AppPsi => "app-psi",
        }
    }
}

/// The PSI window a bar is read in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Window {
    #[default]
    Avg10,
    Avg60,
    Avg300,
}

/// A bar: the built-in one of the signal, the admission limit of the profile, or a percentage.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Bar {
    #[default]
    Builtin,
    Admission,
    Percent(f64),
}

/// One signal's trigger. `up_to` none: the signal is off.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Trigger {
    pub bar: Bar,
    pub window: Window,
    /// How long the bar must hold, seconds. A trigger that may evict (`up_to` at pressure or above) needs more than 0.
    pub for_s: u64,
    pub up_to: Option<Level>,
    /// The trigger's own `settle`, seconds; none: the settings'.
    pub settle_s: Option<u64>,
}

/// The five triggers of a machine.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Triggers {
    pub mem_available: Trigger,
    pub mem_fall: Trigger,
    pub psi_full: Trigger,
    pub psi_some: Trigger,
    pub app_psi: Trigger,
}

impl Default for Triggers {
    fn default() -> Self {
        let fact = |up_to| Trigger {
            bar: Bar::Builtin,
            window: Window::Avg10,
            for_s: FACT_FOR_S,
            up_to: Some(up_to),
            settle_s: None,
        };
        Triggers {
            mem_available: fact(Level::Danger),
            mem_fall: fact(Level::Danger),
            psi_full: Trigger {
                bar: Bar::Percent(50.0),
                window: Window::Avg10,
                for_s: 10,
                up_to: Some(Level::Pressure),
                settle_s: None,
            },
            psi_some: Trigger {
                bar: Bar::Admission,
                window: Window::Avg10,
                for_s: 0,
                up_to: Some(Level::Tight),
                settle_s: None,
            },
            app_psi: fact(Level::Danger),
        }
    }
}

impl Triggers {
    /// The trigger of S, to change.
    pub fn of_mut(&mut self, s: Signal) -> &mut Trigger {
        match s {
            Signal::MemAvailable => &mut self.mem_available,
            Signal::MemFall => &mut self.mem_fall,
            Signal::PsiFull => &mut self.psi_full,
            Signal::PsiSome => &mut self.psi_some,
            Signal::AppPsi => &mut self.app_psi,
        }
    }

    pub fn get(&self, s: Signal) -> &Trigger {
        match s {
            Signal::MemAvailable => &self.mem_available,
            Signal::MemFall => &self.mem_fall,
            Signal::PsiFull => &self.psi_full,
            Signal::PsiSome => &self.psi_some,
            Signal::AppPsi => &self.app_psi,
        }
    }

    /// The set to use: SELF when every trigger that may evict holds its bar for more than 0 s (so no single sample
    /// evicts), else the built-in defaults and a notice that names the signal.
    pub fn resolve(&self) -> (Triggers, Option<String>) {
        let bad: Vec<&str> = Signal::ALL
            .iter()
            .filter(|s| {
                let t = self.get(**s);
                t.up_to.is_some_and(|l| l >= Level::Pressure) && t.for_s == 0
            })
            .map(|s| s.name())
            .collect();
        if bad.is_empty() {
            return (self.clone(), None);
        }
        (
            Triggers::default(),
            Some(format!(
                "jobs.sizing.triggers: {} may evict with a hold time of 0 s, so one sample would evict; the built-in triggers are used",
                bad.join(", ")
            )),
        )
    }
}
