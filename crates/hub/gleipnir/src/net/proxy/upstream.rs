//! A proxy of the user's network that this proxy goes through (a company proxy), for every target that its `no_proxy`
//! does not name. Only this process speaks to it: a sandbox sees only our own proxy, so the user's name and password for
//! it never leave this process, and no error or log holds them.

use std::fmt;
use std::net::IpAddr;

use base64::Engine as _;
use hulda::Secret;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::net::host::{Host, Target, parse_target};

/// The port of a proxy address that names none (curl's).
const DEFAULT_PORT: u16 = 1080;

/// The user's proxy.
#[derive(Debug, Clone)]
pub struct Upstream {
    /// Where it listens. It may be a private address: the user named it.
    pub at: Target,
    /// The `Proxy-Authorization` value.
    authorization: Option<Secret<String>>,
    no_proxy: Vec<NoProxy>,
}

/// Why the user's proxy gave no tunnel. No part of its address is in any of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpstreamFailure {
    /// It could not be resolved or connected to.
    Unreachable,
    /// It closed, or its connection broke, before it answered.
    NoAnswer,
    /// The wait for it ended. It may still answer.
    TimedOut,
    /// 407: it wants a user name and a password, or refuses the ones it got.
    NeedsCredentials,
    /// Any other status but 200.
    Refused(u16),
    /// Its answer was no HTTP answer, or longer than the limit of a head.
    BadAnswer,
}

impl fmt::Display for UpstreamFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            UpstreamFailure::Unreachable => f.write_str("the proxy could not be reached"),
            UpstreamFailure::NoAnswer => f.write_str("the proxy gave no answer"),
            UpstreamFailure::TimedOut => f.write_str("gave up waiting for the proxy's answer"),
            UpstreamFailure::NeedsCredentials => {
                f.write_str("the proxy wants a user name and a password")
            }
            UpstreamFailure::Refused(status) => write!(f, "the proxy refused ({status})"),
            UpstreamFailure::BadAnswer => f.write_str("the proxy's answer could not be read"),
        }
    }
}

/// One entry of `no_proxy`, with the port it is for (none: every port).
#[derive(Debug, Clone)]
enum NoProxy {
    All,
    /// A host or a domain: the name itself and every name under it.
    Name(String, Option<u16>),
    /// An address or a range of addresses, for a target that is an address.
    Range(IpAddr, u8, Option<u16>),
}

impl NoProxy {
    /// The entry of TEXT; `None` for one that does not read (a bad port, a bad range), which then counts for nothing.
    fn parse(text: &str) -> Option<NoProxy> {
        if text == "*" {
            return Some(NoProxy::All);
        }
        let (host, port) = if let Some(rest) = text.strip_prefix('[') {
            let (host, after) = rest.split_once(']')?;
            let port = match after.strip_prefix(':') {
                Some(port) => Some(port.parse().ok()?),
                None if after.is_empty() => None,
                None => return None,
            };
            (host, port)
        } else {
            match text.split_once(':') {
                // more than one colon: an IPv6 address with no port
                Some((_, rest)) if rest.contains(':') => (text, None),
                Some((host, port)) => (host, Some(port.parse().ok()?)),
                None => (text, None),
            }
        };
        let (base, bits) = match host.split_once('/') {
            Some((base, bits)) => (base, Some(bits.parse::<u8>().ok()?)),
            None => (host, None),
        };
        if let Ok(ip) = base.parse::<IpAddr>() {
            let all = if ip.is_ipv4() { 32 } else { 128 };
            let bits = bits.unwrap_or(all);
            return (bits <= all).then_some(NoProxy::Range(ip, bits, port));
        }
        if bits.is_some() {
            return None;
        }
        let name = host.trim_start_matches('*').trim_start_matches('.');
        (!name.is_empty()).then(|| NoProxy::Name(name.to_owned(), port))
    }

    fn covers(&self, target: &Target) -> bool {
        let at = |port: &Option<u16>| port.is_none_or(|p| p == target.port);
        match self {
            NoProxy::All => true,
            NoProxy::Name(name, port) => match &target.host {
                Host::Name(host) => {
                    at(port) && (host == name || host.ends_with(&format!(".{name}")))
                }
                _ => false,
            },
            NoProxy::Range(base, bits, port) => {
                let ip = match &target.host {
                    Host::Name(_) => return false,
                    Host::V4(a) => IpAddr::V4(*a),
                    Host::V6(a) => IpAddr::V6(*a),
                };
                at(port) && same_prefix(*base, ip, *bits)
            }
        }
    }
}

/// Whether A and B, of one family, share their first BITS bits.
fn same_prefix(a: IpAddr, b: IpAddr, bits: u8) -> bool {
    let ((a, b), all) = match (a, b) {
        (IpAddr::V4(a), IpAddr::V4(b)) => {
            ((u128::from(u32::from(a)), u128::from(u32::from(b))), 32)
        }
        (IpAddr::V6(a), IpAddr::V6(b)) => ((u128::from(a), u128::from(b)), 128),
        _ => return false,
    };
    (a ^ b).checked_shr(all - u32::from(bits)).unwrap_or(0) == 0
}

impl Upstream {
    /// The proxy of URL (`http://USER:PASSWORD@HOST:PORT`, the scheme and the port optional, as `http_proxy` gives
    /// them) with the entries of NO_PROXY. The reason of a refusal never holds any part of URL.
    pub fn parse(url: &str, no_proxy: &str) -> villa::Result<Upstream> {
        let rest = match url.split_once("://") {
            Some(("http", rest)) => rest,
            Some(_) => return Err(villa::Error::invalid("only an http proxy is supported")),
            None => url,
        };
        // a `/` in a password would end the address there and print what is before it as a host
        let (rest, after) = rest.split_once('/').unwrap_or((rest, ""));
        if after.contains('@') {
            return Err(villa::Error::invalid(
                "a `/` in the proxy's user name or password is written `%2F`",
            ));
        }
        let (user, host) = match rest.rsplit_once('@') {
            Some((user, host)) => (Some(user), host),
            None => (None, rest),
        };
        let has_port = match host.rsplit_once(':') {
            Some((_, port)) => !host.ends_with(']') && !port.is_empty(),
            None => false,
        };
        let host = if has_port {
            host.to_owned()
        } else {
            format!("{}:{DEFAULT_PORT}", host.trim_end_matches(':'))
        };
        let at = parse_target(&host)
            .map_err(|_| villa::Error::invalid("the proxy's address is not a host and a port"))?;
        let authorization = user.map(|user| {
            let mut plain = percent_decoded(user);
            if !plain.contains(&b':') {
                plain.push(b':');
            }
            let coded = base64::engine::general_purpose::STANDARD.encode(plain);
            Secret::new(format!("Basic {coded}"))
        });
        Ok(Upstream {
            at,
            authorization,
            no_proxy: no_proxy
                .split(|c: char| c == ',' || c.is_ascii_whitespace())
                .filter(|e| !e.is_empty())
                .filter_map(|e| NoProxy::parse(&e.to_ascii_lowercase()))
                .collect(),
        })
    }

    /// Whether `no_proxy` sends TARGET direct: `*`, a host or a domain (`.corp` or `corp`), an address or a range
    /// (`10.0.0.0/8`), each with an optional port.
    pub(super) fn bypasses(&self, target: &Target) -> bool {
        self.no_proxy.iter().any(|entry| entry.covers(target))
    }

    /// Asks the proxy on STREAM for a tunnel to TARGET. Gives the bytes that came after its answer. A head over
    /// MAX_HEAD bytes and any status but 200 (a redirect too) are failures.
    pub(super) async fn tunnel(
        &self,
        stream: &mut (impl AsyncRead + AsyncWrite + Unpin),
        target: &Target,
        max_head: usize,
    ) -> Result<Vec<u8>, UpstreamFailure> {
        let mut head = format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n");
        if let Some(a) = &self.authorization {
            head.push_str("Proxy-Authorization: ");
            head.push_str(a.expose());
            head.push_str("\r\n");
        }
        head.push_str("\r\n");
        stream
            .write_all(head.as_bytes())
            .await
            .map_err(|_| UpstreamFailure::NoAnswer)?;
        let mut answer = Vec::new();
        let mut buf = [0u8; 1024];
        loop {
            let n = match stream.read(&mut buf).await {
                Ok(0) | Err(_) => return Err(UpstreamFailure::NoAnswer),
                Ok(n) => n,
            };
            answer.extend_from_slice(&buf[..n]);
            let end = answer.windows(4).position(|w| w == b"\r\n\r\n");
            if end.unwrap_or(answer.len()) > max_head {
                return Err(UpstreamFailure::BadAnswer);
            }
            let Some(end) = end else { continue };
            // only the three digits of the status are taken from what the proxy said
            let status = answer[..end]
                .split(|c| c.is_ascii_whitespace())
                .nth(1)
                .filter(|s| s.len() == 3 && s.iter().all(u8::is_ascii_digit))
                .and_then(|s| std::str::from_utf8(s).ok())
                .and_then(|s| s.parse::<u16>().ok())
                .ok_or(UpstreamFailure::BadAnswer)?;
            return match status {
                200 => Ok(answer.split_off(end + 4)),
                407 => Err(UpstreamFailure::NeedsCredentials),
                other => Err(UpstreamFailure::Refused(other)),
            };
        }
    }
}

/// TEXT with each `%XX` as its byte; anything else as it is.
fn percent_decoded(text: &str) -> Vec<u8> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let coded = (bytes[i] == b'%')
            .then(|| bytes.get(i + 1..i + 3))
            .flatten()
            .and_then(|h| std::str::from_utf8(h).ok())
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        match coded {
            Some(b) => {
                out.push(b);
                i += 3;
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    out
}
