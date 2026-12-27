//! Entity vectors through the gateway (Urdr Task 12b; storage §5.2, §5.6 door 4; call 13).
//!
//! - **The providers** are those of kind `tei` and `ollama` with the `embed` capability in the settings' provider table
//!   (`ratatoskr::gateway::Gate::embedders`), and the built-in model's worker ([`crate::search::worker::WorkerEmbedder`]).
//!   Texts go to the hub's own loopback listener as the editor's `POST /p/PROVIDER/embed` (TEI) or `/api/embed`
//!   (Ollama), with an in-memory editor token and no key, so the gateway counts the request in `spend` like any
//!   other.  The hub **never starts** a provider: one that does not answer is passed over.
//! - **The chain is the user's** ([`ordered`]): the embed role's steps in their order, each a server or `(builtin)`
//!   (the built-in model); the built-in model goes last only when no step names it and `search.builtin` is on.
//!   Nothing else is added and nothing is reordered.  `entity_vec` is keyed `(n, model)`, so each model keeps its own
//!   vectors and the preferred one takes over again when it answers.
//! - **A round** ([`fill_chain`]) takes at most [`BATCH`] stale entities (no vector of the first answering model,
//!   [`urdr::graph::search::vec_stale`]) at a time.  An embedder that fails (refused, 5xx, timeout) is marked down and
//!   the **same batch** goes to the next one that answers.  An entity whose source, id or `data.path` the
//!   personal-notes deny-list denies (an unknown source form too) is never sent, even when the scan's door let it in
//!   (door 4), and is recorded as skipped for the model at its version (`entity_vec_skip`, F6): no round lists it
//!   again until it changes. An entity gone between the reads is neither sent nor counted as denied. While the user's
//!   deny file has a problem, bypassed or not, no entity is sent ([`norn::deny::Looked::vectors`]): the round stays owed.
//! - **The write checks again.** The provider is awaited outside the writer, so the write stores a vector only for an
//!   entity that, in the writer's tx, is live at the version and with the text that was read: one excised, revoked,
//!   retired or changed meanwhile keeps no vector of the old text, and the next batch sends its text of now.
//! - **Backoff per embedder** ([`Chain`], [`BACKOFF`]): a down one is asked again with one cached text after 1, 5 and
//!   30 minutes, then every 6 hours, on the hub's clock; an answer resets it.  While every embedder is down no round
//!   starts and no record is read ([`Driver`]).  Each change of state is one [`Change`]: one log line, and the
//!   Notices row ([`notice_text`]) follows the chain.
//! - **The schedule** ([`Timer`]): a round runs after the store has seen no write that put an entity's text for
//!   [`IDLE`] (the writer's `texts`, [`urdr::graph::writer::WriterStatus::texts`]).  Lease, status, event and `kv` writes do
//!   not count: housekeeping (leases, the prune) writes every minute, and would keep every round away.

use crate::search::send::{Gate, NotOfFiles};
use crate::search::sources::Sends;
use hrafn_embed::fingerprint::{FingerprintRecord, Identity, Pooling};
use norn::deny::{DenyList, SharedDeny, Source, Verdict};
use norn::store::{CoordDb, CoordError};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;
use stund::Instant;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use urdr::graph::search::{
    BoxFuture, EmbedError, Embedder, SKIP_DENIED, vec_put, vec_skip, vec_stale, vec_stale_kind,
};
use urdr::graph::{Class, TxMeta};

/// Entities per request.
pub const BATCH: usize = 64;

/// How long the store must be quiet (no text written) before a round.
pub const IDLE: Duration = Duration::from_secs(60);

/// The most entities one round gives a vector. A round that is bounded leaves the rest of a backlog to the next round, after
/// the next quiet minute: a machine that has many entities without vectors (an import, a new model) is not driven flat out
/// for hours.
pub const ROUND_MAX: usize = 8 * BATCH;

/// How long one request to the provider may take.
const DEADLINE: Duration = Duration::from_secs(60);

/// The most characters of one entity that are sent.
const MAX_TEXT: usize = 8000;

/// Which API a provider speaks.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Api {
    /// `POST /embed {"inputs"}` answers a list of vectors.
    Tei,
    /// `POST /api/embed {"model", "input"}` answers `{"embeddings"}`; the model is the embed role's step.
    Ollama(String),
}

/// The `tei` or `ollama` provider PROVIDER at BASE (its URL in the table), reached through the gateway's loopback
/// listener on PORT with TOKEN.
///
/// Its model is what its last [`probe`](crate::search::DocEmbedder::probe) proved, as a fingerprint: a TEI server's
/// `/info` (model, revision, dtype, pooling, longest input) or an Ollama model's `/api/show` and `/api/tags` digest, and
/// the length of one probe embed. Until it has answered it has none, and it embeds nothing: no vector of a model that is
/// not known is ever stored.
pub struct ProviderEmbedder {
    port: u16,
    token: hulda::Secret<String>,
    provider: String,
    base: String,
    api: Api,
    ident: std::sync::Mutex<Option<Identity>>,
    /// What the server said when the dims were last measured, and the dims.
    dims_seen: std::sync::Mutex<Option<(String, u32)>>,
    /// Its entry says `trusted`.
    marked: bool,
}

/// A [`ProviderEmbedder`] on its way to another process.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct ToldEmbedder {
    port: u16,
    #[serde(with = "runstav::secret_text")]
    token: hulda::Secret<String>,
    provider: String,
    base: String,
    /// The model of an Ollama provider; none: it is a TEI provider.
    ollama: Option<String>,
    marked: bool,
}

/// Whether the URL BASE names this machine (`localhost`, 127.x or ::1): the only providers that receive document text
/// unless their entry says `trusted` (Task 23).
pub fn is_loopback(base: &str) -> bool {
    let Ok(uri) = base.parse::<bifrost::Uri>() else {
        return false;
    };
    let Some(host) = uri.host() else {
        return false;
    };
    let host = host.trim_start_matches('[').trim_end_matches(']');
    host == "localhost"
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// The text a probe embeds to learn a server's dimensions (the mock server answers it with the model's real dims).
pub const PROBE_TEXT: &str = "drgnx fingerprint probe";

impl ProviderEmbedder {
    /// A TEI provider.
    pub fn tei(
        port: u16,
        token: impl Into<hulda::Secret<String>>,
        provider: &str,
        base: &str,
    ) -> ProviderEmbedder {
        ProviderEmbedder {
            port,
            token: token.into(),
            provider: provider.to_owned(),
            base: base.to_owned(),
            api: Api::Tei,
            ident: std::sync::Mutex::new(None),
            dims_seen: std::sync::Mutex::new(None),
            marked: false,
        }
    }

    /// An Ollama provider embedding with MODEL.
    pub fn ollama(
        port: u16,
        token: impl Into<hulda::Secret<String>>,
        provider: &str,
        base: &str,
        model: &str,
    ) -> ProviderEmbedder {
        ProviderEmbedder {
            port,
            token: token.into(),
            provider: provider.to_owned(),
            base: base.to_owned(),
            api: Api::Ollama(model.to_owned()),
            ident: std::sync::Mutex::new(None),
            dims_seen: std::sync::Mutex::new(None),
            marked: false,
        }
    }

    /// What another process needs to make it again: all but what a probe proved, which each process keeps for itself.
    pub(crate) fn told(&self) -> ToldEmbedder {
        ToldEmbedder {
            port: self.port,
            token: self.token.clone(),
            provider: self.provider.clone(),
            base: self.base.clone(),
            ollama: match &self.api {
                Api::Tei => None,
                Api::Ollama(model) => Some(model.clone()),
            },
            marked: self.marked,
        }
    }

    /// The one that TOLD says.
    pub(crate) fn of(told: ToldEmbedder) -> ProviderEmbedder {
        let ToldEmbedder {
            port,
            token,
            provider,
            base,
            ollama,
            marked,
        } = told;
        match ollama {
            None => ProviderEmbedder::tei(port, token, &provider, &base),
            Some(model) => ProviderEmbedder::ollama(port, token, &provider, &base, &model),
        }
        .marked_trusted(marked)
    }

    /// Its entry's `trusted`: text may go to it off this machine too.
    pub fn marked_trusted(mut self, yes: bool) -> ProviderEmbedder {
        self.marked = yes;
        self
    }

    /// What a probe of this server is cached under: the provider and, for Ollama, the model asked for.
    pub fn cache_key(&self) -> String {
        match &self.api {
            Api::Tei => format!("tei:{}", self.provider),
            Api::Ollama(m) => format!("ollama:{}:{m}", self.provider),
        }
    }

    /// Takes IDENTITY as what a probe proved (a probe of this server a moment ago, kept by the hub).
    pub fn seed(&self, identity: Identity) {
        *saman::lock(&self.ident) = Some(identity);
    }

    /// What the last probe proved, if it did.
    fn known(&self) -> Option<Identity> {
        saman::lock(&self.ident).clone()
    }

    /// The key the entity chain knows this embedder by: its fingerprint's hex, or `unprobed:<provider>` before it has
    /// answered (never a key of a vector: an unprobed embedder embeds nothing).
    fn key(&self) -> String {
        self.known()
            .map_or_else(|| format!("unprobed:{}", self.provider), |i| i.fp.hex())
    }

    /// The provider's id in the table.
    pub fn provider(&self) -> &str {
        &self.provider
    }

    /// Its URL, as the gateway's table had it.
    pub fn base(&self) -> &str {
        &self.base
    }

    /// `tei` or `ollama`.
    pub fn kind(&self) -> &'static str {
        match self.api {
            Api::Tei => "tei",
            Api::Ollama(_) => "ollama",
        }
    }

    /// The vector of query Q. With an INSTRUCTION (the query wording of the query's scope) the text is
    /// `Instruct: <instruction>\nQuery:<q>`, as the Qwen3 embedding models are trained on; documents go plain.
    pub async fn embed_query(
        &self,
        q: &str,
        instruction: Option<&str>,
    ) -> Result<Vec<f32>, EmbedError> {
        let text = query_text(q, instruction);
        let gate = Gate::not_of_files(NotOfFiles::Question);
        let mut v = self.embed_gated(&[text], &gate).await?;
        v.pop()
            .ok_or_else(|| EmbedError(format!("{} answered no vector", self.provider)))
    }

    /// One request to the provider through the gateway: METHOD of PATH (under `/p/ID/`) with BODY (JSON text; none for a
    /// GET). The payload of a 200; any other status is an error naming it.
    async fn request(
        &self,
        method: &str,
        path: &str,
        body: Option<(String, &Gate)>,
    ) -> Result<Vec<u8>, String> {
        let (body, gate) = body.map_or((String::new(), None), |(b, g)| (b, Some(g)));
        let head = format!(
            "{method} /p/{}/{path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer {}\r\n\
             Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            self.provider,
            self.port,
            self.token.expose(),
            body.len()
        );
        let mut s = TcpStream::connect(("127.0.0.1", self.port))
            .await
            .map_err(|e| format!("the gateway does not answer: {e}"))?;
        // the last look: the request is written next. The gateway's own queue is past it.
        if let Some(gate) = gate {
            let _permit = gate.may().await.map_err(|held| held.0)?;
        }
        s.write_all(head.as_bytes())
            .await
            .map_err(|e| e.to_string())?;
        s.write_all(body.as_bytes())
            .await
            .map_err(|e| e.to_string())?;
        let mut raw = Vec::new();
        s.read_to_end(&mut raw).await.map_err(|e| e.to_string())?;
        let (status, payload) = split_response(&raw)?;
        if status != 200 {
            return Err(format!(
                "{} answered {status}: {}",
                self.provider,
                String::from_utf8_lossy(&payload)
                    .chars()
                    .take(200)
                    .collect::<String>()
            ));
        }
        Ok(payload)
    }

    /// Embeds TEXTS (an Ollama request never truncates, and sets its context to CTX tokens).
    async fn post(&self, texts: &[String], ctx: u32, gate: &Gate) -> Result<Vec<Vec<f32>>, String> {
        let (path, body) = match &self.api {
            Api::Tei => ("embed", json!({"inputs": texts})),
            Api::Ollama(model) => (
                "api/embed",
                json!({"model": model, "input": texts, "truncate": false,
                       "options": {"num_ctx": ctx}}),
            ),
        };
        let payload = self
            .request("POST", path, Some((body.to_string(), gate)))
            .await?;
        let vectors =
            |e: serde_json::Error| format!("{} answered what is not vectors: {e}", self.provider);
        let rows: Vec<Vec<f32>> = match &self.api {
            Api::Tei => serde_json::from_slice(&payload).map_err(vectors)?,
            Api::Ollama(_) => {
                #[derive(serde::Deserialize)]
                struct Answer {
                    embeddings: Vec<Vec<f32>>,
                }
                serde_json::from_slice::<Answer>(&payload)
                    .map_err(vectors)?
                    .embeddings
            }
        };
        if rows.len() != texts.len() {
            return Err(format!(
                "{} answered {} vectors for {} texts",
                self.provider,
                rows.len(),
                texts.len()
            ));
        }
        Ok(rows)
    }
}

/// The hub's deny-list that the texts of records were judged under: LIST, of generation GENERATION of DENY. It goes with
/// the texts to their send, and across the link to the search's process as its generation ([`crate::index::EmbedAsk`]):
/// the hub has one list for all records, so one number says it.
#[derive(Clone, Debug)]
pub struct Judged {
    pub deny: SharedDeny,
    pub list: Arc<DenyList>,
    pub generation: u64,
}

impl Judged {
    /// What the sender of the records asks directly before each request.
    pub fn gate(&self) -> Gate {
        let sends = Sends::new(self.deny.clone(), Arc::clone(&self.list));
        Gate::of_project(Arc::new(sends))
    }
}

/// An embedder that can take the texts of work records and memory notes. Those go by
/// [`embed_records`](Self::embed_records) alone; [`Embedder::embed`] of such an embedder refuses.
pub trait RecordEmbedder: Embedder {
    /// The vectors of TEXTS, sent as JUDGED's gate allows.
    fn embed_records<'a>(
        &'a self,
        texts: &'a [String],
        judged: &'a Judged,
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, EmbedError>>;
}

/// What [`Embedder::embed`] of a [`RecordEmbedder`] answers: it has no list to ask.
pub(crate) fn no_list_to_ask<'a>() -> BoxFuture<'a, Result<Vec<Vec<f32>>, EmbedError>> {
    Box::pin(async {
        Err(EmbedError(
            "texts go with the list they were judged by".to_owned(),
        ))
    })
}

impl RecordEmbedder for ProviderEmbedder {
    fn embed_records<'a>(
        &'a self,
        texts: &'a [String],
        judged: &'a Judged,
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, EmbedError>> {
        Box::pin(async move { self.embed_gated(texts, &judged.gate()).await })
    }
}

impl Embedder for ProviderEmbedder {
    fn embed_query<'a>(
        &'a self,
        q: &'a str,
        instruction: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Vec<f32>, EmbedError>> {
        Box::pin(ProviderEmbedder::embed_query(self, q, instruction))
    }

    fn embed<'a>(&'a self, _: &'a [String]) -> BoxFuture<'a, Result<Vec<Vec<f32>>, EmbedError>> {
        no_list_to_ask()
    }

    /// The fingerprint's hex once probed, else `unprobed:<provider>`.
    fn model(&self) -> String {
        self.key()
    }
}

impl ProviderEmbedder {
    /// Vectors for TEXTS, sent as GATE allows.
    async fn embed_gated(
        &self,
        texts: &[String],
        gate: &Gate,
    ) -> Result<Vec<Vec<f32>>, EmbedError> {
        let Some(id) = self.known() else {
            return Err(EmbedError(format!(
                "{} has not stated its model yet: it is probed before it embeds",
                self.provider
            )));
        };
        let post = self.post(texts, id.record.max_tokens, gate);
        match crate::clock::timeout(DEADLINE, post).await {
            Ok(r) => r.map_err(EmbedError),
            Err(_) => Err(EmbedError(format!(
                "{} did not answer in time",
                self.provider
            ))),
        }
    }

    /// Asks the server what its model is, and remembers the answer ([`DocEmbedder::probe`]).
    async fn probe_identity(&self) -> Result<Identity, EmbedError> {
        let asked = async {
            let (record, label) = match &self.api {
                Api::Tei => {
                    let info = self.request("GET", "info", None).await?;
                    let info: Value = serde_json::from_slice(&info)
                        .map_err(|e| format!("{} answered no model info: {e}", self.provider))?;
                    let dims = self.probe_dims(&info.to_string()).await?;
                    let record = record_from_tei(&info, dims).map_err(|e| e.0)?;
                    let label = record.model_id.clone();
                    (record, label)
                }
                Api::Ollama(model) => {
                    let show = self
                        .request(
                            "POST",
                            "api/show",
                            Some((
                                json!({"model": model}).to_string(),
                                &Gate::not_of_files(NotOfFiles::Fixed),
                            )),
                        )
                        .await?;
                    let show: Value = serde_json::from_slice(&show)
                        .map_err(|e| format!("{} answered no model details: {e}", self.provider))?;
                    let tags = self.request("GET", "api/tags", None).await?;
                    let tags: Value = serde_json::from_slice(&tags)
                        .map_err(|e| format!("{} answered no model list: {e}", self.provider))?;
                    let digest = tags["models"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .find(|m| m["name"] == *model || m["model"] == *model)
                        .and_then(|m| m["digest"].as_str())
                        .ok_or_else(|| format!("{} has no model {model}", self.provider))?
                        .to_owned();
                    let dims = self.probe_dims(&format!("{show}{digest}")).await?;
                    (
                        record_from_ollama(&show, &digest, dims).map_err(|e| e.0)?,
                        model.clone(),
                    )
                }
            };
            Ok::<_, String>(Identity::new(record, label))
        };
        let id = match crate::clock::timeout(DEADLINE, asked).await {
            Ok(r) => r.map_err(EmbedError)?,
            Err(_) => {
                return Err(EmbedError(format!(
                    "{} did not answer in time",
                    self.provider
                )));
            }
        };
        *saman::lock(&self.ident) = Some(id.clone());
        Ok(id)
    }

    /// The length of the vector of [`PROBE_TEXT`]: the dims the fingerprint says. A model's dims do not change while
    /// what the server says of it (SAID) does not, so an unchanged answer reuses the last probe's: a probe before every
    /// batch of tier 2 is then one request, not two.
    async fn probe_dims(&self, said: &str) -> Result<u32, String> {
        if let Some((s, d)) = saman::lock(&self.dims_seen).as_ref()
            && s == said
        {
            return Ok(*d);
        }
        let rows = self
            .post(
                &[PROBE_TEXT.to_owned()],
                crate::embed_direct::OLLAMA_CTX,
                &Gate::not_of_files(NotOfFiles::Fixed),
            )
            .await?;
        let dims = rows
            .first()
            .map(|v| v.len() as u32)
            .ok_or_else(|| format!("{} answered no vector", self.provider))?;
        *saman::lock(&self.dims_seen) = Some((said.to_owned(), dims));
        Ok(dims)
    }
}

/// The record of a TEI server from its `GET /info` answer INFO and the dims DIMS of one probe embed: the model, its
/// revision (`model_sha`), dtype, pooling and longest input. TEI normalises what it returns. An answer that names no
/// model, or dims of 0, proves nothing.
pub fn record_from_tei(info: &Value, dims: u32) -> Result<FingerprintRecord, EmbedError> {
    let model_id = info["model_id"]
        .as_str()
        .filter(|m| !m.is_empty())
        .ok_or_else(|| EmbedError("the server's info names no model".to_owned()))?;
    if dims == 0 {
        return Err(EmbedError("the server's vectors have no dims".to_owned()));
    }
    let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
    Ok(FingerprintRecord {
        model_id: model_id.to_owned(),
        weights_sha256: text(&info["model_sha"]),
        quant: text(&info["model_dtype"]),
        pooling: Pooling::parse(
            info["model_type"]["embedding"]["pooling"]
                .as_str()
                .unwrap_or(""),
        ),
        normalized: true,
        dims,
        max_tokens: info["max_input_length"]
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .unwrap_or(0),
        doc_prefix: String::new(),
        query_template: QUERY_TEMPLATE.to_owned(),
        embed_text_version: crate::search::EMBED_TEXT_VERSION,
    })
}

/// The record of an Ollama model from its `POST /api/show` answer SHOW, the digest DIGEST its `/api/tags` row gives and
/// the dims DIMS of one probe embed. The digest is what proves the weights. A show without a family proves nothing.
pub fn record_from_ollama(
    show: &Value,
    digest: &str,
    dims: u32,
) -> Result<FingerprintRecord, EmbedError> {
    let family = show["details"]["family"]
        .as_str()
        .filter(|f| !f.is_empty())
        .ok_or_else(|| EmbedError("the model's details name no family".to_owned()))?;
    if digest.is_empty() || dims == 0 {
        return Err(EmbedError(
            "no digest or no dims: the model is not proven".to_owned(),
        ));
    }
    let model_id = match show["details"]["parameter_size"].as_str() {
        Some(size) if !size.is_empty() => format!("{family}/{size}"),
        _ => family.to_owned(),
    };
    let info = &show["model_info"];
    let arch = info["general.architecture"].as_str().unwrap_or(family);
    // llama.cpp's pooling types: 0 none, 1 mean, 2 cls, 3 last
    let pooling = match info[format!("{arch}.pooling_type")].as_u64() {
        Some(1) => Pooling::Mean,
        Some(2) => Pooling::Cls,
        Some(3) => Pooling::Last,
        _ => Pooling::Unknown,
    };
    Ok(FingerprintRecord {
        model_id,
        weights_sha256: digest.to_owned(),
        quant: show["details"]["quantization_level"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
        pooling,
        normalized: true,
        dims,
        max_tokens: info[format!("{arch}.context_length")]
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .unwrap_or(crate::embed_direct::OLLAMA_CTX),
        doc_prefix: String::new(),
        query_template: QUERY_TEMPLATE.to_owned(),
        embed_text_version: crate::search::EMBED_TEXT_VERSION,
    })
}

/// The wording of a query to a server ([`ProviderEmbedder::embed_query`]): the Qwen3 embedding models' instruction form.
pub const QUERY_TEMPLATE: &str = "Instruct: {task}\nQuery:{query}";

/// The text of a question sent to a server: with an INSTRUCTION, `Instruct: <instruction>\nQuery:<q>` (the form the Qwen3
/// embedding models are trained on); without one, Q. A document goes plain, never through this.
pub fn query_text(q: &str, instruction: Option<&str>) -> String {
    match instruction {
        Some(i) => QUERY_TEMPLATE.replace("{task}", i).replace("{query}", q),
        None => q.to_owned(),
    }
}

impl crate::search::DocEmbedder for ProviderEmbedder {
    fn identity(&self) -> Option<Identity> {
        self.known()
    }

    fn probe(&self) -> BoxFuture<'_, Result<Identity, EmbedError>> {
        Box::pin(self.probe_identity())
    }

    fn source_id(&self) -> String {
        self.provider.clone()
    }

    /// A server on this machine, or one whose entry says `trusted`.
    fn trusted(&self) -> bool {
        self.marked || is_loopback(&self.base)
    }

    fn embed_docs<'a>(
        &'a self,
        texts: &'a [String],
        _overriding: bool,
        gate: &'a Gate,
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, EmbedError>> {
        Box::pin(self.embed_gated(texts, gate))
    }
}

/// How long the doctor's probe waits for one address to accept.
const PROBE: Duration = Duration::from_secs(3);

/// Which address family answers at BASE (a URL): `ipv4` or `ipv6`, the first address of the host's that accepts a
/// connection; none when none does.  `localhost` can resolve to `::1` first and the server listen on `127.0.0.1` only
/// (storage design §12A.3 item 11), so the doctor says what answered.
pub async fn answered_family(base: &str) -> Option<&'static str> {
    let uri: bifrost::Uri = base.parse().ok()?;
    let host = uri.host()?.trim_start_matches('[').trim_end_matches(']');
    let port = uri
        .port_u16()
        .unwrap_or(if uri.scheme_str() == Some("https") {
            443
        } else {
            80
        });
    let addrs = crate::clock::real(tokio::net::lookup_host((host, port)))
        .await
        .ok()?;
    for a in addrs {
        let connect = crate::clock::real(TcpStream::connect(a));
        // timer: deadline — a connect to an address that never answers has a bound, per address
        if let Ok(Ok(_)) = crate::clock::timeout(PROBE, connect).await {
            return Some(if a.is_ipv4() { "ipv4" } else { "ipv6" });
        }
    }
    None
}

/// An HTTP/1.1 response read to its end: the status and the (de-chunked) body.
pub(crate) fn split_response(raw: &[u8]) -> Result<(u16, Vec<u8>), String> {
    let end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or("the gateway's answer has no head")?;
    let head = String::from_utf8_lossy(&raw[..end]).to_ascii_lowercase();
    let status = head
        .split(' ')
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or("the gateway's answer has no status")?;
    let rest = &raw[end + 4..];
    if !head.contains("transfer-encoding: chunked") {
        return Ok((status, rest.to_vec()));
    }
    let mut out = Vec::new();
    let mut at = 0;
    loop {
        let eol = rest[at..]
            .windows(2)
            .position(|w| w == b"\r\n")
            .ok_or("a chunk has no size")?;
        let size = std::str::from_utf8(&rest[at..at + eol])
            .ok()
            .and_then(|s| usize::from_str_radix(s.split(';').next().unwrap_or("").trim(), 16).ok())
            .ok_or("a chunk's size is not a number")?;
        at += eol + 2;
        if size == 0 {
            return Ok((status, out));
        }
        let chunk = rest
            .get(at..at + size)
            .ok_or("the answer ends inside a chunk")?;
        out.extend_from_slice(chunk);
        at += size + 2;
    }
}

/// How a round ended.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Nothing was stale (or only denied entities were).
    Nothing,
    /// Every stale entity has its vector, but the denied ones, which are counted.
    Filled { embedded: usize, denied: usize },
    /// A batch failed twice; the round stopped after EMBEDDED vectors.
    Stopped { embedded: usize, why: String },
}

/// One entity as the round needs it.
struct Row {
    n: i64,
    /// The version the text was read at.
    ver: i64,
    id: String,
    source: Option<String>,
    data: Value,
    text: String,
}

/// Whether R may be sent to a provider (door 4): the deny-list passes its source, id and `data.path`.
fn allowed(b: &saman::Blocking, deny: &DenyList, r: &Row) -> bool {
    let src = match &r.source {
        None => Some(Source::Recorded),
        Some(s) => Source::parse(s),
    };
    src.is_some_and(|s| {
        !matches!(
            deny.check_record(b, &s, &r.id, &r.data),
            Verdict::Denied { .. }
        )
    })
}

/// The entities ROWS (each with its version) are skipped for MODEL, because LIST denies them; false, and nothing is written,
/// when DENY has another list by now: `privacy::apply` took the old list's skips away, and none may come after.
fn skip_denied(
    tx: &mut urdr::graph::Tx<'_>,
    deny: &SharedDeny,
    list: &Arc<DenyList>,
    model: &str,
    rows: &[(i64, i64)],
) -> Result<bool, CoordError> {
    if !deny.still(list) {
        return Ok(false);
    }
    for (n, ver) in rows {
        vec_skip(tx, *n, model, *ver, SKIP_DENIED).map_err(CoordError::from)?;
    }
    Ok(true)
}

/// The `tx` row of the embedder's writes.
pub fn meta() -> TxMeta {
    TxMeta::new("hub", Class::System, "embedder")
}

fn text_of(title: Option<String>, body: Option<String>) -> String {
    let mut t = title.unwrap_or_default();
    if let Some(b) = body {
        if !t.is_empty() {
            t.push_str("\n\n");
        }
        t.push_str(&b);
    }
    t.chars().take(MAX_TEXT).collect()
}

/// Whether R is, in the writer's tx, still live at the version and with the text it was read with: its vector may be
/// stored.  An excise blanks in place without a new version, so the text is compared too.
fn unchanged(c: &urdr::Connection, r: &Row) -> Result<bool, CoordError> {
    let now = c.query_row(
        "select ver, title, body from entity where n = ?1 and retired_tx is null",
        [r.n],
        |row| Ok((row.get::<_, i64>(0)?, text_of(row.get(1)?, row.get(2)?))),
    );
    match now {
        Ok((ver, text)) => Ok(ver == r.ver && text == r.text),
        Err(urdr::SqliteError::QueryReturnedNoRows) => Ok(false),
        Err(e) => Err(e.into()),
    }
}

pub use crate::chain::{BACKOFF, Chain, Change, Health, backoff};

/// Give the stale entities their vectors, BATCH at a time, from the first embedder of EMBEDDERS (the chain, in the
/// user's order) that answers: the batch is read for it, and when it fails the same batch goes to the next one that
/// answers (each model's vectors are its own, so a fallback fills its own and the preferred one takes over when it
/// answers again).  CHAIN says which answer; a failure marks one down at NOW and is told in CHANGES.  READS counts the
/// store reads, the record work.  While no embedder answers, nothing is read.  Each batch is judged by the list that DENY
/// has for vectors then ([`norn::deny::Looked::vectors`]), and judged again when another one comes before it is sent;
/// without one the round ends.
pub async fn fill_chain(
    db: &CoordDb,
    embedders: &[&dyn RecordEmbedder],
    deny: &SharedDeny,
    chain: &mut Chain,
    now: Instant,
    changes: &mut Vec<Change>,
    reads: &mut u64,
) -> Outcome {
    fill_scoped(db, embedders, deny, chain, now, (changes, reads), None).await
}

/// The entities of one kind that a read asks for at once: the memory recall closes the lag of the vectors it reads
/// (`kind` memory, at most `max`) through the same round, so the entity round stays the one writer of `entity_vec`.
pub async fn fill_kind(
    db: &CoordDb,
    embedders: &[&dyn RecordEmbedder],
    deny: &SharedDeny,
    kind: &str,
    max: usize,
) -> Outcome {
    let mut chain = Chain::default();
    let models: Vec<String> = embedders.iter().map(|e| e.model()).collect();
    chain.sync(&models);
    fill_scoped(
        db,
        embedders,
        deny,
        &mut chain,
        crate::clock::now(),
        (&mut Vec::new(), &mut 0),
        Some((kind, max)),
    )
    .await
}

/// [`fill_chain`], with SCOPE (a kind and the most entities) when it is given. OUT is where the chain's changes and the
/// count of reads go.
async fn fill_scoped(
    db: &CoordDb,
    embedders: &[&dyn RecordEmbedder],
    deny: &SharedDeny,
    chain: &mut Chain,
    now: Instant,
    out: (&mut Vec<Change>, &mut u64),
    scope: Option<(&str, usize)>,
) -> Outcome {
    let (changes, reads) = out;
    // the entities this round passed over (denied or gone): not read again in it
    let mut skipped: BTreeSet<i64> = BTreeSet::new();
    let (mut embedded, mut denied) = (0, 0);
    let mut stops: Vec<String> = Vec::new();
    let cap = scope.map_or(ROUND_MAX, |(_, max)| max);
    let kind = scope.map(|(k, _)| k.to_owned());
    'batch: loop {
        // a bounded round: the rest of a backlog is the next round's, after the next quiet minute
        if embedded >= cap {
            return Outcome::Filled { embedded, denied };
        }
        // the list of this batch
        let looked = deny.look().await;
        let generation = looked.generation();
        let Some(list) = looked.vectors() else {
            let why = match looked.failed() {
                Some(why) => format!("the user's deny-list is not known: {why}"),
                None => "the user's deny-list has a problem".to_owned(),
            };
            return Outcome::Stopped { embedded, why };
        };
        let Some(first) = embedders.iter().position(|e| chain.answering(&e.model())) else {
            return Outcome::Stopped {
                embedded,
                why: if stops.is_empty() {
                    "no embedder of the chain answers".to_owned()
                } else {
                    stops.join("; ")
                },
            };
        };
        let (m, extra) = (embedders[first].model(), skipped.len());
        *reads += 1;
        let of_kind = kind.clone();
        let rows = db
            .read(move |c| {
                let limit = u32::try_from(BATCH + extra).unwrap_or(u32::MAX);
                let mut out = Vec::new();
                let stale = match &of_kind {
                    Some(k) => vec_stale_kind(c, &m, k, limit)?,
                    None => vec_stale(c, &m, limit)?,
                };
                for n in stale {
                    out.push(n);
                }
                Ok(out)
            })
            .await;
        let stale = match rows {
            Ok(v) => v,
            Err(e) => {
                return Outcome::Stopped {
                    embedded,
                    why: e.to_string(),
                };
            }
        };
        let todo: Vec<i64> = stale
            .into_iter()
            .filter(|n| !skipped.contains(n))
            .take(BATCH.min(cap - embedded))
            .collect();
        if todo.is_empty() {
            return if embedded == 0 && denied == 0 {
                Outcome::Nothing
            } else {
                Outcome::Filled { embedded, denied }
            };
        }
        let ns = todo.clone();
        *reads += 1;
        let loaded = db
            .read(move |c| {
                let mut st = c.prepare(
                    "select n, id, source, data, title, body, ver from entity where n = ?1 and retired_tx is null",
                )?;
                let mut out = Vec::new();
                for n in ns {
                    let mut rows = st.query_map([n], |r| {
                        Ok(Row {
                            n: r.get(0)?,
                            ver: r.get(6)?,
                            id: r.get(1)?,
                            source: r.get(2)?,
                            data: serde_json::from_str(&r.get::<_, String>(3)?)
                                .unwrap_or(Value::Null),
                            text: text_of(r.get(4)?, r.get(5)?),
                        })
                    })?;
                    if let Some(r) = rows.next() {
                        out.push(r?);
                    }
                }
                Ok(out)
            })
            .await;
        let loaded = match loaded {
            Ok(v) => v,
            Err(e) => {
                return Outcome::Stopped {
                    embedded,
                    why: e.to_string(),
                };
            }
        };
        // an entity gone between the two reads is not stale any more (nor denied); a denied one is recorded as skipped
        // for the model at its version (F6), so no round lists it again until it changes
        let mut send = Vec::new();
        let mut refused = Vec::new();
        let kept = Arc::clone(&list);
        let judged = saman::blocking::FS
            .run("muninn-embed-deny", move |b| {
                loaded
                    .into_iter()
                    .map(|r| {
                        let ok = allowed(b, &kept, &r);
                        (r, ok)
                    })
                    .collect::<Vec<_>>()
            })
            .await;
        let judged = match judged {
            Ok(v) => v,
            Err(e) => {
                return Outcome::Stopped {
                    embedded,
                    why: e.to_string(),
                };
            }
        };
        for (r, ok) in judged {
            if ok {
                send.push(r);
            } else {
                refused.push((r.n, r.ver));
            }
        }
        if !refused.is_empty() {
            let (m, rows) = (embedders[first].model(), refused.clone());
            let (lists, judge) = (deny.clone(), Arc::clone(&list));
            let wrote = db
                .write(meta(), move |tx| skip_denied(tx, &lists, &judge, &m, &rows))
                .await;
            match wrote {
                Ok(true) => denied += refused.len(),
                // judged again under the list of now
                Ok(false) => continue 'batch,
                Err(e) => {
                    return Outcome::Stopped {
                        embedded,
                        why: e.to_string(),
                    };
                }
            }
        }
        for n in &todo {
            if !send.iter().any(|r| r.n == *n) {
                skipped.insert(*n);
            }
        }
        if send.is_empty() {
            continue;
        }
        let texts: Vec<String> = send.iter().map(|r| r.text.clone()).collect();
        // the same batch down the chain: a failure marks the embedder down and the next one that answers takes it
        let mut answer = None;
        for e in &embedders[first..] {
            let model = e.model();
            if !chain.answering(&model) {
                continue;
            }
            // the embedder asks the list directly before each request it sends, after every wait on the way
            let judged = Judged {
                deny: deny.clone(),
                list: Arc::clone(&list),
                generation,
            };
            let why = match e.embed_records(&texts, &judged).await {
                Ok(v) if v.len() == send.len() => {
                    answer = Some((model, v));
                    break;
                }
                Ok(v) => format!("{} vectors for {} texts", v.len(), send.len()),
                // another list came while the batch waited, and its gate held it: it is read, judged and sent again at
                // once, and no embedder is marked down
                Err(_) if deny.stands(&list).await.is_err() => continue 'batch,
                Err(err) => err.0,
            };
            stops.push(format!("{model}: {why}"));
            changes.extend(chain.fail(&model, &why, now));
        }
        // no embedder gave the batch its vectors: the round ends and says why (it is never sent again at once, whether or
        // not the chain marked the failure)
        let Some((m, vectors)) = answer else {
            return Outcome::Stopped {
                embedded,
                why: if stops.is_empty() {
                    "no embedder of the chain answered the batch".to_owned()
                } else {
                    stops.join("; ")
                },
            };
        };
        let put: Vec<(Row, Vec<f32>)> = send.into_iter().zip(vectors).collect();
        let wrote = db
            .write(meta(), move |tx| {
                let (mut stored, mut passed) = (0, Vec::new());
                for (r, v) in &put {
                    // the provider was awaited outside the writer: an entity excised, retired or changed meanwhile
                    // keeps no vector of the text that was sent (it is stale again; this round passes over it, and
                    // the next one sends its text of now)
                    if !unchanged(tx.sql(), r)? {
                        passed.push((r.n, r.id.clone(), r.ver));
                        continue;
                    }
                    vec_put(tx, r.n, &m, v).map_err(CoordError::from)?;
                    stored += 1;
                }
                Ok((stored, passed))
            })
            .await;
        match wrote {
            Ok((count, passed)) => {
                embedded += count;
                if let Some((_, id, ver)) = passed.first() {
                    tracing::warn!(
                        passed = passed.len(),
                        stored = count,
                        "entity vectors not stored: the entity changed after its text was read (first: {id} at version {ver})"
                    );
                }
                skipped.extend(passed.iter().map(|(n, _, _)| *n));
            }
            Err(e) => {
                return Outcome::Stopped {
                    embedded,
                    why: e.to_string(),
                };
            }
        }
    }
}

/// Give the stale entities of E's model their vectors, BATCH at a time, until none is left that may be sent; a failure
/// stops it.
pub async fn fill(db: &CoordDb, e: &dyn RecordEmbedder, deny: &SharedDeny) -> Outcome {
    let mut chain = Chain::default();
    chain.sync(&[e.model()]);
    fill_chain(
        db,
        &[e],
        deny,
        &mut chain,
        crate::clock::now(),
        &mut Vec::new(),
        &mut 0,
    )
    .await
}

/// When a round may start: no text was written for [`IDLE`], and no round runs.  Pure (the clock and the writer's
/// count of writes that put text, [`urdr::graph::writer::WriterStatus::texts`], are arguments).
#[derive(Debug)]
pub struct Timer {
    texts: u64,
    since: Instant,
    running: bool,
    /// The quiet time a round waits for ([`IDLE`]; a test hub's `--embed-idle-ms` shortens it).
    idle: Duration,
}

impl Timer {
    pub fn new(now: Instant) -> Timer {
        Timer {
            texts: 0,
            since: now,
            running: false,
            idle: IDLE,
        }
    }

    /// The writer's count of writes that put text is TEXTS at NOW: a new one starts the quiet minute over. Whether it is new.
    pub fn heard(&mut self, texts: u64, now: Instant) -> bool {
        if texts == self.texts {
            return false;
        }
        self.texts = texts;
        self.since = now;
        true
    }

    /// How long the store must still be quiet at NOW.
    pub fn left(&self, now: Instant) -> Duration {
        self.idle.saturating_sub(now.duration_since(self.since))
    }

    /// Whether a round starts now, given the writer's count of writes that put text so far.
    pub fn due(&mut self, texts: u64, now: Instant) -> bool {
        if self.heard(texts, now) {
            return false;
        }
        if self.running || now.duration_since(self.since) < self.idle {
            return false;
        }
        self.running = true;
        true
    }

    /// The round ended; the quiet minute starts over.
    pub fn finish(&mut self, now: Instant) {
        self.running = false;
        self.since = now;
    }
}

/// A round over the chain EMBEDDERS (the user's order) with its health CHAIN at NOW ([`fill_chain`]); the changes of
/// state it made go to CHANGES.
pub async fn run(
    db: &CoordDb,
    embedders: &[&dyn RecordEmbedder],
    deny: &SharedDeny,
    chain: &mut Chain,
    now: Instant,
    changes: &mut Vec<Change>,
) -> Outcome {
    let models: Vec<String> = embedders.iter().map(|e| e.model()).collect();
    chain.sync(&models);
    fill_chain(db, embedders, deny, chain, now, changes, &mut 0).await
}

/// What one step of the embedder did.
#[derive(Debug, Default)]
pub struct Step {
    /// The changes of state, in order: each one is one log line, and the Notices row follows them.
    pub changes: Vec<Change>,
    /// The round, when one ran.
    pub outcome: Option<Outcome>,
}

/// The embedder's schedule and the chain's health, stepped by its one owner in the hub (`ratatoskr::server`): the down
/// embedders whose wait is over are asked with one cached text; a round runs after a quiet minute only while one answers
/// and a round is owed, so while every embedder is down, or nothing changed since the last round, no record is read.
#[derive(Debug)]
pub struct Driver {
    timer: Timer,
    chain: Chain,
    /// The one text a probe sends, made once.
    ping: String,
    /// The store reads of every round so far.
    reads: u64,
    /// Entities may lack a vector: at the start, after a text was written, when the chain has another model or one answers
    /// again, and after a round that left some (its bound, or it stopped).
    owed: bool,
    /// A step has read the chain.
    stepped: bool,
    /// The Notices row as it was last said ([`Driver::notice`]).
    said: Option<String>,
}

impl Driver {
    /// The Notices row to say now, with LABELS the chain's: its new text, or `Some(None)` when it goes. None: it did not
    /// move. It follows the chain, not the changes: a server that was down before it ever named its model comes back as
    /// another entry, which no [`Change::Up`] tells.
    pub fn notice(&mut self, labels: &[Label]) -> Option<Option<String>> {
        let now = notice_text(&self.chain, labels);
        if now == self.said {
            return None;
        }
        self.said.clone_from(&now);
        Some(now)
    }

    pub fn new(now: Instant) -> Driver {
        Driver {
            timer: Timer::new(now),
            chain: Chain::default(),
            ping: "ping".to_owned(),
            reads: 0,
            owed: true,
            stepped: false,
            said: None,
        }
    }

    /// This driver with IDLE for [`IDLE`] (a test hub's `--embed-idle-ms`: a scenario drives a round without waiting a
    /// real minute for it).
    pub fn with_idle(mut self, idle: Duration) -> Driver {
        self.timer.idle = idle;
        self
    }

    /// The writer's count of writes that put text is TEXTS at NOW ([`urdr::graph::writer::WriterHandle::texts_watch`]).
    pub fn heard(&mut self, texts: u64, now: Instant) {
        self.owed |= self.timer.heard(texts, now);
    }

    /// How long from NOW until a step has something to do by time alone: none before the first step, the end of the quiet
    /// minute of a round that is owed while an embedder answers, or a down embedder's wait. None: only an event (a text, a
    /// change of the chain, Retry now, another list in DENY) gives it work: while DENY has no list for vectors, a round stays
    /// owed.
    pub fn next_in(&self, now: Instant, deny: &SharedDeny) -> Option<Duration> {
        if !self.stepped {
            return Some(Duration::ZERO);
        }
        let may = self.owed && self.chain.any_answering() && deny.is_whole();
        let round = may.then(|| self.timer.left(now));
        round.into_iter().chain(self.chain.next_probe(now)).min()
    }

    pub fn chain(&self) -> &Chain {
        &self.chain
    }

    /// The store reads of every round so far.
    pub fn reads(&self) -> u64 {
        self.reads
    }

    /// Retry now: every down embedder is asked at the next step.
    pub fn retry_now(&mut self, now: Instant) {
        self.chain.retry_now(now);
    }

    /// One step at NOW: EMBEDDERS is the chain in the user's order, TEXTS the writer's count of writes that put text.
    pub async fn step(
        &mut self,
        db: &CoordDb,
        embedders: &[&dyn RecordEmbedder],
        deny: &SharedDeny,
        texts: u64,
        now: Instant,
    ) -> Step {
        let models: Vec<String> = embedders.iter().map(|e| e.model()).collect();
        // another model in the chain has no vectors yet
        self.owed |= !self.chain.entries().iter().map(|(m, _)| m).eq(&models);
        self.chain.sync(&models);
        self.stepped = true;
        self.heard(texts, now);
        let mut step = Step::default();
        for m in self.chain.probes_due(now) {
            let Some(e) = embedders.iter().find(|e| e.model() == m) else {
                continue;
            };
            // a fixed text, as a question: no record goes with it
            match e.embed_query(&self.ping, None).await {
                Ok(_) => step.changes.extend(self.chain.answered(&m)),
                Err(err) => step.changes.extend(self.chain.fail(&m, &err.0, now)),
            }
        }
        self.owed |= step.changes.iter().any(|c| matches!(c, Change::Up { .. }));
        if !self.owed || !self.chain.any_answering() || !deny.is_whole() {
            return step;
        }
        if !self.timer.due(texts, now) {
            return step;
        }
        let out = fill_chain(
            db,
            embedders,
            deny,
            &mut self.chain,
            now,
            &mut step.changes,
            &mut self.reads,
        )
        .await;
        self.timer.finish(now);
        self.owed = match &out {
            Outcome::Nothing => false,
            // a round at its bound leaves the rest of the backlog to the next one
            Outcome::Filled { embedded, .. } => *embedded >= ROUND_MAX,
            Outcome::Stopped { .. } => true,
        };
        step.outcome = Some(out);
        step
    }
}

/// What the hub's embedder shares: its owner task (`ratatoskr::server`) holds the [`Driver`], is woken through this, and
/// leaves here what `search/embedders` says of the chain.
#[derive(Default)]
pub struct Shared {
    /// The chain as the last step left it: each entry's label and health.
    pub view: std::sync::Mutex<Vec<(Label, Health)>>,
    /// The owner's wake ([`moved`](Self::moved)); one that comes during a step is kept for after it.
    wake: tokio::sync::Notify,
    /// Retry now was asked (`search/embed-retry`): the next step probes every down embedder.
    retry: std::sync::atomic::AtomicBool,
    /// A test hub's shorter quiet time in ms (`--embed-idle-ms`); 0 is [`IDLE`].
    pub idle_ms: std::sync::atomic::AtomicU64,
}

impl Shared {
    /// The chain may be another one now (a setting, a model's install, the engine): the owner reads it again.
    pub fn moved(&self) {
        self.wake.notify_one();
    }

    /// Retry now: every down embedder is asked at once.
    pub fn retry_now(&self) {
        self.retry.store(true, std::sync::atomic::Ordering::SeqCst);
        self.moved();
    }

    /// Waits for [`moved`](Self::moved) or [`retry_now`](Self::retry_now).
    pub async fn told(&self) {
        self.wake.notified().await;
    }

    /// Whether Retry now was asked since the last call.
    pub fn take_retry(&self) -> bool {
        self.retry.swap(false, std::sync::atomic::Ordering::SeqCst)
    }

    /// The chain as its last step left it, each entry's state on the wire; a wait as wall-clock seconds.
    pub fn entries(&self) -> Vec<runstav::methods::search::ChainEntry> {
        let (now, wall) = (crate::clock::now(), crate::clock::wall());
        let view = saman::lock(&self.view);
        view.iter()
            .map(|(l, h)| {
                let (state, until, why) = match h {
                    Health::Answering => ("answering", None, None),
                    Health::Down { until, why, .. } => (
                        "backing-off",
                        (wall + until.remaining(now))
                            .duration_since(std::time::UNIX_EPOCH)
                            .ok()
                            .map(|d| d.as_secs()),
                        Some(why.clone()),
                    ),
                };
                runstav::methods::search::ChainEntry {
                    model: l.model.clone(),
                    label: l.label.clone(),
                    state: state.to_owned(),
                    until,
                    why,
                }
            })
            .collect()
    }
}

/// One entry of the chain as the user reads it: LABEL ("TEI at 127.0.0.1:8080", "the built-in model") and its model.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Label {
    pub model: String,
    pub label: String,
}

/// The Notices row of the chain CHAIN with LABELS: none while every embedder answers; else the first down one, and
/// what takes its place (the next that answers, or search on text alone).
pub fn notice_text(chain: &Chain, labels: &[Label]) -> Option<String> {
    let name = |m: &str| {
        labels
            .iter()
            .find(|l| l.model == m)
            .map_or_else(|| m.to_owned(), |l| l.label.clone())
    };
    let down = chain
        .entries()
        .iter()
        .position(|(_, h)| *h != Health::Answering)?;
    let instead = chain.entries()[down + 1..]
        .iter()
        .find(|(_, h)| *h == Health::Answering)
        .map(|(m, _)| m);
    let first = name(&chain.entries()[down].0);
    Some(match instead {
        Some(m) => format!("Embeddings: {first} is not answering; using {}", name(m)),
        None => format!(
            "Embeddings: {first} is not answering; search falls back to text until it answers"
        ),
    })
}

/// The role's chain in the user's order (Task 192): each step of STEPS that names a server of SERVERS on this machine
/// (by provider id), the local engine (ENGINE: its provider id and the engine, when it may run) or `builtin` (the
/// built-in model, BUILTIN when it is ready), nothing else and nothing reordered; the built-in model goes last only when
/// no step names it and SEARCH_BUILTIN is on. A server elsewhere never gets a place (MP-17: work-graph text goes to no
/// remote source, whatever the role names).
pub fn ordered(
    steps: &[crate::settings::ChainStep],
    servers: Vec<ProviderEmbedder>,
    engine: Option<(&str, std::sync::Arc<dyn RecordEmbedder>)>,
    builtin: Option<std::sync::Arc<dyn RecordEmbedder>>,
    search_builtin: bool,
) -> Vec<(Label, std::sync::Arc<dyn RecordEmbedder>)> {
    let builtin_label = |e: &std::sync::Arc<dyn RecordEmbedder>| Label {
        model: e.model(),
        label: "the built-in model".to_owned(),
    };
    let mut servers: Vec<Option<ProviderEmbedder>> = servers
        .into_iter()
        .filter(|s| is_loopback(&s.base))
        .map(Some)
        .collect();
    let mut engine = engine;
    let mut out: Vec<(Label, std::sync::Arc<dyn RecordEmbedder>)> = Vec::new();
    let mut placed = false;
    for s in steps {
        if engine.as_ref().is_some_and(|(id, _)| *id == s.provider)
            && let Some((_, e)) = engine.take()
        {
            out.push((
                Label {
                    model: e.model(),
                    label: "the local engine".to_owned(),
                },
                e,
            ));
            continue;
        }
        if s.provider == BUILTIN_STEP {
            if let Some(b) = &builtin
                && !placed
            {
                out.push((builtin_label(b), b.clone()));
            }
            placed = true;
            continue;
        }
        if let Some(e) = servers
            .iter_mut()
            .find(|e| e.as_ref().is_some_and(|e| e.provider() == s.provider))
            .and_then(Option::take)
        {
            let label = format!("{} at {}", e.kind().to_uppercase(), short_base(&e.base));
            out.push((
                Label {
                    model: e.model(),
                    label,
                },
                std::sync::Arc::new(e),
            ));
        }
    }
    if !placed
        && search_builtin
        && let Some(b) = builtin
    {
        out.push((builtin_label(&b), b));
    }
    out
}

/// The step of the embed role that names the built-in model: `(builtin)`.
pub const BUILTIN_STEP: &str = "builtin";

/// BASE without its scheme: `127.0.0.1:8080`.
fn short_base(base: &str) -> &str {
    let rest = base.split_once("://").map_or(base, |(_, r)| r);
    rest.trim_end_matches('/')
}

#[cfg(test)]
pub(crate) mod tests;
