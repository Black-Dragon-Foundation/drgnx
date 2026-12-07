//! `Content-Length: N\r\n\r\n` and N bytes, for the callers that frame JSON-RPC by hand (an LSP client, the fork shim's
//! mux, a mock server): the one reader and writer of that framing outside the DAP codec ([`crate::codec`]).
//!
//! Header lines are `Name: value`, names kept lower-cased; a blank line before any header is skipped. A header block
//! over [`MAX_HEADER`] bytes, a missing or malformed length, or a body over the caller's cap is an error before the
//! body is read; a clean end of input before the first byte is `None`.

use crate::codec::MAX_HEADER;
use std::collections::HashMap;
use std::io::{self, BufRead, Read, Write};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// One frame: its headers (lower-cased names) and body.
#[derive(Debug, PartialEq, Eq)]
pub struct Frame {
    pub headers: HashMap<String, String>,
    pub body: Vec<u8>,
}

/// Why a frame could not be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// The input ended inside a frame, or could not be read.
    Closed(String),
    /// A header block or a body over its cap (the size announced or read).
    TooLarge(usize),
    /// No `Content-Length`, or one that is no number.
    Bad(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Closed(why) | Error::Bad(why) => f.write_str(why),
            Error::TooLarge(n) => write!(f, "a frame of {n} bytes is over the cap"),
        }
    }
}

impl std::error::Error for Error {}

/// The header block as it is read, line by line.
#[derive(Default)]
struct Head {
    headers: HashMap<String, String>,
    bytes: usize,
    /// Nothing was read yet.
    first: bool,
    /// What came before the end, for the error (a server that prints a message instead of a frame).
    seen: String,
}

impl Head {
    fn new() -> Head {
        Head {
            first: true,
            ..Head::default()
        }
    }

    /// How many bytes the next line may take.
    fn room(&self) -> usize {
        MAX_HEADER - self.bytes.min(MAX_HEADER - 1)
    }

    /// The end of the input: a clean end before any byte is `Ok(None)`.
    fn end(&self) -> Result<Option<Frame>, Error> {
        if self.first {
            Ok(None)
        } else {
            Err(Error::Closed(format!(
                "the input ended inside a header (after {:?})",
                self.seen.chars().take(200).collect::<String>()
            )))
        }
    }

    /// One line (N bytes read): `true` at the blank line that ends a header block.
    fn line(&mut self, line: &str, n: usize) -> Result<bool, Error> {
        self.first = false;
        self.seen.push_str(line);
        self.bytes += n;
        if self.bytes > MAX_HEADER {
            return Err(Error::TooLarge(self.bytes));
        }
        let l = line.trim_end_matches(['\r', '\n']);
        if l.is_empty() {
            return Ok(!self.headers.is_empty());
        }
        if let Some((k, v)) = l.split_once(':') {
            self.headers
                .insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
        }
        Ok(false)
    }

    /// The body's length, once the block ended.
    fn length(&self, max: usize) -> Result<usize, Error> {
        let v = self
            .headers
            .get("content-length")
            .ok_or_else(|| Error::Bad("no Content-Length".into()))?;
        let len: usize = v
            .parse()
            .map_err(|_| Error::Bad(format!("Content-Length {v:?}")))?;
        if len > max {
            return Err(Error::TooLarge(len));
        }
        Ok(len)
    }
}

/// One frame from R, a body of at most MAX bytes: `None` at a clean end of input.
pub async fn read<R: AsyncBufRead + Unpin>(r: &mut R, max: usize) -> Result<Option<Frame>, Error> {
    let mut head = Head::new();
    loop {
        let mut line = String::new();
        // read a byte at a time past the cap check: `read_line` would buffer without a limit
        let n = read_line_capped(r, &mut line, head.room())
            .await
            .map_err(|e| Error::Closed(e.to_string()))?;
        if n == 0 {
            return head.end();
        }
        if head.line(&line, n)? {
            break;
        }
    }
    let len = head.length(max)?;
    let mut body = vec![0u8; len];
    r.read_exact(&mut body)
        .await
        .map_err(|e| Error::Closed(format!("the input ended inside a body: {e}")))?;
    Ok(Some(Frame {
        headers: head.headers,
        body,
    }))
}

/// A line of R (to `\n`) appended to LINE, at most CAP bytes: the count read; over the cap it stops with the cap's worth.
async fn read_line_capped<R: AsyncBufRead + Unpin>(
    r: &mut R,
    line: &mut String,
    cap: usize,
) -> io::Result<usize> {
    let mut bytes = Vec::new();
    loop {
        let buf = r.fill_buf().await?;
        if buf.is_empty() {
            break;
        }
        let take = buf
            .iter()
            .position(|b| *b == b'\n')
            .map_or(buf.len(), |i| i + 1);
        let take = take.min(cap.saturating_sub(bytes.len()).max(1));
        bytes.extend_from_slice(&buf[..take]);
        let done = bytes.last() == Some(&b'\n');
        r.consume(take);
        if done || bytes.len() >= cap {
            break;
        }
    }
    let n = bytes.len();
    line.push_str(&String::from_utf8_lossy(&bytes));
    Ok(n)
}

/// [`read`] over a blocking reader.
pub fn read_blocking<R: BufRead>(r: &mut R, max: usize) -> Result<Option<Frame>, Error> {
    let mut head = Head::new();
    loop {
        let mut line = String::new();
        let n = r
            .by_ref()
            .take(head.room() as u64)
            .read_line(&mut line)
            .map_err(|e| Error::Closed(e.to_string()))?;
        if n == 0 {
            return head.end();
        }
        if head.line(&line, n)? {
            break;
        }
    }
    let len = head.length(max)?;
    let mut body = vec![0u8; len];
    r.read_exact(&mut body)
        .map_err(|e| Error::Closed(format!("the input ended inside a body: {e}")))?;
    Ok(Some(Frame {
        headers: head.headers,
        body,
    }))
}

/// The header block for a body of LEN bytes, with EXTRA headers first.
pub fn head(len: usize, extra: &[(&str, &str)]) -> Vec<u8> {
    let mut out = String::new();
    for (k, v) in extra {
        out.push_str(&format!("{k}: {v}\r\n"));
    }
    out.push_str(&format!("Content-Length: {len}\r\n\r\n"));
    out.into_bytes()
}

/// BODY as one frame (with EXTRA headers) on W, flushed.
pub async fn write<W: AsyncWrite + Unpin>(
    w: &mut W,
    extra: &[(&str, &str)],
    body: &[u8],
) -> io::Result<()> {
    w.write_all(&head(body.len(), extra)).await?;
    w.write_all(body).await?;
    w.flush().await
}

/// [`write`] on a blocking writer.
pub fn write_blocking<W: Write>(w: &mut W, extra: &[(&str, &str)], body: &[u8]) -> io::Result<()> {
    w.write_all(&head(body.len(), extra))?;
    w.write_all(body)?;
    w.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_is_written_and_read_back_with_its_headers() {
        let mut out = Vec::new();
        write_blocking(&mut out, &[("Drgnx-Conn", "7")], b"{}").unwrap();
        assert_eq!(out, b"Drgnx-Conn: 7\r\nContent-Length: 2\r\n\r\n{}");
        let f = read_blocking(&mut &out[..], 10).unwrap().unwrap();
        assert_eq!(f.body, b"{}");
        assert_eq!(f.headers["drgnx-conn"], "7");
        assert_eq!(read_blocking(&mut &b""[..], 10), Ok(None));
    }

    #[test]
    fn a_bad_cut_or_oversized_frame_is_an_error_before_its_body() {
        let r = |b: &[u8]| read_blocking(&mut &b[..], 10);
        assert_eq!(r(b"Content-Length: 11\r\n\r\n"), Err(Error::TooLarge(11)));
        assert!(matches!(r(b"X: 1\r\n\r\n{}"), Err(Error::Bad(_))));
        assert!(matches!(
            r(b"Content-Length: x\r\n\r\n"),
            Err(Error::Bad(_))
        ));
        assert!(matches!(
            r(b"Content-Length: 4\r\n\r\nno"),
            Err(Error::Closed(_))
        ));
        assert!(matches!(r(b"Content-Len"), Err(Error::Closed(_))));
        // a blank line before any header is skipped
        assert_eq!(
            r(b"\r\nContent-Length: 1\r\n\r\nx").unwrap().unwrap().body,
            b"x"
        );
    }
}
