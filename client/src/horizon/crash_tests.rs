//! Tries to crash the mod: random and hostile packets, taps, drags, keys, window sizes, saved files
//! and sound. A panic in any of these closes the game.

use super::*;
use crate::proto::*;
use crate::screen::Step;
use mod_api::prelude::*;
use mod_api::{DrawContext, GuiClipRefusal, Host, Text, TextFormError};

struct Game(std::path::PathBuf);
impl Host for Game {}
mod_api::impl_host_areas!(Game, except(config));
impl ConfigHost for Game {
    fn instance_dir(&self) -> std::path::PathBuf {
        self.0.clone()
    }
}
impl ClientHost for Game {}
mod_api::impl_client_host_areas!(Game, except(config, screens, client_input, network, services, effects, menus));
impl ScreensClientHost for Game {
    fn mod_screen(&self) -> Option<&str> {
        Some(MOD_ID)
    }
    fn is_key_down(&self, _: &str) -> bool {
        false
    }
    fn mod_screen_close(&mut self, _: &str) {}
    fn screen_widgets(&mut self) -> Option<&mut dyn mod_api::ScreenWidgets> {
        None
    }
}

impl ClientInputClientHost for Game {
    fn mod_key_mapping(&self, _: &str, _: &str) -> Result<mod_api::ModKeyMappingRef, mod_api::ModKeyRefusal> {
        Err(mod_api::ModKeyRefusal::Unavailable)
    }
    fn set_clipboard_text(&self, _: &str) -> bool {
        true
    }
}
impl ConfigClientHost for Game {
    fn translate(&self, _: &str) -> Option<String> {
        Some("%s %2$s % §k %".into())
    }
}
impl ServicesClientHost for Game {
    fn client_session(&self) -> &dyn mod_api::ClientSession {
        self
    }
}
impl mod_api::ClientSession for Game {
    fn client_server(&self) -> Option<mod_api::ClientServer<'_>> {
        None
    }
}
impl EffectsClientHost for Game {
    fn play_local_sound(&self, _: &mod_api::SoundPlay, _: u32) -> Option<mod_api::SoundRef> {
        None
    }
}
impl MenusClientHost for Game {
    fn local_player(&self) -> Option<mod_api::PlayerRef> {
        None
    }
}
impl NetworkClientHost for Game {
    fn chat_line(&mut self, _: Text) -> Result<(), TextFormError> {
        Ok(())
    }
}

/// Checks what we ask the game to draw: a place that is no number has crashed renderers.
struct Canvas([f32; 2]);
fn sane(what: &str, v: &[f32]) {
    assert!(v.iter().all(|v| v.is_finite()), "{what} at {v:?}");
}
impl DrawContext for Canvas {
    fn size(&self) -> [f32; 2] {
        self.0
    }
    fn fill(&mut self, r: [f32; 4], _: u32) {
        sane("fill", &r);
    }
    fn sprite(&mut self, _: &str, s: [f32; 4], d: [f32; 4], _: Option<u32>) -> bool {
        sane("sprite", &[s, d].concat());
        true
    }
    fn text(&mut self, _: &str, at: [f32; 2], _: u32, _: bool) {
        sane("text", &at);
    }
    fn text_width(&self, t: &str) -> f32 {
        t.chars().count() as f32 * 6.0
    }
    fn gui_nine_slice(&mut self, _: &str, r: [f32; 4], _: u32) {
        sane("nine slice", &r);
    }
    fn scrolling_text(&mut self, _: &Text, r: [f32; 4], _: u32) -> Result<(), TextFormError> {
        sane("scrolling text", &r);
        Ok(())
    }
    fn gui_tooltip(&mut self, _: &[Text], at: [f32; 2]) -> Result<(), TextFormError> {
        sane("tooltip", &at);
        Ok(())
    }
    fn draw_menu_background(&mut self, _: [f32; 4], _: bool) {}
    fn with_scissor(&mut self, r: [f32; 4], f: &mut dyn FnMut(&mut dyn DrawContext)) -> Result<(), GuiClipRefusal> {
        sane("scissor", &r);
        f(self);
        Ok(())
    }
}

/// xorshift: the same attack every run.
pub struct Dice(u64);
impl Dice {
    fn n(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n.max(1) as u64) as usize
    }
    fn of<T: Clone>(&mut self, all: &[T]) -> T {
        all[self.n(all.len())].clone()
    }
    fn id(&mut self) -> Uuid {
        Uuid::from_u128(self.n(40) as u128)
    }
    fn text(&mut self, max: usize) -> String {
        let s = self.of(&["", " ", "Alex", "§k§4x", "%s%1$s%", "\n\t\0", "שלום", "👨‍👩‍👧‍👦", "e\u{301}\u{202e}", "/../..", "\u{fffd}", "ﷺﷺﷺ"]);
        s.repeat(self.of(&[1, 1, 2, 300])).chars().take(max).collect()
    }
}

/// A packet a server can send, sometimes damaged.
fn packet(d: &mut Dice) -> (&'static str, Vec<u8>) {
    let state = |d: &mut Dice| PlayerState { group: d.of(&[None, Some(1), Some(2)]).map(Uuid::from_u128), muted: d.n(2) == 0, force_muted: d.n(9) == 0, disabled: d.n(3) == 0, force_disabled: d.n(9) == 0, disconnected: d.n(3) == 0, ..PlayerState::default_disconnected(d.id(), &d.text(200)) };
    let (channel, mut body) = match d.n(10) {
        0 => {
            let host = d.text(50);
            let host = d.of(&["127.0.0.1", "", "[::1]:99999", "24454", ":", "[", "256.1.1.1:-1", &host]).to_owned();
            let p = ToClient::Secret(SecretPacket { secret: &[1; 16], connection_id: d.id(), server_port: d.of(&[24454, 0, -1, i32::MAX, i32::MIN]), player_uuid: d.id(), codec: Codec::Voip, mtu_size: d.of(&[1024, 0, i32::MIN, i32::MAX]), voice_chat_distance: d.of(&[48.0, f64::NAN, f64::INFINITY, -1.0]), keep_alive: d.of(&[1000, 0, -1, i32::MAX, i32::MIN]), groups_enabled: true, voice_host: &host, allow_recording: true });
            (p.channel(), p.encode())
        }
        1 => {
            let all: Vec<_> = (0..d.of(&[0, 1, 30, 400])).map(|_| state(d)).collect();
            let p = ToClient::PlayerStates(&all);
            (p.channel(), p.encode())
        }
        2 => (channel::REMOVE_PLAYER_STATE, d.id().as_bytes().to_vec()),
        3 | 4 => {
            let g = ClientGroup { id: d.id(), name: d.text(24), has_password: d.n(2) == 0, persistent: d.n(2) == 0, hidden: d.n(4) == 0, kind: d.of(&[GroupType::Normal, GroupType::Open, GroupType::Isolated]) };
            let p = ToClient::AddGroup(&g);
            (p.channel(), p.encode())
        }
        5 => (channel::REMOVE_GROUP, d.id().as_bytes().to_vec()),
        6 => {
            let p = ToClient::JoinedGroup { group: d.of(&[None, Some(1), Some(2)]).map(Uuid::from_u128), wrong_password: d.n(4) == 0 };
            (p.channel(), p.encode())
        }
        7 => {
            let mut w = Writer::default();
            let id = d.of(&["a", "b", "other", "___", "music"]);
            VolumeCategory { id: id.into(), name: d.text(16), name_key: Some(d.text(99)), description: Some(d.text(99)), description_key: None, icon: (d.n(2) == 0).then(|| vec![d.n(1 << 32) as u32; 256]), parent: d.of(&[None, Some("a"), Some("b"), Some("other")]).map(String::from) }.write(&mut w);
            (channel::ADD_CATEGORY, w.0)
        }
        _ => {
            let s = state(d);
            let p = ToClient::PlayerState(&s);
            (p.channel(), p.encode())
        }
    };
    if d.n(4) == 0 {
        match d.n(3) {
            0 => body.truncate(d.n(body.len() + 1)),
            1 => body.extend((0..d.n(40)).map(|i| i as u8)),
            _ => (0..4).for_each(|_| { let i = d.n(body.len()); if let Some(b) = body.get_mut(i) { *b = d.n(256) as u8 } }),
        }
    }
    (channel, body)
}

fn dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("vc-crash-{name}-{}", std::process::id()));
    std::fs::create_dir_all(dir.join(CONFIG).parent().unwrap()).unwrap();
    dir
}

/// The screens, HUD and packets together, as in play: anything may arrive while anything is open.
#[test]
fn random_play_never_panics() {
    let _turn = crate::talk::TURN.lock().unwrap_or_else(|e| e.into_inner());
    let mut host = Game(dir("play"));
    std::fs::write(host.0.join("sunrise-touch.json"), r#"{"mode":"tap","button_scale":1e300,"button_visibility":[1,1,1,1],"left_handed":true,"layouts":[[],[{"center":[1e300,-1e300],"size":1e300},{"center":[0.5,0.5],"size":-9},{"center":"x"},{}],[]],"custom_buttons":[{"layouts":7},3]}"#).unwrap();
    let d = &mut Dice(0x9E37_79B9_7F4A_7C15);
    with_client(|c| c.config(&host).onboarding_finished = true);
    let pages = [Page::Main, Page::Settings, Page::JoinGroup, Page::CreateGroup, Page::Password(Uuid::from_u128(1)), Page::Group, Page::Devices { mic: true }, Page::Devices { mic: false }, Page::Volumes { players: true }, Page::Volumes { players: false }, Page::RecordingFolder, Page::TouchButtons]
        .into_iter().chain([Step::Intro, Step::Skip, Step::Speaker, Step::Mic, Step::Activation, Step::Ptt, Step::Voice, Step::Final].map(Page::Onboarding)).collect::<Vec<_>>();
    let mut screen = [427.0f32, 240.0];
    let start = std::time::Instant::now();
    let (mut steps, mut connected) = (0, 0);
    while start.elapsed() < crate::voice::attack_time() {
        steps += 1;
        let at = [d.n(screen[0] as usize + 20) as f32 - 10.0, d.n(screen[1] as usize + 20) as f32 - 10.0];
        let action = d.n(40);
        match action {
            0 => { let p = d.of(&pages); with_client(|c| c.ui = Some(Ui::new(p))) }
            1 => screen = [d.of(&[0.0, 1.0, 40.0, 200.0, 427.0, 640.0, 5000.0]), d.of(&[0.0, 1.0, 30.0, 100.0, 240.0, 360.0, 3000.0])],
            2..=5 => { let (name, body) = packet(d); on_payload(&mut host, name, &body) }
            6..=16 => { let b = d.of(&[0, 0, 0, 0, 1, 2, 7, -1]); with_ui(&host, |ui, c| ui.press(&host, c, at, b)); }
            17..=24 => { with_ui(&host, |ui, c| ui.dragged(&host, c, at)); }
            25..=28 => { with_ui(&host, |ui, c| ui.released(c, 0)); }
            29 | 30 => { let dy = d.of(&[1.0, -1.0, 1e9, -1e9, 0.0]); with_ui(&host, |ui, c| ui.scrolled(&host, c, dy)); }
            31 => { let k = d.of(&["key.keyboard.escape", "key.keyboard.a", "key.keyboard.unknown", "", "\u{0}"]); with_ui(&host, |ui, _| ui.key(&host, k)); }
            32 => { let i = d.n(3); let s = d.text(300); with_client(|c| if let Some(ui) = &mut c.ui { ui.set_field(Some(i), &s) }) }
            33 => with_client(|c| c.debug = !c.debug),
            _ => {}
        }
        with_client(|c| c.poll_connecting());
        // What the tick does with the taps, but opening devices and folders.
        with_client(|c| {
            let Some(ui) = &mut c.ui else { return };
            for p in std::mem::take(&mut ui.pending) {
                if let Pending::Send(p) = p {
                    p.encode();
                }
            }
            ui.sync_fields(&mut host);
        });
        let mut canvas = Canvas(screen);
        with_ui(&host, |ui, c| ui.draw(&mut canvas, &host, c, at));
        with_client(|c| {
            debug_lines(&host, c);
            icon(c);
            connected += usize::from(c.session.is_some());
            nametag_icon(c, "Alex");
            let Client { config: Some(cfg), session, groups, states, group, own, groups_enabled, categories, .. } = c else { return };
            crate::screen::draw_group_hud(&mut canvas, &Ctx { cfg, session: session.as_ref(), groups, states, group: *group, own: *own, groups_enabled: *groups_enabled, categories, test: None, can_enable: true });
        });
        for b in TouchButton::ALL {
            if let Some(r) = crate::talk::rect(b, screen) {
                crate::talk::draw(&mut canvas, b, r, true, false);
            }
        }
    }
    println!("{steps} steps, {connected} with a voice connection");
    assert!(connected > 0);
    assert!(steps > 1000, "{steps}");
    with_client(|c| *c = Client::default());
    std::fs::remove_dir_all(host.0).unwrap();
}

/// Settings files a crash, a full disk or a person's typing left broken.
#[test]
fn broken_files_never_panic() {
    let host = dir("files");
    let d = &mut Dice(77);
    let path = host.join(CONFIG);
    drop(ClientConfig::load(&path));
    let good = std::fs::read(&path).unwrap();
    for _ in 0..400 {
        let mut bad = good.clone();
        for _ in 0..d.n(30) {
            let i = d.n(bad.len());
            match d.n(3) {
                0 => bad[i] = d.n(256) as u8,
                1 => { bad.splice(i..i, d.of(&["NaN", "inf", "-1e999", "99999999999999999999", "\\u", "\\uD800", "\\", "=", "\0"]).bytes()); }
                _ => drop(bad.drain(i..(i + d.n(50)).min(good.len()).max(i).min(bad.len()))),
            }
            if bad.is_empty() {
                bad.push(b'=');
            }
        }
        for (name, junk) in [("player-volumes.properties", "00000000-0000-0000-0000-000000000001=NaN\n=\\u12"), ("category-volumes.properties", "a=inf\n"), ("username-cache.json", "{\"\\uD800\":\"\\")] {
            std::fs::write(path.with_file_name(name), junk).unwrap();
        }
        std::fs::write(&path, &bad).unwrap();
        let mut cfg = ClientConfig::load(&path);
        for v in [cfg.voice_chat_volume, cfg.microphone_gain, cfg.group_hud_icon_scale, cfg.hud_icon_scale, cfg.voice_activation_threshold, cfg.player_volume(Uuid::from_u128(1)), cfg.category_volume("a")] {
            assert!(v.is_finite(), "{v}");
        }
        cfg.set_player_volume(Uuid::from_u128(1), 2.0);
        cfg.set_muted(true);
    }
    // Folders where the files should be, and one that can't be made.
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    ClientConfig::load(&path).set_muted(true);
    drop(ClientConfig::load(std::path::Path::new("/dev/null/x/y.properties")));
    std::fs::remove_dir_all(host).unwrap();
}
