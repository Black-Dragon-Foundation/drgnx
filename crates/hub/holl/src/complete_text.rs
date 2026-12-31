//! `complete/text` (docs/develop/hub.md, "AI text"): text at the user's cursor from a model on this machine. The hub
//! builds the question, so the rules of private files hold whatever the caller does: of a file that is private, or a
//! text with a secret, no byte goes to a model. A server that is not on this machine is never asked.
//!
//! The beginning of a question stays the same while the user types (it starts at a multiple of [`STEP`] lines), so the
//! model's server reads only what is new. At a new place a shorter question goes first and the full one after it,
//! behind the user's back, for the keys that follow.

mod extra;

use crate::front::Front;
use extra::Piece;
use muninn::infill;
use runstav::methods::Params;
use runstav::methods::complete::{TextAnswer, TextParams};
use runstav::methods::gateway::ProviderKind;
use runstav::methods::search::{TextEngineAnswer, TextEngineParams};
use runstav::wire::{Error, ErrorCode};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::oneshot;

// fixed: the lines that a question's beginning moves by
const STEP: usize = 32;
// fixed: the rough number of bytes of one token of code
const TOKEN: usize = 4;
// fixed: the bounds of the tokens of a question that a caller can ask for
const TOKENS: std::ops::RangeInclusive<u32> = 100..=8000;
// fixed: the most tokens and lines of an answer: one line in a line with text, a few on an empty line
const ONE_LINE: u32 = 48;
const SEVERAL: u32 = 192;
const LINES_MOST: usize = 16;
// fixed: the most bytes of a file that a question is made of
const FILE_MOST: u64 = 8 << 20;

/// What the hub keeps of one connection's questions.
#[derive(Default)]
pub struct Talk {
    /// Ends what runs for this connection when it is dropped or sent.
    stop: Option<oneshot::Sender<()>>,
    /// The file and the start of the question of the newest place.
    place: Option<(PathBuf, usize)>,
    /// The server has read the full question of that place.
    warm: Arc<AtomicBool>,
    /// The pieces beside the file that the full question of that place holds.
    extra: Arc<Vec<Piece>>,
}

pub type Talks = Mutex<HashMap<u64, Talk>>;

/// The `complete/*` methods; the params back when they are of another method.
pub async fn serve(
    f: &Front,
    conn: u64,
    params: Params,
) -> Result<Result<Value, Error>, Box<Params>> {
    Ok(match params {
        Params::CompleteCancel(_) => {
            if let Some(talk) = saman::lock(&f.language_servers.text).get_mut(&conn) {
                talk.stop = None;
            }
            Ok(json!({"taken": true}))
        }
        Params::CompleteText(p) => text(f, conn, p).await.map(|a| json!(a)),
        p => return Err(Box::new(p)),
    })
}

fn failed(e: impl std::fmt::Display) -> Error {
    Error::new(ErrorCode::Unavailable, e.to_string())
}

/// The model's server that the role `complete` names.
struct Server {
    kind: ProviderKind,
    port: u16,
    path: String,
    model: Option<String>,
    /// drgnx's own engine: its port is asked of the search, which starts it.
    ours: bool,
}

fn server(f: &Front) -> Result<Server, &'static str> {
    let current = f.settings.current();
    let shipped = crate::settings::defaults();
    let steps = crate::settings::providers::role_chain(
        &current.loaded.values.ai_roles,
        &shipped.roles,
        "complete",
    );
    let step = steps.first().ok_or("no model is named for this")?;
    let entry = crate::settings::providers::effective(
        &shipped.presets,
        &current.loaded.values.ai_providers,
    )
    .into_iter()
    .find(|p| p.id == step.provider)
    .ok_or("the model's provider is not known")?;
    let kind = entry.kind.ok_or("the model's provider has no kind")?;
    let ours = entry.url.is_none() && kind == ProviderKind::Llama;
    let (port, base) = match &entry.url {
        Some(url) => {
            infill::on_this_machine(url).ok_or("the model's provider is on another machine")?
        }
        None if ours => (0, String::new()),
        None => return Err("the model's provider has no address"),
    };
    let call = match kind {
        ProviderKind::Openai => "/completions",
        ProviderKind::Ollama => "/api/generate",
        ProviderKind::Llama | ProviderKind::Llamacpp => "/infill",
        _ => return Err("the model's provider cannot write text"),
    };
    Ok(Server {
        kind,
        port,
        path: format!("{base}{call}"),
        model: step.model.clone(),
        ours,
    })
}

/// The port of drgnx's own engine, or why there is none.
async fn our_port(f: &Front, stop_on_battery: bool) -> Result<u16, String> {
    let answer = f
        .search
        .index()
        .ask(Params::SearchTextEngine(TextEngineParams {
            stop_on_battery,
        }))
        .await
        .map_err(|_| "the search does not serve the engine".to_owned())?
        .map_err(|e| e.message)?;
    let answer: TextEngineAnswer = serde_json::from_value(answer).map_err(|e| e.to_string())?;
    answer
        .port
        .ok_or_else(|| answer.off.unwrap_or_else(|| "there is no engine".into()))
}

impl Server {
    /// The server takes pieces of other files (llama.cpp's `input_extra`).
    fn takes_pieces(&self) -> bool {
        matches!(self.kind, ProviderKind::Llama | ProviderKind::Llamacpp)
    }

    fn body_with(&self, pieces: &[Piece], before: &str, after: &str, tokens: u32) -> Value {
        let mut body = self.body(before, after, tokens);
        if self.takes_pieces() && !pieces.is_empty() {
            let extra: Vec<Value> = pieces
                .iter()
                .map(|(name, text)| json!({"filename": name, "text": text}))
                .collect();
            body["input_extra"] = json!(extra);
        }
        body
    }

    fn body(&self, before: &str, after: &str, tokens: u32) -> Value {
        match self.kind {
            ProviderKind::Llama | ProviderKind::Llamacpp => json!({
                "input_prefix": before, "input_suffix": after, "n_predict": tokens,
                "cache_prompt": true,
            }),
            ProviderKind::Ollama => json!({
                "model": self.model, "prompt": before, "suffix": after, "stream": false,
                "options": {"num_predict": tokens},
            }),
            _ => json!({
                "model": self.model, "prompt": before, "suffix": after, "max_tokens": tokens,
                "stream": false,
            }),
        }
    }

    fn text_of<'a>(&self, answer: &'a Value) -> &'a str {
        let text = match self.kind {
            ProviderKind::Llama | ProviderKind::Llamacpp => &answer["content"],
            ProviderKind::Ollama => &answer["response"],
            _ => &answer["choices"][0]["text"],
        };
        text.as_str().unwrap_or_default()
    }
}

/// The text of PATH as the user's editor shows it; none when the editor's text is not known.
async fn shown(f: &Front, root: &Path, path: &Path) -> Result<Option<String>, Error> {
    let editor = crate::front::index::unsaved_texts(f, root)
        .await
        .map_err(failed)?;
    if editor.unknown.iter().any(|(rel, _)| root.join(rel) == path) {
        return Ok(None);
    }
    for (rel, text) in editor.texts {
        if root.join(&rel) == path {
            return Ok(String::from_utf8(text.to_vec()).ok());
        }
    }
    let path = path.to_path_buf();
    crate::clock::blocking(move |b| eitri::read_file(b, &path, FILE_MOST).ok())
        .await
        .map(|bytes| bytes.and_then(|b| String::from_utf8(b).ok()))
        .map_err(failed)
}

/// The byte of line LINE and column COLUMN of TEXT.
fn cursor(text: &str, line: u32, column: u32) -> Option<usize> {
    let mut start = 0;
    for _ in 0..line {
        start += text[start..].find('\n')? + 1;
    }
    let at = start.checked_add(column as usize)?;
    let ends = text[start..].find('\n').map_or(text.len(), |n| start + n);
    (at <= ends && text.is_char_boundary(at)).then_some(at)
}

/// Where the text before AT of a question of at most MOST bytes starts: at a line whose number is a multiple of
/// [`STEP`] where the size allows it.
fn start_of(text: &str, at: usize, most: usize) -> usize {
    let starts: Vec<usize> = std::iter::once(0)
        .chain(text[..at].match_indices('\n').map(|(i, _)| i + 1))
        .collect();
    let here = starts.len() - 1;
    let first = starts.partition_point(|s| at - s > most).min(here);
    let line = Some(first.next_multiple_of(STEP))
        .filter(|l| *l <= here)
        .unwrap_or(first);
    let start = starts[line];
    if at - start <= most {
        return start;
    }
    // one line longer than the whole question
    let mut cut = at - most;
    while !text.is_char_boundary(cut) {
        cut += 1;
    }
    cut
}

/// The text after AT of a question, at most MOST bytes, ended at a line's end.
fn after(text: &str, at: usize, most: usize) -> &str {
    let rest = &text[at..];
    if rest.len() <= most {
        return rest;
    }
    let mut cut = most;
    while !rest.is_char_boundary(cut) {
        cut -= 1;
    }
    rest[..cut].rfind('\n').map_or(&rest[..cut], |n| &rest[..n])
}

/// What of ANSWER is offered: its first line, or on an empty line up to [`LINES_MOST`] lines.
fn offered(answer: &str, empty: bool) -> String {
    let most = if empty { LINES_MOST } else { 1 };
    let lines: Vec<&str> = answer.split('\n').take(most).collect();
    lines.join("\n").trim_end().to_owned()
}

async fn text(f: &Front, conn: u64, p: TextParams) -> Result<TextAnswer, Error> {
    let root = PathBuf::from(p.root.as_str());
    let path = PathBuf::from(p.path.as_str());
    if !path.starts_with(&root) {
        return Err(Error::new(
            ErrorCode::InvalidParams,
            "the file is not in the folder",
        ));
    }
    let seq = p.seq;
    let off = |why: &str| {
        Ok(TextAnswer {
            seq,
            text: String::new(),
            off: Some(why.to_owned()),
        })
    };
    // a new question ends the one before, whatever it answers
    let (stop, mut stopped) = oneshot::channel();
    saman::lock(&f.language_servers.text)
        .entry(conn)
        .or_default()
        .stop = Some(stop);
    let privacy = crate::private::words(f, vec![path.clone()]).await?;
    if privacy != [runstav::methods::files::Privacy::Normal] {
        return off("private file");
    }
    let mut server = match server(f) {
        Ok(server) => server,
        Err(why) => return off(why),
    };
    if server.ours {
        let port = tokio::select! {
            port = our_port(f, p.stop_on_battery) => port,
            _ = &mut stopped => return off("cancelled"),
        };
        match port {
            Ok(port) => server.port = port,
            Err(why) => return off(&why),
        }
    }
    let Some(file) = shown(f, &root, &path).await? else {
        return off("the editor's text is not known");
    };
    let Some(at) = cursor(&file, p.line, p.column) else {
        return off("the file has no such place");
    };
    let bytes = |tokens: u32| tokens.clamp(*TOKENS.start(), *TOKENS.end()) as usize * TOKEN;
    let (short, full) = (bytes(p.first_tokens.min(p.tokens)), bytes(p.tokens));
    let parts = |most: usize| {
        let start = start_of(&file, at, most / 4 * 3);
        (start, after(&file, at, most / 4))
    };
    let (first_start, first_after) = parts(short);
    let (full_start, full_after) = parts(full);
    // the whole of what can be sent is judged, not only what goes now
    if stig::secret::content(&file.as_bytes()[full_start..at + full_after.len()]) {
        return off("private text");
    }
    let key = (path.clone(), first_start);
    let (warm, new, mut pieces) = {
        let mut talks = saman::lock(&f.language_servers.text);
        let talk = talks.entry(conn).or_default();
        let new = talk.place.as_ref() != Some(&key);
        if new {
            talk.place = Some(key);
            talk.warm = Arc::default();
            talk.extra = Arc::default();
        }
        (talk.warm.clone(), new, talk.extra.clone())
    };
    let same = first_start == full_start;
    let whole = same || (!new && warm.load(Ordering::Acquire));
    let (start, rest) = if whole {
        (full_start, full_after)
    } else {
        (first_start, first_after)
    };
    let empty = file[..at]
        .rsplit('\n')
        .next()
        .is_some_and(|l| l.trim().is_empty());
    let tokens = if empty { SEVERAL } else { ONE_LINE };
    let with: &[Piece] = if whole { &pieces } else { &[] };
    let body = server.body_with(with, &file[start..at], rest, tokens);
    // the pieces of a new place are looked for while its first question runs: they are for the full one
    let looked = async {
        let wanted = new && server.takes_pieces();
        match wanted {
            true => Some(extra::pieces(f, &p.root, &path, &file[..at]).await),
            false => None,
        }
    };
    let (answer, found) = tokio::select! {
        both = async { tokio::join!(infill::post(server.port, &server.path, &body), looked) } => both,
        // a newer question, or a cancel
        _ = &mut stopped => return off("cancelled"),
    };
    let answer = answer.map_err(failed)?;
    let mut unread = false;
    if let Some(found) = found {
        unread = !found.is_empty();
        pieces = Arc::new(found);
        if let Some(talk) = saman::lock(&f.language_servers.text).get_mut(&conn) {
            talk.extra = pieces.clone();
        }
    }
    let text = offered(server.text_of(&answer), empty);
    // the server reads the full question now, so that the next key at this place finds it read
    let cold = !warm.load(Ordering::Acquire) && full_start != start;
    if server.takes_pieces() && (cold || unread) {
        let body = server.body_with(&pieces, &file[full_start..at], full_after, 0);
        crate::clock::spawn("complete:warm", async move {
            tokio::select! {
                read = infill::post(server.port, &server.path, &body) => {
                    warm.store(read.is_ok(), Ordering::Release);
                }
                _ = stopped => {}
            }
        });
    }
    Ok(TextAnswer {
        seq,
        text,
        off: None,
    })
}

#[cfg(test)]
mod tests {
    //! test-pattern: unit

    use super::*;

    fn file(lines: usize) -> String {
        (0..lines).map(|i| format!("let x{i:04} = 0;\n")).collect()
    }

    /// Proves: the beginning of a question stays while the user types on, so the server's read of it stays.
    #[test]
    fn the_beginning_of_a_question_stays_while_the_user_types() {
        let text = file(400);
        let at = cursor(&text, 300, 4).unwrap();
        let start = start_of(&text, at, 3000);
        assert!(at - start <= 3000);
        assert_eq!(text[..start].matches('\n').count() % STEP, 0);
        for typed in 1..6 {
            let mut more = text.clone();
            more.insert_str(at, &"a".repeat(typed));
            assert_eq!(start_of(&more, at + typed, 3000), start);
        }
    }

    #[test]
    fn a_question_is_cut_at_its_size_and_at_characters() {
        let text = "\u{e4}".repeat(100);
        let start = start_of(&text, text.len(), 33);
        assert!(text.is_char_boundary(start) && text.len() - start <= 33);
        assert_eq!(after("ab\ncd\nef", 0, 6), "ab\ncd");
        assert_eq!(cursor("ab\ncd", 1, 2), Some(5));
        assert_eq!(cursor("ab\ncd", 0, 3), None);
    }

    #[test]
    fn a_line_with_text_takes_one_line_of_the_answer() {
        assert_eq!(offered("a + b;\nc\n", false), "a + b;");
        assert_eq!(offered("one\n    two\n\n", true), "one\n    two");
    }
}
