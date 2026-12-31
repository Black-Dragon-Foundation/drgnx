//! test-pattern: table

use super::profile_of;
use norn::matrix::Effective;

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
    let plan = las::plan(
        &profile,
        runstav::methods::matrix::Role::Chat,
        &Effective::default(),
    );
    assert!(matches!(plan.enforced, las::Enforced::No(_)));
    assert_eq!(plan.login_dir, None);
    let refused = stjorn::runner::review::profile_refusal(&profile.name, Some(&profile));
    assert!(refused.is_some_and(|why| why.contains("can only chat")));
}
