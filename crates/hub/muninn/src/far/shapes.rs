//! The types that have no JSON of their own, or one that would lose something on the way.

use super::any_path::{self, AnyPath};
use crate::embed::{ProviderEmbedder, ToldEmbedder};
use crate::host::{Providers, VectorsProvider};
use runstav::wire::Error;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::path::PathBuf;

/// Bytes, as base64.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Bytes(pub Vec<u8>);

impl Serialize for Bytes {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use base64::Engine as _;
        s.serialize_str(&base64::engine::general_purpose::STANDARD.encode(&self.0))
    }
}

impl<'de> Deserialize<'de> for Bytes {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Bytes, D::Error> {
        use base64::Engine as _;
        let text = String::deserialize(d)?;
        base64::engine::general_purpose::STANDARD
            .decode(text)
            .map(Bytes)
            .map_err(|_| serde::de::Error::custom("not base64"))
    }
}

/// An error with its kind, its text and its detail, and the text of what is under it.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Fault {
    kind: String,
    message: String,
    detail: Option<String>,
    source: Option<String>,
}

/// The text of an error of the other process.
#[derive(Debug)]
struct Below(String);

impl std::fmt::Display for Below {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Below {}

impl From<villa::Error> for Fault {
    fn from(e: villa::Error) -> Fault {
        let below: Vec<String> =
            std::iter::successors(std::error::Error::source(&e), |e| e.source())
                .map(ToString::to_string)
                .collect();
        Fault {
            kind: e.kind().wire().to_owned(),
            message: e.message().to_owned(),
            detail: e.detail().map(str::to_owned),
            source: (!below.is_empty()).then(|| below.join(": ")),
        }
    }
}

impl From<Fault> for villa::Error {
    fn from(f: Fault) -> villa::Error {
        let kind = villa::Kind::from_wire(&f.kind).unwrap_or(villa::Kind::Internal);
        let mut e = villa::Error::new(kind, f.message);
        if let Some(detail) = f.detail {
            e = e.with_detail(detail);
        }
        if let Some(source) = f.source {
            e = e.with_source(Below(source));
        }
        e
    }
}

/// [`Providers`].
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct ToldProviders {
    embedders: Result<Vec<ToldEmbedder>, Error>,
    vectors: Vec<ToldVectors>,
    vectors_stamp: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct ToldVectors {
    id: String,
    url: String,
    token: Option<Token>,
    trusted: bool,
}

/// A token: plain on the link, which is a socket pair of the two processes, and in no log and no `Debug`.
#[derive(Debug, Serialize, Deserialize)]
struct Token(#[serde(with = "runstav::secret_text")] hulda::Secret<String>);

impl From<Providers> for ToldProviders {
    fn from(p: Providers) -> ToldProviders {
        let vectors = p.vectors.into_iter().map(|v| ToldVectors {
            id: v.id,
            url: v.url,
            token: v.token.map(Token),
            trusted: v.trusted,
        });
        ToldProviders {
            embedders: p
                .embedders
                .map(|all| all.iter().map(ProviderEmbedder::told).collect()),
            vectors: vectors.collect(),
            vectors_stamp: p.vectors_stamp,
        }
    }
}

impl From<ToldProviders> for Providers {
    fn from(p: ToldProviders) -> Providers {
        let vectors = p.vectors.into_iter().map(|v| VectorsProvider {
            id: v.id,
            url: v.url,
            token: v.token.map(|t| t.0),
            trusted: v.trusted,
        });
        Providers {
            embedders: p
                .embedders
                .map(|all| all.into_iter().map(ProviderEmbedder::of).collect()),
            vectors: vectors.collect(),
            vectors_stamp: p.vectors_stamp,
        }
    }
}

/// [`hrafn::TreeSpec`].
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Tree {
    key: String,
    #[serde(with = "any_path")]
    root: PathBuf,
    #[serde(with = "any_path")]
    gitdir: PathBuf,
}

impl From<hrafn::TreeSpec> for Tree {
    fn from(t: hrafn::TreeSpec) -> Tree {
        Tree {
            key: t.key,
            root: t.root,
            gitdir: t.gitdir,
        }
    }
}

impl From<Tree> for hrafn::TreeSpec {
    fn from(t: Tree) -> hrafn::TreeSpec {
        hrafn::TreeSpec {
            key: t.key,
            root: t.root,
            gitdir: t.gitdir,
        }
    }
}

/// Vectors: the bytes of each one's numbers, so each bit is the same on the other side.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Vectors(Vec<Bytes>);

impl From<Vec<Vec<f32>>> for Vectors {
    fn from(all: Vec<Vec<f32>>) -> Vectors {
        let bytes = |v: Vec<f32>| Bytes(v.iter().flat_map(|x| x.to_le_bytes()).collect());
        Vectors(all.into_iter().map(bytes).collect())
    }
}

impl From<Vectors> for Vec<Vec<f32>> {
    fn from(all: Vectors) -> Vec<Vec<f32>> {
        let numbers = |b: Bytes| {
            let (each, _) = b.0.as_chunks::<4>();
            each.iter().map(|x| f32::from_le_bytes(*x)).collect()
        };
        all.0.into_iter().map(numbers).collect()
    }
}

/// `index/watch`: the watcher's events of the opening EPOCH of the project ID, to the follower WATCH.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Watch {
    pub watch: u64,
    pub id: String,
    pub epoch: u64,
}

/// `host/watched`: events for the follower WATCH, in their order.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Watched {
    pub watch: u64,
    /// Empty: there are no more, the project is closed.
    pub events: Vec<hrafn::WatchEvent>,
}

/// `host/overlay-paths`: a session, and its worktree.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct OverlayOf {
    pub session: String,
    pub root: AnyPath,
}
