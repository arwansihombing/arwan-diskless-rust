//! Automatic IPv4 network interface detection for multi-NIC servers.

use if_addrs::{get_if_addrs, IfAddr};
use std::net::Ipv4Addr;

#[derive(Debug, Clone)]
pub struct DetectedNic {
    pub name: String,
    pub ip: Ipv4Addr,
    pub netmask: Ipv4Addr,
    pub prefix_len: u8,
    pub broadcast: Ipv4Addr,
}

pub fn netmask_to_prefix(mask: Ipv4Addr) -> u8 {
    u32::from(mask).count_ones() as u8
}

pub fn compute_broadcast(ip: Ipv4Addr, netmask: Ipv4Addr) -> Ipv4Addr {
    let ip_u = u32::from(ip);
    let mask_u = u32::from(netmask);
    Ipv4Addr::from((ip_u & mask_u) | !mask_u)
}

pub fn same_subnet(a: Ipv4Addr, b: Ipv4Addr, netmask: Ipv4Addr) -> bool {
    let m = u32::from(netmask);
    (u32::from(a) & m) == (u32::from(b) & m)
}

fn is_rfc1918(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    o[0] == 10 || (o[0] == 172 && (16..=31).contains(&o[1])) || (o[0] == 192 && o[1] == 168)
}

/// Enumerates all usable IPv4 NICs (excludes loopback and 169.254.x.x link-local).
pub fn detect_nics() -> Vec<DetectedNic> {
    let Ok(addrs) = get_if_addrs() else {
        return Vec::new();
    };

    let mut out = Vec::new();
    for iface in addrs {
        if iface.is_loopback() {
            continue;
        }
        if let IfAddr::V4(v4) = iface.addr {
            if v4.ip.is_loopback() || v4.ip.is_link_local() || v4.ip.is_unspecified() {
                continue;
            }
            let prefix_len = netmask_to_prefix(v4.netmask);
            let broadcast = v4
                .broadcast
                .unwrap_or_else(|| compute_broadcast(v4.ip, v4.netmask));
            out.push(DetectedNic {
                name: iface.name,
                ip: v4.ip,
                netmask: v4.netmask,
                prefix_len,
                broadcast,
            });
        }
    }
    out
}

/// Selects the best NIC for DHCP/TFTP binding:
/// 1. Exact match with `preferred_ip` if specified
/// 2. Same subnet as `hint_ip` (e.g. client IP or DHCP pool start)
/// 3. First RFC 1918 private interface
/// 4. First available non-loopback IPv4 interface
pub fn select_nic<'a>(
    nics: &'a [DetectedNic],
    preferred_ip: Option<Ipv4Addr>,
    hint_ip: Option<Ipv4Addr>,
) -> Option<&'a DetectedNic> {
    if nics.is_empty() {
        return None;
    }

    if let Some(pref) = preferred_ip {
        if let Some(nic) = nics.iter().find(|n| n.ip == pref) {
            return Some(nic);
        }
    }

    if let Some(hint) = hint_ip {
        if let Some(nic) = nics.iter().find(|n| same_subnet(n.ip, hint, n.netmask)) {
            return Some(nic);
        }
    }

    if let Some(nic) = nics.iter().find(|n| is_rfc1918(n.ip)) {
        return Some(nic);
    }

    nics.first()
}

/// Derives default DHCP pool (`.100`..=`.199`) and router (`.1`) for a detected NIC.
pub fn derive_default_pool(nic: &DetectedNic) -> (String, String, String, Option<String>) {
    let o = nic.ip.octets();
    let net_u = u32::from(nic.ip) & u32::from(nic.netmask);
    let mask_str = nic.netmask.to_string();

    if nic.prefix_len <= 24 {
        let start = Ipv4Addr::from(net_u | 100);
        let end = Ipv4Addr::from(net_u | 199);
        let router = Ipv4Addr::from(net_u | 1);
        let router_opt = if router != nic.ip {
            Some(router.to_string())
        } else {
            None
        };
        (start.to_string(), end.to_string(), mask_str, router_opt)
    } else {
        // Fallback for smaller subnets
        let base = format!("{}.{}.{}.", o[0], o[1], o[2]);
        let start = Ipv4Addr::from(net_u + 10);
        let end = Ipv4Addr::from(u32::from(nic.broadcast).saturating_sub(2));
        (
            start.to_string(),
            end.to_string(),
            mask_str,
            Some(format!("{}1", base)),
        )
    }
}
