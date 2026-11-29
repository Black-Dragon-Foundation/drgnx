pub fn frame(body: &[u8]) -> String {
    format!("Content-Length: {}\r\n\r\n", body.len())
}

pub fn with_a_header(body: &[u8]) -> String {
    format!("Drgnx-Conn: 1\r\nContent-Length: {}\r\n\r\n", body.len())
}

pub fn http_answer() -> &'static str {
    "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n"
}

pub fn http_header_block() -> &'static str {
    "Content-Length: 2\r\nConnection: close\r\n\r\n"
}
