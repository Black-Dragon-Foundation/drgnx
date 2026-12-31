//! The one check of the signature on the list of extensions (docs/develop/packs.md, "The signed list"). The signature
//! is the SSH format of `ssh-keygen -Y sign` with an Ed25519 key, read strictly: our namespace, one key kind, exact
//! lengths, and nothing after the end. Nothing else in drgnx decides whether a list is ours.

use sha2::Digest as _;

/// The namespace that the list is signed for: a signature for another use is not one for the list.
pub const NAMESPACE: &str = "drgnx-extensions";

/// The keys that a release takes: the first and the spare. Their public halves are also in
/// `etc/extensions-list/keys.pub`; a test holds the two equal. The private halves are with the user.
pub const RELEASE_KEYS: &[PublicKey] = &[
    PublicKey([
        0x4f, 0xc2, 0x2f, 0x59, 0x3f, 0xb4, 0x51, 0x59, 0x33, 0x7f, 0x9b, 0x4f, 0x98, 0x25, 0xde,
        0x9a, 0x82, 0x5f, 0xa3, 0xa8, 0x13, 0xe6, 0xf9, 0xe8, 0xf3, 0x19, 0x48, 0xe9, 0x45, 0x10,
        0x95, 0x09,
    ]),
    PublicKey([
        0x29, 0xb1, 0xa7, 0x96, 0xfe, 0xc9, 0xcf, 0xbd, 0x73, 0x97, 0x3f, 0x77, 0x1c, 0xdf, 0x98,
        0xd0, 0xa3, 0x34, 0x82, 0x7e, 0x32, 0x63, 0x4d, 0x7c, 0xc0, 0x4a, 0xfc, 0x35, 0x2f, 0x3c,
        0x16, 0x06,
    ]),
];

/// The longest signature file that is read.
const MAX_ARMORED: usize = 4096;
const BEGIN: &str = "-----BEGIN SSH SIGNATURE-----";
const END: &str = "-----END SSH SIGNATURE-----";
const KIND: &[u8] = b"ssh-ed25519";

/// An Ed25519 public key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PublicKey(pub [u8; 32]);

/// Why a signature is not taken.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// Not the text form of an SSH signature.
    Armor,
    /// The bytes in it are not the format, or have something after their end.
    Format,
    /// It was made for another use.
    Namespace,
    /// Its key is none of ours.
    Key,
    /// The message is not the one that was signed.
    Signature,
}

/// A signature that was read and not yet checked.
#[derive(Debug, PartialEq, Eq)]
pub struct Envelope {
    pub key: PublicKey,
    hash: Hash,
    signature: [u8; 64],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Hash {
    Sha256,
    Sha512,
}

impl Hash {
    fn name(self) -> &'static str {
        match self {
            Hash::Sha256 => "sha256",
            Hash::Sha512 => "sha512",
        }
    }

    fn of(self, message: &[u8]) -> Vec<u8> {
        match self {
            Hash::Sha256 => sha2::Sha256::digest(message).to_vec(),
            Hash::Sha512 => sha2::Sha512::digest(message).to_vec(),
        }
    }
}

/// A made-up key of the tests, and what `ssh-keygen -Y sign` writes with it. No build that a user gets has it.
#[cfg(any(test, feature = "test-support"))]
pub mod testkey;

/// Whether a list that KEY signed may name ADDRESS as a repository of our extension ID. What a row of our list names
/// counts as ours, so a release takes our repository of that extension only.
pub fn our_repository(key: &PublicKey, id: &str, address: &str) -> bool {
    // the made-up lists of the tests name folders and hosts that are not there
    #[cfg(any(test, feature = "test-support"))]
    if *key == testkey::key() || *key == testkey::spare() {
        return address.is_empty() || address.ends_with(&format!("drgnx-ext-{id}"));
    }
    address
        .strip_prefix(crate::list::OUR_REPOSITORIES)
        .is_some_and(|rest| rest == id && RELEASE_KEYS.contains(key))
}

/// Which of KEYS signed MESSAGE (its place in KEYS), by the signature ARMORED; else why not.
pub fn check(message: &[u8], armored: &[u8], keys: &[PublicKey]) -> Result<usize, Refused> {
    let envelope = read(armored)?;
    let which = keys
        .iter()
        .position(|k| *k == envelope.key)
        .ok_or(Refused::Key)?;
    let mut signed = b"SSHSIG".to_vec();
    put(&mut signed, NAMESPACE.as_bytes());
    put(&mut signed, b"");
    put(&mut signed, envelope.hash.name().as_bytes());
    put(&mut signed, &envelope.hash.of(message));
    ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, envelope.key.0)
        .verify(&signed, &envelope.signature)
        .map_err(|_| Refused::Signature)?;
    Ok(which)
}

/// The signature in the text ARMORED, read strictly.
pub fn read(armored: &[u8]) -> Result<Envelope, Refused> {
    if armored.len() > MAX_ARMORED {
        return Err(Refused::Armor);
    }
    let text = std::str::from_utf8(armored).map_err(|_| Refused::Armor)?;
    let body = text
        .strip_prefix(BEGIN)
        .and_then(|t| t.strip_prefix('\n'))
        .and_then(|t| t.strip_suffix('\n').unwrap_or(t).strip_suffix(END))
        .ok_or(Refused::Armor)?;
    let blob = unbase64(&body.split('\n').collect::<String>()).ok_or(Refused::Armor)?;
    let mut at = Bytes(&blob);
    if at.take(6)? != b"SSHSIG" || at.number()? != 1 {
        return Err(Refused::Format);
    }
    let mut key = Bytes(at.string()?);
    if key.string()? != KIND {
        return Err(Refused::Format);
    }
    let public = PublicKey(key.string()?.try_into().map_err(|_| Refused::Format)?);
    key.end()?;
    if at.string()? != NAMESPACE.as_bytes() {
        return Err(Refused::Namespace);
    }
    if !at.string()?.is_empty() {
        return Err(Refused::Format);
    }
    let hash = match at.string()? {
        b"sha256" => Hash::Sha256,
        b"sha512" => Hash::Sha512,
        _ => return Err(Refused::Format),
    };
    let mut signed = Bytes(at.string()?);
    if signed.string()? != KIND {
        return Err(Refused::Format);
    }
    let signature = signed.string()?.try_into().map_err(|_| Refused::Format)?;
    signed.end()?;
    at.end()?;
    Ok(Envelope {
        key: public,
        hash,
        signature,
    })
}

/// The SSH wire form, read front to back.
struct Bytes<'a>(&'a [u8]);

impl<'a> Bytes<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], Refused> {
        let (head, rest) = self.0.split_at_checked(n).ok_or(Refused::Format)?;
        self.0 = rest;
        Ok(head)
    }

    fn number(&mut self) -> Result<u32, Refused> {
        let n = self.take(4)?.try_into().map_err(|_| Refused::Format)?;
        Ok(u32::from_be_bytes(n))
    }

    fn string(&mut self) -> Result<&'a [u8], Refused> {
        let n = usize::try_from(self.number()?).map_err(|_| Refused::Format)?;
        self.take(n)
    }

    fn end(&self) -> Result<(), Refused> {
        match self.0.is_empty() {
            true => Ok(()),
            false => Err(Refused::Format),
        }
    }
}

fn put(out: &mut Vec<u8>, part: &[u8]) {
    let n = u32::try_from(part.len()).unwrap_or(u32::MAX);
    out.extend_from_slice(&n.to_be_bytes());
    out.extend_from_slice(part);
}

/// Standard base64 with its padding, nothing else.
fn unbase64(text: &str) -> Option<Vec<u8>> {
    let bytes = text.as_bytes();
    if bytes.is_empty() || !bytes.len().is_multiple_of(4) {
        return None;
    }
    let pad = bytes.iter().rev().take_while(|&&b| b == b'=').count();
    if pad > 2 {
        return None;
    }
    let (mut out, mut hold, mut bits) = (Vec::with_capacity(bytes.len() / 4 * 3), 0u32, 0);
    for &b in &bytes[..bytes.len() - pad] {
        let six = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        hold = (hold << 6 | u32::from(six)) & 0xff_ffff;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((hold >> bits) as u8);
        }
    }
    // the bits left over are padding and must be zero
    (hold & ((1 << bits) - 1) == 0).then_some(out)
}

#[cfg(test)]
mod tests;
