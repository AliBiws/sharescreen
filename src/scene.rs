//! A shared screen as a grid of JPEG tiles, each with a version number.
//!
//! The sharer's encoder writes changed tiles into a `Scene`; the host keeps
//! one `Scene` per presenter and relays it. Every receiver tracks which tile
//! versions it already has (`SendState`), so it only ever gets the newest
//! version of tiles it has not seen: slow links skip stale frames instead of
//! building up lag.

use std::{collections::VecDeque, io, sync::Arc, time::Duration};

use parking_lot::{Condvar, Mutex};

use crate::protocol::{self, Cursor, Tile};

pub const TILE_W: u32 = 256;
pub const TILE_H: u32 = 128;

pub type Rect = (u32, u32, u32, u32);

pub fn tile_rects(w: u32, h: u32) -> Vec<Rect> {
    let mut v = Vec::new();
    let mut y = 0;
    while y < h {
        let th = TILE_H.min(h - y);
        let mut x = 0;
        while x < w {
            let tw = TILE_W.min(w - x);
            v.push((x, y, tw, th));
            x += tw;
        }
        y += th;
    }
    v
}

pub struct EncTile {
    pub rect: Rect,
    pub version: u64,
    pub jpeg: Arc<Vec<u8>>,
}

#[derive(Default)]
pub struct Scene {
    /// Bumps on every change (tiles or cursor).
    pub seq: u64,
    /// Bumps when the size changes or the share restarts: receivers then
    /// need every tile again.
    pub generation: u64,
    pub width: u16,
    pub height: u16,
    pub cursor: Cursor,
    pub tiles: Vec<EncTile>,
}

impl Scene {
    pub fn is_live(&self) -> bool {
        self.width > 0
    }

    /// Start over with a new size; all tiles empty.
    pub fn reset(&mut self, w: u32, h: u32) {
        self.generation += 1;
        self.seq += 1;
        self.width = w as u16;
        self.height = h as u16;
        self.tiles =
            tile_rects(w, h).into_iter().map(|rect| EncTile { rect, version: 0, jpeg: Arc::default() }).collect();
    }

    /// The share stopped.
    pub fn clear(&mut self) {
        self.generation += 1;
        self.seq += 1;
        self.width = 0;
        self.height = 0;
        self.tiles.clear();
        self.cursor = Cursor::default();
    }

    /// Host side: merge a FRAME received from a presenter.
    pub fn apply_wire(&mut self, payload: &[u8]) -> io::Result<()> {
        let (head, tiles) = protocol::decode_frame(payload)?;
        let (w, h) = (head.width as u32, head.height as u32);
        if w == 0 || h == 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "empty frame"));
        }
        if w != self.width as u32 || h != self.height as u32 {
            self.reset(w, h);
        }
        self.seq += 1;
        let seq = self.seq;
        let cols = w.div_ceil(TILE_W);
        for t in tiles {
            let (x, y) = (t.x as u32, t.y as u32);
            if x % TILE_W != 0 || y % TILE_H != 0 {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "tile off grid"));
            }
            let idx = ((y / TILE_H) * cols + x / TILE_W) as usize;
            let Some(slot) = self.tiles.get_mut(idx) else {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "tile out of range"));
            };
            if slot.rect != (x, y, t.w as u32, t.h as u32) {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "tile size mismatch"));
            }
            slot.version = seq;
            slot.jpeg = Arc::new(t.jpeg.to_vec());
        }
        self.cursor = head.cursor;
        Ok(())
    }
}

/// What one receiver already has of one scene.
#[derive(Default)]
pub struct SendState {
    last_seq: u64,
    generation: u64,
    have: Vec<u64>,
}

impl SendState {
    pub fn is_current(&self, scene: &Scene) -> bool {
        !scene.is_live() || scene.seq == self.last_seq
    }

    /// Encode everything new in `scene` as a FRAME payload into `out`.
    /// Returns false when there is nothing to send.
    pub fn collect(&mut self, scene: &Scene, out: &mut Vec<u8>) -> bool {
        if self.is_current(scene) {
            return false;
        }
        if scene.generation != self.generation || self.have.len() != scene.tiles.len() {
            self.generation = scene.generation;
            self.have = vec![0; scene.tiles.len()];
        }
        self.last_seq = scene.seq;
        let mut tiles = Vec::new();
        for (i, t) in scene.tiles.iter().enumerate() {
            if t.version > self.have[i] && !t.jpeg.is_empty() {
                self.have[i] = t.version;
                let (x, y, w, h) = t.rect;
                tiles.push(Tile { x: x as u16, y: y as u16, w: w as u16, h: h as u16, jpeg: t.jpeg.as_slice() });
            }
        }
        protocol::encode_frame(out, scene.seq, scene.width, scene.height, scene.cursor, &tiles);
        true
    }
}

/// Outgoing side of a connection: control messages plus the local screen
/// (when presenting). Writers wait on `wake`.
#[derive(Default)]
pub struct Outbox {
    pub state: Mutex<OutboxState>,
    pub wake: Condvar,
}

#[derive(Default)]
pub struct OutboxState {
    pub control: VecDeque<(u8, Vec<u8>)>,
    pub scene: Scene,
    pub closed: bool,
}

impl Outbox {
    pub fn push(&self, kind: u8, payload: Vec<u8>) {
        self.state.lock().control.push_back((kind, payload));
        self.wake.notify_all();
    }

    pub fn close(&self) {
        self.state.lock().closed = true;
        self.wake.notify_all();
    }

    pub fn wait(&self, state: &mut parking_lot::MutexGuard<'_, OutboxState>, timeout: Duration) {
        self.wake.wait_for(state, timeout);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tile_frame(w: u16, h: u16, tiles: &[(u16, u16, u16, u16)]) -> Vec<u8> {
        let data = vec![1u8, 2, 3];
        let t: Vec<Tile<'_>> = tiles.iter().map(|&(x, y, w, h)| Tile { x, y, w, h, jpeg: &data }).collect();
        let mut out = Vec::new();
        protocol::encode_frame(&mut out, 1, w, h, Cursor::default(), &t);
        out
    }

    #[test]
    fn relay_sends_only_new_tiles() {
        let mut scene = Scene::default();
        scene.apply_wire(&tile_frame(600, 300, &[(0, 0, 256, 128), (256, 128, 256, 128)])).unwrap();
        let mut rx = SendState::default();
        let mut out = Vec::new();
        assert!(rx.collect(&scene, &mut out));
        let (_, tiles) = protocol::decode_frame(&out).unwrap();
        assert_eq!(tiles.len(), 2);
        assert!(!rx.collect(&scene, &mut out), "nothing new");

        scene.apply_wire(&tile_frame(600, 300, &[(512, 256, 88, 44)])).unwrap();
        assert!(rx.collect(&scene, &mut out));
        let (_, tiles) = protocol::decode_frame(&out).unwrap();
        assert_eq!(tiles.len(), 1);
        assert_eq!((tiles[0].x, tiles[0].y), (512, 256));

        // A late joiner gets every tile received so far.
        let mut late = SendState::default();
        assert!(late.collect(&scene, &mut out));
        assert_eq!(protocol::decode_frame(&out).unwrap().1.len(), 3);
    }

    #[test]
    fn rejects_off_grid_tiles() {
        let mut scene = Scene::default();
        assert!(scene.apply_wire(&tile_frame(600, 300, &[(10, 0, 256, 128)])).is_err());
        assert!(scene.apply_wire(&tile_frame(600, 300, &[(0, 0, 100, 128)])).is_err());
    }

    #[test]
    fn resize_resends_everything() {
        let mut scene = Scene::default();
        scene.apply_wire(&tile_frame(256, 128, &[(0, 0, 256, 128)])).unwrap();
        let mut rx = SendState::default();
        let mut out = Vec::new();
        rx.collect(&scene, &mut out);
        scene.apply_wire(&tile_frame(512, 128, &[(0, 0, 256, 128), (256, 0, 256, 128)])).unwrap();
        assert!(rx.collect(&scene, &mut out));
        assert_eq!(protocol::decode_frame(&out).unwrap().1.len(), 2);
    }
}
