//! Room host: accepts participants, checks the PIN, keeps the roster and
//! relays every presenter's screen to the participants watching it.
//!
//! One reader and one sender thread per participant. Readers merge incoming
//! screens into that presenter's `Scene`; senders wake on any change and send
//! each participant the newest tiles of the screens it subscribed to.

use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    io::{BufReader, BufWriter, Write},
    net::{IpAddr, Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use parking_lot::{Condvar, Mutex};

use crate::{
    discovery::Responder,
    netif,
    protocol::{
        self, Announce, HostCmd, Join, Notice, Participant, Reject, RejectCode, Roster, TCP_PORT, Welcome, kind,
    },
    scene::{Scene, SendState},
};

/// Wrong PINs allowed per address before a cool-down.
const MAX_PIN_TRIES: u32 = 5;
const PIN_COOLDOWN: Duration = Duration::from_secs(60);

#[derive(Clone, Debug)]
pub struct RoomConfig {
    pub name: String,
    pub host_name: String,
    /// None: anyone on the network can join.
    pub pin: Option<String>,
}

pub struct Room {
    pub port: u16,
    pub host_token: String,
    shared: Arc<RoomShared>,
    accept: Option<thread::JoinHandle<()>>,
    _responder: Responder,
}

struct RoomShared {
    inner: Mutex<RoomInner>,
    changed: Condvar,
    announce: Arc<Mutex<Announce>>,
    cfg: RoomConfig,
    host_token: String,
}

#[derive(Default)]
struct RoomInner {
    /// Bumps on any change; senders wake up and look.
    seq: u64,
    roster_seq: u64,
    next_id: u32,
    members: BTreeMap<u32, Member>,
    locked: bool,
    ended: bool,
    failures: HashMap<IpAddr, (u32, Instant)>,
}

struct Member {
    info: Participant,
    scene: Scene,
    subscribed: Vec<u32>,
    outbox: VecDeque<(u8, Vec<u8>)>,
    socket: TcpStream,
    /// Removed by the host: gone from the roster right away; the connection
    /// closes once the farewell message is delivered.
    removed: bool,
}

impl RoomInner {
    fn touch(&mut self, roster: bool) {
        self.seq += 1;
        if roster {
            self.roster_seq += 1;
        }
    }

    fn roster(&self) -> Roster {
        Roster {
            participants: self.members.values().filter(|m| !m.removed).map(|m| m.info.clone()).collect(),
            locked: self.locked,
        }
    }
}

impl RoomShared {
    fn notify(&self, inner: &RoomInner) {
        {
            let mut a = self.announce.lock();
            a.participants = inner.members.values().filter(|m| !m.removed).count() as u32;
            a.presenting = inner.members.values().filter(|m| !m.removed && m.info.presenting).count() as u32;
            a.locked = inner.locked;
        }
        self.changed.notify_all();
    }
}

impl Room {
    pub fn start(cfg: RoomConfig) -> anyhow::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::UNSPECIFIED, TCP_PORT))
            .or_else(|_| TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0)))?;
        let port = listener.local_addr()?.port();
        listener.set_nonblocking(true)?;

        let host_token = format!("{:016x}{:016x}", protocol::random_u64(), protocol::random_u64());
        let announce = Arc::new(Mutex::new(Announce {
            id: format!("{:016x}", protocol::random_u64()),
            room: cfg.name.clone(),
            host: cfg.host_name.clone(),
            os: protocol::os_name(),
            port,
            pin_required: cfg.pin.is_some(),
            locked: false,
            participants: 0,
            presenting: 0,
        }));
        let responder = Responder::start(announce.clone())?;
        let shared = Arc::new(RoomShared {
            inner: Mutex::new(RoomInner { next_id: 1, ..Default::default() }),
            changed: Condvar::new(),
            announce,
            cfg,
            host_token: host_token.clone(),
        });
        let s2 = shared.clone();
        let accept = thread::Builder::new().name("room-accept".into()).spawn(move || accept_loop(listener, s2))?;
        Ok(Self { port, host_token, shared, accept: Some(accept), _responder: responder })
    }
}

impl Drop for Room {
    fn drop(&mut self) {
        {
            let mut g = self.shared.inner.lock();
            g.ended = true;
            g.touch(false);
        }
        self.shared.changed.notify_all();
        // Give senders a moment to tell everyone the room ended.
        let deadline = Instant::now() + Duration::from_millis(1500);
        while Instant::now() < deadline && !self.shared.inner.lock().members.is_empty() {
            thread::sleep(Duration::from_millis(20));
        }
        for m in self.shared.inner.lock().members.values() {
            let _ = m.socket.shutdown(Shutdown::Both);
        }
        if let Some(t) = self.accept.take() {
            let _ = t.join();
        }
    }
}

fn accept_loop(listener: TcpListener, shared: Arc<RoomShared>) {
    let mut handles: Vec<thread::JoinHandle<()>> = Vec::new();
    let mut net = netif::snapshot();
    let mut net_at = Instant::now();
    loop {
        if shared.inner.lock().ended {
            break;
        }
        let (stream, addr) = match listener.accept() {
            Ok(c) => c,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(40));
                handles.retain(|h| !h.is_finished());
                continue;
            }
            Err(_) => continue,
        };
        if net_at.elapsed() > Duration::from_secs(3) {
            net = netif::snapshot();
            net_at = Instant::now();
        }
        // Only the local network: connections through a VPN are refused.
        let allowed = match addr.ip() {
            IpAddr::V4(ip) => net.is_local_peer(ip),
            IpAddr::V6(ip) => ip.is_loopback(),
        };
        if !allowed {
            let _ = stream.shutdown(Shutdown::Both);
            continue;
        }
        let s = shared.clone();
        if let Ok(h) = thread::Builder::new().name("room-member".into()).spawn(move || {
            let _ = handle_member(stream, addr, &s);
        }) {
            handles.push(h);
        }
    }
    for h in handles {
        let _ = h.join();
    }
}

fn reject(stream: &TcpStream, code: RejectCode, message: &str) -> anyhow::Result<()> {
    let mut w = stream;
    protocol::write_msg(&mut w, kind::REJECT, &protocol::json(&Reject { code, message: message.into() }))?;
    w.flush()?;
    close_gracefully(stream);
    Ok(())
}

/// Close after a final message so that it is actually delivered.
///
/// Closing a socket that still has unread incoming data (for example the
/// client's pings) makes Linux and Windows send a reset, which can destroy
/// the final message before the client reads it. So: send FIN, drain what
/// the client still sends until it closes its side (or a timeout), then close.
fn close_gracefully(stream: &TcpStream) {
    let _ = stream.shutdown(Shutdown::Write);
    let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut sink = [0u8; 16 * 1024];
    let mut r = stream;
    while Instant::now() < deadline {
        match std::io::Read::read(&mut r, &mut sink) {
            Ok(0) => break,
            Ok(_) => continue,
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => continue,
            Err(_) => break,
        }
    }
    let _ = stream.shutdown(Shutdown::Both);
}

fn handle_member(stream: TcpStream, addr: SocketAddr, shared: &RoomShared) -> anyhow::Result<()> {
    stream.set_nonblocking(false)?;
    stream.set_nodelay(true)?;
    let _ = socket2::SockRef::from(&stream).set_send_buffer_size(4 * 1024 * 1024);
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    stream.set_write_timeout(Some(Duration::from_secs(10)))?;

    let mut reader = BufReader::with_capacity(1 << 20, stream.try_clone()?);
    let mut buf = Vec::new();
    if protocol::read_msg(&mut reader, &mut buf)? != kind::JOIN {
        anyhow::bail!("bad handshake");
    }
    let join: Join = serde_json::from_slice(&buf)?;
    if join.version != protocol::PROTOCOL_VERSION {
        reject(&stream, RejectCode::Version, "This app is a different version. Update ShareScreen on both computers.")?;
        return Ok(());
    }
    let is_host = addr.ip().is_loopback()
        && join.host_token.as_deref().map(|t| protocol::secret_eq(t, &shared.host_token)).unwrap_or(false);

    let id = {
        let mut g = shared.inner.lock();
        if !is_host {
            let ip = addr.ip();
            if let Some((n, since)) = g.failures.get(&ip).copied() {
                if since.elapsed() > PIN_COOLDOWN {
                    g.failures.remove(&ip);
                } else if n >= MAX_PIN_TRIES {
                    drop(g);
                    reject(&stream, RejectCode::TooManyTries, "Too many wrong PINs. Wait a minute and try again.")?;
                    return Ok(());
                }
            }
            if let Some(pin) = &shared.cfg.pin
                && !protocol::secret_eq(join.pin.trim(), pin)
            {
                let e = g.failures.entry(ip).or_insert((0, Instant::now()));
                e.0 += 1;
                e.1 = Instant::now();
                drop(g);
                reject(&stream, RejectCode::WrongPin, "Wrong PIN.")?;
                return Ok(());
            }
            if g.locked {
                drop(g);
                reject(&stream, RejectCode::Locked, "The host locked this room.")?;
                return Ok(());
            }
            g.failures.remove(&ip);
        }
        let id = g.next_id;
        g.next_id += 1;
        let name = join.name.trim().chars().take(40).collect::<String>();
        let name = if name.is_empty() { addr.ip().to_string() } else { name };
        g.members.insert(
            id,
            Member {
                info: Participant {
                    id,
                    name,
                    os: join.os.chars().take(20).collect(),
                    is_host,
                    presenting: false,
                    width: 0,
                    height: 0,
                },
                scene: Scene::default(),
                subscribed: Vec::new(),
                outbox: VecDeque::new(),
                socket: stream.try_clone()?,
                removed: false,
            },
        );
        g.touch(true);
        shared.notify(&g);
        id
    };

    let mut writer = BufWriter::with_capacity(256 * 1024, stream.try_clone()?);
    let welcome = Welcome {
        version: protocol::PROTOCOL_VERSION,
        your_id: id,
        room: shared.cfg.name.clone(),
        pin: shared.cfg.pin.clone(),
    };
    let sent = protocol::write_msg(&mut writer, kind::WELCOME, &protocol::json(&welcome)).and_then(|_| writer.flush());
    stream.set_read_timeout(None)?;

    if sent.is_ok() {
        thread::scope(|scope| {
            let sender = scope.spawn(|| {
                match send_loop(id, writer, shared) {
                    // Final message sent (removed / room ended): half-close and
                    // let the reader drain until the client hangs up.
                    Ok(true) => {
                        let _ = stream.shutdown(Shutdown::Write);
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
                    }
                    _ => {
                        let _ = stream.shutdown(Shutdown::Both);
                    }
                }
            });
            let r = read_loop(id, &mut reader, shared);
            let _ = stream.shutdown(Shutdown::Both);
            {
                let mut g = shared.inner.lock();
                g.members.remove(&id);
                g.touch(true);
                shared.notify(&g);
            }
            let _ = sender.join();
            r
        })
    } else {
        let mut g = shared.inner.lock();
        g.members.remove(&id);
        g.touch(true);
        shared.notify(&g);
        Ok(())
    }
}

fn read_loop(id: u32, reader: &mut impl std::io::Read, shared: &RoomShared) -> anyhow::Result<()> {
    let mut buf = Vec::new();
    loop {
        let k = protocol::read_msg(reader, &mut buf)?;
        let mut g = shared.inner.lock();
        match g.members.get(&id) {
            None => return Ok(()),
            Some(m) if m.removed => continue, // drain until the client hangs up
            Some(_) => {}
        }
        match k {
            kind::FRAME => {
                let me = g.members.get_mut(&id).unwrap();
                // Only between SHARE_START and SHARE_STOP. Frames still in
                // flight after the host stopped this presentation are dropped,
                // so they cannot switch presenting back on.
                if !me.info.presenting || me.scene.apply_wire(&buf).is_err() {
                    continue;
                }
                let (w, h) = (me.scene.width as u32, me.scene.height as u32);
                let roster = me.info.width != w || me.info.height != h;
                me.info.width = w;
                me.info.height = h;
                g.touch(roster);
            }
            kind::SHARE_START => {
                let me = g.members.get_mut(&id).unwrap();
                me.info.presenting = true;
                g.touch(true);
            }
            kind::SHARE_STOP => {
                let me = g.members.get_mut(&id).unwrap();
                me.info.presenting = false;
                me.scene.clear();
                g.touch(true);
            }
            kind::SUBSCRIBE => {
                let ids: Vec<u32> = serde_json::from_slice(&buf).unwrap_or_default();
                g.members.get_mut(&id).unwrap().subscribed = ids.into_iter().take(64).collect();
                g.touch(false);
            }
            kind::PING => {
                let payload = buf.clone();
                g.members.get_mut(&id).unwrap().outbox.push_back((kind::PONG, payload));
                g.touch(false);
            }
            kind::HOST_CMD => {
                if !g.members[&id].info.is_host {
                    continue;
                }
                let Ok(cmd) = serde_json::from_slice::<HostCmd>(&buf) else { continue };
                match cmd {
                    HostCmd::StopPresenting(target) => {
                        if let Some(t) = g.members.get_mut(&target) {
                            t.info.presenting = false;
                            t.scene.clear();
                            t.outbox.push_back((kind::SHARE_STOP, Vec::new()));
                            let n = Notice { text: "The host stopped your presentation.".into() };
                            t.outbox.push_back((kind::NOTICE, protocol::json(&n)));
                        }
                    }
                    HostCmd::Remove(target) if target != id => {
                        if let Some(t) = g.members.get_mut(&target) {
                            let r = Reject {
                                code: RejectCode::Removed,
                                message: "The host removed you from the room.".into(),
                            };
                            t.outbox.push_back((kind::REJECT, protocol::json(&r)));
                            t.removed = true;
                            t.info.presenting = false;
                            t.scene.clear();
                        }
                    }
                    HostCmd::Remove(_) => {}
                    HostCmd::SetLocked(locked) => g.locked = locked,
                }
                g.touch(true);
            }
            _ => continue,
        }
        shared.notify(&g);
    }
}

/// Returns `Ok(true)` after sending a final REJECT (graceful close wanted).
fn send_loop(id: u32, mut w: BufWriter<TcpStream>, shared: &RoomShared) -> anyhow::Result<bool> {
    let mut last_seq = 0u64;
    let mut last_roster = 0u64;
    let mut streams: HashMap<u32, SendState> = HashMap::new();
    let mut frame = Vec::with_capacity(1 << 20);
    loop {
        let mut msgs: Vec<(u8, Vec<u8>)> = Vec::new();
        let mut close = false;
        {
            let mut g = shared.inner.lock();
            while g.seq == last_seq && !g.ended {
                shared.changed.wait_for(&mut g, Duration::from_millis(500));
            }
            last_seq = g.seq;
            if g.ended {
                let r = Reject { code: RejectCode::Ended, message: "The host ended the room.".into() };
                msgs.push((kind::REJECT, protocol::json(&r)));
                close = true;
            } else {
                let roster = (g.roster_seq != last_roster).then(|| g.roster());
                last_roster = g.roster_seq;
                let Some(me) = g.members.get_mut(&id) else { return Ok(false) };
                for m in me.outbox.drain(..) {
                    close |= m.0 == kind::REJECT;
                    msgs.push(m);
                }
                let subscribed = me.subscribed.clone();
                if let Some(r) = roster {
                    msgs.push((kind::ROSTER, protocol::json(&r)));
                }
                streams.retain(|sid, _| subscribed.contains(sid) && g.members.contains_key(sid));
                for sid in subscribed {
                    let Some(presenter) = g.members.get(&sid).filter(|m| !m.removed) else { continue };
                    if sid == id {
                        continue;
                    }
                    let st = streams.entry(sid).or_default();
                    if st.collect(&presenter.scene, &mut frame) {
                        let mut payload = Vec::with_capacity(frame.len() + 4);
                        payload.extend_from_slice(&sid.to_le_bytes());
                        payload.extend_from_slice(&frame);
                        msgs.push((kind::STREAM, payload));
                    }
                }
            }
        }
        // Writing happens outside the lock; a slow participant only delays
        // itself, and skips straight to the newest tiles next round.
        for (k, p) in &msgs {
            protocol::write_msg(&mut w, *k, p)?;
        }
        w.flush()?;
        if close {
            return Ok(true);
        }
    }
}
