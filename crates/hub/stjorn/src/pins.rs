//! The names the provider proxy resolves to a fixed address (a session's proxy, a plugin's and the browser's).

use std::net::IpAddr;

/// Names the provider proxy resolves to a fixed address: those of `drgnx-sandbox-proxy-pinned-addresses` in VALUES;
/// a test build adds `DRGNX_TEST_PROXY_PINS` (`NAME=ADDR,…`), so a row can reach the mock LLM on loopback under a name.
pub fn pins(values: &hattr::RuntimeValues) -> Vec<(String, IpAddr)> {
    let out = values.sandbox_proxy_pins.clone();
    #[cfg(any(test, feature = "test-hooks"))]
    let out = {
        let mut out = out;
        if let Ok(v) = std::env::var("DRGNX_TEST_PROXY_PINS") {
            out.extend(
                v.split(',')
                    .filter_map(|p| p.split_once('='))
                    .filter_map(|(n, a)| Some((n.to_string(), a.parse().ok()?))),
            );
        }
        out
    };
    out
}
