//! The `journal`, `http` and `expect_http` steps: the user's editor journal, and plain HTTP asks of the hub.

use super::*;

impl Runner<'_> {
    /// `journal`: the user types into `path` of the project `root` as the editor does. The step asks the hub (`streams/journal`
    /// on `conn`, request id `id`) for the document of the file and its text events now, then appends
    /// to the editor's journal the events of the change: `at` (a char position), `deleted` (the text removed there, default
    /// none) and `inserted` (default none). A file the hub has no document of starts with a create and the file's text,
    /// `base` (the text on disk the editor opened; default none). The hub takes the
    /// journal by itself; a later row polls for what it made of it.
    pub(super) fn journal(&mut self, b2: &saman::Blocking, step: &Step) -> R {
        let idx = self.hub_index(None).ok();
        let root = self.text(b2, idx, step, "root")?;
        let path = self.text(b2, idx, step, "path")?;
        let id = step
            .obj
            .get("id")
            .and_then(Value::as_i64)
            .ok_or("journal needs a numeric \"id\"")?;
        let at = step.obj.get("at").and_then(Value::as_u64).unwrap_or(0) as usize;
        let base = str_of(&step.obj, "base").unwrap_or_default().to_string();
        let deleted = str_of(&step.obj, "deleted").unwrap_or_default().to_string();
        let inserted = str_of(&step.obj, "inserted")
            .unwrap_or_default()
            .to_string();
        let ask = json!({"id": id, "method": "streams/journal", "params": {"root": root, "paths": [path]}});
        let name = str_of(&step.obj, "conn").unwrap_or("c").to_string();
        let within = ms(&step.obj, "within_ms", 5000);
        let conn = self
            .conns
            .get_mut(&name)
            .ok_or_else(|| format!("no connection named {name:?}"))?;
        conn.send_bytes(format!("{ask}\n").as_bytes())?;
        let reply = conn.expect(b2, &json!({ "id": id }), within, &mut Captures::default())?;
        let answer = reply
            .get("result")
            .ok_or_else(|| format!("streams/journal: {reply}"))?;
        let bad = |what: &str| format!("streams/journal answered no {what}: {answer}");
        let writer = *self.editor.writer.get_or_insert_with(|| {
            let mut id = [0u8; 16];
            getrandom::fill(&mut id).expect("the OS random source");
            skra::WriterId(id)
        });
        let folder = answer
            .get("folder")
            .and_then(Value::as_str)
            .ok_or_else(|| bad("folder"))?;
        let d = answer.pointer("/docs/0").ok_or_else(|| bad("document"))?;
        let doc = skra::DocId(
            d.get("doc")
                .and_then(Value::as_u64)
                .ok_or_else(|| bad("doc"))?,
        );
        let from_hub: Option<Vec<skra::EventId>> = match d.get("parents").and_then(Value::as_array)
        {
            None => None,
            Some(a) => Some(
                a.iter()
                    .map(|p| {
                        let s = p.as_str().ok_or_else(|| bad("parent"))?;
                        let (w, n) = s.split_once(':').ok_or_else(|| bad("parent"))?;
                        let mut b = [0u8; 16];
                        for (i, x) in b.iter_mut().enumerate() {
                            *x = w
                                .get(2 * i..2 * i + 2)
                                .and_then(|h| u8::from_str_radix(h, 16).ok())
                                .ok_or_else(|| bad("parent"))?;
                        }
                        Ok(skra::EventId {
                            writer: skra::WriterId(b),
                            seq: n.parse().map_err(|_| bad("parent"))?,
                        })
                    })
                    .collect::<R<Vec<_>>>()?,
            ),
        };
        let own = self.editor.last.get(&doc.0).copied();
        let rel = Path::new(&path)
            .strip_prefix(&root)
            .unwrap_or(Path::new(&path))
            .to_path_buf();
        let folder = Path::new(folder);
        if skra::Journal::file_of(b2, folder, doc).is_none() {
            // the hub takes a journal for the project of the file that it names
            let dir = folder.join(format!("{:016x}", doc.0));
            let name = skra::Record::Text {
                doc,
                path: Some(Path::new(&root).join(&rel)),
                text: Vec::new(),
            };
            let said = eitri::fs::create_dir_all(b2, &dir)
                .map_err(villa::Error::from)
                .and_then(|()| skra::Segment::open(b2, &dir, "0000.seg"))
                .and_then(|seg| seg.append(&name).and_then(|_| seg.sync(b2)));
            said.map_err(|e| e.to_string())?;
        }
        let journal = skra::Journal::open(b2, folder, doc).map_err(|e| e.to_string())?;
        let now = stund::wall()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as u64);
        let push =
            |ed: &mut Editor, parents: Vec<skra::EventId>, op: skra::Op| -> R<skra::EventId> {
                let id = skra::EventId {
                    writer,
                    seq: ed.seq,
                };
                ed.seq += 1;
                journal
                    .append(
                        b2,
                        &skra::Event {
                            id,
                            parents: skra::Version::of(parents),
                            task: None,
                            time_ms: now,
                            op,
                        },
                    )
                    .map_err(|e| e.to_string())?;
                Ok(id)
            };
        // the text events the next one follows: the hub's, else the editor's own, else none (a create)
        let mut parents: Vec<skra::EventId> = match (&from_hub, own) {
            (Some(p), _) => p.clone(),
            (None, Some(o)) => vec![o],
            (None, None) => {
                push(
                    &mut self.editor,
                    Vec::new(),
                    skra::Op::Create {
                        doc,
                        path: rel,
                        bytes: false,
                    },
                )?;
                // opening a file that is on disk: its text is the document's first insert
                if base.is_empty() {
                    Vec::new()
                } else {
                    vec![push(
                        &mut self.editor,
                        Vec::new(),
                        skra::Op::Insert {
                            doc,
                            pos: 0,
                            text: base,
                        },
                    )?]
                }
            }
        };
        if !deleted.is_empty() {
            let e = push(
                &mut self.editor,
                parents.clone(),
                skra::Op::Delete {
                    doc,
                    pos: at,
                    len: deleted.chars().count(),
                    text: deleted,
                },
            )?;
            parents = vec![e];
        }
        if !inserted.is_empty() {
            let e = push(
                &mut self.editor,
                parents.clone(),
                skra::Op::Insert {
                    doc,
                    pos: at,
                    text: inserted,
                },
            )?;
            parents = vec![e];
        }
        if let Some(last) = parents.first().copied().filter(|_| from_hub.is_none()) {
            self.editor.last.insert(doc.0, last);
        }
        journal.sync(b2).map_err(|e| e.to_string())
    }

    /// One HTTP/1.1 request on connection `conn` (opened to `to`; without `to` the open one is used again).
    pub(super) fn http(&mut self, b2: &saman::Blocking, step: &Step) -> R {
        use crate::http::{Exchange, ReadMode};
        let idx = self.hub_index(None).ok();
        let name = str_of(&step.obj, "conn").unwrap_or("c").to_string();
        let mut ex = if step.obj.contains_key("to") {
            let to = self.text(b2, idx, step, "to")?;
            if let Some(old) = self.http.remove(&name) {
                old.close();
            }
            Exchange::connect(b2, &to)?
        } else {
            let mut ex = self
                .http
                .remove(&name)
                .ok_or_else(|| format!("no http connection named {name:?} (give \"to\")"))?;
            ex.restart();
            ex
        };
        let method = str_of(&step.obj, "method").unwrap_or("GET");
        let path = self.text(b2, idx, step, "path")?;
        let mut head = format!("{method} {path} HTTP/1.1\r\n");
        let (mut has_host, mut has_len) = (false, false);
        if let Some(h) = step.obj.get("headers") {
            let h = h.as_object().ok_or("\"headers\" is an object")?;
            for (k, v) in h {
                has_host |= k.eq_ignore_ascii_case("host");
                has_len |= k.eq_ignore_ascii_case("content-length");
                let v = Self::capture_text(&self.subst(b2, idx, v, true));
                head.push_str(&format!("{k}: {v}\r\n"));
            }
        }
        if !has_host {
            head.push_str("Host: localhost\r\n");
        }
        let body: Option<Vec<u8>> = if let Some(b) = step.obj.get("body_bytes") {
            let b = b.as_object().ok_or("\"body_bytes\" is {fill, n}")?;
            let n = b
                .get("n")
                .and_then(Value::as_u64)
                .ok_or("body_bytes needs \"n\"")? as usize;
            Some(str_of(b, "fill").unwrap_or("a").repeat(n).into_bytes())
        } else if step.obj.contains_key("body") {
            Some(self.text(b2, idx, step, "body")?.into_bytes())
        } else {
            None
        };
        if let Some(b) = &body
            && !has_len
        {
            head.push_str(&format!("Content-Length: {}\r\n", b.len()));
        }
        head.push_str("\r\n");
        let mut data = head.into_bytes();
        data.extend(body.unwrap_or_default());
        // a server may answer early and close without reading all of a big body: the answer still counts
        let sent = ex.send(&data);
        let mode = ReadMode::parse(step.obj.get("read"))?;
        let read = ex.read(&mode, Instant::now() + ms(&step.obj, "within_ms", 5000));
        match (sent, read) {
            (_, Ok(())) => {}
            (Err(e), Err(_)) | (Ok(()), Err(e)) => return Err(e),
        }
        if step
            .obj
            .get("close_after")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            ex.close();
        } else {
            self.http.insert(name, ex);
        }
        Ok(())
    }

    /// The response read so far on `conn` must match; more is read up to `within_ms`.
    pub(super) fn expect_http(&mut self, b: &saman::Blocking, step: &Step) -> R {
        let idx = self.hub_index(None).ok();
        let name = str_of(&step.obj, "conn").unwrap_or("c").to_string();
        let want = crate::http::Want {
            status: step.obj.get("status").and_then(Value::as_u64),
            headers: step
                .obj
                .get("headers")
                .map(|h| self.subst(b, idx, h, false)),
            body_contains: if step.obj.contains_key("body_contains") {
                Some(self.text(b, idx, step, "body_contains")?)
            } else {
                None
            },
            body_json: step
                .obj
                .get("body_json")
                .map(|j| self.subst(b, idx, j, false)),
        };
        let mut ex = self
            .http
            .remove(&name)
            .ok_or_else(|| format!("no http connection named {name:?}"))?;
        let r = crate::http::expect(
            &mut ex,
            &want,
            &mut self.caps,
            ms(&step.obj, "within_ms", 5000),
        );
        self.http.insert(name, ex);
        r
    }
}
