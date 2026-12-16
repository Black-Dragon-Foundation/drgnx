//! A [`Config`] as the command line that starts `sleipnir serve` on it: what the hub gives the process of its own runner.

use super::Config;
use forseti::Profile;

impl Config {
    /// The command line that [`Config::parse`] reads back to this config (`exe` is the child's own binary: not a flag).
    pub fn to_args(&self) -> Vec<String> {
        let mut a = vec![
            "--root".to_string(),
            self.root.display().to_string(),
            "--prefix".into(),
            self.prefix.clone(),
            "--hub-id".into(),
            self.hub_id.clone(),
            "--profile".into(),
            match self.profile {
                Profile::Dedicated => "dedicated",
                Profile::Workstation => "workstation",
            }
            .into(),
            "--name".into(),
            self.name.clone(),
        ];
        let mut opt = |flag: &str, v: Option<String>| {
            if let Some(v) = v {
                a.push(flag.into());
                a.push(v);
            }
        };
        opt(
            "--watchdog",
            self.watchdog.as_ref().map(|d| d.display().to_string()),
        );
        opt("--reserve-mib", self.reserve_mib.map(|n| n.to_string()));
        opt(
            "--reserve-threads",
            self.reserve_threads.map(|n| n.to_string()),
        );
        opt("--io-pct", self.io_pct.map(|n| n.to_string()));
        opt("--island", self.island.clone());
        opt("--scheduler", self.scheduler.clone());
        for f in &self.features {
            a.push("--feature".into());
            a.push(f.clone());
        }
        if self.allow.own_account {
            a.push("--allow-own-account".into());
        }
        if self.allow.admin {
            a.push("--allow-admin".into());
        }
        if self.light {
            a.push("--light".into());
        }
        a
    }
}
