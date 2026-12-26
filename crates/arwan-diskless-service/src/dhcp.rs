//! Pure-Rust DHCP/PXE server (RFC 2131 / RFC 4578) supporting Proxy and Full modes.
//!
//! Designed for 60+ concurrent PXE boot storms using non-blocking Tokio tasks.
//! Secure Boot safe: serves `bootmgfw.efi` for UEFI architectures by default.

use crate::logger;
use crate::net_detect::{select_nic, DetectedNic};
use arwan_shared::{DhcpMode, ServerConfig};
use socket2::{Domain, Protocol, Socket, Type};
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::net::UdpSocket;
use tokio::sync::{watch, Mutex};

const DHCP_MAGIC_COOKIE: [u8; 4] = [0x63, 0x82, 0x53, 0x63];

const BOOTREQUEST: u8 = 1;
const BOOTREPLY: u8 = 2;

const DHCP_DISCOVER: u8 = 1;
const DHCP_OFFER: u8 = 2;
const DHCP_REQUEST: u8 = 3;
const DHCP_DECLINE: u8 = 4;
const DHCP_ACK: u8 = 5;
const DHCP_NAK: u8 = 6;
const DHCP_RELEASE: u8 = 7;
const DHCP_INFORM: u8 = 8;

const OPT_PAD: u8 = 0;
const OPT_SUBNET_MASK: u8 = 1;
const OPT_ROUTER: u8 = 3;
const OPT_DNS: u8 = 6;
const OPT_REQUESTED_IP: u8 = 50;
const OPT_LEASE_TIME: u8 = 51;
const OPT_MSG_TYPE: u8 = 53;
const OPT_SERVER_ID: u8 = 54;
const OPT_VENDOR_CLASS: u8 = 60;
const OPT_TFTP_SERVER: u8 = 66;
const OPT_BOOT_FILE: u8 = 67;
const OPT_USER_CLASS: u8 = 77;
const OPT_CLIENT_ARCH: u8 = 93;
const OPT_CLIENT_GUID: u8 = 97;
const OPT_END: u8 = 255;

#[derive(Default)]
pub struct DhcpMetrics {
    pub requests_seen: AtomicU64,
    pub offers_sent: AtomicU64,
    pub acks_sent: AtomicU64,
    pub naks_sent: AtomicU64,
    pub active_leases: AtomicU64,
    pub ignored_packets: AtomicU64,
}

#[derive(Debug, Clone)]
pub struct DhcpPacket {
    pub op: u8,
    pub htype: u8,
    pub hlen: u8,
    pub _hops: u8,
    pub xid: u32,
    pub _secs: u16,
    pub flags: u16,
    pub ciaddr: Ipv4Addr,
    #[cfg_attr(not(test), allow(dead_code))]
    pub yiaddr: Ipv4Addr,
    #[cfg_attr(not(test), allow(dead_code))]
    pub siaddr: Ipv4Addr,
    pub giaddr: Ipv4Addr,
    pub chaddr: [u8; 16],
    pub msg_type: Option<u8>,
    pub requested_ip: Option<Ipv4Addr>,
    pub server_id: Option<Ipv4Addr>,
    pub vendor_class: Option<String>,
    pub user_class: Option<String>,
    pub client_arch: Option<u16>,
    pub client_guid: Option<Vec<u8>>,
}

impl DhcpPacket {
    pub fn mac_string(&self) -> String {
        let len = (self.hlen as usize).min(6);
        self.chaddr[..len]
            .iter()
            .map(|b| format!("{:02X}", b))
            .collect::<Vec<_>>()
            .join(":")
    }

    pub fn is_pxe_client(&self) -> bool {
        self.vendor_class
            .as_deref()
            .map(|v| v.starts_with("PXEClient"))
            .unwrap_or(false)
    }

    pub fn is_http_boot_client(&self) -> bool {
        self.vendor_class
            .as_deref()
            .map(|v| v.starts_with("HTTPClient"))
            .unwrap_or(false)
    }

    pub fn is_ipxe_client(&self) -> bool {
        self.user_class
            .as_deref()
            .map(|u| u.contains("iPXE"))
            .unwrap_or(false)
    }

    pub fn is_uefi(&self) -> bool {
        matches!(self.client_arch, Some(6 | 7 | 8 | 9 | 10 | 11 | 16))
    }
}

pub fn parse_dhcp_packet(buf: &[u8]) -> Option<DhcpPacket> {
    if buf.len() < 240 {
        return None;
    }
    if buf[236..240] != DHCP_MAGIC_COOKIE {
        return None;
    }

    let mut chaddr = [0u8; 16];
    chaddr.copy_from_slice(&buf[28..44]);

    let mut pkt = DhcpPacket {
        op: buf[0],
        htype: buf[1],
        hlen: buf[2],
        _hops: buf[3],
        xid: u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]),
        _secs: u16::from_be_bytes([buf[8], buf[9]]),
        flags: u16::from_be_bytes([buf[10], buf[11]]),
        ciaddr: Ipv4Addr::new(buf[12], buf[13], buf[14], buf[15]),
        yiaddr: Ipv4Addr::new(buf[16], buf[17], buf[18], buf[19]),
        siaddr: Ipv4Addr::new(buf[20], buf[21], buf[22], buf[23]),
        giaddr: Ipv4Addr::new(buf[24], buf[25], buf[26], buf[27]),
        chaddr,
        msg_type: None,
        requested_ip: None,
        server_id: None,
        vendor_class: None,
        user_class: None,
        client_arch: None,
        client_guid: None,
    };

    let mut i = 240;
    while i < buf.len() {
        let code = buf[i];
        i += 1;
        if code == OPT_PAD {
            continue;
        }
        if code == OPT_END {
            break;
        }
        if i >= buf.len() {
            break;
        }
        let len = buf[i] as usize;
        i += 1;
        if i + len > buf.len() {
            break;
        }
        let val = &buf[i..i + len];
        i += len;

        match code {
            OPT_MSG_TYPE if len == 1 => pkt.msg_type = Some(val[0]),
            OPT_REQUESTED_IP if len == 4 => {
                pkt.requested_ip = Some(Ipv4Addr::new(val[0], val[1], val[2], val[3]));
            }
            OPT_SERVER_ID if len == 4 => {
                pkt.server_id = Some(Ipv4Addr::new(val[0], val[1], val[2], val[3]));
            }
            OPT_VENDOR_CLASS => {
                pkt.vendor_class = Some(String::from_utf8_lossy(val).to_string());
            }
            OPT_USER_CLASS => {
                pkt.user_class = Some(String::from_utf8_lossy(val).to_string());
            }
            OPT_CLIENT_ARCH if len >= 2 => {
                pkt.client_arch = Some(u16::from_be_bytes([val[0], val[1]]));
            }
            OPT_CLIENT_GUID => {
                pkt.client_guid = Some(val.to_vec());
            }
            _ => {}
        }
    }

    Some(pkt)
}

#[derive(Debug, Clone)]
struct LeaseEntry {
    ip: Ipv4Addr,
    expires_at: Instant,
}

pub struct LeasePool {
    start: u32,
    end: u32,
    lease_duration: Duration,
    by_mac: HashMap<String, LeaseEntry>,
    by_ip: HashMap<Ipv4Addr, String>,
}

impl LeasePool {
    pub fn new(start: Ipv4Addr, end: Ipv4Addr, lease_secs: u32) -> Result<Self, String> {
        let s = u32::from(start);
        let e = u32::from(end);
        if s > e {
            return Err(format!("DHCP pool tidak valid: {} > {}", start, end));
        }
        Ok(Self {
            start: s,
            end: e,
            lease_duration: Duration::from_secs(lease_secs as u64),
            by_mac: HashMap::new(),
            by_ip: HashMap::new(),
        })
    }

    fn evict_expired(&mut self) {
        let now = Instant::now();
        let expired: Vec<(String, Ipv4Addr)> = self
            .by_mac
            .iter()
            .filter(|(_, entry)| entry.expires_at <= now)
            .map(|(mac, entry)| (mac.clone(), entry.ip))
            .collect();
        for (mac, ip) in expired {
            self.by_mac.remove(&mac);
            if self.by_ip.get(&ip).map(|m| m.as_str()) == Some(mac.as_str()) {
                self.by_ip.remove(&ip);
            }
        }
    }

    fn in_pool(&self, ip: Ipv4Addr) -> bool {
        let v = u32::from(ip);
        v >= self.start && v <= self.end
    }

    pub fn offer(&mut self, mac: &str, requested: Option<Ipv4Addr>) -> Option<Ipv4Addr> {
        self.evict_expired();

        if let Some(existing) = self.by_mac.get_mut(mac) {
            existing.expires_at = Instant::now() + self.lease_duration;
            return Some(existing.ip);
        }

        if let Some(req) = requested {
            if self.in_pool(req) && !self.by_ip.contains_key(&req) {
                return Some(self.assign(mac, req));
            }
        }

        for ip_u in self.start..=self.end {
            let candidate = Ipv4Addr::from(ip_u);
            if !self.by_ip.contains_key(&candidate) {
                return Some(self.assign(mac, candidate));
            }
        }
        None
    }

    pub fn confirm(&mut self, mac: &str, requested: Ipv4Addr) -> Option<Ipv4Addr> {
        self.evict_expired();
        if !self.in_pool(requested) {
            return None;
        }
        match self.by_ip.get(&requested) {
            Some(owner) if owner != mac => None,
            _ => Some(self.assign(mac, requested)),
        }
    }

    pub fn release(&mut self, mac: &str) {
        if let Some(entry) = self.by_mac.remove(mac) {
            if self.by_ip.get(&entry.ip).map(|m| m.as_str()) == Some(mac) {
                self.by_ip.remove(&entry.ip);
            }
        }
    }

    pub fn active_count(&mut self) -> usize {
        self.evict_expired();
        self.by_mac.len()
    }

    fn assign(&mut self, mac: &str, ip: Ipv4Addr) -> Ipv4Addr {
        if let Some(old) = self.by_mac.remove(mac) {
            if old.ip != ip && self.by_ip.get(&old.ip).map(|m| m.as_str()) == Some(mac) {
                self.by_ip.remove(&old.ip);
            }
        }
        self.by_mac.insert(
            mac.to_string(),
            LeaseEntry {
                ip,
                expires_at: Instant::now() + self.lease_duration,
            },
        );
        self.by_ip.insert(ip, mac.to_string());
        ip
    }
}

fn push_opt(out: &mut Vec<u8>, code: u8, data: &[u8]) {
    let len = data.len().min(255);
    out.push(code);
    out.push(len as u8);
    out.extend_from_slice(&data[..len]);
}

fn write_fixed_str(dst: &mut [u8], s: &str) {
    let bytes = s.as_bytes();
    let len = bytes.len().min(dst.len().saturating_sub(1));
    dst[..len].copy_from_slice(&bytes[..len]);
}

#[allow(clippy::too_many_arguments)]
pub fn build_dhcp_reply(
    req: &DhcpPacket,
    reply_type: u8,
    yiaddr: Ipv4Addr,
    server_ip: Ipv4Addr,
    boot_file: &str,
    config: &ServerConfig,
    include_ip_options: bool,
) -> Vec<u8> {
    let mut pkt = vec![0u8; 240];
    pkt[0] = BOOTREPLY;
    pkt[1] = req.htype;
    pkt[2] = req.hlen;
    pkt[3] = 0; // hops
    pkt[4..8].copy_from_slice(&req.xid.to_be_bytes());
    pkt[8..10].copy_from_slice(&0u16.to_be_bytes());
    pkt[10..12].copy_from_slice(&req.flags.to_be_bytes());
    // ciaddr left 0 for OFFER/ACK on new leases
    pkt[16..20].copy_from_slice(&yiaddr.octets());
    pkt[20..24].copy_from_slice(&server_ip.octets()); // siaddr = next-server
    pkt[24..28].copy_from_slice(&req.giaddr.octets());
    pkt[28..44].copy_from_slice(&req.chaddr);

    // sname (64 bytes at 44..108): server IP string
    let server_str = server_ip.to_string();
    write_fixed_str(&mut pkt[44..108], &server_str);

    // file (128 bytes at 108..236): bootfile name
    if !boot_file.is_empty() {
        write_fixed_str(&mut pkt[108..236], boot_file);
    }

    pkt[236..240].copy_from_slice(&DHCP_MAGIC_COOKIE);

    // Options
    push_opt(&mut pkt, OPT_MSG_TYPE, &[reply_type]);
    push_opt(&mut pkt, OPT_SERVER_ID, &server_ip.octets());

    if include_ip_options && reply_type != DHCP_NAK {
        push_opt(&mut pkt, OPT_LEASE_TIME, &config.dhcp_lease_secs.to_be_bytes());
        if let Ok(mask) = config.dhcp_subnet_mask.parse::<Ipv4Addr>() {
            push_opt(&mut pkt, OPT_SUBNET_MASK, &mask.octets());
        }
        if let Some(router_str) = &config.dhcp_router {
            if let Ok(router) = router_str.parse::<Ipv4Addr>() {
                push_opt(&mut pkt, OPT_ROUTER, &router.octets());
            }
        }
        let mut dns_bytes = Vec::new();
        for d in &config.dhcp_dns {
            if let Ok(ip) = d.parse::<Ipv4Addr>() {
                dns_bytes.extend_from_slice(&ip.octets());
            }
        }
        if !dns_bytes.is_empty() {
            push_opt(&mut pkt, OPT_DNS, &dns_bytes);
        }
    }

    if reply_type != DHCP_NAK {
        if req.is_http_boot_client() {
            push_opt(&mut pkt, OPT_VENDOR_CLASS, b"HTTPClient");
        } else if req.is_pxe_client() {
            push_opt(&mut pkt, OPT_VENDOR_CLASS, b"PXEClient");
        }
        push_opt(&mut pkt, OPT_TFTP_SERVER, server_str.as_bytes());
        if !boot_file.is_empty() {
            push_opt(&mut pkt, OPT_BOOT_FILE, boot_file.as_bytes());
        }
        if let Some(guid) = &req.client_guid {
            push_opt(&mut pkt, OPT_CLIENT_GUID, guid);
        }
    }

    pkt.push(OPT_END);
    pkt
}

pub fn select_boot_file(req: &DhcpPacket, server_ip: Ipv4Addr, config: &ServerConfig) -> String {
    if req.is_ipxe_client() {
        // Avoid infinite iPXE boot loop by serving the dynamic HTTP iPXE script directly.
        return format!("http://{}:{}/boot.ipxe", server_ip, config.http_port);
    }
    if req.is_http_boot_client() {
        // UEFI HTTP Boot client requests an HTTP URL for the signed EFI bootloader.
        return format!(
            "http://{}:{}/efi/{}",
            server_ip, config.http_port, config.boot_file_uefi
        );
    }
    if req.is_uefi() {
        config.boot_file_uefi.clone()
    } else {
        config.boot_file_bios.clone()
    }
}

pub fn create_dhcp_socket(bind_addr: SocketAddrV4) -> Result<UdpSocket, String> {
    let sock = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))
        .map_err(|e| format!("Gagal membuat socket UDP DHCP: {}", e))?;
    sock.set_reuse_address(true)
        .map_err(|e| format!("Gagal set SO_REUSEADDR: {}", e))?;
    sock.set_broadcast(true)
        .map_err(|e| format!("Gagal set SO_BROADCAST: {}", e))?;
    sock.set_nonblocking(true)
        .map_err(|e| format!("Gagal set nonblocking DHCP socket: {}", e))?;
    sock.bind(&bind_addr.into())
        .map_err(|e| format!("Gagal bind DHCP socket {}: {}", bind_addr, e))?;

    let std_sock: std::net::UdpSocket = sock.into();
    UdpSocket::from_std(std_sock).map_err(|e| format!("Gagal registrasi DHCP socket ke Tokio: {}", e))
}

/// Computes reply destination according to RFC 2131 (and loopback test friendliness).
fn compute_reply_target(req: &DhcpPacket, src: SocketAddr, yiaddr: Ipv4Addr) -> SocketAddr {
    if src.ip().is_loopback() || src.port() != 68 {
        return src;
    }
    if !req.giaddr.is_unspecified() {
        return SocketAddr::new(IpAddr::V4(req.giaddr), 67);
    }
    let broadcast_flag = (req.flags & 0x8000) != 0;
    if !broadcast_flag && !req.ciaddr.is_unspecified() {
        return SocketAddr::new(IpAddr::V4(req.ciaddr), 68);
    }
    if !broadcast_flag && !yiaddr.is_unspecified() && req.msg_type == Some(DHCP_INFORM) {
        return SocketAddr::new(IpAddr::V4(yiaddr), 68);
    }
    SocketAddr::new(IpAddr::V4(Ipv4Addr::BROADCAST), 68)
}

#[allow(clippy::too_many_arguments)]
pub async fn process_dhcp_packet(
    data: &[u8],
    src: SocketAddr,
    config: &ServerConfig,
    nics: &[DetectedNic],
    default_server_ip: Ipv4Addr,
    lease_pool: &Mutex<LeasePool>,
    metrics: &DhcpMetrics,
    echo_stdout: bool,
) -> Option<(Vec<u8>, SocketAddr)> {
    let req = parse_dhcp_packet(data)?;
    if req.op != BOOTREQUEST {
        return None;
    }
    let msg_type = req.msg_type?;
    metrics.requests_seen.fetch_add(1, Ordering::Relaxed);

    // Choose server IP matching client's subnet on multi-NIC servers.
    let hint_ip = match src.ip() {
        IpAddr::V4(v4) if !v4.is_unspecified() && !v4.is_loopback() => Some(v4),
        _ => {
            if !req.giaddr.is_unspecified() {
                Some(req.giaddr)
            } else if !req.ciaddr.is_unspecified() {
                Some(req.ciaddr)
            } else {
                None
            }
        }
    };
    let server_ip = select_nic(nics, Some(default_server_ip), hint_ip)
        .map(|n| n.ip)
        .unwrap_or(default_server_ip);

    let boot_file = select_boot_file(&req, server_ip, config);
    let mac = req.mac_string();

    match config.dhcp_mode {
        DhcpMode::Proxy => {
            // Proxy DHCP only responds to PXE/HTTP/iPXE boot clients; never interferes with normal router leases.
            if !req.is_pxe_client() && !req.is_http_boot_client() && !req.is_ipxe_client() {
                metrics.ignored_packets.fetch_add(1, Ordering::Relaxed);
                return None;
            }
            let reply_type = match msg_type {
                DHCP_DISCOVER => DHCP_OFFER,
                DHCP_REQUEST | DHCP_INFORM => DHCP_ACK,
                _ => return None,
            };
            let reply = build_dhcp_reply(
                &req,
                reply_type,
                Ipv4Addr::UNSPECIFIED,
                server_ip,
                &boot_file,
                config,
                false,
            );
            let target = compute_reply_target(&req, src, Ipv4Addr::UNSPECIFIED);
            if reply_type == DHCP_OFFER {
                metrics.offers_sent.fetch_add(1, Ordering::Relaxed);
            } else {
                metrics.acks_sent.fetch_add(1, Ordering::Relaxed);
            }
            logger::info(
                &format!(
                    "DHCP Proxy: {} dari {} (arch={:?}) -> {} next-server={} bootfile={}",
                    if msg_type == DHCP_DISCOVER { "DISCOVER" } else { "REQUEST" },
                    mac,
                    req.client_arch,
                    if reply_type == DHCP_OFFER { "OFFER" } else { "ACK" },
                    server_ip,
                    boot_file
                ),
                echo_stdout,
            );
            Some((reply, target))
        }
        DhcpMode::Full => match msg_type {
            DHCP_DISCOVER => {
                let mut pool = lease_pool.lock().await;
                let offered_ip = pool.offer(&mac, req.requested_ip)?;
                let active = pool.active_count() as u64;
                drop(pool);
                metrics.active_leases.store(active, Ordering::Relaxed);
                metrics.offers_sent.fetch_add(1, Ordering::Relaxed);

                let reply = build_dhcp_reply(
                    &req,
                    DHCP_OFFER,
                    offered_ip,
                    server_ip,
                    &boot_file,
                    config,
                    true,
                );
                let target = compute_reply_target(&req, src, offered_ip);
                logger::info(
                    &format!(
                        "DHCP Full: DISCOVER dari {} (arch={:?}) -> OFFER {} next-server={} bootfile={}",
                        mac, req.client_arch, offered_ip, server_ip, boot_file
                    ),
                    echo_stdout,
                );
                Some((reply, target))
            }
            DHCP_REQUEST => {
                if let Some(sid) = req.server_id {
                    if sid != server_ip {
                        metrics.ignored_packets.fetch_add(1, Ordering::Relaxed);
                        return None;
                    }
                }
                let requested = req.requested_ip.unwrap_or(req.ciaddr);
                let mut pool = lease_pool.lock().await;
                let result = if !requested.is_unspecified() {
                    pool.confirm(&mac, requested)
                } else {
                    pool.offer(&mac, None)
                };
                let active = pool.active_count() as u64;
                drop(pool);
                metrics.active_leases.store(active, Ordering::Relaxed);

                match result {
                    Some(ip) => {
                        metrics.acks_sent.fetch_add(1, Ordering::Relaxed);
                        let reply = build_dhcp_reply(
                            &req,
                            DHCP_ACK,
                            ip,
                            server_ip,
                            &boot_file,
                            config,
                            true,
                        );
                        let target = compute_reply_target(&req, src, ip);
                        logger::info(
                            &format!(
                                "DHCP Full: REQUEST dari {} -> ACK {} next-server={} bootfile={}",
                                mac, ip, server_ip, boot_file
                            ),
                            echo_stdout,
                        );
                        Some((reply, target))
                    }
                    None => {
                        metrics.naks_sent.fetch_add(1, Ordering::Relaxed);
                        let reply = build_dhcp_reply(
                            &req,
                            DHCP_NAK,
                            Ipv4Addr::UNSPECIFIED,
                            server_ip,
                            "",
                            config,
                            false,
                        );
                        let target = SocketAddr::new(IpAddr::V4(Ipv4Addr::BROADCAST), 68);
                        logger::warn(
                            &format!("DHCP Full: REQUEST dari {} untuk {} ditolak -> NAK", mac, requested),
                            echo_stdout,
                        );
                        Some((reply, target))
                    }
                }
            }
            DHCP_RELEASE | DHCP_DECLINE => {
                let mut pool = lease_pool.lock().await;
                pool.release(&mac);
                let active = pool.active_count() as u64;
                drop(pool);
                metrics.active_leases.store(active, Ordering::Relaxed);
                logger::info(&format!("DHCP Full: RELEASE dari {}", mac), echo_stdout);
                None
            }
            DHCP_INFORM => {
                metrics.acks_sent.fetch_add(1, Ordering::Relaxed);
                let reply = build_dhcp_reply(
                    &req,
                    DHCP_ACK,
                    req.ciaddr,
                    server_ip,
                    &boot_file,
                    config,
                    true,
                );
                let target = compute_reply_target(&req, src, req.ciaddr);
                Some((reply, target))
            }
            _ => None,
        },
    }
}

pub async fn run_dhcp_server(
    config: Arc<ServerConfig>,
    nics: Vec<DetectedNic>,
    default_server_ip: Ipv4Addr,
    metrics: Arc<DhcpMetrics>,
    mut shutdown_rx: watch::Receiver<bool>,
    echo_stdout: bool,
) -> Result<(), String> {
    let pool_start: Ipv4Addr = config
        .dhcp_pool_start
        .parse()
        .map_err(|e| format!("dhcp_pool_start tidak valid: {}", e))?;
    let pool_end: Ipv4Addr = config
        .dhcp_pool_end
        .parse()
        .map_err(|e| format!("dhcp_pool_end tidak valid: {}", e))?;
    let lease_pool = Arc::new(Mutex::new(LeasePool::new(
        pool_start,
        pool_end,
        config.dhcp_lease_secs,
    )?));

    // Bind 0.0.0.0:<port> so broadcast DHCPDISCOVER from 0.0.0.0:68 is received reliably on Windows.
    let bind_addr = SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, config.dhcp_port);
    let socket = Arc::new(create_dhcp_socket(bind_addr)?);

    logger::info(
        &format!(
            "DHCP server aktif di UDP {} (mode={:?}, next-server={}, bootfile_uefi={}, pool={}..{})",
            bind_addr,
            config.dhcp_mode,
            default_server_ip,
            config.boot_file_uefi,
            pool_start,
            pool_end
        ),
        echo_stdout,
    );

    let mut recv_buf = vec![0u8; 2048];
    loop {
        tokio::select! {
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    logger::info("DHCP server menerima sinyal shutdown.", echo_stdout);
                    break;
                }
            }
            res = socket.recv_from(&mut recv_buf) => {
                match res {
                    Ok((len, src)) => {
                        let pkt_bytes = recv_buf[..len].to_vec();
                        let cfg = Arc::clone(&config);
                        let nics_clone = nics.clone();
                        let pool = Arc::clone(&lease_pool);
                        let met = Arc::clone(&metrics);
                        let sock = Arc::clone(&socket);
                        tokio::spawn(async move {
                            if let Some((reply, target)) = process_dhcp_packet(
                                &pkt_bytes,
                                src,
                                &cfg,
                                &nics_clone,
                                default_server_ip,
                                &pool,
                                &met,
                                echo_stdout,
                            )
                            .await
                            {
                                if let Err(e) = sock.send_to(&reply, target).await {
                                    logger::warn(
                                        &format!("Gagal kirim DHCP reply ke {}: {}", target, e),
                                        echo_stdout,
                                    );
                                }
                            }
                        });
                    }
                    Err(e) => {
                        logger::warn(&format!("DHCP recv_from error: {}", e), echo_stdout);
                    }
                }
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_discover(mac: [u8; 6], xid: u32, pxe: bool, arch: Option<u16>) -> Vec<u8> {
        let mut p = vec![0u8; 240];
        p[0] = BOOTREQUEST;
        p[1] = 1;
        p[2] = 6;
        p[4..8].copy_from_slice(&xid.to_be_bytes());
        p[10..12].copy_from_slice(&0x8000u16.to_be_bytes());
        p[28..34].copy_from_slice(&mac);
        p[236..240].copy_from_slice(&DHCP_MAGIC_COOKIE);
        push_opt(&mut p, OPT_MSG_TYPE, &[DHCP_DISCOVER]);
        if pxe {
            push_opt(&mut p, OPT_VENDOR_CLASS, b"PXEClient:Arch:00007:UNDI:003016");
        }
        if let Some(a) = arch {
            push_opt(&mut p, OPT_CLIENT_ARCH, &a.to_be_bytes());
        }
        p.push(OPT_END);
        p
    }

    fn make_request(mac: [u8; 6], xid: u32, req_ip: Ipv4Addr, server_ip: Ipv4Addr) -> Vec<u8> {
        let mut p = vec![0u8; 240];
        p[0] = BOOTREQUEST;
        p[1] = 1;
        p[2] = 6;
        p[4..8].copy_from_slice(&xid.to_be_bytes());
        p[28..34].copy_from_slice(&mac);
        p[236..240].copy_from_slice(&DHCP_MAGIC_COOKIE);
        push_opt(&mut p, OPT_MSG_TYPE, &[DHCP_REQUEST]);
        push_opt(&mut p, OPT_REQUESTED_IP, &req_ip.octets());
        push_opt(&mut p, OPT_SERVER_ID, &server_ip.octets());
        push_opt(&mut p, OPT_VENDOR_CLASS, b"PXEClient:Arch:00007:UNDI:003016");
        push_opt(&mut p, OPT_CLIENT_ARCH, &7u16.to_be_bytes());
        p.push(OPT_END);
        p
    }

    #[tokio::test]
    async fn full_dhcp_discover_offer_request_ack() {
        let mut cfg = ServerConfig::default();
        cfg.dhcp_mode = DhcpMode::Full;
        cfg.dhcp_pool_start = "10.0.0.10".to_string();
        cfg.dhcp_pool_end = "10.0.0.99".to_string();

        let server_ip = Ipv4Addr::new(10, 0, 0, 1);
        let pool = Mutex::new(LeasePool::new(
            Ipv4Addr::new(10, 0, 0, 10),
            Ipv4Addr::new(10, 0, 0, 99),
            3600,
        )
        .unwrap());
        let metrics = DhcpMetrics::default();
        let src: SocketAddr = "127.0.0.1:40000".parse().unwrap();

        let disc = make_discover([0xAA, 0xBB, 0xCC, 0x00, 0x00, 0x01], 0x12345678, true, Some(7));
        let (offer_bytes, _) = process_dhcp_packet(&disc, src, &cfg, &[], server_ip, &pool, &metrics, false)
            .await
            .expect("expected OFFER");
        let offer = parse_dhcp_packet(&offer_bytes).unwrap();
        assert_eq!(offer.msg_type, Some(DHCP_OFFER));
        assert_eq!(offer.yiaddr, Ipv4Addr::new(10, 0, 0, 10));
        assert_eq!(offer.siaddr, server_ip);

        let req = make_request([0xAA, 0xBB, 0xCC, 0x00, 0x00, 0x01], 0x12345678, offer.yiaddr, server_ip);
        let (ack_bytes, _) = process_dhcp_packet(&req, src, &cfg, &[], server_ip, &pool, &metrics, false)
            .await
            .expect("expected ACK");
        let ack = parse_dhcp_packet(&ack_bytes).unwrap();
        assert_eq!(ack.msg_type, Some(DHCP_ACK));
        assert_eq!(ack.yiaddr, Ipv4Addr::new(10, 0, 0, 10));
    }

    #[tokio::test]
    async fn proxy_dhcp_ignores_non_pxe_and_selects_uefi_bootfile() {
        let cfg = ServerConfig::default(); // Proxy mode, boot_file_uefi = bootmgfw.efi
        let server_ip = Ipv4Addr::new(192, 168, 8, 17);
        let pool = Mutex::new(LeasePool::new(
            Ipv4Addr::new(192, 168, 8, 100),
            Ipv4Addr::new(192, 168, 8, 199),
            3600,
        )
        .unwrap());
        let metrics = DhcpMetrics::default();
        let src: SocketAddr = "127.0.0.1:40001".parse().unwrap();

        let normal = make_discover([0x02, 0x00, 0x00, 0x00, 0x00, 0x01], 1, false, None);
        assert!(process_dhcp_packet(&normal, src, &cfg, &[], server_ip, &pool, &metrics, false)
            .await
            .is_none());

        let pxe_uefi = make_discover([0x02, 0x00, 0x00, 0x00, 0x00, 0x02], 2, true, Some(7));
        let (reply_bytes, _) = process_dhcp_packet(&pxe_uefi, src, &cfg, &[], server_ip, &pool, &metrics, false)
            .await
            .expect("expected Proxy OFFER");
        let reply = parse_dhcp_packet(&reply_bytes).unwrap();
        assert_eq!(reply.msg_type, Some(DHCP_OFFER));
        assert_eq!(reply.yiaddr, Ipv4Addr::UNSPECIFIED);
        assert_eq!(reply.siaddr, server_ip);
        assert_eq!(select_boot_file(&reply, server_ip, &cfg), "undionly.kpxe"); // no arch echoed
        let pxe_parsed = parse_dhcp_packet(&pxe_uefi).unwrap();
        assert_eq!(select_boot_file(&pxe_parsed, server_ip, &cfg), "bootmgfw.efi");

        // Option 77 = iPXE -> HTTP boot.ipxe URL
        let mut ipxe_pkt = make_discover([0x02, 0x00, 0x00, 0x00, 0x00, 0x03], 3, true, Some(7));
        ipxe_pkt.pop(); // remove OPT_END
        push_opt(&mut ipxe_pkt, OPT_USER_CLASS, b"iPXE");
        ipxe_pkt.push(OPT_END);
        let ipxe_parsed = parse_dhcp_packet(&ipxe_pkt).unwrap();
        assert_eq!(
            select_boot_file(&ipxe_parsed, server_ip, &cfg),
            "http://192.168.8.17:8080/boot.ipxe"
        );

        // Option 60 = HTTPClient -> UEFI HTTP Boot EFI URL
        let mut http_pkt = vec![0u8; 240];
        http_pkt[0] = BOOTREQUEST;
        http_pkt[1] = 1;
        http_pkt[2] = 6;
        http_pkt[236..240].copy_from_slice(&DHCP_MAGIC_COOKIE);
        push_opt(&mut http_pkt, OPT_MSG_TYPE, &[DHCP_DISCOVER]);
        push_opt(&mut http_pkt, OPT_VENDOR_CLASS, b"HTTPClient:Arch:00016:UNDI:003001");
        push_opt(&mut http_pkt, OPT_CLIENT_ARCH, &16u16.to_be_bytes());
        http_pkt.push(OPT_END);
        let http_parsed = parse_dhcp_packet(&http_pkt).unwrap();
        assert_eq!(
            select_boot_file(&http_parsed, server_ip, &cfg),
            "http://192.168.8.17:8080/efi/bootmgfw.efi"
        );
    }

    #[tokio::test]
    async fn full_dhcp_60_concurrent_clients() {
        let mut cfg = ServerConfig::default();
        cfg.dhcp_mode = DhcpMode::Full;
        cfg.dhcp_pool_start = "10.10.0.10".to_string();
        cfg.dhcp_pool_end = "10.10.0.100".to_string();

        let cfg = Arc::new(cfg);
        let server_ip = Ipv4Addr::new(10, 10, 0, 1);
        let pool = Arc::new(Mutex::new(LeasePool::new(
            Ipv4Addr::new(10, 10, 0, 10),
            Ipv4Addr::new(10, 10, 0, 100),
            3600,
        )
        .unwrap()));
        let metrics = Arc::new(DhcpMetrics::default());

        let mut handles = Vec::new();
        for i in 0u8..60 {
            let c = Arc::clone(&cfg);
            let p = Arc::clone(&pool);
            let m = Arc::clone(&metrics);
            handles.push(tokio::spawn(async move {
                let mac = [0xDE, 0xAD, 0xBE, 0xEF, 0x00, i];
                let disc = make_discover(mac, 1000 + i as u32, true, Some(7));
                let src: SocketAddr = "127.0.0.1:41000".parse().unwrap();
                let (bytes, _) = process_dhcp_packet(&disc, src, &c, &[], server_ip, &p, &m, false)
                    .await
                    .expect("expected offer");
                parse_dhcp_packet(&bytes).unwrap().yiaddr
            }));
        }

        let mut ips = std::collections::HashSet::new();
        for h in handles {
            ips.insert(h.await.unwrap());
        }
        assert_eq!(ips.len(), 60, "all 60 clients must get unique IPs");
        assert_eq!(metrics.offers_sent.load(Ordering::Relaxed), 60);
    }
}
