//! test-pattern: table

use super::{delete_home, home_holds, profile_of};
use norn::matrix::Effective;
use runstav::methods::matrix::{Preset, Role};

/// A data folder with the homes of `gem` and `other`, each with a file.
fn homes(b: &saman::Blocking) -> tempfile::TempDir {
    let data = tempfile::tempdir().unwrap();
    for id in ["gem", "other"] {
        let home = data.path().join(las::AGENT_HOMES).join(id);
        eitri::fs::create_dir_all(b, &home).unwrap();
        eitri::fs::write(b, home.join("login"), "x").unwrap();
    }
    data
}

#[test]
fn a_home_holds_something_only_when_it_is_there_and_not_empty() {
    saman::entry(|b| {
        let data = homes(b);
        assert!(home_holds(b, data.path(), "gem"));
        assert!(!home_holds(b, data.path(), "none"));
        eitri::fs::create_dir_all(b, data.path().join(las::AGENT_HOMES).join("empty")).unwrap();
        assert!(!home_holds(b, data.path(), "empty"));
    })
    .unwrap();
}

#[test]
fn a_removal_deletes_that_home_and_only_it() {
    saman::entry(|b| {
        let data = homes(b);
        delete_home(b, data.path(), "gem").unwrap();
        let homes = data.path().join(las::AGENT_HOMES);
        assert!(!eitri::fs::present(b, homes.join("gem")));
        assert!(eitri::fs::present(b, homes.join("other/login")));
        // every id that an extension may have has its folder deleted, one with `_` too
        let own = homes.join("my_agent");
        eitri::fs::create_dir_all(b, &own).unwrap();
        eitri::fs::write(b, own.join("login"), "x").unwrap();
        assert!(home_holds(b, data.path(), "my_agent"));
        delete_home(b, data.path(), "my_agent").unwrap();
        assert!(!eitri::fs::present(b, &own));
        // a name that is not one folder reaches nothing
        for id in ["..", "../agent-homes", "other/login", "", "."] {
            assert!(delete_home(b, data.path(), id).is_err(), "{id}");
        }
        assert!(eitri::fs::present(b, homes.join("other/login")));
    })
    .unwrap();
}

#[test]
fn a_link_in_the_place_of_a_home_is_not_followed() {
    saman::entry(|b| {
        let data = homes(b);
        let away = tempfile::tempdir().unwrap();
        eitri::fs::write(b, away.path().join("kept"), "x").unwrap();
        let homes = data.path().join(las::AGENT_HOMES);
        eitri::fs::symlink(b, away.path(), homes.join("linked")).unwrap();
        delete_home(b, data.path(), "linked").unwrap();
        assert!(eitri::fs::present(b, away.path().join("kept")));
        // the folder of all homes as a link: nothing is deleted through it
        let other = tempfile::tempdir().unwrap();
        eitri::fs::create_dir_all(b, away.path().join("gem")).unwrap();
        eitri::fs::symlink(b, away.path(), other.path().join(las::AGENT_HOMES)).unwrap();
        assert!(delete_home(b, other.path(), "gem").is_err());
        assert!(eitri::fs::present(b, away.path().join("gem")));
    })
    .unwrap();
}

#[test]
fn a_foreign_agent_is_chat_only() {
    // its program has the name of an agent of ours: it gets nothing of that one
    let mut manifest = skald::read_extension(
        b"schema = 1\nid = \"gem\"\nname = \"Gem\"\nversion = \"1\"\nlicense = \"MIT\"\n[parts]\nagent = \"agent.toml\"\n",
        b"schema = 1\nsummary = \"An agent program.\"\n",
    )
    .unwrap();
    manifest.agent = skald::agent::read(
        "gem",
        b"schema = 1\n[program]\nfind = \"claude\"\n[reach]\nhosts = [\"api.example.com:443\"]\n",
    )
    .ok();
    let profile = profile_of(&manifest).unwrap();
    assert_eq!(profile.provider(), None);
    // under each preset of the matrix as under none
    let who = norn::matrix::Who {
        role: Some(Role::Chat),
        agent: Some(profile.name.clone()),
        ..norn::matrix::Who::default()
    };
    let presets = [Preset::Cautious, Preset::Balanced, Preset::Autonomous]
        .map(|p| norn::matrix::effective(&[&norn::matrix::preset(p)], &who));
    for cells in presets.iter().chain([&Effective::default()]) {
        let plan = las::plan(&profile, Role::Chat, cells);
        assert!(matches!(plan.enforced, las::Enforced::No(_)));
        assert_eq!(plan.login_dir, None);
    }
    let refused = stjorn::runner::review::profile_refusal(&profile.name, Some(&profile));
    assert!(refused.is_some_and(|why| why.contains("can only chat")));
}
