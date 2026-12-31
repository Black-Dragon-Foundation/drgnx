use super::*;

/// The public halves of two throwaway keys; their private halves are gone.
const FIRST: PublicKey = PublicKey(hex(
    "0f2389d24c23d3e2e0a0ee043bbaa2f95346e0e15d1cf4a28e60483e06c542d7",
));
const OTHER: PublicKey = PublicKey(hex(
    "f415dbeddd0ea42906e7a812d88f76b2a206e76595a05ddf9e874c556e28f144",
));
const MESSAGE: &[u8] = b"schema = 1\nnumber = 7\n";
/// `ssh-keygen -Y sign -n drgnx-extensions` of [`MESSAGE`] by the first key.
const GOOD: &str = "-----BEGIN SSH SIGNATURE-----
U1NIU0lHAAAAAQAAADMAAAALc3NoLWVkMjU1MTkAAAAgDyOJ0kwj0+LgoO4EO7qi+VNG4O
FdHPSijmBIPgbFQtcAAAAQZHJnbngtZXh0ZW5zaW9ucwAAAAAAAAAGc2hhNTEyAAAAUwAA
AAtzc2gtZWQyNTUxOQAAAEC4TgYhMKm9Wt5eb7zIN1lnKzNxZQ545oOsx6qojV2VltcSrf
Z5S5PyEXVKzTeI3dyJAxxxR5tfyO1oqmTS9/oL
-----END SSH SIGNATURE-----
";
/// The same key and message, signed for the namespace `other`.
const ELSEWHERE: &str = "-----BEGIN SSH SIGNATURE-----
U1NIU0lHAAAAAQAAADMAAAALc3NoLWVkMjU1MTkAAAAgDyOJ0kwj0+LgoO4EO7qi+VNG4O
FdHPSijmBIPgbFQtcAAAAFb3RoZXIAAAAAAAAABnNoYTUxMgAAAFMAAAALc3NoLWVkMjU1
MTkAAABA7ZSf3HIvqarrGL5v1kSPoN7kVuz4WHiHeFisFjTZ2+1oQ27HQWiZN33CgZlJzt
kiWmpvSmVFi6TH4weONpw2BA==
-----END SSH SIGNATURE-----
";

const fn hex(text: &str) -> [u8; 32] {
    let t = text.as_bytes();
    let mut out = [0; 32];
    let mut i = 0;
    while i < 32 {
        out[i] = nibble(t[2 * i]) << 4 | nibble(t[2 * i + 1]);
        i += 1;
    }
    out
}

const fn nibble(c: u8) -> u8 {
    match c {
        b'0'..=b'9' => c - b'0',
        _ => c - b'a' + 10,
    }
}

/// GOOD with the byte at PLACE of its binary form changed, and its bytes after that cut to KEEP.
fn changed(change: impl FnOnce(&mut Vec<u8>)) -> Vec<u8> {
    let body: String = GOOD.lines().filter(|l| !l.starts_with("-----")).collect();
    let mut blob = unbase64(&body).unwrap();
    change(&mut blob);
    armor(&blob)
}

fn armor(blob: &[u8]) -> Vec<u8> {
    const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut text = String::new();
    for chunk in blob.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = u32::from(b[0]) << 16 | u32::from(b[1]) << 8 | u32::from(b[2]);
        for i in 0..4 {
            match i <= chunk.len() {
                true => text.push(char::from(A[(n >> (18 - 6 * i) & 63) as usize])),
                false => text.push('='),
            }
        }
    }
    format!("{BEGIN}\n{text}\n{END}\n").into_bytes()
}

#[test]
fn the_signature_of_the_first_key_is_taken_and_says_which_key() {
    assert_eq!(check(MESSAGE, GOOD.as_bytes(), &[FIRST, OTHER]), Ok(0));
    assert_eq!(check(MESSAGE, GOOD.as_bytes(), &[OTHER, FIRST]), Ok(1));
    assert_eq!(check(MESSAGE, &changed(|_| ()), &[FIRST]), Ok(0));
}

#[test]
fn a_list_with_a_wrong_signature_is_refused() {
    let keys = [FIRST];
    let got = |m: &[u8], s: &[u8]| check(m, s, &keys);
    assert_eq!(
        got(b"schema = 1\nnumber = 8\n", GOOD.as_bytes()),
        Err(Refused::Signature)
    );
    assert_eq!(
        got(MESSAGE, &changed(|b| *b.last_mut().unwrap() ^= 1)),
        Err(Refused::Signature)
    );
    assert_eq!(check(MESSAGE, GOOD.as_bytes(), &[OTHER]), Err(Refused::Key));
    assert_eq!(got(MESSAGE, ELSEWHERE.as_bytes()), Err(Refused::Namespace));
    // one byte more than the format, and one less
    assert_eq!(got(MESSAGE, &changed(|b| b.push(0))), Err(Refused::Format));
    assert_eq!(
        got(
            MESSAGE,
            &changed(|b| {
                b.pop();
            })
        ),
        Err(Refused::Format)
    );
    assert_eq!(
        got(MESSAGE, &changed(|b| b[0] = b'T')),
        Err(Refused::Format)
    );
    assert_eq!(got(MESSAGE, &changed(|b| b[9] = 2)), Err(Refused::Format));
    // text around the armor
    for text in [
        format!("x{GOOD}"),
        format!("{GOOD}x"),
        GOOD.replace('+', "-"),
    ] {
        assert_eq!(got(MESSAGE, text.as_bytes()), Err(Refused::Armor), "{text}");
    }
    assert_eq!(got(MESSAGE, &[b'A'; MAX_ARMORED + 1]), Err(Refused::Armor));
}

/// Catches: a release that takes a row of its list at a repository that is not our repository of that extension.
#[test]
fn a_release_lists_only_our_repository_of_the_id() {
    let ours = |address: &str| our_repository(&RELEASE_KEYS[0], "zig", address);
    assert!(ours(
        "https://github.com/black-dragon-foundation/drgnx-ext-zig"
    ));
    for address in [
        "",
        "https://github.com/black-dragon-foundation/drgnx-ext-zig.git",
        "https://github.com/black-dragon-foundation/drgnx-ext-rust",
        "https://github.com/someone/drgnx-ext-zig",
        "/somewhere/drgnx-ext-zig",
    ] {
        assert!(!ours(address), "{address}");
    }
}

#[test]
fn a_release_takes_only_our_two_keys() {
    assert_eq!(
        check(MESSAGE, GOOD.as_bytes(), RELEASE_KEYS),
        Err(Refused::Key)
    );
    let ours: Vec<PublicKey> = include_str!("../../../../../etc/extensions-list/keys.pub")
        .lines()
        .map(|line| {
            let blob = unbase64(line.split(' ').nth(1).unwrap()).unwrap();
            PublicKey(blob[blob.len() - 32..].try_into().unwrap())
        })
        .collect();
    assert_eq!(RELEASE_KEYS, ours);
    assert_eq!(RELEASE_KEYS.len(), 2);
    assert_ne!(RELEASE_KEYS[0], RELEASE_KEYS[1]);
    assert!(!RELEASE_KEYS.contains(&testkey::key()));
}
