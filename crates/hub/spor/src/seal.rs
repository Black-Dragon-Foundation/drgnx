//! Seals: the hub's Ed25519 signature over a batch of events. The hash is the SHA-256 of the events' encoded records in
//! order, so a changed byte of any event (also a redaction) changes it, and the seal is made again.

use ring::signature::{ED25519, Ed25519KeyPair, KeyPair, UnparsedPublicKey};
use sha2::{Digest, Sha256};
use skra::{Event, Record, Seal};

/// The hub's signing key and what it makes of it.
pub(crate) struct Signer {
    pair: Ed25519KeyPair,
}

/// The hash of `evs`, in order.
pub(crate) fn hash_of<'a>(evs: impl IntoIterator<Item = &'a Event>) -> [u8; 32] {
    let mut h = Sha256::new();
    let mut buf = Vec::new();
    for ev in evs {
        buf.clear();
        skra::encode(&Record::Event(ev.clone()), &mut buf);
        h.update(&buf);
    }
    h.finalize().into()
}

impl Signer {
    pub(crate) fn new(seed: &[u8; 32]) -> villa::Result<Signer> {
        let pair = Ed25519KeyPair::from_seed_unchecked(seed)
            .map_err(|_| villa::Error::invalid("the stream signing key is not a usable seed"))?;
        Ok(Signer { pair })
    }

    /// The key that checks this hub's seals.
    pub(crate) fn public(&self) -> &[u8] {
        self.pair.public_key().as_ref()
    }
    /// The seal of `evs` (not empty).
    pub(crate) fn seal(&self, evs: &[&Event]) -> villa::Result<Seal> {
        let Some(first) = evs.first() else {
            return Err(villa::Error::internal("a seal of no events"));
        };
        let hash = hash_of(evs.iter().copied());
        let mut sig = [0u8; 64];
        sig.copy_from_slice(self.pair.sign(&hash).as_ref());
        Ok(Seal {
            first: first.id,
            count: u32::try_from(evs.len())
                .map_err(|_| villa::Error::invalid("a batch of more than 2^32 events"))?,
            hash,
            sig,
        })
    }

    /// `seal` is what the hub signed over `evs`.
    pub(crate) fn check(&self, seal: &Seal, evs: &[&Event]) -> villa::Result<()> {
        let bad = |why: &str| villa::Error::invalid(format!("a seal does not hold: {why}"));
        if evs.len() != seal.count as usize || evs.first().map(|e| e.id) != Some(seal.first) {
            return Err(bad("the events are not the batch it names"));
        }
        if hash_of(evs.iter().copied()) != seal.hash {
            return Err(bad("the events changed after it was made"));
        }
        UnparsedPublicKey::new(&ED25519, self.pair.public_key().as_ref())
            .verify(&seal.hash, &seal.sig)
            .map_err(|_| bad("its signature is not the hub's"))
    }
}
