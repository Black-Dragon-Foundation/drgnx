//! The control socket's clients (`client`): the commands ask it first, and the outside bridge asks it for its two local
//! tools. The hub's side of the socket is `vaka::control`.

pub mod client;
pub mod mcp;
