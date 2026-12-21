//! LAN discovery over UDP broadcast.
//!
//! Viewers send a probe out of every LAN interface (Wi-Fi and Ethernet,
//! never a VPN) to that interface's broadcast address once a second. A
//! room host answers each probe with an `Announce`. A room that stops
//! answering drops off the list after a few seconds.

use std::{
    collections::HashMap,
    net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use parking_lot::Mutex;
use socket2::{Domain, Protocol, Socket, Type};

use crate::{
    netif::{self, NetworkSnapshot},
    protocol::{Announce, DISCOVERY_PORT, MAGIC_ANNOUNCE, MAGIC_PROBE, Probe},
};

const PROBE_EVERY: Duration = Duration::from_millis(1000);
const EXPIRE_AFTER: Duration = Duration::from_millis(3500);

// ---------------------------------------------------------------------------
// Sharer side: answer probes.

pub struct Responder {
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Responder {
    pub fn start(announce: Arc<Mutex<Announce>>) -> anyhow::Result<Self> {
        let sock = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
        sock.set_reuse_address(true)?;
        #[cfg(all(unix, not(any(target_os = "solaris", target_os = "illumos"))))]
        sock.set_reuse_port(true)?;
        sock.set_broadcast(true)?;
        sock.bind(&SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, DISCOVERY_PORT).into())?;
        let sock: UdpSocket = sock.into();
        sock.set_read_timeout(Some(Duration::from_millis(300)))?;

        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = stop.clone();
        let thread = thread::Builder::new().name("discovery-responder".into()).spawn(move || {
            let mut buf = [0u8; 2048];
            let mut net = netif::snapshot();
            let mut net_at = Instant::now();
            while !stop2.load(Ordering::Relaxed) {
                let Ok((n, from)) = sock.recv_from(&mut buf) else { continue };
                if !buf[..n].starts_with(MAGIC_PROBE) {
                    continue;
                }
                let IpAddr::V4(from_ip) = from.ip() else { continue };
                if net_at.elapsed() > Duration::from_secs(3) {
                    net = netif::snapshot();
                    net_at = Instant::now();
                }
                // Only answer peers on our own LAN: probes that arrived
                // through a VPN tunnel are ignored.
                if !net.is_local_peer(from_ip) {
                    continue;
                }
                let payload = {
                    let a = announce.lock();
                    serde_json::to_vec(&*a).unwrap_or_default()
                };
                let mut msg = Vec::with_capacity(MAGIC_ANNOUNCE.len() + payload.len());
                msg.extend_from_slice(MAGIC_ANNOUNCE);
                msg.extend_from_slice(&payload);
                let _ = sock.send_to(&msg, from);
            }
        })?;
        Ok(Self { stop, thread: Some(thread) })
    }
}

impl Drop for Responder {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

// ---------------------------------------------------------------------------
// Viewer side: probe and collect answers.

#[derive(Clone, Debug)]
pub struct FoundServer {
    pub announce: Announce,
    pub addr: SocketAddr,
    /// Local interface the answer came in on ("Wi-Fi", "Ethernet", "This device").
    pub via: String,
    pub last_seen: Instant,
}

#[derive(Default)]
pub struct ScanState {
    pub servers: Vec<FoundServer>,
    pub network: NetworkSnapshot,
}

pub struct Scanner {
    pub state: Arc<Mutex<ScanState>>,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

struct ProbeSocket {
    sock: UdpSocket,
    target: SocketAddr,
    via: String,
}

fn probe_socket(bind_ip: Ipv4Addr, target: Ipv4Addr, via: String) -> Option<ProbeSocket> {
    let sock = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP)).ok()?;
    sock.set_broadcast(true).ok()?;
    sock.bind(&SocketAddrV4::new(bind_ip, 0).into()).ok()?;
    sock.set_nonblocking(true).ok()?;
    Some(ProbeSocket { sock: sock.into(), target: SocketAddrV4::new(target, DISCOVERY_PORT).into(), via })
}

impl Scanner {
    pub fn start(my_name: String, on_change: impl Fn() + Send + 'static) -> Self {
        let state = Arc::new(Mutex::new(ScanState::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let (state2, stop2) = (state.clone(), stop.clone());
        let thread = thread::Builder::new()
            .name("discovery-scanner".into())
            .spawn(move || scan_loop(my_name, state2, stop2, on_change))
            .expect("spawn scanner");
        Self { state, stop, thread: Some(thread) }
    }
}

impl Drop for Scanner {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn scan_loop(my_name: String, state: Arc<Mutex<ScanState>>, stop: Arc<AtomicBool>, on_change: impl Fn()) {
    let probe = {
        let mut p = MAGIC_PROBE.to_vec();
        p.extend(serde_json::to_vec(&Probe { name: my_name }).unwrap_or_default());
        p
    };
    let mut sockets: Vec<ProbeSocket> = Vec::new();
    let mut socket_key = String::new();
    let mut last_probe = Instant::now() - PROBE_EVERY;
    let mut found: HashMap<String, FoundServer> = HashMap::new();
    let mut buf = [0u8; 4096];

    while !stop.load(Ordering::Relaxed) {
        let mut changed = false;

        if last_probe.elapsed() >= PROBE_EVERY {
            last_probe = Instant::now();
            // Re-read interfaces every round: Wi-Fi may roam, a cable may be
            // plugged in, a VPN may come up.
            let net = netif::snapshot();
            let key: String = net.lan.iter().map(|i| format!("{}={};", i.name, i.ip)).collect();
            if key != socket_key {
                socket_key = key;
                sockets.clear();
                for i in &net.lan {
                    let via = format!("{} · {}", i.kind.label(), i.name);
                    if let Some(s) = probe_socket(i.ip, i.broadcast, via) {
                        sockets.push(s);
                    }
                }
                // Same machine, for testing with one computer.
                if let Some(s) = probe_socket(Ipv4Addr::LOCALHOST, Ipv4Addr::LOCALHOST, "This device".into()) {
                    sockets.push(s);
                }
            }
            for s in &sockets {
                let _ = s.sock.send_to(&probe, s.target);
            }
            let before = found.len();
            found.retain(|_, f| f.last_seen.elapsed() < EXPIRE_AFTER);
            changed |= found.len() != before;
            state.lock().network = net;
        }

        for s in &sockets {
            while let Ok((n, from)) = s.sock.recv_from(&mut buf) {
                let msg = &buf[..n];
                if !msg.starts_with(MAGIC_ANNOUNCE) {
                    continue;
                }
                let Ok(announce) = serde_json::from_slice::<Announce>(&msg[MAGIC_ANNOUNCE.len()..]) else {
                    continue;
                };
                let addr = SocketAddr::new(from.ip(), announce.port);
                let is_loop = from.ip().is_loopback();
                let entry = found.get(&announce.id);
                // The same sharer can answer on several paths (loopback,
                // Ethernet, Wi-Fi). Keep the first real LAN path we saw.
                let replace = match entry {
                    None => true,
                    Some(e) => e.addr == addr || (e.addr.ip().is_loopback() && !is_loop),
                };
                if replace {
                    changed |= entry.map(|e| e.announce != announce || e.addr != addr).unwrap_or(true);
                    found.insert(
                        announce.id.clone(),
                        FoundServer { announce, addr, via: s.via.clone(), last_seen: Instant::now() },
                    );
                } else if let Some(e) = found.get_mut(&announce.id) {
                    e.last_seen = Instant::now();
                }
            }
        }

        if changed {
            let mut list: Vec<FoundServer> = found.values().cloned().collect();
            list.sort_by_key(|s| s.announce.room.to_lowercase());
            state.lock().servers = list;
            on_change();
        }
        thread::sleep(Duration::from_millis(30));
    }
}
