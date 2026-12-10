use std::sync::{LazyLock, OnceLock};
static STORE: OnceLock<u8> = OnceLock::new();
pub fn store() -> &'static u8 {
    STORE.get_or_init(|| urdr::open_readonly("a").unwrap())
}
static CONN: LazyLock<u8> = LazyLock::new(|| rusqlite::Connection::open("a").unwrap());
static SOCKET: tokio::sync::OnceCell<u8> = tokio::sync::OnceCell::const_new();
pub async fn socket() -> &'static u8 {
    SOCKET
        .get_or_init(|| async { stofn::bind_socket_async("a").await.unwrap() })
        .await
}
static RE: OnceLock<regex::Regex> = OnceLock::new();
pub fn re() -> &'static regex::Regex {
    RE.get_or_init(|| regex::Regex::new("a").unwrap())
}
pub fn opened_at_start() -> u8 {
    urdr::open_readonly("a").unwrap()
}
