//! `host:port` targets in strict ASCII, and which addresses count as public (Task 10).
//!
//! There is no `idna` stack: a name is ASCII LDH (A-labels allowed) and an address is a plain literal. Everything else
//! is refused, so no target that a resolver or another parser could read differently gets through (`127.1`,
//! `0x7f.0.0.1`, a NUL, a U-label).

use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// The host of a [`Target`], in its normal form: a name in lower case without a trailing dot, or an address.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Host {
    Name(String),
    V4(Ipv4Addr),
    V6(Ipv6Addr),
}

/// A `host:port` the proxy compares and connects to. `Display` is the normal form (`[v6]:port` for IPv6).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Target {
    pub host: Host,
    pub port: u16,
}

impl fmt::Display for Target {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.host {
            Host::Name(n) => write!(f, "{n}:{}", self.port),
            Host::V4(a) => write!(f, "{a}:{}", self.port),
            Host::V6(a) => write!(f, "[{a}]:{}", self.port),
        }
    }
}

/// Why [`parse_target`] refused a string.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetError {
    /// A NUL, a space, a control character or a byte outside ASCII.
    NotAscii,
    /// A `*` anywhere: entries and requests are exact.
    Wildcard,
    /// No `:PORT`, or a port that is 0, over 65535, not decimal or written with a leading zero.
    BadPort,
    /// A name that is not ASCII LDH: `_`, an empty or over-long label, a hyphen at a label's edge, a last label that
    /// does not start with a letter, over 253 characters.
    BadName,
    /// An address in a form other than four decimal octets, or an IPv6 address outside brackets or with a zone.
    BadAddress,
}

impl fmt::Display for TargetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            TargetError::NotAscii => "not printable ASCII",
            TargetError::Wildcard => "a wildcard",
            TargetError::BadPort => "no port, or not a port in 1-65535",
            TargetError::BadName => "not an ASCII host name",
            TargetError::BadAddress => "not an address in its plain form",
        })
    }
}

impl std::error::Error for TargetError {}

/// `s` as a [`Target`]: `NAME:PORT`, `A.B.C.D:PORT` or `[V6]:PORT`.
pub fn parse_target(s: &str) -> Result<Target, TargetError> {
    if s.bytes().any(|c| !(0x21..=0x7e).contains(&c)) {
        return Err(TargetError::NotAscii);
    }
    if s.contains('*') {
        return Err(TargetError::Wildcard);
    }
    let (host, port) = if let Some(rest) = s.strip_prefix('[') {
        let (inner, after) = rest.split_once(']').ok_or(TargetError::BadAddress)?;
        let port = after.strip_prefix(':').ok_or(TargetError::BadPort)?;
        (Host::V6(parse_v6(inner)?), port)
    } else {
        let (host, port) = s.rsplit_once(':').ok_or(TargetError::BadPort)?;
        if host.contains([':', '[', ']']) {
            return Err(TargetError::BadAddress);
        }
        (parse_host(host)?, port)
    };
    Ok(Target {
        host,
        port: parse_port(port)?,
    })
}

/// A port in decimal, 1-65535, with no sign and no leading zero.
fn parse_port(s: &str) -> Result<u16, TargetError> {
    let plain =
        (1..=5).contains(&s.len()) && s.bytes().all(|c| c.is_ascii_digit()) && !s.starts_with('0');
    match s.parse::<u16>() {
        Ok(p) if plain => Ok(p),
        _ => Err(TargetError::BadPort),
    }
}

/// An IPv6 address as written inside brackets: hex digits, colons and an embedded dotted IPv4 tail; no zone.
fn parse_v6(s: &str) -> Result<Ipv6Addr, TargetError> {
    if s.len() > 45
        || !s
            .bytes()
            .all(|c| c.is_ascii_hexdigit() || c == b':' || c == b'.')
    {
        return Err(TargetError::BadAddress);
    }
    s.parse().map_err(|_| TargetError::BadAddress)
}

/// A host outside brackets: digits and dots only make an IPv4 address (or nothing); anything else is a name.
fn parse_host(s: &str) -> Result<Host, TargetError> {
    if !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit() || c == b'.') {
        return parse_v4(s).map(Host::V4).ok_or(TargetError::BadAddress);
    }
    parse_name(s).map(Host::Name)
}

/// Exactly four decimal octets, each 0-255 without a leading zero: no `127.1`, `2130706433` or `010.0.0.1`.
fn parse_v4(s: &str) -> Option<Ipv4Addr> {
    let mut octets = [0u8; 4];
    let mut parts = s.split('.');
    for o in &mut octets {
        let p = parts.next()?;
        if p.is_empty() || p.len() > 3 || (p.len() > 1 && p.starts_with('0')) {
            return None;
        }
        *o = p.parse().ok()?;
    }
    parts.next().is_none().then_some(Ipv4Addr::from(octets))
}

/// An ASCII LDH name in lower case, one trailing dot dropped: labels of 1-63 letters, digits and inner hyphens
/// (A-labels are such labels), at most 253 in all, the last label starting with a letter so that no name reads as an
/// address.
fn parse_name(s: &str) -> Result<String, TargetError> {
    let name = s.strip_suffix('.').unwrap_or(s).to_ascii_lowercase();
    if name.is_empty() || name.len() > 253 {
        return Err(TargetError::BadName);
    }
    let label_ok = |l: &str| {
        (1..=63).contains(&l.len())
            && l.bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
            && !l.starts_with('-')
            && !l.ends_with('-')
    };
    let last = name.rsplit('.').next().unwrap_or_default();
    if name.split('.').all(label_ok) && last.starts_with(|c: char| c.is_ascii_lowercase()) {
        Ok(name)
    } else {
        Err(TargetError::BadName)
    }
}

/// Names that reach a cloud's metadata service (the design's list; the agent browser's `METADATA_NEVER` replaces it
/// once both are on one line).
pub const METADATA_NAMES: &[&str] = &["metadata.google.internal"];
/// The metadata services' addresses.
pub const METADATA_ADDRS: &[&str] = &["169.254.169.254", "fd00:ec2::254"];

/// One entry of a job's allow-list: an exact target, or `*.SUFFIX:PORT` (a name that ends in `.SUFFIX`, at any depth).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum AllowEntry {
    Exact(Target),
    /// `suffix` is in lower case, with no leading dot and no trailing dot.
    Suffix {
        suffix: String,
        port: u16,
    },
}

/// `entry` as an allow-list entry, by the one rule set for every allow path.
///
/// - `NAME:PORT`, `A.B.C.D:PORT` and `[V6]:PORT` are exact. A metadata name or address, and an address that is not
///   public, are refused.
/// - `*.SUFFIX:PORT` is a suffix: at least two labels (`*.com` is refused), one `*` at the start, no address. A suffix
///   that covers a metadata name, or is a public suffix of [`PUBLIC_SUFFIXES`], is refused.
pub fn parse_allow(entry: &str) -> villa::Result<AllowEntry> {
    if entry.starts_with('*') {
        return parse_suffix(entry);
    }
    let t = parse_target(entry).map_err(|e| villa::Error::invalid(format!("{entry:?}: {e}")))?;
    let never = match &t.host {
        Host::Name(n) => METADATA_NAMES.contains(&n.as_str()),
        Host::V4(a) => {
            !is_public(IpAddr::V4(*a)) || METADATA_ADDRS.contains(&a.to_string().as_str())
        }
        Host::V6(a) => {
            !is_public(IpAddr::V6(*a)) || METADATA_ADDRS.contains(&a.to_string().as_str())
        }
    };
    if never {
        return Err(villa::Error::refused(format!(
            "{entry:?}: a metadata service or an address that isn't public is never reached"
        )));
    }
    Ok(AllowEntry::Exact(t))
}

fn parse_suffix(entry: &str) -> villa::Result<AllowEntry> {
    let bad = |why: &str| villa::Error::invalid(format!("{entry:?}: {why}"));
    let rest = entry
        .strip_prefix("*.")
        .ok_or_else(|| bad("a suffix entry is `*.SUFFIX:PORT`"))?;
    if rest.contains('*') {
        return Err(bad("one `*` only, at the start"));
    }
    let (name, port) = rest
        .rsplit_once(':')
        .ok_or_else(|| bad("no port, `*.SUFFIX:PORT`"))?;
    let port = parse_port(port).map_err(|e| bad(&e.to_string()))?;
    if name.contains([':', '[', ']']) {
        return Err(bad("a suffix is a name, never an address"));
    }
    let suffix = parse_name(name).map_err(|e| bad(&e.to_string()))?;
    if suffix.split('.').count() < 2 {
        return Err(bad(
            "a suffix needs two labels at least (`*.com` covers the world)",
        ));
    }
    if METADATA_NAMES
        .iter()
        .any(|m| *m == suffix || m.ends_with(&format!(".{suffix}")))
    {
        return Err(villa::Error::refused(format!(
            "{entry:?}: this suffix covers a metadata service, which is never reached"
        )));
    }
    if PUBLIC_SUFFIXES.contains(&suffix.as_str()) {
        return Err(villa::Error::refused(format!(
            "{entry:?}: {suffix} is a public suffix: it covers names of other owners"
        )));
    }
    Ok(AllowEntry::Suffix { suffix, port })
}

/// Public suffixes under which unrelated owners register names (a built-in subset of the public suffix list: the
/// multi-label registries and the hosting domains that hand out names). A suffix entry equal to one is refused.
pub const PUBLIC_SUFFIXES: &[&str] = &[
    "co.uk",
    "org.uk",
    "ac.uk",
    "gov.uk",
    "me.uk",
    "ltd.uk",
    "plc.uk",
    "net.uk",
    "sch.uk",
    "com.au",
    "net.au",
    "org.au",
    "edu.au",
    "gov.au",
    "co.nz",
    "org.nz",
    "net.nz",
    "co.jp",
    "or.jp",
    "ne.jp",
    "ac.jp",
    "co.kr",
    "or.kr",
    "co.in",
    "net.in",
    "org.in",
    "co.za",
    "org.za",
    "com.br",
    "net.br",
    "org.br",
    "com.cn",
    "net.cn",
    "org.cn",
    "com.mx",
    "org.mx",
    "com.tr",
    "com.tw",
    "com.hk",
    "com.sg",
    "com.ar",
    "com.co",
    "co.il",
    "co.id",
    "co.th",
    "com.ua",
    "github.io",
    "gitlab.io",
    "githubusercontent.com",
    "herokuapp.com",
    "appspot.com",
    "cloudfront.net",
    "amazonaws.com",
    "s3.amazonaws.com",
    "compute.amazonaws.com",
    "compute-1.amazonaws.com",
    "elb.amazonaws.com",
    "execute-api.amazonaws.com",
    "blogspot.com",
    "azurewebsites.net",
    "azureedge.net",
    "cloudapp.azure.com",
    "web.app",
    "firebaseapp.com",
    "pages.dev",
    "workers.dev",
    "netlify.app",
    "vercel.app",
    "fly.dev",
    "onrender.com",
    "repl.co",
    "glitch.me",
    "ngrok.io",
    "trycloudflare.com",
    "myshopify.com",
    "wordpress.com",
    "weebly.com",
    "wixsite.com",
    "bitbucket.io",
    "surge.sh",
    "now.sh",
    "readthedocs.io",
    "r2.dev",
];

impl AllowEntry {
    /// Whether this entry lets `t` through: an exact one the same target; a suffix a name that ends in `.SUFFIX` (a dot
    /// boundary, never the suffix alone, never an address) on its port.
    pub fn matches(&self, t: &Target) -> bool {
        match self {
            AllowEntry::Exact(e) => e == t,
            AllowEntry::Suffix { suffix, port } => match &t.host {
                Host::Name(n) => t.port == *port && name_under(n, suffix),
                Host::V4(_) | Host::V6(_) => false,
            },
        }
    }

    /// Whether this entry (a list's) covers every name `other` (a job's) lets through: an exact one an equal exact one;
    /// a suffix an exact name under it, an equal suffix and a narrower one (on its port).
    pub fn covers(&self, other: &AllowEntry) -> bool {
        match (self, other) {
            (AllowEntry::Exact(a), AllowEntry::Exact(b)) => a == b,
            (AllowEntry::Suffix { .. }, AllowEntry::Exact(t)) => self.matches(t),
            (
                AllowEntry::Suffix { suffix: s, port: p },
                AllowEntry::Suffix { suffix: o, port: q },
            ) => p == q && (s == o || name_under(o, s)),
            (AllowEntry::Exact(_), AllowEntry::Suffix { .. }) => false,
        }
    }

    /// The text that is stored and compared: lower case, no trailing dot.
    pub fn normal(&self) -> String {
        match self {
            AllowEntry::Exact(t) => t.to_string(),
            AllowEntry::Suffix { suffix, port } => format!("*.{suffix}:{port}"),
        }
    }
}

/// Whether the name `n` (normal form) is a name under `suffix`: it ends in `.suffix`.
pub fn name_under(n: &str, suffix: &str) -> bool {
    n.len() > suffix.len() + 1
        && n.ends_with(suffix)
        && n.as_bytes()[n.len() - suffix.len() - 1] == b'.'
}

/// A warning for a suffix of fewer than three labels, which covers a whole organisation's names.
pub fn suffix_warning(e: &AllowEntry) -> Option<String> {
    match e {
        AllowEntry::Suffix { suffix, .. } if suffix.split('.').count() < 3 => Some(format!(
            "{}: this suffix covers every name of {suffix}'s owner; list the hosts or a longer suffix if you can",
            e.normal()
        )),
        _ => None,
    }
}

/// Whether `ip` is a public address: not private, shared, loopback, link-local, documentation, benchmarking,
/// multicast or reserved. An IPv6 address that carries an IPv4 one (mapped, IPv4-compatible, NAT64, 6to4) is judged
/// by the IPv4 address inside it.
pub fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(a) => public_v4(a),
        IpAddr::V6(a) => public_v6(a),
    }
}

fn public_v4(a: Ipv4Addr) -> bool {
    let [a0, a1, a2, _] = a.octets();
    let not_public = a0 == 0 // this network
        || a0 == 10 // private
        || (a0 == 100 && (64..=127).contains(&a1)) // shared (CGNAT)
        || a0 == 127 // loopback
        || (a0 == 169 && a1 == 254) // link-local, the cloud metadata address
        || (a0 == 172 && (16..=31).contains(&a1)) // private
        || (a0 == 192 && a1 == 0 && a2 == 0) // IETF protocol assignments
        || (a0 == 192 && a1 == 0 && a2 == 2) // documentation
        || (a0 == 192 && a1 == 168) // private
        || (a0 == 198 && (a1 == 18 || a1 == 19)) // benchmarking
        || (a0 == 198 && a1 == 51 && a2 == 100) // documentation
        || (a0 == 203 && a1 == 0 && a2 == 113) // documentation
        || a0 >= 224; // multicast, reserved, broadcast
    !not_public
}

fn public_v6(a: Ipv6Addr) -> bool {
    let w = a.segments();
    let inner = |hi: u16, lo: u16| Ipv4Addr::from((u32::from(hi) << 16) | u32::from(lo));
    if a.is_unspecified() || a.is_loopback() {
        return false;
    }
    // ::ffff:0:0/96 (mapped) and ::/96 (IPv4-compatible)
    if w[..5] == [0; 5] && (w[5] == 0xffff || w[5] == 0) {
        return public_v4(inner(w[6], w[7]));
    }
    // 64:ff9b::/96 (NAT64)
    if w[0] == 0x64 && w[1] == 0xff9b && w[2..6] == [0; 4] {
        return public_v4(inner(w[6], w[7]));
    }
    // 2002::/16 (6to4): the IPv4 address is the next 32 bits
    if w[0] == 0x2002 {
        return public_v4(inner(w[1], w[2]));
    }
    let not_public = (w[0] & 0xe000) != 0x2000 // only 2000::/3 is global unicast: the rest is unrouted or reserved (GL-T10-4)
        || (w[0] & 0xfe00) == 0xfc00 // fc00::/7 unique local
        || (w[0] & 0xffc0) == 0xfe80 // fe80::/10 link-local
        || (w[0] & 0xffc0) == 0xfec0 // fec0::/10 site-local
        || (w[0] & 0xff00) == 0xff00 // ff00::/8 multicast
        || (w[0] == 0x2001 && w[1] == 0xdb8) // documentation
        || (w[0] == 0x2001 && w[1] == 0) // Teredo
        || (w[0] == 0x64 && w[1] == 0xff9b && w[2] == 1) // 64:ff9b:1::/48 local NAT64
        || (w[0] == 0x100 && w[1..4] == [0; 3]); // 100::/64 discard
    !not_public
}

/// An address as the web policy judges it: plain, or an IPv6 address that carries an IPv4 one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Embedded {
    /// IPv4, or IPv6 that carries no IPv4 address (`::` and `::1` among them).
    Plain(IpAddr),
    /// `outer` carries `v4`: IPv4-mapped `::ffff:0:0/96`, IPv4-compatible `::/96`, NAT64 `64:ff9b::/96` and
    /// `64:ff9b:1::/48` (the last 32 bits), 6to4 `2002::/16` (the 32 bits after the prefix) or Teredo `2001::/32`
    /// (the client's address, the last 32 bits inverted).
    Wrapped { outer: Ipv6Addr, v4: Ipv4Addr },
}

/// `ip` with the IPv4 address it carries, if it carries one.
pub fn unwrap_embedded(ip: IpAddr) -> Embedded {
    let IpAddr::V6(a) = ip else {
        return Embedded::Plain(ip);
    };
    let w = a.segments();
    let v4 = |hi: u16, lo: u16| Ipv4Addr::from((u32::from(hi) << 16) | u32::from(lo));
    let inner = if a.is_unspecified() || a.is_loopback() {
        None
    } else if w[..5] == [0; 5] && (w[5] == 0xffff || w[5] == 0) {
        // mapped, compatible
        Some(v4(w[6], w[7]))
    } else if w[0] == 0x64 && w[1] == 0xff9b && (w[2..6] == [0; 4] || w[2] == 1) {
        // NAT64, the well-known and the local-use prefix
        Some(v4(w[6], w[7]))
    } else if w[0] == 0x2002 {
        Some(v4(w[1], w[2]))
    } else if w[0] == 0x2001 && w[1] == 0 {
        Some(v4(!w[6], !w[7]))
    } else {
        None
    };
    match inner {
        Some(v4) => Embedded::Wrapped { outer: a, v4 },
        None => Embedded::Plain(ip),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unwrap_embedded_table() {
        let wrapped = [
            ("::ffff:192.168.1.20", "192.168.1.20"),
            ("::ffff:7f00:1", "127.0.0.1"),
            ("::10.1.2.3", "10.1.2.3"),
            ("::0.0.0.2", "0.0.0.2"),
            ("64:ff9b::a9fe:a9fe", "169.254.169.254"),
            ("64:ff9b:1::c0a8:114", "192.168.1.20"),
            ("64:ff9b:1:ffff::7f00:1", "127.0.0.1"),
            ("2002:a83f:8110::", "168.63.129.16"),
            ("2002:c0a8:101:1::1", "192.168.1.1"),
            // Teredo: server 65.54.227.120, client 192.0.2.45 stored inverted (RFC 4380's example)
            ("2001:0:4136:e378:8000:63bf:3fff:fdd2", "192.0.2.45"),
        ];
        for (outer, inner) in wrapped {
            assert_eq!(
                unwrap_embedded(v6(outer)),
                Embedded::Wrapped {
                    outer: outer.parse().unwrap(),
                    v4: inner.parse().unwrap()
                },
                "{outer}"
            );
        }
        for plain in [
            "::",
            "::1",
            "fe80::1",
            "fd00:ec2::254",
            "2606:4700::1111",
            "64:ff9b:2::1",
            "2001:db8::1",
            "2001:1::1",
            "2003::1",
        ] {
            assert_eq!(
                unwrap_embedded(v6(plain)),
                Embedded::Plain(v6(plain)),
                "{plain}"
            );
        }
        assert_eq!(
            unwrap_embedded(v4("10.0.0.1")),
            Embedded::Plain(v4("10.0.0.1"))
        );
    }

    fn name(n: &str, port: u16) -> Target {
        Target {
            host: Host::Name(n.to_owned()),
            port,
        }
    }

    #[test]
    fn names_table() {
        let l63 = "a".repeat(63);
        let l64 = "a".repeat(64);
        // 4 labels of 61 + 4 dots + "abcde" (5) = 253; one longer is 254
        let n253 = format!("{0}.{0}.{0}.{0}.abcde", "a".repeat(61));
        let n254 = format!("{0}.{0}.{0}.{0}.abcdef", "a".repeat(61));
        assert_eq!(n253.len(), 253);
        assert_eq!(n254.len(), 254);
        let ok: Vec<(String, Target, &str)> = vec![
            (
                "Example.COM:443".into(),
                name("example.com", 443),
                "example.com:443",
            ),
            (
                "example.com.:443".into(),
                name("example.com", 443),
                "example.com:443",
            ),
            (
                "xn--bcher-kva.de:443".into(),
                name("xn--bcher-kva.de", 443),
                "xn--bcher-kva.de:443",
            ),
            ("a-b.c:1".into(), name("a-b.c", 1), "a-b.c:1"),
            (
                "localhost:65535".into(),
                name("localhost", 65535),
                "localhost:65535",
            ),
            ("9a.b2:80".into(), name("9a.b2", 80), "9a.b2:80"),
            (format!("{l63}.com:80"), name(&format!("{l63}.com"), 80), ""),
            (format!("{n253}:80"), name(&n253, 80), ""),
            (format!("{n253}.:80"), name(&n253, 80), ""),
            (
                "1.2.3.4:80".into(),
                Target {
                    host: Host::V4(Ipv4Addr::new(1, 2, 3, 4)),
                    port: 80,
                },
                "1.2.3.4:80",
            ),
            (
                "0.0.0.0:1".into(),
                Target {
                    host: Host::V4(Ipv4Addr::UNSPECIFIED),
                    port: 1,
                },
                "0.0.0.0:1",
            ),
            (
                "[2001:DB8::1]:443".into(),
                Target {
                    host: Host::V6("2001:db8::1".parse().unwrap()),
                    port: 443,
                },
                "[2001:db8::1]:443",
            ),
            (
                "[::ffff:7f00:1]:80".into(),
                Target {
                    host: Host::V6("::ffff:127.0.0.1".parse().unwrap()),
                    port: 80,
                },
                "[::ffff:127.0.0.1]:80",
            ),
            // the longest IPv6 text (45 characters) is still an address
            (
                "[0000:0000:0000:0000:0000:ffff:255.255.255.255]:80".into(),
                Target {
                    host: Host::V6("::ffff:255.255.255.255".parse().unwrap()),
                    port: 80,
                },
                "[::ffff:255.255.255.255]:80",
            ),
        ];
        for (input, want, shown) in ok {
            let got = parse_target(&input).unwrap_or_else(|e| panic!("{input:?}: {e}"));
            assert_eq!(got, want, "{input:?}");
            if !shown.is_empty() {
                assert_eq!(got.to_string(), shown, "{input:?}");
            }
            // the normal form parses back to itself
            assert_eq!(parse_target(&got.to_string()), Ok(got), "{input:?}");
        }

        use TargetError::*;
        let bad: Vec<(String, TargetError)> = vec![
            (format!("{l64}.com:80"), BadName),
            (format!("{n254}:80"), BadName),
            ("-a.com:1".into(), BadName),
            ("a-.com:1".into(), BadName),
            ("a..b:1".into(), BadName),
            (".a.com:1".into(), BadName),
            ("a.com..:1".into(), BadName),
            (":443".into(), BadName),
            ("foo_bar.com:443".into(), BadName),
            ("_dmarc.example.com:443".into(), BadName),
            ("example.123:80".into(), BadName),
            ("example.1a:80".into(), BadName),
            ("a%2e.com:80".into(), BadName),
            ("a/b.com:80".into(), BadName),
            ("user@example.com:80".into(), BadName),
            ("example.com".into(), BadPort),
            ("example.com:".into(), BadPort),
            ("example.com:0".into(), BadPort),
            ("example.com:00".into(), BadPort),
            ("example.com:0443".into(), BadPort),
            ("example.com:65536".into(), BadPort),
            ("example.com:999999".into(), BadPort),
            ("example.com:+443".into(), BadPort),
            ("example.com:-1".into(), BadPort),
            ("example.com:44a".into(), BadPort),
            ("[::1]".into(), BadPort),
            ("[::1]80".into(), BadPort),
            ("::1:80".into(), BadAddress),
            ("[::1:80".into(), BadAddress),
            ("::1]:80".into(), BadAddress),
            ("[example.com]:80".into(), BadAddress),
            ("[1.2.3.4]:80".into(), BadAddress),
            ("1.2.3.256:80".into(), BadAddress),
            ("1.2.3:80".into(), BadAddress),
            ("1.2.3.4.5:80".into(), BadAddress),
            ("1.2.3.4.:80".into(), BadAddress),
            ("a b.com:80".into(), NotAscii),
            ("a\tb.com:80".into(), NotAscii),
            ("a\u{7f}b.com:80".into(), NotAscii),
            ("".into(), BadPort),
            ("*:443".into(), Wildcard),
            ("*.example.com:443".into(), Wildcard),
            ("a.*.com:443".into(), Wildcard),
        ];
        for (input, want) in bad {
            assert_eq!(parse_target(&input), Err(want), "{input:?}");
        }
    }

    #[test]
    fn odd_literals_refused() {
        // Each is refused by the parser, or parses to an address that is not public: never a name a resolver could
        // read as an address, never a public one.
        let rows: &[(&str, Option<TargetError>)] = &[
            ("127.1:80", Some(TargetError::BadAddress)),
            ("2130706433:80", Some(TargetError::BadAddress)),
            ("0x7f.0.0.1:80", Some(TargetError::BadName)),
            ("0x7f000001:80", Some(TargetError::BadName)),
            ("010.0.0.1:80", Some(TargetError::BadAddress)),
            ("0177.0.0.1:80", Some(TargetError::BadAddress)),
            ("127.0.0.01:80", Some(TargetError::BadAddress)),
            ("[fe80::1%eth0]:80", Some(TargetError::BadAddress)),
            ("[fe80::1%25eth0]:80", Some(TargetError::BadAddress)),
            ("a\0b.com:443", Some(TargetError::NotAscii)),
            ("bücher.de:443", Some(TargetError::NotAscii)),
            ("*.example.com:443", Some(TargetError::Wildcard)),
            ("[::ffff:127.0.0.1]:80", None),
            ("[::ffff:7f00:1]:80", None),
            ("[::127.0.0.1]:80", None),
            ("[64:ff9b::a9fe:a9fe]:80", None),
            ("[64:ff9b::169.254.169.254]:80", None),
            ("[2002:a9fe:a9fe::]:80", None),
            ("[::]:80", None),
            ("[::1]:80", None),
            ("169.254.169.254:80", None),
            ("0.0.0.0:80", None),
            ("127.0.0.1:80", None),
        ];
        for (input, err) in rows {
            match (parse_target(input), err) {
                (Err(got), Some(want)) => assert_eq!(got, *want, "{input:?}"),
                (Ok(t), None) => {
                    let ip = match t.host {
                        Host::V4(a) => IpAddr::V4(a),
                        Host::V6(a) => IpAddr::V6(a),
                        Host::Name(n) => panic!("{input:?} parsed as the name {n:?}"),
                    };
                    assert!(!is_public(ip), "{input:?} counted as public");
                }
                (got, want) => panic!("{input:?}: got {got:?}, want {want:?}"),
            }
        }
    }

    fn v4(s: &str) -> IpAddr {
        IpAddr::V4(s.parse().unwrap())
    }
    fn v6(s: &str) -> IpAddr {
        IpAddr::V6(s.parse().unwrap())
    }

    #[test]
    fn ranges_table() {
        // Each range: its first and last address are not public, the addresses just outside it are.
        let not_public = [
            "0.0.0.0",
            "0.255.255.255",
            "10.0.0.0",
            "10.255.255.255",
            "100.64.0.0",
            "100.127.255.255",
            "127.0.0.1",
            "127.255.255.255",
            "169.254.0.0",
            "169.254.169.254",
            "169.254.255.255",
            "172.16.0.0",
            "172.31.255.255",
            "192.0.0.0",
            "192.0.0.255",
            "192.0.2.0",
            "192.0.2.255",
            "192.168.0.0",
            "192.168.255.255",
            "198.18.0.0",
            "198.19.255.255",
            "198.51.100.0",
            "198.51.100.255",
            "203.0.113.0",
            "203.0.113.255",
            "224.0.0.0",
            "239.255.255.255",
            "240.0.0.0",
            "255.255.255.254",
            "255.255.255.255",
        ];
        for a in not_public {
            assert!(!is_public(v4(a)), "{a} counted as public");
        }
        let public = [
            "1.0.0.0",
            "9.255.255.255",
            "11.0.0.0",
            "100.63.255.255",
            "100.128.0.0",
            "126.255.255.255",
            "128.0.0.0",
            "169.253.255.255",
            "169.255.0.0",
            "172.15.255.255",
            "172.32.0.0",
            "192.0.1.0",
            "192.0.3.0",
            "192.167.255.255",
            "192.169.0.0",
            "198.17.255.255",
            "198.20.0.0",
            "198.51.99.255",
            "198.51.101.0",
            "203.0.112.255",
            "203.0.114.0",
            "223.255.255.255",
            "8.8.8.8",
        ];
        for a in public {
            assert!(is_public(v4(a)), "{a} counted as not public");
        }
        let not_public6 = [
            "::",
            "::1",
            "fc00::",
            "fdff:ffff:ffff:ffff:ffff:ffff:ffff:ffff",
            "fe80::1",
            "febf:ffff::",
            "fec0::1",
            "feff::1",
            "ff00::",
            "ff02::1",
            "2001:db8::1",
            "2001:db8:ffff::",
            "2001::1",
            "2001:0:ffff::1",
            "64:ff9b:1::1",
            "64:ff9b:1:ffff::1",
            "100::1",
            "100::ffff:ffff:ffff:ffff",
            // GL-T10-4: only 2000::/3 is global unicast; the rest is unrouted or reserved, listed or not
            "fbff::1",
            "fe00::1",
            "64:ff9b:2::1",
            "100:0:0:1::1",
            "4000::1",
            "8000::1",
            "c000::1",
            "e000::1",
            "1fff::1",
            "::ffff:0:808:808",
        ];
        for a in not_public6 {
            assert!(!is_public(v6(a)), "{a} counted as public");
        }
        let public6 = [
            "2606:4700::1111",
            "2001:4860:4860::8888",
            "2001:1::1",
            "2001:db9::1",
            "2a00:1450::1",
            "3fff::1",
        ];
        for a in public6 {
            assert!(is_public(v6(a)), "{a} counted as not public");
        }
    }

    #[test]
    fn errors_say_what_is_wrong() {
        use TargetError::*;
        let all = [NotAscii, Wildcard, BadPort, BadName, BadAddress];
        let said: std::collections::HashSet<String> = all.iter().map(|e| e.to_string()).collect();
        assert_eq!(
            said.len(),
            all.len(),
            "each error has its own text: {said:?}"
        );
        assert!(said.iter().all(|s| !s.is_empty()));
    }

    #[test]
    fn mapped_nat64_6to4_judged_by_v4() {
        let rows = [
            // IPv4-mapped ::ffff:0:0/96
            ("::ffff:127.0.0.1", false),
            ("::ffff:10.1.2.3", false),
            ("::ffff:169.254.169.254", false),
            ("::ffff:8.8.8.8", true),
            // IPv4-compatible ::/96
            ("::127.0.0.1", false),
            ("::192.168.1.1", false),
            ("::8.8.8.8", true),
            // NAT64 64:ff9b::/96
            ("64:ff9b::a9fe:a9fe", false),
            ("64:ff9b::7f00:1", false),
            ("64:ff9b::808:808", true),
            // 6to4 2002::/16: the IPv4 address is the next 32 bits
            ("2002:7f00:1::", false),
            ("2002:a9fe:a9fe::1", false),
            ("2002:c0a8:101::", false),
            ("2002:808:808::1", true),
        ];
        for (a, public) in rows {
            assert_eq!(is_public(v6(a)), public, "{a}");
        }
    }

    fn allow(s: &str) -> AllowEntry {
        match parse_allow(s) {
            Ok(e) => e,
            Err(why) => panic!("{s} was refused: {why}"),
        }
    }

    #[test]
    fn suffix_matches_names_as_the_proxy_reads_them() {
        let e = parse_allow("*.hf.co:443");
        assert!(e.is_ok(), "{e:?}");
        let e = allow("*.hf.co:443");
        for yes in [
            "x.hf.co:443",
            "a.b.hf.co:443",
            "CAS-Bridge.XetHub.HF.co.:443",
        ] {
            assert!(e.matches(&parse_target(yes).unwrap()), "{yes}");
        }
        for no in [
            "hf.co:443",
            "evilhf.co:443",
            "hf.co.evil.example:443",
            "x.hf.co:80",
            "1.2.3.4:443",
        ] {
            assert!(!e.matches(&parse_target(no).unwrap()), "{no}");
        }
        let exact = allow("hf.co:443");
        assert!(exact.matches(&parse_target("hf.co:443").unwrap()));
        assert!(!exact.matches(&parse_target("x.hf.co:443").unwrap()));
    }

    #[test]
    fn bad_suffix_entries_are_refused() {
        for bad in [
            "*",
            "*:443",
            "*.com:443",
            "*.co:443",
            "a.*.b:443",
            "**.x.y:443",
            "*.x.y",
            "*.x.y:0",
            "*.1.2.3.4:443",
            "*.-x.y:443",
            "*.x-.y:443",
        ] {
            assert!(parse_allow(bad).is_err(), "{bad} was read");
        }
        assert!(parse_allow("*.x.y:443").is_ok());
    }

    #[test]
    fn a_suffix_that_covers_a_metadata_name_is_refused() {
        for bad in ["*.google.internal:80", "*.metadata.google.internal:80"] {
            assert!(parse_allow(bad).is_err(), "{bad} was read");
        }
        assert!(parse_allow("metadata.google.internal:80").is_err());
        assert!(parse_allow("*.example.internal:80").is_ok());
    }

    #[test]
    fn a_public_suffix_is_refused() {
        for bad in ["*.co.uk:443", "*.github.io:443", "*.s3.amazonaws.com:443"] {
            assert!(parse_allow(bad).is_err(), "{bad} was read");
        }
        let two = allow("*.hf.co:443");
        assert!(suffix_warning(&two).is_some());
        let three = allow("*.cdn.hf.co:443");
        assert_eq!(suffix_warning(&three), None);
        assert_eq!(suffix_warning(&allow("hf.co:443")), None);
    }

    #[test]
    fn the_normal_form_is_lower_case_without_a_trailing_dot() {
        assert_eq!(allow("*.HF.co.:443").normal(), "*.hf.co:443");
        assert_eq!(allow("*.hf.co:443").normal(), "*.hf.co:443");
        assert_eq!(
            allow("Index.Crates.IO.:443").normal(),
            "index.crates.io:443"
        );
        assert_eq!(
            allow("[2606:4700:4700::1111]:443").normal(),
            "[2606:4700:4700::1111]:443"
        );
    }

    proptest::proptest! {
        #[test]
        fn suffix_match_is_a_dot_boundary(
            label in "[a-z][a-z0-9]{0,10}",
            s1 in "[a-z][a-z0-9]{0,10}",
            port in 1u16..,
        ) {
            // `example` is no public suffix, so every such entry is read
            let suffix = format!("{s1}.example");
            let e = parse_allow(&format!("*.{suffix}:{port}"));
            proptest::prop_assert!(e.is_ok(), "{e:?}");
            let e = e.unwrap();
            let at = |name: String| parse_target(&format!("{name}:{port}")).unwrap();
            let under = format!("{}.{}", label, suffix);
            let glued = format!("{}{}", label, suffix);
            proptest::prop_assert!(e.matches(&at(under)));
            proptest::prop_assert!(!e.matches(&at(suffix.clone())));
            proptest::prop_assert!(!e.matches(&at(glued)));
        }
    }
}
