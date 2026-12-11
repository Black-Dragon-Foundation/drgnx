//! The control socket's clients (`client`): the commands ask it first, and the outside bridge asks it for its two local
//! tools. The hub's side of the socket stays in `ratatoskr::control`.

pub mod client;
pub mod mcp;
