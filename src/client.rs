//! Participant: joins a room, presents its own screen, and receives the
//! screens of the people it watches.

use std::{
    collections::HashMap,
    io::{BufReader, BufWriter, Write},
    net::{IpAddr, Shutdown, SocketAddr, TcpStream},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use parking_lot::Mutex;
use rayon::prelude::*;
use socket2::{Domain, Protocol, Socket, Type};
use zune_jpeg::{
    JpegDecoder,
    zune_core::{bytestream::ZCursor, colorspace::ColorSpace, options::DecoderOptions},
};

use crate::{
    encoder::{EncoderConfig, EncoderStats, ScreenEncoder},
    netif,
    protocol::{self, Cursor, HostCmd, Join, Notice, Participant, Reject, RejectCode, Roster, Welcome, kind},
    scene::{Outbox, SendState},
};

#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    Connecting,
    Connected,
    Closed { message: String, code: Option<RejectCode> },
}

#[derive(Clone, Copy, Debug)]
pub struct DirtyRect {
    pub x: usize,
    pub y: usize,
    pub w: usize,
    pub h: usize,
}

/// One presenter's screen, as received.
pub struct StreamView {
    pub width: usize,
    pub height: usize,
    pub rgba: Vec<u8>,
    pub dirty: Vec<DirtyRect>,
    /// Whole image must be re-uploaded (new size or too many small rects).
    pub full_dirty: bool,
    pub cursor: Cursor,
    pub fps: f32,
    frames: u32,
    window: Instant,
}

impl Default for StreamView {
    fn default() -> Self {
        Self {
            width: 0,
            height: 0,
            rgba: Vec::new(),
            dirty: Vec::new(),
            full_dirty: false,
            cursor: Cursor::default(),
            fps: 0.0,
            frames: 0,
            window: Instant::now(),
        }
    }
}

pub struct ClientState {
    pub status: Status,
    pub room: String,
    pub pin: Option<String>,
    pub my_id: u32,
    pub roster: Roster,
    pub streams: HashMap<u32, StreamView>,
    /// Network path used, e.g. "Wi-Fi · en0".
    pub via: String,
    pub rtt_ms: f32,
    pub mbps_in: f32,
    pub mbps_out: f32,
    pub notices: Vec<(String, Instant)>,
    pub presenting: bool,
}

impl ClientState {
    pub fn me(&self) -> Option<&Participant> {
        self.roster.participants.iter().find(|p| p.id == self.my_id)
    }
    pub fn is_host(&self) -> bool {
        self.me().map(|p| p.is_host).unwrap_or(false)
    }
}

pub struct ClientSession {
    pub state: Arc<Mutex<ClientState>>,
    outbox: Arc<Outbox>,
    encoder: Arc<Mutex<Option<ScreenEncoder>>>,
    stop: Arc<AtomicBool>,
    stream: Arc<Mutex<Option<TcpStream>>>,
    ctx: egui::Context,
    subscribed: Vec<u32>,
}

impl ClientSession {
    pub fn connect(
        addr: SocketAddr,
        room: String,
        my_name: String,
        pin: String,
        host_token: Option<String>,
        ctx: egui::Context,
    ) -> Self {
        let state = Arc::new(Mutex::new(ClientState {
            status: Status::Connecting,
            room,
            pin: None,
            my_id: 0,
            roster: Roster::default(),
            streams: HashMap::new(),
            via: String::new(),
            rtt_ms: 0.0,
            mbps_in: 0.0,
            mbps_out: 0.0,
            notices: Vec::new(),
            presenting: false,
        }));
        let outbox = Arc::new(Outbox::default());
        let encoder: Arc<Mutex<Option<ScreenEncoder>>> = Arc::default();
        let stop = Arc::new(AtomicBool::new(false));
        let stream = Arc::new(Mutex::new(None));
        {
            let (state, outbox, encoder, stop, stream, ctx) =
                (state.clone(), outbox.clone(), encoder.clone(), stop.clone(), stream.clone(), ctx.clone());
            thread::Builder::new()
                .name("client-net".into())
                .spawn(move || {
                    let join = Join {
                        version: protocol::PROTOCOL_VERSION,
                        name: my_name,
                        os: protocol::os_name(),
                        pin,
                        host_token,
                    };
                    let res = run(addr, join, &state, &outbox, &encoder, &stream, &ctx);
                    outbox.close();
                    // Stop presenting: dropping the encoder stops capture.
                    let enc = encoder.lock().take();
                    drop(enc);
                    let status = match res {
                        Ok(r) => Status::Closed { message: r.message, code: Some(r.code) },
                        Err(_) if stop.load(Ordering::Relaxed) => {
                            Status::Closed { message: "You left the room.".into(), code: None }
                        }
                        Err(e) => Status::Closed { message: friendly_error(&e), code: None },
                    };
                    let mut st = state.lock();
                    st.status = status;
                    st.presenting = false;
                    drop(st);
                    ctx.request_repaint();
                })
                .expect("spawn client");
        }
        Self { state, outbox, encoder, stop, stream, ctx, subscribed: Vec::new() }
    }

    /// Tell the host whose screens we want to receive.
    pub fn subscribe(&mut self, mut ids: Vec<u32>) {
        ids.sort_unstable();
        ids.dedup();
        if ids != self.subscribed {
            self.outbox.push(kind::SUBSCRIBE, protocol::json(&ids));
            self.subscribed = ids;
        }
    }

    pub fn start_presenting(&self, cfg: EncoderConfig) -> anyhow::Result<()> {
        if self.encoder.lock().is_some() {
            return Ok(());
        }
        self.outbox.push(kind::SHARE_START, Vec::new());
        let ctx = self.ctx.clone();
        match ScreenEncoder::start(cfg, self.outbox.clone(), move || ctx.request_repaint()) {
            Ok(enc) => {
                *self.encoder.lock() = Some(enc);
                self.state.lock().presenting = true;
                Ok(())
            }
            Err(e) => {
                self.outbox.push(kind::SHARE_STOP, Vec::new());
                Err(e)
            }
        }
    }

    pub fn stop_presenting(&self) {
        let enc = self.encoder.lock().take();
        drop(enc);
        self.state.lock().presenting = false;
        self.outbox.push(kind::SHARE_STOP, Vec::new());
    }

    pub fn encoder_stats(&self) -> Option<EncoderStats> {
        self.encoder.lock().as_ref().map(|e| e.stats.lock().clone())
    }

    pub fn host_cmd(&self, cmd: HostCmd) {
        self.outbox.push(kind::HOST_CMD, protocol::json(&cmd));
    }
}

impl Drop for ClientSession {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.outbox.close();
        let enc = self.encoder.lock().take();
        drop(enc);
        if let Some(s) = self.stream.lock().take() {
            let _ = s.shutdown(Shutdown::Both);
        }
    }
}

fn friendly_error(e: &anyhow::Error) -> String {
    if let Some(io) = e.downcast_ref::<std::io::Error>() {
        use std::io::ErrorKind::*;
        return match io.kind() {
            ConnectionRefused => "Connection refused. Is the room still open?".into(),
            TimedOut | WouldBlock => {
                "Could not reach the room. Check that both computers are on the same network and the firewall allows ShareScreen.".into()
            }
            UnexpectedEof | ConnectionReset | ConnectionAborted | BrokenPipe => "Connection to the room was lost.".into(),
            _ => format!("Connection error: {io}"),
        };
    }
    format!("{e:#}")
}

/// Open a TCP connection that leaves through the LAN interface facing `addr`,
/// never through a VPN tunnel, even if the VPN claims the default route.
fn connect_lan(addr: SocketAddr) -> anyhow::Result<(TcpStream, String)> {
    let sock = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP))?;
    let mut via = String::from("This device");
    if let IpAddr::V4(ip) = addr.ip()
        && !ip.is_loopback()
    {
        let net = netif::snapshot();
        if let Some(lan) = net.route_for(ip) {
            via = format!("{} · {}", lan.kind.label(), lan.name);
            #[cfg(any(target_os = "macos", target_os = "ios"))]
            if let Some(idx) = lan.index.and_then(std::num::NonZeroU32::new) {
                let _ = sock.bind_device_by_index_v4(Some(idx));
            }
            sock.bind(&SocketAddr::new(IpAddr::V4(lan.ip), 0).into())?;
        } else {
            via = "Routed network".into();
        }
    }
    sock.connect_timeout(&addr.into(), Duration::from_secs(4))?;
    Ok((sock.into(), via))
}

/// Runs the connection. Returns the host's reason when the host closes it.
fn run(
    addr: SocketAddr,
    join: Join,
    state: &Mutex<ClientState>,
    outbox: &Arc<Outbox>,
    encoder: &Mutex<Option<ScreenEncoder>>,
    stream_slot: &Mutex<Option<TcpStream>>,
    ctx: &egui::Context,
) -> anyhow::Result<Reject> {
    let (stream, via) = connect_lan(addr)?;
    stream.set_nodelay(true)?;
    let _ = socket2::SockRef::from(&stream).set_recv_buffer_size(4 * 1024 * 1024);
    let _ = socket2::SockRef::from(&stream).set_send_buffer_size(4 * 1024 * 1024);
    *stream_slot.lock() = Some(stream.try_clone()?);

    let mut writer = BufWriter::with_capacity(256 * 1024, stream.try_clone()?);
    protocol::write_msg(&mut writer, kind::JOIN, &protocol::json(&join))?;
    writer.flush()?;

    let mut reader = BufReader::with_capacity(1 << 20, stream.try_clone()?);
    let mut buf = Vec::new();
    stream.set_read_timeout(Some(Duration::from_secs(8)))?;
    match protocol::read_msg(&mut reader, &mut buf)? {
        kind::WELCOME => {
            let w: Welcome = serde_json::from_slice(&buf)?;
            let mut s = state.lock();
            s.my_id = w.your_id;
            s.room = w.room;
            s.pin = w.pin;
            s.via = via;
            s.status = Status::Connected;
        }
        kind::REJECT => return Ok(serde_json::from_slice(&buf)?),
        _ => anyhow::bail!("unexpected reply from the room"),
    }
    stream.set_read_timeout(None)?;
    ctx.request_repaint();

    let bytes_out = Arc::new(AtomicU64::new(0));
    let epoch = Instant::now();
    let writer_thread = {
        let (outbox, bytes_out) = (outbox.clone(), bytes_out.clone());
        thread::Builder::new().name("client-writer".into()).spawn(move || {
            let _ = write_loop(writer, &outbox, &bytes_out, epoch);
            outbox.close();
        })?
    };

    let result = read_loop(&mut reader, &mut buf, state, encoder, &bytes_out, epoch, ctx);
    outbox.close();
    let _ = stream.shutdown(Shutdown::Both);
    let _ = writer_thread.join();
    result
}

fn write_loop(
    mut w: BufWriter<TcpStream>,
    outbox: &Outbox,
    bytes_out: &AtomicU64,
    epoch: Instant,
) -> std::io::Result<()> {
    let mut send = SendState::default();
    let mut frame = Vec::with_capacity(1 << 20);
    let mut last_ping = Instant::now() - Duration::from_secs(2);
    loop {
        let (control, has_frame) = {
            let mut st = outbox.state.lock();
            loop {
                if st.closed {
                    return Ok(());
                }
                if !st.control.is_empty()
                    || !send.is_current(&st.scene)
                    || last_ping.elapsed() >= Duration::from_secs(1)
                {
                    break;
                }
                outbox.wait(&mut st, Duration::from_millis(200));
            }
            let control: Vec<(u8, Vec<u8>)> = st.control.drain(..).collect();
            let has = send.collect(&st.scene, &mut frame);
            (control, has)
        };
        let mut n = 0u64;
        for (k, p) in &control {
            protocol::write_msg(&mut w, *k, p)?;
            n += p.len() as u64 + 5;
        }
        if has_frame {
            protocol::write_msg(&mut w, kind::FRAME, &frame)?;
            n += frame.len() as u64 + 5;
        }
        if last_ping.elapsed() >= Duration::from_secs(1) {
            last_ping = Instant::now();
            let t = epoch.elapsed().as_micros() as u64;
            protocol::write_msg(&mut w, kind::PING, &t.to_le_bytes())?;
        }
        // Blocks while the network is busy; meanwhile the encoder keeps
        // updating the scene, so the next round sends only the newest tiles.
        w.flush()?;
        bytes_out.fetch_add(n, Ordering::Relaxed);
    }
}

fn read_loop(
    reader: &mut impl std::io::Read,
    buf: &mut Vec<u8>,
    state: &Mutex<ClientState>,
    encoder: &Mutex<Option<ScreenEncoder>>,
    bytes_out: &AtomicU64,
    epoch: Instant,
    ctx: &egui::Context,
) -> anyhow::Result<Reject> {
    let mut bytes_in = 0u64;
    let mut window = Instant::now();
    loop {
        let k = protocol::read_msg(reader, buf)?;
        bytes_in += buf.len() as u64 + 5;
        match k {
            kind::STREAM if buf.len() > 4 => {
                let sid = u32::from_le_bytes(buf[..4].try_into().unwrap());
                let (head, tiles) = protocol::decode_frame(&buf[4..])?;
                let decoded: Vec<(protocol::Tile<'_>, Option<Vec<u8>>)> = tiles
                    .into_par_iter()
                    .map(|t| {
                        let px = decode_jpeg(t.jpeg, t.w as usize, t.h as usize);
                        (t, px)
                    })
                    .collect();
                let mut st = state.lock();
                let presenting = st.roster.participants.iter().any(|p| p.id == sid && p.presenting);
                if presenting {
                    apply(st.streams.entry(sid).or_default(), &head, decoded);
                }
                drop(st);
                ctx.request_repaint();
            }
            kind::ROSTER => {
                let roster: Roster = serde_json::from_slice(buf)?;
                let mut st = state.lock();
                st.streams.retain(|id, _| roster.participants.iter().any(|p| p.id == *id && p.presenting));
                st.roster = roster;
                drop(st);
                ctx.request_repaint();
            }
            kind::PONG if buf.len() == 8 => {
                let sent = u64::from_le_bytes(buf[..8].try_into().unwrap());
                let rtt = (epoch.elapsed().as_micros() as u64).saturating_sub(sent) as f32 / 1000.0;
                let mut s = state.lock();
                s.rtt_ms = if s.rtt_ms == 0.0 { rtt } else { s.rtt_ms * 0.7 + rtt * 0.3 };
            }
            kind::SHARE_STOP => {
                let enc = encoder.lock().take();
                drop(enc);
                state.lock().presenting = false;
                ctx.request_repaint();
            }
            kind::NOTICE => {
                if let Ok(n) = serde_json::from_slice::<Notice>(buf) {
                    state.lock().notices.push((n.text, Instant::now()));
                    ctx.request_repaint();
                }
            }
            kind::REJECT => return Ok(serde_json::from_slice(buf)?),
            _ => {}
        }
        let el = window.elapsed().as_secs_f32();
        if el >= 1.0 {
            let mut s = state.lock();
            s.mbps_in = bytes_in as f32 * 8.0 / el / 1_000_000.0;
            s.mbps_out = bytes_out.swap(0, Ordering::Relaxed) as f32 * 8.0 / el / 1_000_000.0;
            for v in s.streams.values_mut() {
                let e = v.window.elapsed().as_secs_f32();
                v.fps = v.frames as f32 / e;
                v.frames = 0;
                v.window = Instant::now();
            }
            bytes_in = 0;
            window = Instant::now();
        }
    }
}

fn decode_jpeg(data: &[u8], w: usize, h: usize) -> Option<Vec<u8>> {
    let opts = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGBA);
    let mut dec = JpegDecoder::new_with_options(ZCursor::new(data), opts);
    let mut out = vec![0u8; w * h * 4];
    dec.decode_into(&mut out).ok()?;
    Some(out)
}

const MAX_RECTS: usize = 96;

fn apply(v: &mut StreamView, head: &protocol::FrameHeader, tiles: Vec<(protocol::Tile<'_>, Option<Vec<u8>>)>) {
    let (w, h) = (head.width as usize, head.height as usize);
    if v.width != w || v.height != h {
        v.width = w;
        v.height = h;
        v.rgba = vec![0; w * h * 4];
        v.dirty.clear();
        v.full_dirty = true;
    }
    v.cursor = head.cursor;
    if !tiles.is_empty() {
        v.frames += 1;
    }
    for (t, px) in tiles {
        let Some(px) = px else { continue };
        let (tx, ty, tw, th) = (t.x as usize, t.y as usize, t.w as usize, t.h as usize);
        for row in 0..th {
            let dst = ((ty + row) * w + tx) * 4;
            let src = row * tw * 4;
            v.rgba[dst..dst + tw * 4].copy_from_slice(&px[src..src + tw * 4]);
        }
        if !v.full_dirty {
            v.dirty.push(DirtyRect { x: tx, y: ty, w: tw, h: th });
            if v.dirty.len() > MAX_RECTS {
                v.dirty.clear();
                v.full_dirty = true;
            }
        }
    }
}
