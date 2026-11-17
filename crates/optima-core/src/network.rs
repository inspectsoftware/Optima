//! Network (Optima.Core.Network): which remote addresses can be a game server.

use std::net::IpAddr;

/// EndpointFilter: keeps only addresses that can plausibly be a game server, public unicast IPv4.
pub fn is_public_unicast(address: IpAddr) -> bool {
    let IpAddr::V4(v4) = address else { return false };
    let b = v4.octets();
    !matches!(
        (b[0], b[1]),
        (0 | 10 | 127, _) | (100, 64..=127) | (169, 254) | (172, 16..=31) | (192, 168) | (224.., _)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_ipv4_ranges() {
        for (address, expected) in [
            ("8.8.8.8", true),
            ("1.1.1.1", true),
            ("34.120.10.5", true),
            ("100.20.1.1", true), // public, below the 100.64/10 CGNAT range
            ("10.0.0.5", false),
            ("127.0.0.1", false),
            ("169.254.10.1", false),
            ("172.16.0.1", false),
            ("172.31.255.255", false),
            ("172.32.0.1", true), // just outside 172.16/12
            ("192.168.1.1", false),
            ("100.64.0.1", false), // carrier NAT
            ("224.0.0.1", false),  // multicast
            ("255.255.255.255", false),
            ("0.0.0.0", false),
        ] {
            assert_eq!(is_public_unicast(address.parse().unwrap()), expected, "{address}");
        }
    }

    #[test]
    fn ipv6_is_excluded() {
        assert!(!is_public_unicast("2606:4700:4700::1111".parse().unwrap()));
    }
}
