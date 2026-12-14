//! The host key of an SSH runner (docs/develop/hub.md, "Runners: the host key"; networking design 9.2): the hub never
//! trusts an unknown key by itself.
//!
//! The user's own `known_hosts` is asked first (`ssh` with strict checking): a host it knows needs no pin, and a host
//! it holds another key for is refused with both fingerprints. A host it does not know presents its key to a probe
//! (the same ssh, so a `ProxyJump` works); the user confirms the fingerprint (`--pin`, asked by the CLI only), and the
//! confirmed keys go into the runner's record, which is their one store. The runner's `known_hosts` file is an output
//! the hub renders from the record each time it writes the ssh config: it is never read back.

use super::cloud::ca::pin::HostKey;

/// What the user's own `known_hosts` says of a host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UserFile {
    /// It holds the host's key (strict checking passes): no pin is needed, and ssh keeps using that file.
    Known,
    /// It holds no key for the host.
    Unknown,
    /// It holds another key: the fingerprints of the keys it holds, when they could be read.
    Differs { known: Vec<String> },
}

/// What a probe of a host found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostKeys {
    pub user: UserFile,
    /// The keys the host presented (none when the user's file knows it: nothing to confirm).
    pub presented: Vec<HostKey>,
}

/// Why a host key is not accepted. The text names the fingerprints and, where the user can act, the command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeyRefusal {
    /// The host is unknown and no fingerprint was confirmed: the keys it presents.
    Unconfirmed {
        host: String,
        presented: Vec<(String, String)>,
    },
    /// A confirmed fingerprint is not among the keys the host presents now.
    NotConfirmed {
        host: String,
        confirmed: Vec<String>,
        presented: Vec<String>,
    },
    /// The user's `known_hosts` holds another key.
    Differs {
        host: String,
        known: Vec<String>,
        presented: Vec<String>,
    },
}

impl std::fmt::Display for KeyRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            KeyRefusal::Unconfirmed { host, presented } => {
                let keys: Vec<String> = presented
                    .iter()
                    .map(|(a, fp)| format!("{a} {fp}"))
                    .collect();
                let pins: String = presented
                    .iter()
                    .map(|(_, fp)| format!(" --pin {fp}"))
                    .collect();
                write!(
                    f,
                    "the host key of {host} is not known (your known_hosts holds none for it). It presents: {}. \
                     Check it, then confirm it with: ratatoskr runner add {host} ...{pins} (the options as before)",
                    keys.join(", ")
                )
            }
            KeyRefusal::NotConfirmed {
                host,
                confirmed,
                presented,
            } => write!(
                f,
                "the host key of {host} is not the one you confirmed: you confirmed {}, it presents {}",
                confirmed.join(", "),
                presented.join(", ")
            ),
            KeyRefusal::Differs {
                host,
                known,
                presented,
            } => write!(
                f,
                "the host key of {host} differs from your known_hosts: it holds {}, the host presents {}",
                if known.is_empty() {
                    "another key".to_string()
                } else {
                    known.join(", ")
                },
                presented.join(", ")
            ),
        }
    }
}

/// The keys to record for HOST: none when the user's file knows it, else the presented keys whose fingerprint the
/// user CONFIRMED. A refusal otherwise.
pub fn decide(
    host: &str,
    found: &HostKeys,
    confirmed: &[String],
) -> Result<Vec<HostKey>, KeyRefusal> {
    let presented: Vec<String> = found.presented.iter().map(HostKey::fingerprint).collect();
    match &found.user {
        UserFile::Known => Ok(Vec::new()),
        UserFile::Differs { known } => Err(KeyRefusal::Differs {
            host: host.to_string(),
            known: known.clone(),
            presented,
        }),
        UserFile::Unknown if confirmed.is_empty() => Err(KeyRefusal::Unconfirmed {
            host: host.to_string(),
            presented: found
                .presented
                .iter()
                .map(|k| (k.algo.clone(), k.fingerprint()))
                .collect(),
        }),
        UserFile::Unknown => {
            // every fingerprint the user confirmed is a key the host presents now, or the host is not the one checked
            if confirmed.iter().all(|c| presented.contains(c)) {
                Ok(found
                    .presented
                    .iter()
                    .filter(|k| confirmed.contains(&k.fingerprint()))
                    .cloned()
                    .collect())
            } else {
                Err(KeyRefusal::NotConfirmed {
                    host: host.to_string(),
                    confirmed: confirmed.to_vec(),
                    presented,
                })
            }
        }
    }
}

/// The keys in KNOWN_HOSTS text: a line is `[hosts] algo base64 [comment]` or `algo base64`; a marker line
/// (`@revoked`, `@cert-authority`), a comment and a line that is no key are skipped.
pub fn parse(text: &str) -> Vec<HostKey> {
    use super::cloud::b64_decode;
    let mut keys = Vec::new();
    for line in text.lines() {
        let w: Vec<&str> = line.split_whitespace().collect();
        if w.is_empty() || w[0].starts_with('#') || w[0].starts_with('@') {
            continue;
        }
        // the algorithm is the word before the blob, and the blob names it first (a string of the wire)
        let found = (0..w.len().saturating_sub(1)).find_map(|i| {
            let blob = b64_decode(w[i + 1])?;
            let name = w[i].as_bytes();
            let n = u32::from_be_bytes(blob.get(..4)?.try_into().ok()?) as usize;
            (blob.get(4..4 + n)? == name).then(|| HostKey {
                algo: w[i].to_string(),
                blob,
            })
        });
        keys.extend(found);
    }
    keys
}

/// The fingerprint ssh prints for the key a host presented under a pin that fails: `The fingerprint for the ED25519 key
/// sent by the remote host is SHA256:...`.
pub fn presented_in(stderr: &str) -> Option<String> {
    let at = stderr.find("sent by the remote host is")?;
    stderr[at..]
        .split_whitespace()
        .find(|w| w.starts_with("SHA256:"))
        .map(|w| w.trim_end_matches(['.', ',']).to_string())
}

/// The host a failed key check names, in ssh's words: `No ED25519 host key is known for HOST and you have requested
/// strict checking` or `Host key for HOST has changed and you have requested strict checking`. The name is the one ssh
/// looked up (the `HostKeyAlias` of a pinned runner), without the `[ ]:port` of a port other than 22.
pub fn named_host(stderr: &str) -> Option<String> {
    ["host key is known for ", "Host key for "]
        .iter()
        .find_map(|p| {
            let at = stderr.find(p)? + p.len();
            let word = stderr[at..].split_whitespace().next()?;
            let host = word
                .strip_prefix('[')
                .and_then(|w| w.split_once(']'))
                .map_or(word, |(h, _)| h);
            Some(host.trim_end_matches([',', '.']).to_string())
        })
}

/// The file and line ssh names as the offending key: `Offending ECDSA key in /path/known_hosts:12`.
pub fn offending(stderr: &str) -> Option<(String, usize)> {
    let at = stderr.find("Offending ")?;
    let rest = &stderr[at..];
    let from = rest.find(" key in ")? + " key in ".len();
    let place = rest[from..].split_whitespace().next()?;
    let (path, line) = place.rsplit_once(':')?;
    Some((path.to_string(), line.parse().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runners::cloud::{b64, ca::pin::HostKey};

    fn key(algo: &str, seed: u8) -> HostKey {
        // a key blob starts with its algorithm's name, as a string of the wire
        let mut blob = (algo.len() as u32).to_be_bytes().to_vec();
        blob.extend_from_slice(algo.as_bytes());
        blob.extend_from_slice(&[seed; 32]);
        HostKey {
            algo: algo.to_string(),
            blob,
        }
    }

    fn found(user: UserFile, keys: &[HostKey]) -> HostKeys {
        HostKeys {
            user,
            presented: keys.to_vec(),
        }
    }

    #[test]
    fn a_host_the_users_known_hosts_knows_needs_no_pin_and_no_confirmation() {
        let a = key("ssh-ed25519", 1);
        assert_eq!(decide("h", &found(UserFile::Known, &[]), &[]), Ok(vec![]));
        // a confirmation for a known host changes nothing: the user's file stays the truth
        assert_eq!(
            decide(
                "h",
                &found(UserFile::Known, std::slice::from_ref(&a)),
                &[a.fingerprint()]
            ),
            Ok(vec![])
        );
    }

    #[test]
    fn an_unknown_key_with_no_confirmation_is_refused_with_its_fingerprint_and_the_command() {
        let a = key("ssh-ed25519", 1);
        let r = decide(
            "desk",
            &found(UserFile::Unknown, std::slice::from_ref(&a)),
            &[],
        )
        .unwrap_err();
        assert!(matches!(r, KeyRefusal::Unconfirmed { .. }), "{r:?}");
        let text = r.to_string();
        assert!(text.contains(&a.fingerprint()), "{text}");
        assert!(text.contains("ssh-ed25519"), "{text}");
        assert!(
            text.contains("runner add desk") && text.contains("--pin"),
            "{text}"
        );
    }

    #[test]
    fn a_confirmed_fingerprint_pins_that_key_and_no_other() {
        let (a, b) = (key("ssh-ed25519", 1), key("ecdsa-sha2-nistp256", 2));
        let got = decide(
            "h",
            &found(UserFile::Unknown, &[a.clone(), b.clone()]),
            &[b.fingerprint()],
        );
        assert_eq!(got, Ok(vec![b]));
    }

    #[test]
    fn a_confirmed_fingerprint_the_host_no_longer_presents_is_refused_naming_both() {
        let (a, b) = (key("ssh-ed25519", 1), key("ssh-ed25519", 2));
        let r = decide(
            "h",
            &found(UserFile::Unknown, std::slice::from_ref(&b)),
            &[a.fingerprint()],
        )
        .unwrap_err();
        assert!(matches!(r, KeyRefusal::NotConfirmed { .. }), "{r:?}");
        let text = r.to_string();
        assert!(
            text.contains(&a.fingerprint()) && text.contains(&b.fingerprint()),
            "{text}"
        );
    }

    #[test]
    fn a_key_other_than_the_one_in_the_users_known_hosts_is_refused_naming_both() {
        let (known, now) = (key("ssh-ed25519", 1), key("ssh-ed25519", 2));
        let r = decide(
            "h",
            &found(
                UserFile::Differs {
                    known: vec![known.fingerprint()],
                },
                std::slice::from_ref(&now),
            ),
            &[now.fingerprint()],
        )
        .unwrap_err();
        assert!(matches!(r, KeyRefusal::Differs { .. }), "{r:?}");
        let text = r.to_string();
        assert!(
            text.contains(&known.fingerprint()) && text.contains(&now.fingerprint()),
            "{text}"
        );
    }

    #[test]
    fn known_hosts_text_and_ssh_messages_are_read() {
        let a = key("ssh-ed25519", 7);
        let text = format!(
            "# a comment\n\n@revoked bad ssh-rsa AAAA\ndesk,10.0.0.2 {} {}\n[h]:2222 {} {} a comment\n{} {}\n",
            a.algo,
            b64(&a.blob),
            a.algo,
            b64(&a.blob),
            a.algo,
            b64(&a.blob)
        );
        assert_eq!(parse(&text), vec![a.clone(), a.clone(), a.clone()]);
        let msg = "@@@@\nIT IS POSSIBLE THAT SOMEONE IS DOING SOMETHING NASTY!\nThe fingerprint for the ED25519 key sent by the remote host is\nSHA256:abcDEF0123456789abcDEF0123456789abcDEF01234.\nPlease contact your system administrator.\nOffending ECDSA key in /srv/u/.ssh/known_hosts:12\nHost key for desk has changed";
        assert_eq!(
            presented_in(msg).as_deref(),
            Some("SHA256:abcDEF0123456789abcDEF0123456789abcDEF01234")
        );
        assert_eq!(
            offending(msg),
            Some(("/srv/u/.ssh/known_hosts".to_string(), 12))
        );
        assert_eq!(presented_in("Permission denied"), None);
        assert_eq!(offending("Permission denied"), None);
    }

    #[test]
    fn the_host_a_failed_key_check_names_is_read_from_ssh_s_words() {
        assert_eq!(
            named_host("No ED25519 host key is known for jump.example and you have requested strict checking.")
                .as_deref(),
            Some("jump.example")
        );
        assert_eq!(
            named_host("Host key for [jump.example]:2222 has changed and you have requested strict checking.")
                .as_deref(),
            Some("jump.example")
        );
        assert_eq!(named_host("Permission denied"), None);
    }
}
