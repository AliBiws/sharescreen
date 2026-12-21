//! `sharescreen --selftest [--real] [frame.png]`
//!
//! Runs a whole meeting on this machine, without a window: start a room with
//! a PIN, find it on the network, join, present, watch, and use the host
//! controls. Exits non-zero on the first failure, so CI can run it.
//! Uses a synthetic test pattern unless `--real` is given (then it needs
//! screen-recording permission).

use std::time::{Duration, Instant};

use crate::{
    capture,
    client::{ClientSession, Status},
    discovery::Scanner,
    encoder::EncoderConfig,
    netif,
    protocol::{self, HostCmd, RejectCode},
    room::{Room, RoomConfig},
};

fn wait_for(what: &str, timeout: Duration, mut ok: impl FnMut() -> bool) -> anyhow::Result<Duration> {
    let t0 = Instant::now();
    while !ok() {
        if t0.elapsed() > timeout {
            anyhow::bail!("timed out: {what}");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Ok(t0.elapsed())
}

fn pass(msg: impl AsRef<str>) {
    println!("  ✔ {}", msg.as_ref());
}

fn closed_code(c: &ClientSession) -> Option<Option<RejectCode>> {
    match &c.state.lock().status {
        Status::Closed { code, .. } => Some(*code),
        _ => None,
    }
}

fn enc() -> EncoderConfig {
    EncoderConfig { monitor_index: 0, fps: 30, quality: 80, max_height: Some(1080) }
}

pub fn run(args: &[String]) -> anyhow::Result<()> {
    let real = args.iter().any(|a| a == "--real");
    let out_png = args.iter().find(|a| a.ends_with(".png")).cloned();
    capture::use_test_pattern(!real);

    let net = netif::snapshot();
    println!("Network");
    for i in &net.lan {
        println!("  LAN      {:<10} {:<9} {}", i.name, i.kind.label(), i.ip);
    }
    for i in &net.ignored {
        println!("  ignored  {:<10} {:<15} {}", i.name, i.ip.to_string(), i.reason);
    }
    println!("Checks");

    let ctx = egui::Context::default();
    let pin = protocol::random_pin();
    let room_name = format!("Selftest {}", protocol::random_u64() % 10_000);
    let room = Room::start(RoomConfig { name: room_name.clone(), host_name: "Host".into(), pin: Some(pin.clone()) })?;
    pass(format!("room started on port {} with PIN", room.port));

    // Discovery
    let scanner = Scanner::start("selftest".into(), || {});
    let mut found = None;
    let took = wait_for("room shows up in discovery", Duration::from_secs(15), || {
        found = scanner.state.lock().servers.iter().find(|s| s.announce.room == room_name).cloned();
        found.is_some()
    })?;
    let found = found.unwrap();
    anyhow::ensure!(found.announce.pin_required, "announce should say a PIN is required");
    pass(format!("discovered in {} ms via {} ({})", took.as_millis(), found.via, found.addr));

    // Host joins its own room through loopback with the host token.
    let local = std::net::SocketAddr::from(([127, 0, 0, 1], room.port));
    let host = ClientSession::connect(
        local,
        room_name.clone(),
        "Host".into(),
        String::new(),
        Some(room.host_token.clone()),
        ctx.clone(),
    );
    wait_for("host joins", Duration::from_secs(10), || host.state.lock().status == Status::Connected)?;
    anyhow::ensure!(host.state.lock().is_host(), "host should have host rights");
    pass("host joined with host rights");

    // Wrong PIN is refused.
    let intruder =
        ClientSession::connect(found.addr, room_name.clone(), "Intruder".into(), "000000x".into(), None, ctx.clone());
    wait_for("wrong PIN refused", Duration::from_secs(10), || closed_code(&intruder).is_some())?;
    anyhow::ensure!(closed_code(&intruder) == Some(Some(RejectCode::WrongPin)), "expected WrongPin");
    pass("wrong PIN refused");

    // Guest joins with the PIN.
    let mut guest =
        ClientSession::connect(found.addr, room_name.clone(), "Guest".into(), pin.clone(), None, ctx.clone());
    wait_for("guest joins", Duration::from_secs(10), || guest.state.lock().status == Status::Connected)?;
    wait_for("both see 2 participants", Duration::from_secs(10), || {
        host.state.lock().roster.participants.len() == 2 && guest.state.lock().roster.participants.len() == 2
    })?;
    let guest_id = guest.state.lock().my_id;
    let host_id = host.state.lock().my_id;
    pass("guest joined with PIN; roster has 2 people");

    // Guest presents, host watches.
    let mut host = host;
    guest.start_presenting(enc())?;
    host.subscribe(vec![guest_id]);
    let first = wait_for("host receives guest's screen", Duration::from_secs(15), || {
        host.state.lock().streams.get(&guest_id).map(|s| s.width > 0).unwrap_or(false)
    })?;
    pass(format!("guest presents, host sees it (first frame {} ms)", first.as_millis()));

    std::thread::sleep(Duration::from_millis(2200));
    {
        let st = host.state.lock();
        let s = &st.streams[&guest_id];
        let es = guest.encoder_stats().unwrap_or_default();
        println!(
            "    {}x{}  {:.0} fps received  {:.1} Mbps  rtt {:.1} ms  encode {:.1} ms",
            s.width, s.height, s.fps, st.mbps_in, st.rtt_ms, es.encode_ms
        );
        anyhow::ensure!(s.fps >= 5.0, "stream too slow: {:.1} fps", s.fps);
        if let Some(path) = &out_png
            && let Some(img) = xcap::image::RgbaImage::from_raw(s.width as u32, s.height as u32, s.rgba.clone())
        {
            img.save(path)?;
            println!("    saved received frame to {path}");
        }
    }

    // Two presenters at once: everyone sees everyone.
    host.start_presenting(enc())?;
    guest.subscribe(vec![host_id]);
    wait_for("guest receives host's screen", Duration::from_secs(15), || {
        guest.state.lock().streams.get(&host_id).map(|s| s.width > 0).unwrap_or(false)
    })?;
    wait_for("roster shows 2 presenters", Duration::from_secs(10), || {
        guest.state.lock().roster.participants.iter().filter(|p| p.presenting).count() == 2
    })?;
    pass("two people present at once, each sees the other");

    // Host stops the guest's presentation.
    host.host_cmd(HostCmd::StopPresenting(guest_id));
    wait_for("guest presentation stopped by host", Duration::from_secs(10), || {
        let g = guest.state.lock();
        !g.presenting && !g.notices.is_empty()
    })?;
    wait_for("host no longer has guest stream", Duration::from_secs(10), || {
        !host.state.lock().streams.contains_key(&guest_id)
    })?;
    pass("host can stop someone's presentation");

    // Locked room refuses new people, even with the right PIN.
    host.host_cmd(HostCmd::SetLocked(true));
    wait_for("room locked", Duration::from_secs(10), || guest.state.lock().roster.locked)?;
    let late = ClientSession::connect(found.addr, room_name.clone(), "Late".into(), pin.clone(), None, ctx.clone());
    wait_for("locked room refuses", Duration::from_secs(10), || closed_code(&late).is_some())?;
    anyhow::ensure!(closed_code(&late) == Some(Some(RejectCode::Locked)), "expected Locked");
    host.host_cmd(HostCmd::SetLocked(false));
    pass("host can lock the room");

    // Host removes the guest.
    host.host_cmd(HostCmd::Remove(guest_id));
    wait_for("guest removed", Duration::from_secs(10), || closed_code(&guest).is_some())?;
    anyhow::ensure!(closed_code(&guest) == Some(Some(RejectCode::Removed)), "expected Removed");
    wait_for("roster back to 1", Duration::from_secs(10), || host.state.lock().roster.participants.len() == 1)?;
    pass("host can remove someone");

    // Ending the room tells everyone.
    drop(room);
    wait_for("host told room ended", Duration::from_secs(10), || closed_code(&host).is_some())?;
    anyhow::ensure!(closed_code(&host) == Some(Some(RejectCode::Ended)), "expected Ended");
    pass("ending the room disconnects everyone");

    drop(host);
    drop(guest);
    println!("All checks passed ✅");
    Ok(())
}
