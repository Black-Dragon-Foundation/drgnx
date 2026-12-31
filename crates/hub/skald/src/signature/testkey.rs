use super::{BEGIN, END, KIND, NAMESPACE, PublicKey, put};
use ring::signature::{Ed25519KeyPair, KeyPair as _};
use sha2::Digest as _;

fn pair() -> Ed25519KeyPair {
    Ed25519KeyPair::from_seed_unchecked(&[7; 32]).unwrap()
}

pub fn key() -> PublicKey {
    PublicKey(pair().public_key().as_ref().try_into().unwrap())
}

fn base64(bytes: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, b)| n | u32::from(*b) << (16 - 8 * i));
        for i in 0..4 {
            out.push(if i <= chunk.len() {
                char::from(ABC[(n >> (18 - 6 * i)) as usize & 63])
            } else {
                '='
            });
        }
    }
    out
}

/// The signature file of MESSAGE.
pub fn sign(message: &[u8]) -> String {
    let mut signed = b"SSHSIG".to_vec();
    put(&mut signed, NAMESPACE.as_bytes());
    put(&mut signed, b"");
    put(&mut signed, b"sha512");
    put(&mut signed, &sha2::Sha512::digest(message));
    let signature = pair().sign(&signed);

    let mut public = Vec::new();
    put(&mut public, KIND);
    put(&mut public, &key().0);
    let mut inner = Vec::new();
    put(&mut inner, KIND);
    put(&mut inner, signature.as_ref());

    let mut blob = b"SSHSIG".to_vec();
    blob.extend(1u32.to_be_bytes());
    put(&mut blob, &public);
    put(&mut blob, NAMESPACE.as_bytes());
    put(&mut blob, b"");
    put(&mut blob, b"sha512");
    put(&mut blob, &inner);
    format!("{BEGIN}\n{}\n{END}\n", base64(&blob))
}
