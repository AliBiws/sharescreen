use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use egui::{
    Align, Align2, Color32, CornerRadius, FontId, Layout, Margin, Pos2, Rect, RichText, Sense, Stroke, TextureHandle,
    TextureOptions, pos2, vec2,
};

use crate::{
    capture::{self, MonitorInfo},
    client::{ClientSession, Status},
    discovery::{FoundServer, Scanner},
    encoder::EncoderConfig,
    netif::NetworkSnapshot,
    protocol::{self, HostCmd, Participant, RejectCode, TCP_PORT},
    room::{Room, RoomConfig},
    theme::{self, *},
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Quality {
    Smooth,
    Balanced,
    Sharp,
    Native,
}

impl Quality {
    const ALL: [Quality; 4] = [Quality::Smooth, Quality::Balanced, Quality::Sharp, Quality::Native];
    fn label(self) -> &'static str {
        match self {
            Quality::Smooth => "Smooth · 720p",
            Quality::Balanced => "Balanced · 1080p",
            Quality::Sharp => "Sharp · 1440p",
            Quality::Native => "Native",
        }
    }
    fn params(self) -> (Option<u32>, u8) {
        match self {
            Quality::Smooth => (Some(720), 70),
            Quality::Balanced => (Some(1080), 80),
            Quality::Sharp => (Some(1440), 86),
            Quality::Native => (None, 92),
        }
    }
}

struct PinPrompt {
    addr: SocketAddr,
    room: String,
    pin: String,
    error: Option<String>,
}

struct Meeting {
    client: ClientSession,
    addr: SocketAddr,
    textures: HashMap<u32, TextureHandle>,
    focus: Option<u32>,
    show_people: bool,
    fullscreen: bool,
    share_error: Option<String>,
}

pub struct App {
    my_name: String,
    scanner: Scanner,
    monitors: Vec<MonitorInfo>,
    monitor: usize,
    quality: Quality,
    fps: u32,
    // Lobby
    room_name: String,
    use_pin: bool,
    pin: String,
    manual_addr: String,
    lobby_error: Option<String>,
    lobby_notice: Option<String>,
    pin_prompt: Option<PinPrompt>,
    // Meeting
    room: Option<Room>,
    meeting: Option<Meeting>,
    /// Dev helper: `SHARESCREEN_SNAPSHOT=out.png [SHARESCREEN_SNAPSHOT_MODE=lobby|meeting]`
    /// renders the window to a PNG and exits.
    snapshot: Option<(String, String, Instant, bool)>,
    snapshot_done: Arc<AtomicBool>,
    demo_guest: Option<ClientSession>,
    /// Snapshot mode: a sample room in the lobby list.
    demo_room: Option<Room>,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        theme::apply(&cc.egui_ctx);
        let my_name = protocol::device_name();
        let ctx = cc.egui_ctx.clone();
        let scanner = Scanner::start(my_name.clone(), move || ctx.request_repaint());
        let monitors = capture::list_monitors();
        let monitor = monitors.iter().position(|m| m.primary).unwrap_or(0);
        Self {
            room_name: format!("{my_name}'s room"),
            my_name,
            scanner,
            monitors,
            monitor,
            quality: Quality::Balanced,
            fps: 30,
            use_pin: true,
            pin: protocol::random_pin(),
            manual_addr: String::new(),
            lobby_error: None,
            lobby_notice: None,
            pin_prompt: None,
            room: None,
            meeting: None,
            snapshot: std::env::var("SHARESCREEN_SNAPSHOT").ok().map(|p| {
                (
                    p,
                    std::env::var("SHARESCREEN_SNAPSHOT_MODE").unwrap_or_else(|_| "lobby".into()),
                    Instant::now(),
                    false,
                )
            }),
            snapshot_done: Default::default(),
            demo_guest: None,
            demo_room: None,
        }
    }

    fn name(&self) -> String {
        let n = self.my_name.trim();
        if n.is_empty() { protocol::device_name() } else { n.to_string() }
    }

    fn start_room(&mut self, ctx: &egui::Context) {
        let pin = self.pin.trim().to_string();
        if self.use_pin && (pin.len() < 4 || !pin.chars().all(|c| c.is_ascii_digit())) {
            self.lobby_error = Some("The PIN needs at least 4 digits.".into());
            return;
        }
        let room_name = if self.room_name.trim().is_empty() {
            format!("{}'s room", self.name())
        } else {
            self.room_name.trim().into()
        };
        let cfg = RoomConfig { name: room_name.clone(), host_name: self.name(), pin: self.use_pin.then_some(pin) };
        match Room::start(cfg) {
            Ok(room) => {
                let addr = SocketAddr::from(([127, 0, 0, 1], room.port));
                let client = ClientSession::connect(
                    addr,
                    room_name,
                    self.name(),
                    String::new(),
                    Some(room.host_token.clone()),
                    ctx.clone(),
                );
                self.room = Some(room);
                self.open_meeting(client, addr);
            }
            Err(e) => {
                let msg = format!("{e:#}");
                self.lobby_error = Some(if msg.to_lowercase().contains("in use") {
                    "Another room is already running on this computer.".into()
                } else {
                    format!("Could not start the room: {msg}")
                });
            }
        }
    }

    fn join(&mut self, addr: SocketAddr, room: String, pin: String, ctx: &egui::Context) {
        let client = ClientSession::connect(addr, room, self.name(), pin, None, ctx.clone());
        self.open_meeting(client, addr);
    }

    fn open_meeting(&mut self, client: ClientSession, addr: SocketAddr) {
        self.lobby_error = None;
        self.lobby_notice = None;
        self.meeting = Some(Meeting {
            client,
            addr,
            textures: HashMap::new(),
            focus: None,
            show_people: true,
            fullscreen: false,
            share_error: None,
        });
    }

    fn leave(&mut self, ctx: &egui::Context) {
        if let Some(m) = &self.meeting
            && m.fullscreen
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
        }
        self.meeting = None;
        self.room = None;
        self.demo_guest = None;
    }

    fn encoder_config(&self) -> EncoderConfig {
        let (max_height, quality) = self.quality.params();
        EncoderConfig { monitor_index: self.monitor, fps: self.fps, quality, max_height }
    }
}

fn share_error_text(e: &anyhow::Error) -> String {
    let msg = format!("{e:#}");
    let lower = msg.to_lowercase();
    if cfg!(target_os = "macos")
        && (lower.contains("permission")
            || lower.contains("denied")
            || lower.contains("tcc")
            || lower.contains("not authorized"))
    {
        return "Screen Recording permission is needed: System Settings → Privacy & Security → Screen & System Audio Recording → allow ShareScreen, then restart it.".into();
    }
    format!("Could not share your screen: {msg}")
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.drive_snapshot(&ctx);

        // A closed meeting returns to the lobby with its reason.
        let closed = self.meeting.as_ref().and_then(|m| match &m.client.state.lock().status {
            Status::Closed { message, code } => Some((message.clone(), *code, m.addr)),
            _ => None,
        });
        if let Some((message, code, addr)) = closed {
            let room = self.meeting.as_ref().map(|m| m.client.state.lock().room.clone()).unwrap_or_default();
            self.leave(&ctx);
            match code {
                Some(RejectCode::WrongPin) => {
                    self.pin_prompt =
                        Some(PinPrompt { addr, room, pin: String::new(), error: Some("Wrong PIN. Try again.".into()) })
                }
                Some(RejectCode::Removed) | Some(RejectCode::Ended) | None => self.lobby_notice = Some(message),
                _ => self.lobby_error = Some(message),
            }
        }

        if self.meeting.is_some() {
            self.meeting_ui(ui, &ctx);
        } else {
            self.lobby_ui(ui, &ctx);
        }
    }

    fn on_exit(&mut self) {
        self.meeting = None;
        self.room = None;
    }
}

impl App {
    fn drive_snapshot(&mut self, ctx: &egui::Context) {
        let Some((path, mode, start, requested)) = self.snapshot.clone() else { return };
        let t = start.elapsed().as_secs_f32();
        ctx.request_repaint_after(Duration::from_millis(100));
        if mode == "lobby" && self.demo_room.is_none() && t > 0.2 {
            self.my_name = "Alex".into();
            self.room_name = "Alex's room".into();
            self.demo_room = Room::start(RoomConfig {
                name: "Team standup".into(),
                host_name: "Sara".into(),
                pin: Some(protocol::random_pin()),
            })
            .ok();
        }
        if mode == "meeting" && self.room.is_none() && t > 0.5 && self.lobby_error.is_none() {
            capture::use_test_pattern(true);
            self.my_name = "Alex".into();
            self.room_name = "Design review".into();
            self.start_room(ctx);
            if let Some(room) = &self.room {
                let addr = SocketAddr::from(([127, 0, 0, 1], room.port));
                let guest = ClientSession::connect(
                    addr,
                    String::new(),
                    "Sara's laptop".into(),
                    self.pin.clone(),
                    None,
                    ctx.clone(),
                );
                self.demo_guest = Some(guest);
            }
        }
        if let Some(g) = &self.demo_guest
            && t > 1.5
            && g.state.lock().status == Status::Connected
            && !g.state.lock().presenting
        {
            let _ = g.start_presenting(self.encoder_config());
        }
        if mode == "meeting"
            && t > 2.0
            && let Some(m) = &self.meeting
            && !m.client.state.lock().presenting
            && m.client.state.lock().status == Status::Connected
        {
            let _ = m.client.start_presenting(self.encoder_config());
        }
        if !requested && t > 5.0 {
            let (path, done, c) = (path.clone(), self.snapshot_done.clone(), ctx.clone());
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::ScreenshotCallback::new(move |img| {
                let [w, h] = img.resolution();
                let raw: Vec<u8> = img.pixels().iter().flat_map(|c| c.to_array()).collect();
                if let Some(buf) = xcap::image::RgbaImage::from_raw(w as u32, h as u32, raw) {
                    let _ = buf.save(&path);
                }
                done.store(true, Ordering::SeqCst);
                c.request_repaint();
            })));
            self.snapshot.as_mut().unwrap().3 = true;
        }
        if self.snapshot_done.load(Ordering::SeqCst) {
            self.leave(ctx);
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }
}

// ---------------------------------------------------------------------------
// Lobby

impl App {
    fn lobby_ui(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let (rooms, network) = {
            let s = self.scanner.state.lock();
            (s.servers.clone(), s.network.clone())
        };
        egui::CentralPanel::default().frame(egui::Frame::new().fill(BG).inner_margin(Margin::symmetric(28, 22))).show(
            ui,
            |ui| {
                // Docs screenshots show sample values, not this machine's name and address.
                let (device, network) =
                    if self.snapshot.is_some() { demo_network() } else { (protocol::device_name(), network) };
                header(ui, &format!("This computer: {device}"), &network);
                ui.add_space(14.0);
                if let Some(n) = self.lobby_notice.clone() {
                    banner(ui, &n, ACCENT, &mut self.lobby_notice);
                    ui.add_space(8.0);
                }
                let area = ui.available_rect_before_wrap();
                let gap = 18.0;
                let col_w = ((area.width() - gap) / 2.0).floor();
                let left = Rect::from_min_size(area.min, vec2(col_w, area.height()));
                let right = Rect::from_min_size(pos2(area.min.x + col_w + gap, area.min.y), vec2(col_w, area.height()));
                let inner_h = area.height() - 46.0;
                ui.scope_builder(egui::UiBuilder::new().max_rect(left), |ui| {
                    theme::card().show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.set_height(inner_h);
                        self.start_card(ui, ctx, &network);
                    });
                });
                ui.scope_builder(egui::UiBuilder::new().max_rect(right), |ui| {
                    theme::card().show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.set_height(inner_h);
                        self.rooms_card(ui, ctx, &rooms);
                    });
                });
            },
        );
        self.pin_modal(ctx);
    }

    fn start_card(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, network: &NetworkSnapshot) {
        card_title(ui, Icon::Screen, ACCENT, "Start a room", "Everyone who joins can present their screen");
        ui.add_space(12.0);

        field_label(ui, "Your name");
        ui.add(egui::TextEdit::singleline(&mut self.my_name).desired_width(f32::INFINITY).margin(vec2(10.0, 8.0)));

        field_label(ui, "Room name");
        ui.add(egui::TextEdit::singleline(&mut self.room_name).desired_width(f32::INFINITY).margin(vec2(10.0, 8.0)));

        field_label(ui, "Security");
        ui.horizontal(|ui| {
            toggle(ui, &mut self.use_pin);
            ui.label(RichText::new("Require a PIN to join").color(TEXT));
        });
        if self.use_pin {
            ui.horizontal(|ui| {
                let w = ui.available_width() - 120.0;
                ui.add(
                    egui::TextEdit::singleline(&mut self.pin)
                        .font(FontId::monospace(22.0))
                        .char_limit(8)
                        .desired_width(w)
                        .align(Align2::CENTER_CENTER)
                        .margin(vec2(10.0, 8.0)),
                );
                self.pin.retain(|c| c.is_ascii_digit());
                if ui.add_sized(vec2(110.0, 42.0), egui::Button::new("🎲 New PIN")).clicked() {
                    self.pin = protocol::random_pin();
                }
            });
            ui.label(RichText::new("Tell the PIN to the people you invite.").small().color(MUTED));
        } else {
            ui.label(RichText::new("Anyone on your network can join.").small().color(AMBER));
        }

        if let Some(err) = &self.lobby_error {
            ui.add_space(6.0);
            notice(ui, err, RED);
        }
        if network.lan.is_empty() {
            ui.add_space(6.0);
            notice(
                ui,
                "Not connected to a local network. Connect to Wi-Fi or plug in a cable so others can find you.",
                AMBER,
            );
        }

        ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
            if big_button(ui, "Start room", ACCENT, ACCENT_HOVER).clicked() {
                self.start_room(ctx);
            }
        });
    }

    fn rooms_card(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, rooms: &[FoundServer]) {
        ui.horizontal(|ui| {
            card_title(ui, Icon::Radar, GREEN, "Join a room", "Rooms on your Wi-Fi and wired network");
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add(egui::Spinner::new().size(14.0).color(MUTED));
            });
        });
        ui.add_space(12.0);

        let manual_h = 110.0;
        let list_h = (ui.available_height() - manual_h).max(120.0);
        let mut join: Option<(SocketAddr, String, bool)> = None;
        egui::ScrollArea::vertical().max_height(list_h).auto_shrink([false, true]).show(ui, |ui| {
            if rooms.is_empty() {
                ui.add_space(30.0);
                ui.vertical_centered(|ui| {
                    radar(ui, ctx);
                    ui.add_space(10.0);
                    ui.label(RichText::new("Looking for rooms…").size(15.0).color(TEXT));
                    ui.label(
                        RichText::new(
                            "Start a room on any computer on this network,\nor join one by its address below.",
                        )
                        .small()
                        .color(MUTED),
                    );
                });
                ctx.request_repaint_after(Duration::from_millis(33));
            }
            for r in rooms {
                let a = &r.announce;
                let resp = row_frame(true)
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            avatar(ui, &a.room, 40.0);
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 3.0;
                                ui.horizontal(|ui| {
                                    ui.label(RichText::new(&a.room).strong().size(15.0).color(TEXT));
                                    if a.pin_required {
                                        pill(ui, "🔒 PIN", AMBER);
                                    }
                                    if a.locked {
                                        pill(ui, "Locked", RED);
                                    }
                                });
                                let people = if a.participants == 1 {
                                    "1 person".to_string()
                                } else {
                                    format!("{} people", a.participants)
                                };
                                let pres = if a.presenting > 0 {
                                    format!(" · {} presenting", a.presenting)
                                } else {
                                    String::new()
                                };
                                ui.label(
                                    RichText::new(format!("Host {} · {people}{pres} · {}", a.host, r.via))
                                        .small()
                                        .color(MUTED),
                                );
                            });
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if accent_button(ui, "Join").clicked() {
                                    join = Some((r.addr, a.room.clone(), a.pin_required));
                                }
                            });
                        });
                    })
                    .response
                    .interact(Sense::click());
                if resp.double_clicked() {
                    join = Some((r.addr, a.room.clone(), a.pin_required));
                }
                ui.add_space(2.0);
            }
        });

        ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
            ui.horizontal(|ui| {
                let w = ui.available_width() - 100.0;
                let edit = ui.add(
                    egui::TextEdit::singleline(&mut self.manual_addr)
                        .hint_text("192.168.1.20")
                        .desired_width(w)
                        .margin(vec2(10.0, 8.0)),
                );
                let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if ui.add_sized(vec2(90.0, 34.0), egui::Button::new("Join")).clicked() || enter {
                    match parse_addr(&self.manual_addr) {
                        Some(addr) => join = Some((addr, addr.ip().to_string(), true)),
                        None => self.lobby_error = Some("Enter an address like 192.168.1.20".into()),
                    }
                }
            });
            field_label(ui, "Or join by address");
            ui.separator();
        });

        if let Some((addr, room, pin_required)) = join {
            if pin_required {
                self.pin_prompt = Some(PinPrompt { addr, room, pin: String::new(), error: None });
            } else {
                self.join(addr, room, String::new(), ctx);
            }
        }
    }

    fn pin_modal(&mut self, ctx: &egui::Context) {
        let Some(prompt) = &mut self.pin_prompt else { return };
        let mut submit = false;
        let mut cancel = false;
        let modal = egui::Modal::new(egui::Id::unique("pin_modal"))
            .frame(
                egui::Frame::new()
                    .fill(CARD)
                    .stroke(Stroke::new(1.0, BORDER))
                    .corner_radius(CornerRadius::same(16))
                    .inner_margin(Margin::same(24)),
            )
            .show(ctx, |ui| {
                ui.set_width(340.0);
                ui.vertical_centered(|ui| {
                    ui.label(RichText::new("🔒").size(30.0));
                    ui.label(RichText::new(format!("Join “{}”", prompt.room)).size(17.0).strong().color(TEXT));
                    ui.label(RichText::new("Enter the PIN from the host").color(MUTED));
                    ui.add_space(8.0);
                    let edit = ui.add(
                        egui::TextEdit::singleline(&mut prompt.pin)
                            .font(FontId::monospace(26.0))
                            .char_limit(8)
                            .hint_text("••••••")
                            .align(Align2::CENTER_CENTER)
                            .desired_width(220.0)
                            .margin(vec2(10.0, 10.0)),
                    );
                    prompt.pin.retain(|c| c.is_ascii_digit());
                    edit.request_focus();
                    if edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        submit = true;
                    }
                    if let Some(e) = &prompt.error {
                        ui.label(RichText::new(e).color(RED));
                    }
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        let w = (ui.available_width() - 10.0) / 2.0;
                        if ui.add_sized(vec2(w, 38.0), egui::Button::new("Cancel")).clicked() {
                            cancel = true;
                        }
                        let b = egui::Button::new(RichText::new("Join").strong().color(Color32::WHITE)).fill(ACCENT);
                        if ui.add_sized(vec2(w, 38.0), b).clicked() {
                            submit = true;
                        }
                    });
                });
            });
        if modal.should_close() {
            cancel = true;
        }
        if submit && !prompt.pin.is_empty() {
            let p = self.pin_prompt.take().unwrap();
            self.join(p.addr, p.room, p.pin, ctx);
        } else if cancel {
            self.pin_prompt = None;
        }
    }
}

fn demo_network() -> (String, NetworkSnapshot) {
    use crate::netif::{IgnoredInterface, LanInterface, LinkKind};
    let lan = LanInterface {
        name: "en0".into(),
        ip: [192, 168, 1, 24].into(),
        netmask: [255, 255, 255, 0].into(),
        broadcast: [192, 168, 1, 255].into(),
        index: None,
        kind: LinkKind::WiFi,
    };
    let vpn = IgnoredInterface { name: "utun3".into(), ip: [10, 8, 0, 2].into(), reason: "VPN tunnel" };
    ("Studio-PC".into(), NetworkSnapshot { lan: vec![lan], ignored: vec![vpn] })
}

fn parse_addr(s: &str) -> Option<SocketAddr> {
    let s = s.trim();
    if let Ok(a) = s.parse::<SocketAddr>() {
        return Some(a);
    }
    s.parse::<IpAddr>().ok().map(|ip| SocketAddr::new(ip, TCP_PORT))
}

// ---------------------------------------------------------------------------
// Meeting

struct Snapshot {
    room: String,
    pin: Option<String>,
    my_id: u32,
    is_host: bool,
    presenting: bool,
    locked: bool,
    people: Vec<Participant>,
    via: String,
    rtt: f32,
    mbps_in: f32,
    mbps_out: f32,
    connected: bool,
    notice: Option<String>,
}

impl App {
    fn meeting_ui(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let snap = {
            let m = self.meeting.as_mut().unwrap();
            let mut st = m.client.state.lock();
            st.notices.retain(|(_, t)| t.elapsed() < Duration::from_secs(5));
            // Upload changed pixels of every stream to the GPU.
            for (id, v) in st.streams.iter_mut() {
                if v.width == 0 {
                    continue;
                }
                let opts = TextureOptions::LINEAR;
                let tex = m.textures.get_mut(id);
                let need_full =
                    v.full_dirty || tex.as_ref().map(|t| t.resolution() != [v.width, v.height]).unwrap_or(true);
                if need_full {
                    let img = egui::ColorImage::from_rgba_unmultiplied([v.width, v.height], &v.rgba);
                    match tex {
                        Some(t) => t.set(img, opts),
                        None => {
                            m.textures.insert(*id, ctx.load_texture(format!("stream-{id}"), img, opts));
                        }
                    }
                } else if let Some(tex) = tex {
                    for r in &v.dirty {
                        let mut buf = Vec::with_capacity(r.w * r.h * 4);
                        for row in r.y..r.y + r.h {
                            let s = (row * v.width + r.x) * 4;
                            buf.extend_from_slice(&v.rgba[s..s + r.w * 4]);
                        }
                        tex.set_partial([r.x, r.y], egui::ColorImage::from_rgba_unmultiplied([r.w, r.h], &buf), opts);
                    }
                }
                v.full_dirty = false;
                v.dirty.clear();
            }
            m.textures.retain(|id, _| st.streams.contains_key(id));
            Snapshot {
                room: st.room.clone(),
                pin: st.pin.clone(),
                my_id: st.my_id,
                is_host: st.is_host(),
                presenting: st.presenting,
                locked: st.roster.locked,
                people: st.roster.participants.clone(),
                via: st.via.clone(),
                rtt: st.rtt_ms,
                mbps_in: st.mbps_in,
                mbps_out: st.mbps_out,
                connected: st.status == Status::Connected,
                notice: st.notices.last().map(|n| n.0.clone()),
            }
        };

        // Who is on stage, and what we subscribe to.
        let presenters: Vec<Participant> =
            snap.people.iter().filter(|p| p.presenting && p.id != snap.my_id).cloned().collect();
        {
            let m = self.meeting.as_mut().unwrap();
            if let Some(f) = m.focus
                && !presenters.iter().any(|p| p.id == f)
            {
                m.focus = None;
            }
            let subs: Vec<u32> = match m.focus {
                Some(f) => vec![f],
                None => presenters.iter().map(|p| p.id).collect(),
            };
            m.client.subscribe(subs);
        }

        let fullscreen = self.meeting.as_ref().unwrap().fullscreen;
        if !fullscreen {
            egui::Panel::top("meeting_top")
                .exact_size(60.0)
                .frame(egui::Frame::new().fill(BG).inner_margin(Margin::symmetric(20, 10)))
                .show(ui, |ui| self.meeting_top(ui, ctx, &snap));
            egui::Panel::bottom("meeting_bottom")
                .exact_size(78.0)
                .frame(egui::Frame::new().fill(BG).inner_margin(Margin::symmetric(20, 14)))
                .show(ui, |ui| self.meeting_controls(ui, ctx, &snap));
            if self.meeting.as_ref().is_some_and(|m| m.show_people) {
                egui::Panel::right("people")
                    .exact_size(300.0)
                    .frame(egui::Frame::new().fill(BG).inner_margin(Margin { left: 0, right: 20, top: 4, bottom: 4 }))
                    .show(ui, |ui| self.people_panel(ui, &snap));
            }
        }
        if self.meeting.is_none() {
            return; // left the room from the controls
        }
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(if fullscreen { Color32::BLACK } else { BG }).inner_margin(if fullscreen {
                Margin::ZERO
            } else {
                Margin::symmetric(20, 4)
            }))
            .show(ui, |ui| self.stage(ui, ctx, &snap, &presenters));

        if let Some(text) = &snap.notice {
            egui::Area::new(egui::Id::unique("notice")).anchor(Align2::CENTER_TOP, vec2(0.0, 70.0)).show(ctx, |ui| {
                egui::Frame::new()
                    .fill(Color32::from_rgba_unmultiplied(18, 20, 28, 240))
                    .stroke(Stroke::new(1.0, AMBER.gamma_multiply(0.6)))
                    .corner_radius(CornerRadius::same(12))
                    .inner_margin(Margin::symmetric(16, 10))
                    .show(ui, |ui| ui.label(RichText::new(format!("ℹ {text}")).color(TEXT)));
            });
            ctx.request_repaint_after(Duration::from_millis(500));
        }

        // Keyboard: F / F11 full screen, Esc leaves full screen.
        let typing = ctx.memory(|m| m.focused().is_some());
        let (f_key, esc) = ctx.input(|i| {
            (
                i.key_pressed(egui::Key::F11) || (!typing && i.key_pressed(egui::Key::F) && i.modifiers.is_none()),
                i.key_pressed(egui::Key::Escape),
            )
        });
        if f_key || (esc && fullscreen) {
            let m = self.meeting.as_mut().unwrap();
            m.fullscreen = !m.fullscreen;
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(m.fullscreen));
        }
        if snap.presenting || !presenters.is_empty() {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
    }

    fn meeting_top(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, snap: &Snapshot) {
        ui.horizontal_centered(|ui| {
            logo(ui, 34.0);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                ui.label(RichText::new(&snap.room).size(17.0).strong().color(TEXT));
                let n = snap.people.len();
                ui.label(
                    RichText::new(format!("{} {} in the room", n, if n == 1 { "person" } else { "people" }))
                        .small()
                        .color(MUTED),
                );
            });
            if let Some(pin) = &snap.pin {
                ui.add_space(8.0);
                if pill(ui, &format!("🔒 PIN {pin}"), AMBER).on_hover_text("Click to copy").clicked() {
                    ctx.copy_text(pin.clone());
                }
            }
            if snap.locked {
                pill(ui, "Locked", RED);
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if snap.connected {
                    let stats =
                        format!("↓ {:.1} Mbps  ↑ {:.1} Mbps  ·  {:.0} ms", snap.mbps_in, snap.mbps_out, snap.rtt);
                    ui.label(RichText::new(stats).small().color(MUTED));
                    pill(ui, &snap.via, GREEN);
                } else {
                    ui.add(egui::Spinner::new().size(14.0).color(MUTED));
                    ui.label(RichText::new("Connecting…").color(MUTED));
                }
            });
        });
    }

    fn meeting_controls(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, snap: &Snapshot) {
        let mut leave = false;
        let mut present: Option<bool> = None;
        ui.horizontal_centered(|ui| {
            // Left: what to share.
            ui.add_enabled_ui(!snap.presenting, |ui| {
                if self.monitors.len() > 1 {
                    let current = self.monitors.get(self.monitor).map(|m| m.label()).unwrap_or_default();
                    egui::ComboBox::from_id_salt("monitor").width(210.0).selected_text(current).show_ui(ui, |ui| {
                        for m in &self.monitors {
                            ui.selectable_value(&mut self.monitor, m.index, m.label());
                        }
                    });
                }
                egui::ComboBox::from_id_salt("quality").width(150.0).selected_text(self.quality.label()).show_ui(
                    ui,
                    |ui| {
                        for q in Quality::ALL {
                            ui.selectable_value(&mut self.quality, q, q.label());
                        }
                    },
                );
                egui::ComboBox::from_id_salt("fps").width(80.0).selected_text(format!("{} fps", self.fps)).show_ui(
                    ui,
                    |ui| {
                        for f in [15u32, 30, 60] {
                            ui.selectable_value(&mut self.fps, f, format!("{f} fps"));
                        }
                    },
                );
            });

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let leave_label = if snap.is_host { "End room" } else { "Leave" };
                if pill_button(ui, leave_label, RED, true).clicked() {
                    leave = true;
                }
                let m = self.meeting.as_mut().unwrap();
                let people = format!("👥 {}", snap.people.len());
                if pill_button(ui, &people, if m.show_people { ACCENT } else { FIELD }, m.show_people).clicked() {
                    m.show_people = !m.show_people;
                }
                if pill_button(ui, "⛶ Full screen", FIELD, false).clicked() {
                    m.fullscreen = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(true));
                }
                ui.add_space(12.0);
                let (label, color) =
                    if snap.presenting { ("■  Stop presenting", RED) } else { ("🖥  Present screen", ACCENT) };
                let b = egui::Button::new(RichText::new(label).strong().size(15.0).color(Color32::WHITE))
                    .fill(color)
                    .stroke(Stroke::NONE)
                    .corner_radius(CornerRadius::same(24));
                if ui.add_enabled(snap.connected, b.min_size(vec2(190.0, 46.0))).clicked() {
                    present = Some(!snap.presenting);
                }
            });
        });
        match present {
            Some(true) => {
                let cfg = self.encoder_config();
                let m = self.meeting.as_mut().unwrap();
                m.share_error = m.client.start_presenting(cfg).err().map(|e| share_error_text(&e));
            }
            Some(false) => self.meeting.as_ref().unwrap().client.stop_presenting(),
            None => {}
        }
        if leave {
            self.leave(ctx);
            self.lobby_notice =
                Some(if snap.is_host { "You ended the room.".into() } else { "You left the room.".into() });
        }
    }

    fn people_panel(&mut self, ui: &mut egui::Ui, snap: &Snapshot) {
        let m = self.meeting.as_mut().unwrap();
        theme::card().inner_margin(Margin::same(16)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.set_min_height(ui.available_height() - 34.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new(format!("People ({})", snap.people.len())).size(16.0).strong().color(TEXT));
                if snap.is_host {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let mut locked = snap.locked;
                        if toggle(ui, &mut locked).changed() {
                            m.client.host_cmd(HostCmd::SetLocked(locked));
                        }
                        ui.label(RichText::new("Lock").small().color(MUTED));
                    });
                }
            });
            ui.add_space(6.0);
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                for p in &snap.people {
                    let me = p.id == snap.my_id;
                    ui.horizontal(|ui| {
                        avatar(ui, &p.name, 32.0);
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 1.0;
                            let name = if me { format!("{} (you)", p.name) } else { p.name.clone() };
                            ui.label(RichText::new(name).strong().color(TEXT));
                            let mut tags = vec![p.os.clone()];
                            if p.is_host {
                                tags.insert(0, "Host".into());
                            }
                            if p.presenting {
                                tags.push("🖥 Presenting".into());
                            }
                            ui.label(RichText::new(tags.join(" · ")).small().color(if p.presenting {
                                GREEN
                            } else {
                                MUTED
                            }));
                        });
                        if snap.is_host && !me {
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                ui.menu_button(RichText::new("⋯").size(18.0), |ui| {
                                    if p.presenting && ui.button("■ Stop presenting").clicked() {
                                        m.client.host_cmd(HostCmd::StopPresenting(p.id));
                                        ui.close();
                                    }
                                    if ui.button(RichText::new("✖ Remove from room").color(RED)).clicked() {
                                        m.client.host_cmd(HostCmd::Remove(p.id));
                                        ui.close();
                                    }
                                });
                            });
                        }
                    });
                    ui.add_space(4.0);
                }
            });
        });
    }

    fn stage(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, snap: &Snapshot, presenters: &[Participant]) {
        let m = self.meeting.as_mut().unwrap();
        let area = ui.max_rect();

        if let Some(e) = m.share_error.clone() {
            let r = Rect::from_min_size(area.left_top() + vec2(0.0, 4.0), vec2(area.width(), 60.0));
            ui.scope_builder(egui::UiBuilder::new().max_rect(r), |ui| banner(ui, &e, RED, &mut m.share_error));
        }

        if !snap.connected {
            center_card(ui, area, |ui| {
                ui.add(egui::Spinner::new().size(28.0).color(ACCENT));
                ui.label(RichText::new(format!("Joining {}…", snap.room)).size(16.0).color(TEXT));
            });
            return;
        }

        // Tiles on stage: everyone presenting, plus "you" when you present.
        let mut tiles: Vec<Option<&Participant>> = presenters.iter().map(Some).collect();
        if snap.presenting && m.focus.is_none() {
            tiles.push(None);
        }

        if tiles.is_empty() {
            center_card(ui, area, |ui| {
                ui.label(RichText::new("🖥").size(34.0));
                ui.label(RichText::new("No one is presenting").size(18.0).strong().color(TEXT));
                ui.label(RichText::new("Click “Present screen” to share yours with everyone.").color(MUTED));
                if let Some(pin) = &snap.pin {
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(format!("Others can join “{}” with PIN {pin}", snap.room)).small().color(MUTED),
                    );
                }
            });
            return;
        }

        let streams = m.client.state.lock();
        let textures = &m.textures;
        let draw_stream = |ui: &mut egui::Ui, rect: Rect, p: &Participant| -> egui::Response {
            let resp = ui.interact(rect, egui::Id::unique(("tile", p.id)), Sense::click());
            ui.painter().rect_filled(rect, CornerRadius::same(14), Color32::from_rgb(8, 9, 12));
            let mut drawn = false;
            if let (Some(tex), Some(v)) = (textures.get(&p.id), streams.streams.get(&p.id))
                && v.width > 0
            {
                let img = vec2(v.width as f32, v.height as f32);
                let scale = (rect.width() / img.x).min(rect.height() / img.y);
                let draw = Rect::from_center_size(rect.center(), img * scale);
                ui.painter().image(tex.id(), draw, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
                if v.cursor.visible {
                    paint_cursor(ui.painter(), draw.min + vec2(v.cursor.x as f32, v.cursor.y as f32) * scale);
                }
                drawn = true;
            }
            if !drawn {
                ui.painter().text(rect.center(), Align2::CENTER_CENTER, "Loading…", FontId::proportional(14.0), MUTED);
            }
            if resp.hovered() {
                ui.painter().rect_stroke(
                    rect,
                    CornerRadius::same(14),
                    Stroke::new(2.0, ACCENT),
                    egui::StrokeKind::Inside,
                );
            }
            let fps = streams.streams.get(&p.id).map(|v| v.fps).unwrap_or(0.0);
            name_tag(ui, rect, &p.name, &format!("{fps:.0} fps"));
            resp
        };

        let mut new_focus: Option<Option<u32>> = None;
        let mut toggle_fs = false;

        if let Some(focus) = m.focus {
            let Some(p) = presenters.iter().find(|p| p.id == focus) else { return };
            let others: Vec<&Participant> = presenters.iter().filter(|p| p.id != focus).collect();
            let strip_h = if others.is_empty() && !snap.presenting { 34.0 } else { 46.0 };
            let main = Rect::from_min_max(area.min, pos2(area.max.x, area.max.y - strip_h));
            let resp = draw_stream(ui, main.shrink(2.0), p).on_hover_text("Double-click for full screen");
            if resp.double_clicked() {
                toggle_fs = true;
            }
            let strip = Rect::from_min_max(pos2(area.min.x, main.max.y + 6.0), area.max);
            ui.scope_builder(egui::UiBuilder::new().max_rect(strip), |ui| {
                ui.horizontal(|ui| {
                    if ui.button("⊞ Show everyone").clicked() {
                        new_focus = Some(None);
                    }
                    for o in &others {
                        if ui.button(format!("🖥 {}", o.name)).clicked() {
                            new_focus = Some(Some(o.id));
                        }
                    }
                    if snap.presenting {
                        ui.label(RichText::new("· You are presenting").small().color(GREEN));
                    }
                });
            });
        } else {
            // Grid of everyone presenting, sized to fit the stage.
            let n = tiles.len();
            let aspect = 16.0 / 9.0;
            let gap = 12.0;
            let (mut cols, mut tw) = (1usize, 0.0f32);
            for c in 1..=n {
                let rows = n.div_ceil(c);
                let w = ((area.width() - gap * (c as f32 - 1.0)) / c as f32)
                    .min((area.height() - gap * (rows as f32 - 1.0)) / rows as f32 * aspect);
                if w > tw {
                    tw = w;
                    cols = c;
                }
            }
            let rows = n.div_ceil(cols);
            let th = tw / aspect;
            let total_h = rows as f32 * th + gap * (rows as f32 - 1.0);
            for (i, tile) in tiles.iter().enumerate() {
                let (r, c) = (i / cols, i % cols);
                let in_row = if r == rows - 1 { n - r * cols } else { cols };
                let row_w = in_row as f32 * tw + gap * (in_row as f32 - 1.0);
                let x = area.center().x - row_w / 2.0 + c as f32 * (tw + gap);
                let y = area.center().y - total_h / 2.0 + r as f32 * (th + gap);
                let rect = Rect::from_min_size(pos2(x, y), vec2(tw, th));
                match tile {
                    Some(p) => {
                        let resp =
                            draw_stream(ui, rect, p).on_hover_text("Click to focus · double-click for full screen");
                        if resp.clicked() {
                            new_focus = Some(Some(p.id));
                        }
                        if resp.double_clicked() {
                            new_focus = Some(Some(p.id));
                            toggle_fs = true;
                        }
                    }
                    None => {
                        ui.painter().rect(
                            rect,
                            CornerRadius::same(14),
                            GREEN.gamma_multiply(0.06),
                            Stroke::new(1.0, GREEN.gamma_multiply(0.4)),
                            egui::StrokeKind::Inside,
                        );
                        let stats = m.client.encoder_stats().unwrap_or_default();
                        ui.painter().text(
                            rect.center() - vec2(0.0, 14.0),
                            Align2::CENTER_CENTER,
                            "🖥 You are presenting",
                            FontId::proportional(18.0),
                            GREEN,
                        );
                        ui.painter().text(
                            rect.center() + vec2(0.0, 14.0),
                            Align2::CENTER_CENTER,
                            format!(
                                "{}×{} · {:.0} fps · {:.1} ms encode",
                                stats.width, stats.height, stats.fps, stats.encode_ms
                            ),
                            FontId::proportional(12.5),
                            MUTED,
                        );
                    }
                }
            }
        }
        drop(streams);
        if let Some(f) = new_focus {
            m.focus = f;
        }
        if toggle_fs {
            m.fullscreen = !m.fullscreen;
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(m.fullscreen));
        }
    }
}

fn name_tag(ui: &egui::Ui, rect: Rect, name: &str, extra: &str) {
    let p = ui.painter();
    let text = format!("{name}  ·  {extra}");
    let galley = p.layout_no_wrap(text, FontId::proportional(12.5), Color32::WHITE);
    let r = Rect::from_min_size(rect.left_bottom() + vec2(10.0, -34.0), galley.size() + vec2(20.0, 10.0));
    p.rect_filled(r, CornerRadius::same(8), Color32::from_black_alpha(170));
    p.galley(r.min + vec2(10.0, 5.0), galley, Color32::WHITE);
}

fn center_card(ui: &mut egui::Ui, area: Rect, add: impl FnOnce(&mut egui::Ui)) {
    let r = Rect::from_center_size(area.center(), vec2(440.0, 180.0));
    ui.scope_builder(egui::UiBuilder::new().max_rect(r), |ui| {
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.vertical_centered(add);
        });
    });
}

fn paint_cursor(p: &egui::Painter, at: Pos2) {
    let pts = [(0.0, 0.0), (0.0, 17.0), (4.2, 13.2), (7.2, 19.6), (9.8, 18.4), (6.9, 12.2), (12.2, 12.2)];
    let poly: Vec<Pos2> = pts.iter().map(|(x, y)| at + vec2(*x, *y)).collect();
    p.add(egui::Shape::convex_polygon(poly.clone(), Color32::WHITE, Stroke::NONE));
    // The arrow is concave; draw the outline separately so it reads on any background.
    p.add(egui::Shape::closed_line(poly, Stroke::new(1.3, Color32::BLACK)));
}

// ---------------------------------------------------------------------------
// Small widgets

fn logo(ui: &mut egui::Ui, size: f32) {
    let (r, _) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
    let p = ui.painter();
    let k = size / 40.0;
    p.rect_filled(r, CornerRadius::same((11.0 * k) as u8), ACCENT);
    let screen = Rect::from_center_size(r.center() - vec2(0.0, 2.0 * k), vec2(22.0 * k, 15.0 * k));
    p.rect_stroke(screen, CornerRadius::same(3), Stroke::new(2.0 * k, Color32::WHITE), egui::StrokeKind::Middle);
    p.line_segment(
        [pos2(r.center().x - 5.0 * k, r.bottom() - 9.0 * k), pos2(r.center().x + 5.0 * k, r.bottom() - 9.0 * k)],
        Stroke::new(2.0 * k, Color32::WHITE),
    );
    p.circle_filled(screen.center(), 2.6 * k, Color32::WHITE);
}

fn header(ui: &mut egui::Ui, subtitle: &str, net: &NetworkSnapshot) {
    ui.horizontal(|ui| {
        logo(ui, 40.0);
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            ui.label(RichText::new("ShareScreen").size(21.0).strong().color(TEXT));
            ui.label(RichText::new(subtitle).small().color(MUTED));
        });
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            if !net.ignored.is_empty() {
                let list: Vec<String> =
                    net.ignored.iter().map(|i| format!("{} ({}) — {}", i.name, i.ip, i.reason)).collect();
                let vpn = net.ignored.iter().any(|i| i.reason != "virtual" && i.reason != "not a local network");
                pill(ui, if vpn { "VPN ignored" } else { "Virtual ignored" }, AMBER)
                    .on_hover_text(format!("Not used for sharing:\n{}", list.join("\n")));
            }
            if net.lan.is_empty() {
                pill(ui, "No local network", RED);
            }
            for i in net.lan.iter().rev() {
                pill(ui, &format!("{} · {}", i.kind.label(), i.ip), GREEN)
                    .on_hover_text(format!("Interface {}", i.name));
            }
        });
    });
}

fn banner(ui: &mut egui::Ui, text: &str, color: Color32, slot: &mut Option<String>) {
    egui::Frame::new()
        .fill(color.gamma_multiply(0.12))
        .stroke(Stroke::new(1.0, color.gamma_multiply(0.4)))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(14, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(RichText::new(text).color(TEXT));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.small_button("✖").clicked() {
                        *slot = None;
                    }
                });
            });
        });
}

fn pill(ui: &mut egui::Ui, text: &str, color: Color32) -> egui::Response {
    let galley = ui.painter().layout_no_wrap(text.to_string(), FontId::proportional(12.0), color);
    let size = vec2(galley.size().x + 10.0 + 7.0 + 6.0 + 10.0, 24.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let p = ui.painter();
    p.rect(
        rect,
        CornerRadius::same(12),
        color.gamma_multiply(0.14),
        Stroke::new(1.0, color.gamma_multiply(0.4)),
        egui::StrokeKind::Inside,
    );
    p.circle_filled(pos2(rect.left() + 10.0 + 3.5, rect.center().y), 3.5, color);
    p.galley(pos2(rect.left() + 10.0 + 7.0 + 6.0, rect.center().y - galley.size().y / 2.0), galley, color);
    resp
}

fn pill_button(ui: &mut egui::Ui, text: &str, fill: Color32, strong: bool) -> egui::Response {
    let color = if fill == FIELD { TEXT } else { Color32::WHITE };
    let mut t = RichText::new(text).color(color);
    if strong {
        t = t.strong();
    }
    ui.add(
        egui::Button::new(t)
            .fill(fill)
            .stroke(Stroke::new(1.0, if fill == FIELD { BORDER } else { Color32::TRANSPARENT }))
            .corner_radius(CornerRadius::same(23))
            .min_size(vec2(46.0, 46.0)),
    )
    .on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn toggle(ui: &mut egui::Ui, on: &mut bool) -> egui::Response {
    let (rect, mut resp) = ui.allocate_exact_size(vec2(38.0, 22.0), Sense::click());
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    let t = ui.ctx().animate_bool_responsive(resp.id, *on);
    let bg = if *on { ACCENT } else { FIELD };
    ui.painter().rect(rect, CornerRadius::same(11), bg, Stroke::new(1.0, BORDER), egui::StrokeKind::Inside);
    let x = egui::lerp((rect.left() + 11.0)..=(rect.right() - 11.0), t);
    ui.painter().circle_filled(pos2(x, rect.center().y), 8.0, Color32::WHITE);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

enum Icon {
    Screen,
    Radar,
}

fn card_title(ui: &mut egui::Ui, icon: Icon, color: Color32, title: &str, subtitle: &str) {
    ui.horizontal(|ui| {
        icon_badge(ui, icon, color);
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            ui.label(RichText::new(title).size(18.0).strong().color(TEXT));
            ui.label(RichText::new(subtitle).color(MUTED).small());
        });
    });
}

fn icon_badge(ui: &mut egui::Ui, icon: Icon, color: Color32) {
    let (r, _) = ui.allocate_exact_size(vec2(42.0, 42.0), Sense::hover());
    let p = ui.painter();
    p.rect_filled(r, CornerRadius::same(12), color.gamma_multiply(0.16));
    let s = Stroke::new(2.0, color);
    let c = r.center();
    match icon {
        Icon::Screen => {
            let scr = Rect::from_center_size(c - vec2(0.0, 2.0), vec2(22.0, 15.0));
            p.rect_stroke(scr, CornerRadius::same(3), s, egui::StrokeKind::Middle);
            p.line_segment([pos2(c.x - 5.0, scr.bottom() + 5.0), pos2(c.x + 5.0, scr.bottom() + 5.0)], s);
            p.line_segment([pos2(c.x, scr.bottom()), pos2(c.x, scr.bottom() + 5.0)], s);
        }
        Icon::Radar => {
            p.circle_stroke(c, 11.0, s);
            p.circle_stroke(c, 5.5, Stroke::new(2.0, color.gamma_multiply(0.7)));
            p.circle_filled(c, 2.2, color);
        }
    }
}

fn radar(ui: &mut egui::Ui, ctx: &egui::Context) {
    let (r, _) = ui.allocate_exact_size(vec2(90.0, 90.0), Sense::hover());
    let p = ui.painter();
    let c = r.center();
    let t = ctx.input(|i| i.time) as f32;
    for k in 0..3 {
        let phase = ((t * 0.6) + k as f32 / 3.0).fract();
        let radius = 8.0 + phase * 37.0;
        let a = (1.0 - phase).powf(1.5);
        p.circle_stroke(c, radius, Stroke::new(2.0, GREEN.gamma_multiply(a * 0.8)));
    }
    p.circle_filled(c, 7.0, GREEN);
}

fn avatar(ui: &mut egui::Ui, name: &str, size: f32) {
    let (r, _) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
    let col = theme::avatar_color(name);
    ui.painter().circle_filled(r.center(), size / 2.0, col.gamma_multiply(0.25));
    ui.painter().circle_stroke(r.center(), size / 2.0 - 0.5, Stroke::new(1.0, col.gamma_multiply(0.6)));
    let initial =
        name.chars().find(|c| c.is_alphanumeric()).map(|c| c.to_uppercase().to_string()).unwrap_or_else(|| "?".into());
    ui.painter().text(r.center(), Align2::CENTER_CENTER, initial, FontId::proportional(size * 0.45), col);
}

fn row_frame(interactive: bool) -> egui::Frame {
    egui::Frame::new()
        .fill(if interactive { FIELD } else { Color32::TRANSPARENT })
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::symmetric(12, 10))
}

fn field_label(ui: &mut egui::Ui, text: &str) {
    ui.add_space(4.0);
    ui.label(RichText::new(text).small().strong().color(MUTED));
}

fn notice(ui: &mut egui::Ui, text: &str, color: Color32) {
    egui::Frame::new()
        .fill(color.gamma_multiply(0.10))
        .stroke(Stroke::new(1.0, color.gamma_multiply(0.35)))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(text).color(color));
        });
}

fn big_button(ui: &mut egui::Ui, text: &str, fill: Color32, hover: Color32) -> egui::Response {
    let w = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(vec2(w, 46.0), Sense::click());
    let col = if resp.hovered() { hover } else { fill };
    ui.painter().rect_filled(rect, CornerRadius::same(12), col);
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, text, FontId::proportional(15.5), Color32::WHITE);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn accent_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    ui.add(
        egui::Button::new(RichText::new(text).strong().color(Color32::WHITE))
            .fill(ACCENT)
            .stroke(Stroke::NONE)
            .corner_radius(CornerRadius::same(9)),
    )
    .on_hover_cursor(egui::CursorIcon::PointingHand)
}
