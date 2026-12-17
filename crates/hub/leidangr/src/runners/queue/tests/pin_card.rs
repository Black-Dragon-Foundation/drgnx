use super::*;

// [D] pure (links fed by hand): a pinned runner whose key changed, and a jump host whose key failed, put the runner in
// `needs login` with a card that names the old and the new fingerprint (or the jump host) and the command to run; no job
// is placed there meanwhile
#[test]
fn a_changed_pin_and_a_jump_hosts_key_show_as_cards_with_their_command() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            let cfg = super::super::super::RunnerCfg {
                name: "r1".into(),
                host: "r1.example".into(),
                linger: true,
                cloud: None,
                pinned: vec![],
                remote: super::super::super::Remote {
                    control: vec!["serve".into()],
                    bulk_in: vec!["cat".into()],
                    bulk_out: vec!["cat".into()],
                },
            };
            let pin_changed = LinkError::PinChanged {
                old: vec!["SHA256:old".into()],
                new: Some("SHA256:new".into()),
            };
            hello(&q, "r1", true, 100);
            assert_eq!(
                q.dial(&Refusing(pin_changed.clone()), &cfg, remote("r1", 600))
                    .await,
                Err(pin_changed)
            );
            let card = q.runner_on_owner("r1").unwrap().state.text();
            for part in [
                "SHA256:old",
                "SHA256:new",
                "ratatoskr runner remove r1 --yes",
                "ratatoskr runner add r1.example --trust mine --pin SHA256:new",
            ] {
                assert!(card.contains(part), "{part} in {card}");
            }
            q.submit_on_owner(job("x1", Priority::P3, 64), 100);
            q.tick(100);
            assert_eq!(q.row_on_owner("x1").unwrap().machine, None);
            hello(&q, "r1", true, 110);
            let jump = LinkError::JumpHostKey {
                host: "jump.example".into(),
                changed: true,
            };
            assert_eq!(
                q.dial(&Refusing(jump.clone()), &cfg, remote("r1", 600))
                    .await,
                Err(jump)
            );
            assert_eq!(
                q.runner_on_owner("r1").unwrap().state.text(),
                "needs a login: ssh jump.example true"
            );
        })
    })
    .unwrap();
}
