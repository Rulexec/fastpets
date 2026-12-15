//! Bind address policy: only loopback/private IPv4 literals may be bound
//! (openpets parity). Anything else is a config error at startup.

use std::net::IpAddr;

/// Why a bind address was rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum BindError {
    /// IPv6 (and anything non-IPv4) is out of scope for v1.
    #[error("bind address {0} must be an IPv4 literal")]
    NotIpv4(IpAddr),
    /// Public/unrouted IPv4 is never allowed.
    #[error(
        "bind address {0} is not loopback or private \
         (allowed: 127/8, 10/8, 172.16/12, 192.168/16, 169.254/16, 100.64/10)"
    )]
    NotPrivate(IpAddr),
}

/// True when `ip` is one of the allowed bind ranges:
/// 127/8, 10/8, 172.16/12, 192.168/16, 169.254/16, 100.64/10.
pub fn validate_bind(ip: IpAddr) -> Result<(), BindError> {
    let IpAddr::V4(v4) = ip else {
        return Err(BindError::NotIpv4(ip));
    };
    let [a, b, _, _] = v4.octets();
    let allowed = a == 127
        || a == 10
        || (a == 172 && (b & 0xf0) == 0x10) // 172.16.0.0/12
        || (a == 192 && b == 168)
        || (a == 169 && b == 254)
        || (a == 100 && (b & 0xc0) == 0x40); // 100.64.0.0/10
    if allowed {
        Ok(())
    } else {
        Err(BindError::NotPrivate(ip))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    fn v4(a: u8, b: u8, c: u8, d: u8) -> IpAddr {
        IpAddr::V4(Ipv4Addr::new(a, b, c, d))
    }

    #[test]
    fn accepts_one_address_per_allowed_range() {
        for ip in [
            v4(127, 0, 0, 1),   // loopback
            v4(127, 255, 0, 1), // all of 127/8
            v4(10, 0, 0, 1),    // 10/8
            v4(10, 255, 1, 2),
            v4(172, 16, 0, 1), // 172.16/12 low edge
            v4(172, 31, 255, 254),
            v4(192, 168, 0, 1), // 192.168/16
            v4(192, 168, 13, 37),
            v4(169, 254, 0, 1), // link-local
            v4(169, 254, 9, 9),
            v4(100, 64, 0, 1), // CGNAT low edge
            v4(100, 127, 255, 254),
        ] {
            assert_eq!(validate_bind(ip), Ok(()), "ip: {ip}");
        }
    }

    #[test]
    fn rejects_public_and_boundary_addresses() {
        for ip in [
            v4(8, 8, 8, 8),
            v4(1, 1, 1, 1),
            v4(0, 0, 0, 0),
            v4(172, 15, 0, 1),  // just below 172.16/12
            v4(172, 32, 0, 1),  // just above
            v4(192, 169, 0, 1), // adjacent /16
            v4(100, 63, 0, 1),  // just below 100.64/10
            v4(100, 128, 0, 1), // just above
            v4(169, 255, 0, 1),
            v4(255, 255, 255, 255),
        ] {
            assert!(
                matches!(validate_bind(ip), Err(BindError::NotPrivate(_))),
                "ip: {ip}"
            );
        }
    }

    #[test]
    fn rejects_ipv6_with_distinct_error() {
        for ip in ["::1", "fe80::1", "2001:db8::1"] {
            let ip: IpAddr = ip.parse().unwrap();
            assert_eq!(validate_bind(ip), Err(BindError::NotIpv4(ip)));
        }
    }
}
