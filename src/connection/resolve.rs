use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use tokio::net::lookup_host;
use tokio::time::timeout;

use super::CONNECT_TIMEOUT;
use crate::SyncError;

/// The addresses `host` resolves to that the crate may connect to: only public ones, unless
/// `allow_private` is set. The connection then goes to an address checked here, with the host
/// kept for TLS, so DNS rebinding can't swap one in between.
pub(super) async fn resolve(
    host: &str,
    port: u16,
    allow_private: bool,
) -> Result<Vec<SocketAddr>, SyncError> {
    let found: Vec<SocketAddr> = timeout(CONNECT_TIMEOUT, lookup_host((host, port)))
        .await
        .map_err(|_| SyncError::Unreachable(format!("Looking up `{host}` timed out.")))?
        .map_err(|error| SyncError::Unreachable(format!("`{host}` doesn't resolve: {error}")))?
        .collect();

    let allowed: Vec<SocketAddr> = found
        .iter()
        .copied()
        .filter(|address| allow_private || is_public(address.ip()))
        .collect();
    // Not the address: an app may show the error to whoever typed the host, and it would say
    // where an internal name points.
    if allowed.is_empty() && !found.is_empty() {
        return Err(SyncError::Refused(format!(
            "`{host}` resolves to a private or reserved address."
        )));
    }
    Ok(allowed)
}

/// Whether `ip` is on the public internet. IPv6 has to be global unicast (`2000::/3`), outside
/// documentation, 6to4 and the IETF's protocol assignments, or NAT64 (`64:ff9b::/96`) for a
/// public IPv4 address. That leaves out loopback, link-local, unique local, multicast and
/// IPv4-mapped addresses.
fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => is_public_v4(ip),
        IpAddr::V6(ip) => match ip.segments() {
            [0x64, 0xff9b, 0, 0, 0, 0, high, low] => {
                is_public_v4(Ipv4Addr::from((u32::from(high) << 16) | u32::from(low)))
            }
            [first, second, ..] => {
                first & 0xe000 == 0x2000
                    && !(first == 0x2001 && (second < 0x0200 || second == 0x0db8))
                    && first != 0x2002
            }
        },
    }
}

fn is_public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !(ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_multicast()
        || ip.is_documentation()
        // "This network", shared address space (CGNAT), IETF protocol assignments,
        // benchmarking, and reserved, which includes broadcast.
        || a == 0
        || (a == 100 && b & 0xc0 == 64)
        || (a == 192 && b == 0 && c == 0)
        || (a == 198 && b & 0xfe == 18)
        || a >= 240)
}

#[cfg(test)]
mod tests {
    use super::is_public;

    #[test]
    fn only_public_addresses_pass() {
        for public in [
            "17.42.251.41",
            "8.8.8.8",
            "2a01:111:f400::1",
            "64:ff9b::808:808",
        ] {
            assert!(is_public(public.parse().unwrap()), "{public}");
        }
        for private in [
            "0.0.0.0",
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "192.0.0.8",
            "198.18.0.1",
            "224.0.0.1",
            "240.0.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "fe80::1",
            "fd00::1",
            "ff02::1",
            "::ffff:127.0.0.1",
            "::ffff:8.8.8.8",
            "64:ff9b::a00:1",
            "2001:db8::1",
            "2001::1",
            "2002:a00:1::1",
        ] {
            assert!(!is_public(private.parse().unwrap()), "{private}");
        }
    }
}
