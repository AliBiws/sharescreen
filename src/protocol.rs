//! Wire protocol.
//!
//! TCP stream: every message is `[kind: u8][len: u32 LE][payload: len bytes]`.
//! UDP discovery: `MAGIC_PROBE` / `MAGIC_ANNOUNCE` prefix followed by JSON.
//!
//! A room has one host (the computer that started it). Everyone, the host
//! included, connects to the host over TCP. Presenters upload their screen as
//! FRAME messages; the host relays each presenter's screen to whoever
//! subscribed to it as STREAM messages.

use std::io::{self, Read, Write};

use serde::{Deserialize, Serialize};

pub const PROTOCOL_VERSION: u32 = 2;
pub const TCP_PORT: u16 = 47800;
pub const DISCOVERY_PORT: u16 = 47801;

pub const MAGIC_PROBE: &[u8] = b"SSCR2?";
pub const MAGIC_ANNOUNCE: &[u8] = b"SSCR2!";

/// Largest message we accept; guards against garbage on the socket.
const MAX_MSG: u32 = 64 * 1024 * 1024;

pub mod kind {
    /// participant -> host, JSON `Join`
    pub const JOIN: u8 = 1;
    /// host -> participant, JSON `Welcome`
    pub const WELCOME: u8 = 2;
    /// host -> participant, JSON `Reject`; the connection then closes
    pub const REJECT: u8 = 3;
    /// host -> participant, JSON `Roster`
    pub const ROSTER: u8 = 4;
    /// participant -> host: I am presenting now (empty)
    pub const SHARE_START: u8 = 5;
    /// participant -> host: I stopped presenting (empty).
    /// host -> participant: the host stopped your presentation (empty).
    pub const SHARE_STOP: u8 = 6;
    /// participant -> host: my screen, FRAME payload
    pub const FRAME: u8 = 7;
    /// host -> participant: `presenter id u32 LE` + FRAME payload
    pub const STREAM: u8 = 8;
    /// participant -> host, JSON `Vec<u32>`: presenters I want to watch
    pub const SUBSCRIBE: u8 = 9;
    pub const PING: u8 = 10;
    pub const PONG: u8 = 11;
    /// participant (host only) -> host, JSON `HostCmd`
    pub const HOST_CMD: u8 = 12;
    /// host -> participant, JSON `Notice`
    pub const NOTICE: u8 = 13;
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Join {
    pub version: u32,
    pub name: String,
    pub os: String,
    #[serde(default)]
    pub pin: String,
    /// Secret known only to the app that runs the room: grants host rights.
    #[serde(default)]
    pub host_token: Option<String>,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Welcome {
    pub version: u32,
    pub your_id: u32,
    pub room: String,
    pub pin: Option<String>,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RejectCode {
    WrongPin,
    TooManyTries,
    Version,
    Locked,
    Removed,
    Ended,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Reject {
    pub code: RejectCode,
    pub message: String,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct Participant {
    pub id: u32,
    pub name: String,
    pub os: String,
    pub is_host: bool,
    pub presenting: bool,
    pub width: u32,
    pub height: u32,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq)]
pub struct Roster {
    pub participants: Vec<Participant>,
    pub locked: bool,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(rename_all = "snake_case", tag = "cmd", content = "arg")]
pub enum HostCmd {
    StopPresenting(u32),
    Remove(u32),
    SetLocked(bool),
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Notice {
    pub text: String,
}

/// Room announcement, reply to a discovery probe.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct Announce {
    pub id: String,
    pub room: String,
    pub host: String,
    pub os: String,
    pub port: u16,
    pub pin_required: bool,
    pub locked: bool,
    pub participants: u32,
    pub presenting: u32,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Probe {
    pub name: String,
}

pub fn write_msg(w: &mut impl Write, kind: u8, payload: &[u8]) -> io::Result<()> {
    let mut head = [0u8; 5];
    head[0] = kind;
    head[1..5].copy_from_slice(&(payload.len() as u32).to_le_bytes());
    w.write_all(&head)?;
    w.write_all(payload)
}

pub fn read_msg(r: &mut impl Read, buf: &mut Vec<u8>) -> io::Result<u8> {
    let mut head = [0u8; 5];
    r.read_exact(&mut head)?;
    let len = u32::from_le_bytes([head[1], head[2], head[3], head[4]]);
    if len > MAX_MSG {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "message too large"));
    }
    buf.resize(len as usize, 0);
    r.read_exact(buf)?;
    Ok(head[0])
}

pub fn json<T: Serialize>(v: &T) -> Vec<u8> {
    serde_json::to_vec(v).unwrap_or_default()
}

/// One JPEG-compressed rectangle of the screen.
pub struct Tile<'a> {
    pub x: u16,
    pub y: u16,
    pub w: u16,
    pub h: u16,
    pub jpeg: &'a [u8],
}

/// Cursor position in frame pixels, drawn by the viewer when the capture
/// backend does not paint the cursor into the image itself.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Cursor {
    pub visible: bool,
    pub x: i32,
    pub y: i32,
}

/// FRAME payload layout:
/// `seq u64 | width u16 | height u16 | cursor_visible u8 | cursor_x i32 | cursor_y i32 | tiles u16`
/// then per tile `x u16 | y u16 | w u16 | h u16 | len u32 | jpeg bytes`.
pub fn encode_frame(out: &mut Vec<u8>, seq: u64, width: u16, height: u16, cursor: Cursor, tiles: &[Tile<'_>]) {
    out.clear();
    out.extend_from_slice(&seq.to_le_bytes());
    out.extend_from_slice(&width.to_le_bytes());
    out.extend_from_slice(&height.to_le_bytes());
    out.push(cursor.visible as u8);
    out.extend_from_slice(&cursor.x.to_le_bytes());
    out.extend_from_slice(&cursor.y.to_le_bytes());
    out.extend_from_slice(&(tiles.len() as u16).to_le_bytes());
    for t in tiles {
        out.extend_from_slice(&t.x.to_le_bytes());
        out.extend_from_slice(&t.y.to_le_bytes());
        out.extend_from_slice(&t.w.to_le_bytes());
        out.extend_from_slice(&t.h.to_le_bytes());
        out.extend_from_slice(&(t.jpeg.len() as u32).to_le_bytes());
        out.extend_from_slice(t.jpeg);
    }
}

pub struct FrameHeader {
    pub width: u16,
    pub height: u16,
    pub cursor: Cursor,
}

pub fn decode_frame(buf: &[u8]) -> io::Result<(FrameHeader, Vec<Tile<'_>>)> {
    let bad = || io::Error::new(io::ErrorKind::InvalidData, "malformed frame");
    let mut p = 0usize;
    let mut take = |n: usize| -> io::Result<&[u8]> {
        let s = buf.get(p..p + n).ok_or_else(bad)?;
        p += n;
        Ok(s)
    };
    let _seq = u64::from_le_bytes(take(8)?.try_into().unwrap());
    let width = u16::from_le_bytes(take(2)?.try_into().unwrap());
    let height = u16::from_le_bytes(take(2)?.try_into().unwrap());
    let visible = take(1)?[0] != 0;
    let cx = i32::from_le_bytes(take(4)?.try_into().unwrap());
    let cy = i32::from_le_bytes(take(4)?.try_into().unwrap());
    let n = u16::from_le_bytes(take(2)?.try_into().unwrap()) as usize;
    let mut tiles = Vec::with_capacity(n);
    for _ in 0..n {
        let x = u16::from_le_bytes(take(2)?.try_into().unwrap());
        let y = u16::from_le_bytes(take(2)?.try_into().unwrap());
        let w = u16::from_le_bytes(take(2)?.try_into().unwrap());
        let h = u16::from_le_bytes(take(2)?.try_into().unwrap());
        let len = u32::from_le_bytes(take(4)?.try_into().unwrap()) as usize;
        let jpeg = take(len)?;
        if w == 0 || h == 0 || x as u32 + w as u32 > width as u32 || y as u32 + h as u32 > height as u32 {
            return Err(bad());
        }
        tiles.push(Tile { x, y, w, h, jpeg });
    }
    Ok((FrameHeader { width, height, cursor: Cursor { visible, x: cx, y: cy } }, tiles))
}

pub fn os_name() -> String {
    match std::env::consts::OS {
        "macos" => "macOS".into(),
        "windows" => "Windows".into(),
        "linux" => "Linux".into(),
        other => other.into(),
    }
}

pub fn device_name() -> String {
    let raw = gethostname::gethostname().to_string_lossy().to_string();
    let trimmed = raw.trim_end_matches(".local").trim();
    if trimmed.is_empty() { "My computer".into() } else { trimmed.into() }
}

/// Random number from the OS-seeded hasher (no extra dependency needed).
pub fn random_u64() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos());
    h.write_usize(&h as *const _ as usize);
    h.finish()
}

/// A random 6-digit room PIN.
pub fn random_pin() -> String {
    format!("{:06}", random_u64() % 1_000_000)
}

/// Compare secrets without leaking how many leading characters matched.
pub fn secret_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_roundtrip() {
        let jpeg = [9u8; 10];
        let tiles = [Tile { x: 0, y: 0, w: 4, h: 4, jpeg: &jpeg }];
        let mut out = Vec::new();
        encode_frame(&mut out, 7, 8, 8, Cursor { visible: true, x: 3, y: 4 }, &tiles);
        let (h, t) = decode_frame(&out).unwrap();
        assert_eq!((h.width, h.height, h.cursor.x, h.cursor.y), (8, 8, 3, 4));
        assert_eq!(t[0].jpeg, &jpeg);
        assert!(decode_frame(&out[..out.len() - 1]).is_err());
    }

    #[test]
    fn host_cmd_json() {
        let s = serde_json::to_string(&HostCmd::Remove(3)).unwrap();
        assert_eq!(s, r#"{"cmd":"remove","arg":3}"#);
    }

    #[test]
    fn secrets() {
        assert!(secret_eq("123456", "123456"));
        assert!(!secret_eq("123456", "123457"));
        assert!(!secret_eq("12345", "123456"));
    }
}
