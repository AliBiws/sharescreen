//! Local network interface detection.
//!
//! Only real LAN adapters (Wi-Fi and wired Ethernet) are used for discovery
//! and connections. VPN tunnels and virtual adapters are detected and
//! ignored, so traffic stays on the local network even when a VPN is on.

use std::net::Ipv4Addr;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkKind {
    WiFi,
    Ethernet,
    Lan,
}

impl LinkKind {
    pub fn label(self) -> &'static str {
        match self {
            LinkKind::WiFi => "Wi-Fi",
            LinkKind::Ethernet => "Ethernet",
            LinkKind::Lan => "LAN",
        }
    }
}

#[derive(Clone, Debug)]
pub struct LanInterface {
    pub name: String,
    pub ip: Ipv4Addr,
    pub netmask: Ipv4Addr,
    pub broadcast: Ipv4Addr,
    /// Used on macOS to pin sockets to the interface (IP_BOUND_IF).
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub index: Option<u32>,
    pub kind: LinkKind,
}

impl LanInterface {
    pub fn contains(&self, other: Ipv4Addr) -> bool {
        let m = u32::from(self.netmask);
        (u32::from(self.ip) & m) == (u32::from(other) & m)
    }
}

#[derive(Clone, Debug)]
pub struct IgnoredInterface {
    pub name: String,
    pub ip: Ipv4Addr,
    pub reason: &'static str,
}

#[derive(Clone, Debug, Default)]
pub struct NetworkSnapshot {
    pub lan: Vec<LanInterface>,
    pub ignored: Vec<IgnoredInterface>,
}

impl NetworkSnapshot {
    /// The LAN interface whose subnet contains `ip`, if any.
    pub fn route_for(&self, ip: Ipv4Addr) -> Option<&LanInterface> {
        self.lan.iter().find(|i| i.contains(ip))
    }

    /// True if `ip` belongs to one of our LAN subnets or is this machine.
    pub fn is_local_peer(&self, ip: Ipv4Addr) -> bool {
        ip.is_loopback() || self.lan.iter().any(|i| i.contains(ip) || i.ip == ip)
    }
}

/// Name fragments of VPN, tunnel and virtual adapters on macOS, Linux and Windows.
const VIRTUAL_HINTS: &[(&str, &str)] = &[
    ("utun", "VPN tunnel"),
    ("tun", "VPN tunnel"),
    ("tap", "VPN tunnel"),
    ("ppp", "VPN tunnel"),
    ("ipsec", "VPN tunnel"),
    ("wg", "WireGuard"),
    ("wireguard", "WireGuard"),
    ("wintun", "VPN tunnel"),
    ("tailscale", "Tailscale"),
    ("zerotier", "ZeroTier"),
    ("zt", "ZeroTier"),
    ("nordlynx", "VPN"),
    ("mullvad", "VPN"),
    ("proton", "VPN"),
    ("openvpn", "VPN"),
    ("vpn", "VPN"),
    ("fortinet", "VPN"),
    ("forticlient", "VPN"),
    ("anyconnect", "VPN"),
    ("cisco", "VPN"),
    ("globalprotect", "VPN"),
    ("pangp", "VPN"),
    ("hamachi", "VPN"),
    ("radmin", "VPN"),
    ("cloudflare", "VPN"),
    ("warp", "VPN"),
    ("docker", "virtual"),
    ("veth", "virtual"),
    ("br-", "virtual"),
    ("virbr", "virtual"),
    ("vmnet", "virtual"),
    ("vboxnet", "virtual"),
    ("virtualbox", "virtual"),
    ("vmware", "virtual"),
    ("vethernet", "virtual"),
    ("hyper-v", "virtual"),
    ("bridge", "virtual"),
    ("awdl", "virtual"),
    ("llw", "virtual"),
    ("anpi", "virtual"),
    ("gif", "virtual"),
    ("stf", "virtual"),
    ("loopback", "loopback"),
];

fn classify_name(name: &str) -> Option<&'static str> {
    let n = name.to_ascii_lowercase();
    // Interface names like "tun0" must match at the start; descriptive
    // Windows names like "NordVPN Tunnel" can match anywhere.
    for (hint, reason) in VIRTUAL_HINTS {
        let short = hint.len() <= 4;
        let hit = if short {
            n.starts_with(hint) || n.split(|c: char| !c.is_ascii_alphanumeric()).any(|w| w == *hint)
        } else {
            n.contains(hint)
        };
        if hit {
            return Some(reason);
        }
    }
    None
}

fn link_kind(name: &str) -> LinkKind {
    if let Some(kind) = os_link_kind(name) {
        return kind;
    }
    let n = name.to_ascii_lowercase();
    if n.contains("wi-fi") || n.contains("wifi") || n.contains("wlan") || n.contains("wireless") || n.starts_with("wl")
    {
        LinkKind::WiFi
    } else if n.contains("ethernet")
        || n.starts_with("eth")
        || n.starts_with("enp")
        || n.starts_with("eno")
        || n.starts_with("ens")
    {
        LinkKind::Ethernet
    } else {
        LinkKind::Lan
    }
}

/// macOS: ask `networksetup` which hardware port each device is (cached).
#[cfg(target_os = "macos")]
fn os_link_kind(name: &str) -> Option<LinkKind> {
    use std::{collections::HashMap, sync::OnceLock};
    static PORTS: OnceLock<HashMap<String, LinkKind>> = OnceLock::new();
    let ports = PORTS.get_or_init(|| {
        let mut map = HashMap::new();
        let Ok(out) = std::process::Command::new("/usr/sbin/networksetup").arg("-listallhardwareports").output() else {
            return map;
        };
        let text = String::from_utf8_lossy(&out.stdout);
        let mut port = String::new();
        for line in text.lines() {
            if let Some(p) = line.strip_prefix("Hardware Port: ") {
                port = p.to_ascii_lowercase();
            } else if let Some(dev) = line.strip_prefix("Device: ") {
                let kind = if port.contains("wi-fi") || port.contains("airport") {
                    LinkKind::WiFi
                } else if port.contains("ethernet") || port.contains("lan") {
                    LinkKind::Ethernet
                } else {
                    LinkKind::Lan
                };
                map.insert(dev.trim().to_string(), kind);
            }
        }
        map
    });
    ports.get(name).copied()
}

/// Linux: wireless devices have a `wireless` directory in sysfs.
#[cfg(target_os = "linux")]
fn os_link_kind(name: &str) -> Option<LinkKind> {
    let base = std::path::Path::new("/sys/class/net").join(name);
    if base.join("wireless").exists() || base.join("phy80211").exists() {
        Some(LinkKind::WiFi)
    } else if base.join("device").exists() {
        Some(LinkKind::Ethernet)
    } else {
        None
    }
}

/// Windows: adapter friendly names ("Wi-Fi", "Ethernet 2") are descriptive.
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn os_link_kind(_name: &str) -> Option<LinkKind> {
    None
}

fn is_lan_range(ip: Ipv4Addr) -> bool {
    ip.is_private() || ip.is_link_local()
}

fn is_cgnat(ip: Ipv4Addr) -> bool {
    // 100.64.0.0/10: Tailscale and other overlay networks live here.
    let o = ip.octets();
    o[0] == 100 && (o[1] & 0xC0) == 64
}

pub fn snapshot() -> NetworkSnapshot {
    let mut snap = NetworkSnapshot::default();
    let Ok(ifaces) = if_addrs::get_if_addrs() else {
        return snap;
    };
    for iface in ifaces {
        let if_addrs::IfAddr::V4(v4) = &iface.addr else { continue };
        if v4.ip.is_loopback() || !iface.is_oper_up() {
            continue;
        }
        let ignore = |reason| IgnoredInterface { name: iface.name.clone(), ip: v4.ip, reason };
        if let Some(reason) = classify_name(&iface.name) {
            snap.ignored.push(ignore(reason));
            continue;
        }
        if iface.is_p2p() {
            snap.ignored.push(ignore("VPN tunnel"));
            continue;
        }
        if is_cgnat(v4.ip) {
            snap.ignored.push(ignore("overlay VPN"));
            continue;
        }
        if !is_lan_range(v4.ip) {
            snap.ignored.push(ignore("not a local network"));
            continue;
        }
        if iface.mac_addr().is_none() {
            // Physical Wi-Fi and Ethernet adapters always have a hardware address.
            snap.ignored.push(ignore("virtual adapter"));
            continue;
        }
        let mask = u32::from(v4.netmask);
        let broadcast = v4.broadcast.unwrap_or_else(|| Ipv4Addr::from(u32::from(v4.ip) | !mask));
        snap.lan.push(LanInterface {
            name: iface.name.clone(),
            ip: v4.ip,
            netmask: v4.netmask,
            broadcast,
            index: iface.index,
            kind: link_kind(&iface.name),
        });
    }
    // Wired first, then Wi-Fi: prefer the faster link when both exist.
    snap.lan.sort_by_key(|i| match i.kind {
        LinkKind::Ethernet => 0,
        LinkKind::Lan => 1,
        LinkKind::WiFi => 2,
    });
    snap
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_vpn_names() {
        for n in [
            "utun3",
            "tun0",
            "wg0",
            "tailscale0",
            "NordLynx",
            "ProtonVPN TUN",
            "ZeroTier One [abc]",
            "vEthernet (WSL)",
            "docker0",
            "bridge100",
            "awdl0",
        ] {
            assert!(classify_name(n).is_some(), "{n} should be ignored");
        }
        for n in ["en0", "en1", "eth0", "enp3s0", "wlan0", "wlp2s0", "Wi-Fi", "Ethernet", "Ethernet 2"] {
            assert!(classify_name(n).is_none(), "{n} should be kept");
        }
    }

    #[test]
    fn link_kinds() {
        assert_eq!(link_kind("Wi-Fi"), LinkKind::WiFi);
        assert_eq!(link_kind("wlp2s0"), LinkKind::WiFi);
        assert_eq!(link_kind("Ethernet 2"), LinkKind::Ethernet);
        assert_eq!(link_kind("enp3s0"), LinkKind::Ethernet);
    }

    #[test]
    fn cgnat() {
        assert!(is_cgnat("100.101.2.3".parse().unwrap()));
        assert!(!is_cgnat("100.128.0.1".parse().unwrap()));
    }
}
