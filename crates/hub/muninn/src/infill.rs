//! One request for text at a cursor to a model server on this machine (`complete/text`, docs/develop/hub.md, "AI text").
//! Dropping the future closes the connection, and the server stops its work.

use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

// fixed: the most bytes of an answer that are read
const ANSWER_MOST: u64 = 1 << 20;

/// A URL of a server on this machine, as its port and its path without the last `/`; none for any other URL, so that no
/// text of a question leaves the machine.
pub fn on_this_machine(url: &str) -> Option<(u16, String)> {
    let rest = url.strip_prefix("http://")?;
    let (host, path) = rest.find('/').map_or((rest, ""), |at| rest.split_at(at));
    let (name, port) = host.rsplit_once(':')?;
    let local = matches!(name, "127.0.0.1" | "localhost" | "[::1]");
    let port = port.parse().ok()?;
    local.then(|| (port, path.trim_end_matches('/').to_owned()))
}

/// BODY as a POST to PATH of the server on PORT of this machine: the answer's JSON.
pub async fn post(port: u16, path: &str, body: &Value) -> villa::Result<Value> {
    let body = body.to_string();
    let head = format!(
        "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let asked = async {
        let failed = |e: std::io::Error| format!("the model's server does not answer: {e}");
        let mut s = TcpStream::connect(("127.0.0.1", port))
            .await
            .map_err(failed)?;
        s.write_all(head.as_bytes()).await.map_err(failed)?;
        s.write_all(body.as_bytes()).await.map_err(failed)?;
        let mut raw = Vec::new();
        let mut most = s.take(ANSWER_MOST);
        most.read_to_end(&mut raw).await.map_err(failed)?;
        crate::embed::split_response(&raw)
    };
    let (status, body) = asked.await.map_err(villa::Error::unavailable)?;
    if status != 200 {
        return Err(villa::Error::unavailable(format!(
            "the model's server answered HTTP {status}"
        )));
    }
    serde_json::from_slice(&body).map_err(|e| villa::Error::invalid(e.to_string()))
}

#[cfg(test)]
mod tests {
    //! test-pattern: unit

    use super::*;

    #[test]
    fn only_a_server_of_this_machine_is_asked() {
        assert_eq!(
            on_this_machine("http://127.0.0.1:8012/v1/"),
            Some((8012, "/v1".to_owned()))
        );
        assert_eq!(
            on_this_machine("http://localhost:11434"),
            Some((11434, String::new()))
        );
        for url in [
            "https://127.0.0.1:1",
            "http://example.com:80",
            "http://127.0.0.1.example.com:80",
            "http://user@evil.test:80",
        ] {
            assert_eq!(on_this_machine(url), None, "{url}");
        }
    }
}
