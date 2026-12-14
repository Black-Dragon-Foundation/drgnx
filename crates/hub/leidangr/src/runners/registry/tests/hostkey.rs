//! The registry's host key rows: `runners/add` and `runners/probe-host` on a host whose key the user's own `known_hosts`
//! may not know. The keys are built in memory and the probe's answer is [`Budgeted::keys`]: no row reaches a network or
//! a real `~/.ssh`.

use super::*;
use crate::runners::cloud::ca::pin::HostKey;
use crate::runners::hostkey::{HostKeys, UserFile};

fn host_key(algo: &str, seed: u8) -> HostKey {
    let mut blob = (algo.len() as u32).to_be_bytes().to_vec();
    blob.extend_from_slice(algo.as_bytes());
    blob.extend_from_slice(&[seed; 32]);
    HostKey {
        algo: algo.into(),
        blob,
    }
}

/// What `runners/add` of `newhost` with PIN says (the refusal's text, or "added").
async fn add_says(r: &Rig, pin: &[&str]) -> String {
    let p: AddParams =
        serde_json::from_value(serde_json::json!({"host": "newhost", "trust": "mine", "pin": pin}))
            .unwrap();
    match r.reg.add(p).await {
        Err(e) => e.to_string(),
        Ok(_) => "added".into(),
    }
}

// [D] networking design 9.2: the hub never trusts an unknown host key by itself, and never prompts: a host that
// the user's known_hosts does not know is refused at `add` until its fingerprint is confirmed, with the
// fingerprint and the command in the refusal; a confirmed fingerprint the host does not present, and a key that
// differs from the user's known_hosts, are refused with both fingerprints
#[test]
fn an_unknown_host_key_is_refused_at_add_until_its_fingerprint_is_confirmed() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let r = rig(b).await;
            let (a, other) = (host_key("ssh-ed25519", 1), host_key("ssh-ed25519", 2));
            let set = |user: UserFile, keys: &[HostKey]| {
                *saman::lock(&r.keys) = Some(HostKeys {
                    user,
                    presented: keys.to_vec(),
                });
            };
            set(UserFile::Unknown, std::slice::from_ref(&a));
            let text = add_says(&r, &[]).await;
            assert!(
                text.contains(&a.fingerprint()) && text.contains("--pin"),
                "{text}"
            );
            let text = add_says(&r, &[&other.fingerprint()]).await;
            assert!(
                text.contains(&a.fingerprint()) && text.contains(&other.fingerprint()),
                "{text}"
            );
            set(
                UserFile::Differs {
                    known: vec![other.fingerprint()],
                },
                std::slice::from_ref(&a),
            );
            let text = add_says(&r, &[&a.fingerprint()]).await;
            assert!(
                text.contains(&a.fingerprint()) && text.contains(&other.fingerprint()),
                "{text}"
            );
            // nothing was recorded or started for any of them
            assert_eq!(r.reg.list().await.unwrap().len(), 1, "only r1");
        })
    })
    .unwrap();
}

// [D] the pin is the runner record's: the config that links the runner holds the keys its record holds, and nothing else
#[test]
fn a_runners_links_are_pinned_to_the_keys_of_its_record() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let r = rig(b).await;
            let a = host_key("ssh-ed25519", 1);
            let mut rec = r.reg.record("r1").await.unwrap();
            assert!(r.reg.record_cfg(&rec).pinned.is_empty());
            rec.host_keys = vec![format!(
                "{} {}",
                a.algo,
                crate::runners::cloud::b64(&a.blob)
            )];
            assert_eq!(r.reg.record_cfg(&rec).pinned, vec![a]);
        })
    })
    .unwrap();
}

// [D] the probe of an unknown host answers its keys and goes no further (nothing is read from a host that is not
// trusted yet); a confirmed fingerprint lets it go on
#[test]
fn a_probe_of_an_unknown_host_answers_its_keys_and_nothing_else() {
    use runstav::methods::runners::{HostKeyFp, HostKeyState};
    saman::entry(|b| {
        saman::block_on_current(async move {
            let r = rig(b).await;
            let a = host_key("ssh-ed25519", 1);
            *saman::lock(&r.keys) = Some(HostKeys {
                user: UserFile::Unknown,
                presented: vec![a.clone()],
            });
            match r.reg.probe_host("newhost", &[]).await {
                Ok(p) => {
                    assert_eq!(p.host_key, Some(HostKeyState::Unconfirmed));
                    assert_eq!(
                        p.host_keys,
                        vec![HostKeyFp {
                            algo: "ssh-ed25519".into(),
                            sha256: a.fingerprint()
                        }]
                    );
                    assert!(p.facts.is_none() && p.missing.is_empty(), "{p:?}");
                }
                Err(e) => panic!("{e}"),
            }
        })
    })
    .unwrap();
}
