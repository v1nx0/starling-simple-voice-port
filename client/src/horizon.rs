//! The Starling side of the client: keys, plugin channels, the per-tick drive of the voice
//! session, and the HUD icon.

use crate::audio::Audio;
use crate::config::ClientConfig;
use crate::screen::{Ctx, Page, Pending, Ui, bound_key, key_name};
use crate::proto::{COMPATIBILITY_VERSION, ClientGroup, FromServer, InitData, PlayerState, ToServer, VolumeCategory, channel, split_host_port};
use crate::talk::Button as TouchButton;
use crate::voice::{MicSettings, MicTest, Session};
use mod_api::client::widgets::Button;
use mod_api::{
    ClientChatReceivedEvent, ClientHost, ClientModifiers, ClientPlayerLoggingOutEvent, Command, CommandArgumentValue, ClientPacketEvent, ClientTickPreEvent, Flow, Hooks, MouseButtonPreEvent, MouseScrollingEvent, Identifier, KeyConflictContext,
    KeyRegistration, Registrar, RegistrationContext, RenderGuiPostEvent, RegisterClientCommandsEvent, RenderPlayerPostEvent, ScreenInitPostEvent, ScreenKeyPressedPreEvent, ScreenMouseButtonPressedPreEvent,
    ScreenMouseButtonReleasedPreEvent, ScreenMouseMovedPreEvent, ScreenMouseScrolledPreEvent,
    ScreenRenderBackgroundEvent, ServerboundPlayPacket,
};
use std::collections::HashMap;
use std::net::ToSocketAddrs;
use uuid::Uuid;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::atomic::AtomicBool;
use std::sync::Mutex;

const MOD_ID: &str = "voicechat_client";
const CONFIG: &str = "config/voicechat/voicechat-client.properties";
use crate::screen::QUICK_VOLUME;
/// One wheel step of the quick volume wheel: 10%.
const QUICK_VOLUME_STEP: f64 = 0.1;

/// The player the crosshair points at, for the quick volume wheel: the one nearest the line of
/// sight (eye or chest within about half a block of it, a little more far away), up to 64 blocks.
fn aimed_at(eye: [f64; 3], yaw: f32, pitch: f32, players: impl IntoIterator<Item = (Uuid, [f64; 3])>) -> Option<Uuid> {
    let (y, p) = ((yaw as f64).to_radians(), (pitch as f64).to_radians());
    let dir = [-y.sin() * p.cos(), -p.sin(), y.cos() * p.cos()];
    let miss = |at: [f64; 3]| {
        let d = [at[0] - eye[0], at[1] - eye[1], at[2] - eye[2]];
        let along = d[0] * dir[0] + d[1] * dir[1] + d[2] * dir[2];
        let off = ((d[0] * d[0] + d[1] * d[1] + d[2] * d[2]) - along * along).max(0.0).sqrt();
        (along > 0.5 && along <= 64.0 && off <= 0.7 + 0.03 * along).then_some(off)
    };
    players
        .into_iter()
        .filter_map(|(id, at)| {
            let (chest, hips) = ([at[0], at[1] - 0.7, at[2]], [at[0], at[1] - 1.2, at[2]]);
            [miss(at), miss(chest), miss(hips)].into_iter().flatten().min_by(f64::total_cmp).map(|off| (id, off))
        })
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(id, _)| id)
}

/// The voice chat player the quick volume wheel would change, and their name.
fn quick_volume_target(host: &dyn ClientHost, c: &mut Client) -> Option<(Uuid, String)> {
    // Held, the key stays on the first player it found until it's let go: no need to keep aiming.
    let held = held(host, QUICK_VOLUME);
    if held && !c.quick_volume_was_held {
        c.quick_volume_lock = None;
    }
    c.quick_volume_was_held = held;
    if let Some(s) = c.quick_volume_lock.and_then(|id| c.states.get(&id)).filter(|s| !s.disconnected) {
        return Some((s.uuid, s.name.clone()));
    }
    let found = aimed_target(host, c)?;
    if held {
        c.quick_volume_lock = Some(found.0);
    }
    Some(found)
}

fn aimed_target(host: &dyn ClientHost, c: &Client) -> Option<(Uuid, String)> {
    let cam = host.camera()?;
    // Our own eyes; the camera's position, if the game can't say.
    let eye = host.local_player().and_then(|p| p.entity().eye_position(host)).unwrap_or(cam.position);
    let players = c.states.values().filter(|s| Some(s.uuid) != c.own && !s.disconnected).filter_map(|s| {
        let drawn = c.seen_players.get(&s.name).filter(|(_, t)| t.elapsed() < std::time::Duration::from_millis(500)).map(|(at, _)| *at);
        Some((s.uuid, drawn.or_else(|| host.player(s.uuid.as_u128())?.entity().eye_position(host))?))
    });
    // The front view's camera faces us: aim the way we look, as the crosshair would.
    let (yaw, pitch) = if host.camera_type() == mod_api::CameraType::ThirdPersonFront { (cam.yaw + 180.0, -cam.pitch) } else { (cam.yaw, cam.pitch) };
    let id = aimed_at(eye, yaw, pitch, players)?;
    Some((id, c.states.get(&id).map(|s| s.name.clone()).unwrap_or_default()))
}

#[derive(Default)]
struct Client {
    config: Option<ClientConfig>,
    session: Option<Session>,
    audio: Option<Audio>,
    /// The secret was asked for in this world.
    requested: bool,
    /// The last secret request and how many were sent: a proxy can drop the first.
    last_request: Option<(std::time::Instant, u8)>,
    /// The compatibility version of the last request, and the one the server last answered or
    /// said it speaks: after a proxy move, ask only that one. Kept through `reset`.
    asked_version: i32,
    answered_version: Option<i32>,
    /// The speaker test playing, with its own speaker when there's no voice connection.
    test_sound: Option<(Option<Audio>, std::time::Instant)>,
    /// When we joined this world: the HUD shows "disconnected" only after SVC's 5 s start-up.
    joined_at: Option<std::time::Instant>,
    /// The server answered: it has voice chat.
    server_has_voice: bool,
    /// The server speaks protocol 20 (SVC 2.6.x, or a server that treats us as such).
    legacy: bool,
    /// SVC's debug overlay (Alt + the menu key).
    debug: bool,
    /// When the quick volume wheel last changed a volume: its popup stays a moment after.
    quick_volume_changed: Option<std::time::Instant>,
    /// Players drawn lately, by name: their eye position and when. The game can't look some
    /// players up by id (Donut SMP), but it draws them.
    seen_players: HashMap<String, ([f64; 3], std::time::Instant)>,
    /// The other players the server showed us in the last tick. On a server the game's lookup by
    /// id (`host.player`) finds only ourselves.
    near_players: HashMap<Uuid, mod_api::EntityRef>,
    /// The voices heard now, and for how many ticks.
    heard: HashMap<Uuid, u32>,
    /// How many voices were heard since the last status line, and when that was.
    heard_count: u32,
    status_at: Option<std::time::Instant>,
    /// What the server's secret said, and the address the game was joined by: kept to connect again.
    voice: Option<(InitData, String)>,
    /// How many times the voice server was tried since voice last worked, and the last try.
    attempt: u32,
    tried_at: Option<std::time::Instant>,
    /// Chat said that voice can't connect: say so when it does.
    told_down: bool,
    /// The server listens on voice chat channels.
    offers_voice: bool,
    /// Channels with a packet we couldn't read, each logged once per server.
    unreadable: Vec<String>,
    /// The player the held quick volume key stays on, and whether the key was held last frame.
    quick_volume_lock: Option<Uuid>,
    quick_volume_was_held: bool,
    /// When the quick volume wheel last logged that it found nobody.
    quick_volume_logged: Option<std::time::Instant>,
    /// The voice server's address, looked up off the game thread: a slow lookup froze the game.
    connecting: Option<std::sync::mpsc::Receiver<std::net::SocketAddr>>,
    /// A finger held the talk button last tick.
    talk_pressed: bool,
    /// And the menu button.
    menu_pressed: bool,
    mic_permission: MicPermission,
    /// The window had focus last tick.
    was_focused: bool,
    /// Our muted/disabled state went to the server since connecting.
    state_sent: bool,
    /// The toggle keys' state last tick: a toggle fires once per press, not per auto-repeat.
    keys_down: [bool; 3],
    /// The voice chat menu or settings, while our mod screen is open.
    ui: Option<Ui>,
    /// The server's groups and every player's voice state (SVC's group and state managers).
    groups: HashMap<Uuid, ClientGroup>,
    states: HashMap<Uuid, PlayerState>,
    group: Option<Uuid>,
    own: Option<Uuid>,
    groups_enabled: bool,
    /// Plugin volume categories the server announced (SVC's `ClientCategoryManager`).
    categories: HashMap<String, VolumeCategory>,
    /// The settings' mic test while there's no voice connection, with its own audio devices.
    mic_test: Option<(MicTest, Audio)>,
    /// A stopped recording still being written: its folder, and the writer's answer.
    saving: Option<(std::path::PathBuf, std::sync::mpsc::Receiver<Result<(), String>>)>,
    /// Folders of saved recordings; the chat link opens one by its index, never a path from chat.
    recordings: Vec<std::path::PathBuf>,
}

impl Client {
    /// SVC's `ClientVoicechat.setRecording`, flipped.
    fn toggle_recording(&mut self, host: &mut dyn ClientHost) {
        let (destination, quality) = { let c = self.config(host); (c.recording_destination.clone(), c.recording_quality as u8) };
        let Some(s) = &self.session else { return };
        let mut slot = s.shared.recorder.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(r) = slot.take() {
            drop(slot);
            overlay_coloured(host, "message.voicechat.recording_stopped", "dark_red");
            let text = mod_api::Text::literal(crate::screen::tr(&*host, "message.voicechat.processing_recording_session", &[]));
            chat(host, text);
            self.saving = Some((r.dir.clone(), r.finish()));
        } else if !s.init.allow_recording {
            drop(slot);
            overlay(host, "message.voicechat.recording_disabled");
        } else {
            match crate::record::Recorder::start(&host.instance_dir(), &destination, quality) {
                Ok(r) => {
                    *slot = Some(r);
                    drop(slot);
                    overlay_coloured(host, "message.voicechat.recording_started", "dark_red");
                }
                Err(e) => {
                    drop(slot);
                    let text = mod_api::Text::literal(crate::screen::tr(&*host, "message.voicechat.save_session_failed", &[&e.to_string()]));
                    chat(host, text);
                }
            }
        }
    }

    /// Keeps the recording's player names current, and reports a finished save.
    fn poll_recording(&mut self, host: &mut dyn ClientHost) {
        if let Some(r) = self.session.as_ref().and_then(|s| s.shared.recorder.lock().ok()).as_deref().and_then(Option::as_ref) {
            let mut names = r.names.lock().unwrap_or_else(|e| e.into_inner());
            for s in self.states.values() {
                names.entry(s.uuid).or_insert_with(|| s.name.clone());
            }
        }
        let Some((dir, rx)) = &self.saving else { return };
        let msg = match rx.try_recv() {
            Ok(Ok(())) => {
                let path = dir.display().to_string();
                let mut style = mod_api::text::TextStyle::default();
                style.color = Some("gray".into());
                style.underlined = Some(true);
                self.recordings.push(dir.clone());
                style.click = Some(mod_api::text::TextClick::RunCommand(format!("/{OPEN_RECORDING} {}", self.recordings.len() - 1)));
                style.hover = Some(mod_api::text::TextHover::Text(Box::new(mod_api::Text::literal(crate::screen::tr(&*host, "message.voicechat.open_folder", &[])))));
                let template = crate::screen::tr(&*host, "message.voicechat.save_session", &[]);
                let (before, after) = template.split_once("%s").unwrap_or((&template, ""));
                mod_api::Text::literal(before.to_owned()).append(mod_api::Text::literal(path).with_style(style)).append(mod_api::Text::literal(after.to_owned()))
            }
            Ok(Err(e)) => mod_api::Text::literal(crate::screen::tr(&*host, "message.voicechat.save_session_failed", &[&e])),
            Err(std::sync::mpsc::TryRecvError::Empty) => return,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => mod_api::Text::literal(crate::screen::tr(&*host, "message.voicechat.save_session_failed", &["?"])),
        };
        self.saving = None;
        chat(host, msg);
    }

    fn stop(&mut self) {
        self.audio = None;
        self.connecting = None;
        if let Some(s) = self.session.take() {
            // The connection ends the recording: save it, and say where as if stopped by hand.
            if let Some(r) = s.shared.recorder.lock().unwrap_or_else(|e| e.into_inner()).take() {
                self.saving = Some((r.dir.clone(), r.finish()));
            }
            s.close();
            log::info!("Voice connection closed");
        }
        self.heard.clear();
        (self.heard_count, self.status_at) = (0, None);
        (self.voice, self.attempt, self.tried_at) = (None, 0, None);
        self.state_sent = false;
    }
    fn reset(&mut self) {
        self.stop();
        (self.told_down, self.offers_voice) = (false, false);
        self.requested = false;
        self.last_request = None;
        self.joined_at = None;
        self.server_has_voice = false;
        self.legacy = false;
        self.seen_players.clear();
        self.near_players.clear();
        self.groups.clear();
        self.states.clear();
        self.group = None;
        self.own = None;
        self.groups_enabled = false;
        self.categories.clear();
        self.unreadable.clear();
    }

    /// Logs what a bug report needs: a voice server that never answers, each voice as it starts
    /// (how far, how loud), and a status line a minute. No names or positions: logs get shared.
    fn log_health(&mut self, distance: impl Fn(Uuid) -> Option<f64>) {
        const STATUS: std::time::Duration = std::time::Duration::from_secs(60);
        let (Some(s), Some(cfg)) = (&self.session, &self.config) else { return };
        if !s.is_connected() {
            return;
        }
        let now: HashMap<Uuid, u32> = s.channel_debug().into_iter().map(|(id, _)| (id, self.heard.get(&id).map_or(0, |t| t.saturating_add(1)))).collect();
        // Half a second in: by then its volume is set and the speaker is in the world.
        for (id, _) in now.iter().filter(|(_, ticks)| **ticks == 10) {
            self.heard_count += 1;
            let [l, r] = s.mixer.lock().unwrap_or_else(|e| e.into_inner()).gain(*id).map(|g| g * 100.0);
            let at = distance(*id).map_or("not in sight".into(), |d| format!("{d:.0} blocks away"));
            log::info!("Hearing a voice: {at}, volume {l:.0}% left {r:.0}% right, level {:.0} dB, known player {}", s.audio_level(*id), self.states.contains_key(id));
        }
        self.heard = now;
        let since = *self.status_at.get_or_insert_with(std::time::Instant::now);
        if since.elapsed() >= STATUS {
            log::info!(
                "Voice status: {} voices heard in the last minute, {} players with voice chat, {} groups, in a group {}, muted {}, disabled {}, {:?} activation, voice volume {:.0}%, speaker open {}",
                self.heard_count, self.states.len(), self.groups.len(), self.group.is_some(), cfg.muted, cfg.disabled, cfg.activation, cfg.voice_chat_volume * 100.0, self.audio.as_ref().is_some_and(Audio::speaker_ok)
            );
            (self.heard_count, self.status_at) = (0, Some(std::time::Instant::now()));
        }
    }

    fn mute_on_join(&mut self) {
        if let Some(cfg) = self.config.as_mut().filter(|c| c.mute_on_join) {
            cfg.set_muted(true);
        }
    }

    /// Voice is wanted and down: try again, for as long as we're in this world. The server gives
    /// one secret per stay, so nothing here may give up on it. Each try looks the address up
    /// another way (`srv::target`) and opens a new socket. True: ask the server for a new secret
    /// too, which it gives only if it forgot ours (it timed us out, or voice chat was restarted).
    fn keep_connected(&mut self) -> bool {
        let Some((init, game_host)) = &self.voice else { return false };
        if self.session.as_ref().is_some_and(|s| s.is_connected() && !s.timed_out()) {
            self.attempt = 0;
            if std::mem::take(&mut self.told_down) {
                log::info!("Voice is connected again");
                crate::audio::ERRORS.lock().unwrap_or_else(|e| e.into_inner()).push(("message.voicechat.connected_again", String::new()));
            }
            return false;
        }
        if self.tried_at.is_some_and(|t| t.elapsed() < RECONNECT) {
            return false;
        }
        let attempt = self.attempt;
        if attempt == 0 && self.session.is_some() {
            log::info!("Voice connection timed out; reconnecting");
        }
        if attempt == 1 && !self.told_down {
            self.told_down = true;
            let step = match &self.session {
                None => "has no address we could look up",
                Some(s) if s.shared.authenticated.load(Relaxed) => "accepted us but never confirmed the connection",
                Some(_) => "doesn't answer (UDP blocked, or a wrong address, secret or format)",
            };
            log::warn!("No voice connection after 10 s: the voice server {step}. Trying again every 10 s");
            crate::audio::ERRORS.lock().unwrap_or_else(|e| e.into_inner()).push(("message.voicechat.no_answer", String::new()));
        }
        let (voice_host, port) = init.voice_address(split_host_port(game_host).0);
        // The server named no voice host of its own: it is where the game connected.
        let at_game = init.voice_address("").0.is_empty();
        let game_host = game_host.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        // Off the game thread: a slow lookup froze the game.
        let lookup = move || {
            let voice_host = at_game.then(|| crate::srv::target(&game_host, attempt)).flatten().unwrap_or(voice_host);
            // A name with several addresses: one can be unreachable from here (IPv6), so each gets its turn.
            let turn = if at_game { attempt / 3 } else { attempt } as usize;
            match (voice_host.as_str(), port).to_socket_addrs().map(|a| a.collect::<Vec<_>>()).map(|a| a.get(turn % a.len().max(1)).copied()) {
                Ok(Some(addr)) => drop(tx.send(addr)),
                Ok(None) => log::error!("The voice server {voice_host}:{port} has no address"),
                Err(e) => log::error!("Can't resolve the voice server {voice_host}:{port}: {e}"),
            }
        };
        // A lookup still going is waited for: starting over each time, a slow one never got to answer.
        if self.connecting.is_none() {
            match std::thread::Builder::new().name("VoiceChatLookup".into()).spawn(lookup) {
                Ok(_) => self.connecting = Some(rx),
                Err(e) => log::error!("Voice server lookup not started: {e}"),
            }
        }
        self.tried_at = Some(std::time::Instant::now());
        self.attempt = attempt.saturating_add(1);
        attempt % 3 == 0 && (attempt > 0 || self.session.is_some())
    }

    /// Connects once the voice server's address is known.
    fn poll_connecting(&mut self) {
        let Some(rx) = &self.connecting else { return };
        let found = match rx.try_recv() {
            Err(std::sync::mpsc::TryRecvError::Empty) => return,
            found => found.ok(),
        };
        self.connecting = None;
        let (Some(addr), Some(mic), Some((init, _))) = (found, self.mic_settings(), self.voice.clone()) else { return };
        log::info!("Connecting to the voice server at {addr}");
        if let Some(s) = &self.session {
            if let Err(e) = s.reconnect(addr) {
                log::error!("Voice connection failed: {e}");
            }
            return;
        }
        match Session::connect(init, addr, mic) {
            Ok(s) => {
                let cfg = self.config.as_ref().expect("mic_settings read it");
                self.audio = Some(Audio::start(&cfg.microphone, &cfg.speaker, Some(s.mic_sender()), s.mixer.clone()));
                self.session = Some(s);
            }
            Err(e) => log::error!("Voice connection failed: {e}"),
        }
    }

    /// An SVC 2.6.x server doesn't send us our own state: put ourselves in the group so the
    /// group screen and HUD show our head. A state from the server replaces this one.
    fn set_group(&mut self, group: Option<Uuid>) {
        self.group = group;
        if let Some(own) = self.own {
            // shortcut: the client API has no own-name call, so the name comes from SVC's username cache; empty until a server has sent it once.
            let name = self.config.as_ref().and_then(|c| c.usernames.get(&own)).cloned().unwrap_or_default();
            let s = self.states.entry(own).or_insert_with(|| PlayerState { disconnected: false, ..PlayerState::default_disconnected(own, &name) });
            s.group = group;
        }
    }

    /// The secret says who we are. The states came just before it, ours with the group the
    /// server has us in (after a reconnect it sends no `joined_group`).
    fn set_own(&mut self, own: Uuid) {
        self.own = Some(own);
        self.group = self.states.get(&own).map_or(self.group, |s| s.group);
        if self.group.is_some() {
            self.set_group(self.group);
        }
    }

    /// SVC's `canEnable`: connected, with a speaker.
    fn can_enable(&self) -> bool {
        self.config.as_ref().is_some_and(|c| c.onboarding_finished) && self.session.is_some() && self.audio.as_ref().is_some_and(Audio::speaker_ok)
    }

    /// SVC's `applyForcedState`: a server-forced mute or deafen becomes our own setting too.
    fn apply_forced_state(&mut self, host: &dyn ClientHost) -> bool {
        let Some(own) = self.own.and_then(|id| self.states.get(&id)).cloned() else { return false };
        let cfg = self.config(host);
        let mut changed = false;
        if own.force_muted && !cfg.muted {
            cfg.set_muted(true);
            changed = true;
        }
        if own.force_disabled && !cfg.disabled {
            cfg.set_disabled(true);
            changed = true;
        }
        changed
    }

    /// The screens' view of the client, while a screen is open and the config loaded.
    fn ctx(&mut self) -> Option<(&mut Ui, Ctx<'_>)> {
        let can_enable = self.can_enable();
        let Client { ui: Some(ui), config: Some(cfg), session, groups, states, group, own, groups_enabled, categories, mic_test, .. } = self else { return None };
        let test = mic_test.as_ref().map(|(t, _)| &*t.shared);
        Some((ui, Ctx { cfg, session: session.as_ref(), groups, states, group: *group, own: *own, groups_enabled: *groups_enabled, categories, test, can_enable }))
    }

    fn restart_audio(&mut self) {
        log::info!("Reopening the microphone and speaker");
        let (Some(s), Some(cfg)) = (&self.session, &self.config) else { return };
        self.audio = None;
        self.audio = Some(Audio::start(&cfg.microphone, &cfg.speaker, Some(s.mic_sender()), s.mixer.clone()));
    }
    fn config(&mut self, host: &dyn ClientHost) -> &mut ClientConfig {
        self.config.get_or_insert_with(|| {
            let mut cfg = ClientConfig::load(&host.instance_dir().join(CONFIG));
            crate::talk::load(&host.instance_dir());
            // Until the player chooses in the setup: a phone has no key to hold (SVC: push to talk).
            if !cfg.onboarding_finished {
                cfg.activation = crate::config::Activation::Voice;
            }
            // SVC's place for the group's heads is under Starling's buttons in the top left corner.
            if cfg.group_player_icon_pos == [4, 4] {
                cfg.group_player_icon_pos = [4, 28];
            }
            cfg
        })
    }
    fn mic_settings(&self) -> Option<MicSettings> {
        let c = self.config.as_ref()?;
        Some(MicSettings {
            muted: c.muted,
            // SVC's `isDisabled`: off until the first-run setup is done.
            disabled: c.disabled || !c.onboarding_finished,
            activation: c.activation,
            threshold_db: c.voice_activation_threshold,
            voice_deactivation_delay: c.voice_deactivation_delay,
            ptt_deactivation_delay: c.ptt_deactivation_delay,
            gain_db: c.microphone_gain,
            output_buffer: c.output_buffer_size as usize,
            packet_threshold: c.audio_packet_threshold as usize,
            denoise: c.denoiser,
            vad: c.vad,
            agc: c.automatic_gain_control,
        })
    }
}

static CLIENT: Mutex<Option<Client>> = Mutex::new(None);

fn with_client<R>(f: impl FnOnce(&mut Client) -> R) -> R {
    f(CLIENT.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Client::default))
}

/// SVC's `MicTestButton` with no connection: a microphone thread and speaker of its own.
fn start_mic_test(c: &mut Client) -> Option<(MicTest, Audio)> {
    let (mic, cfg) = (c.mic_settings()?, c.config.as_ref()?);
    let test = MicTest::start(mic).map_err(|e| log::error!("Microphone testing error: {e}")).ok()?;
    let audio = Audio::start(&cfg.microphone, &cfg.speaker, Some(test.mic_sender()), test.mixer.clone());
    log::info!("Mic test audio channel opened");
    Some((test, audio))
}

/// A raw plugin-channel message, as a vanilla `custom_payload` packet: SVC's channels are plain
/// plugin channels on any server (Paper, Fabric or Horizon), not Horizon-negotiated payloads.
const SECRET_TRIES: u8 = 6;
const SECRET_RETRY: std::time::Duration = std::time::Duration::from_secs(5);
/// After `SECRET_TRIES`, on a server that showed it has voice chat.
const SECRET_SLOW_RETRY: std::time::Duration = std::time::Duration::from_secs(30);
/// How long one try to reach the voice server gets.
const RECONNECT: std::time::Duration = std::time::Duration::from_secs(10);
/// The protocols we speak, newest first: SVC 2.7, 2.6.x, 2.5.x, 2.4.x.
const PROTOCOLS: [i32; 4] = [COMPATIBILITY_VERSION, 20, 18, 17];

/// The protocol of an SVC version as its "incompatible" message names it: "2.6.x",
/// "2.5.30" (Bukkit) or "1.20.4-2.4.32" (mods).
fn protocol_of(version: &str) -> Option<i32> {
    let mut parts = version.rsplit('-').next()?.split('.');
    match (parts.next()?, parts.next()?) {
        ("2", "7") => Some(COMPATIBILITY_VERSION),
        ("2", "6") => Some(20),
        ("2", "5") => Some(18),
        ("2", "4") => Some(17),
        _ => None,
    }
}

/// Channels only SVC 2.4.x to 2.6.x servers use.
const LEGACY_CHANNELS: [&str; 3] = [channel::PLAYER_STATE_V18, channel::PLAYER_STATES_V18, LEGACY_UPDATE_STATE];
const LEGACY_UPDATE_STATE: &str = "voicechat:update_state";

/// Tells the server which channels we listen on (as Fabric and Paper clients do), then asks for the secret.
fn request_secret(host: &mut dyn ClientHost, c: &mut Client, n: u8) {
    // Older Bukkit servers send only on channels the client registered.
    let names: Vec<&str> = channel::TO_SERVER.iter().chain(channel::TO_CLIENT.iter()).chain(LEGACY_CHANNELS.iter()).copied().collect();
    send_raw(host, "minecraft:register", names.join("\0").as_bytes());
    // An older server answers 21 with "incompatible" naming its version, and the chat hook
    // switches to that one. Without that, the first try asks as 21, every later one as 20
    // (SVC 2.6.x, the most common), never back. The server makes one secret per stay and
    // ignores later requests, and SVC's proxy reads that secret by the version last asked: a 21
    // passing the proxy before a slow secret makes the proxy drop it, and voice never comes.
    let version = c.answered_version.unwrap_or(if n == 1 { COMPATIBILITY_VERSION } else { 20 });
    c.asked_version = version;
    send(host, &ToServer::RequestSecret { compatibility_version: version });
    c.last_request = Some((std::time::Instant::now(), n));
    log::info!("Asked the server for the voice chat secret (try {n}, compatibility version {version})");
}

fn send_raw(host: &mut dyn ClientHost, channel: &str, data: &[u8]) {
    let mut body = crate::proto::Writer::default();
    body.utf(channel, 32767).raw(data);
    let Ok(id) = Identifier::parse("minecraft:custom_payload") else { return };
    if let Err(e) = host.send_packet(ServerboundPlayPacket::new(id, body.0)) {
        log::warn!("{channel} not sent: {e:?}");
    }
}

fn is_down(host: &dyn ClientHost, id: &str) -> bool {
    host.mod_key_mapping(MOD_ID, id).and_then(|m| m.is_down(host)).unwrap_or(false)
}

/// Takes one press of a key mapping; false when none is waiting.
fn consume_click(host: &mut dyn ClientHost, id: &str) -> bool {
    host.mod_key_mapping(MOD_ID, id).and_then(|m| m.consume_click(host)).unwrap_or(false)
}

/// SVC's PTTKeyHandler: the bound key's raw state, so push to talk works with a screen open
/// (the inventory, the settings' mic test).
fn held(host: &dyn ClientHost, id: &str) -> bool {
    let key = bound_key(host, id);
    if key == "key.keyboard.unknown" {
        return false;
    }
    if key.starts_with("key.keyboard.") {
        // Typing a "u" in the chat must not open the microphone.
        return host.is_key_down(&key) && !(types_text(&key) && host.is_input_captured());
    }
    // `key.mouse.5` is GLFW button 4: its raw state from `mouse_button_pre`, which sees
    // presses over the inventory and other screens too.
    let button = key.strip_prefix("key.mouse.").and_then(|n| n.parse::<u32>().ok()?.checked_sub(1)).filter(|b| *b < 32);
    button.is_some_and(|b| MOUSE_DOWN.load(Relaxed) & (1 << b) != 0) || is_down(host, id)
}

/// A letter, digit or the space bar: a key that writes in a text box.
fn types_text(key: &str) -> bool {
    key.strip_prefix("key.keyboard.").is_some_and(|k| k.chars().count() == 1 || k == "space")
}

/// Shows the mod's touch buttons while the game is played rather than a menu: the menu's, and with
/// push to talk on and connected the talk button. Answers whether a finger holds that one.
fn touch_buttons(host: &mut dyn ClientHost, c: &mut Client) -> bool {
    // Starling grabs the mouse only for a mouse player, who has the key.
    let finger = !host.is_mouse_grabbed();
    let in_game = host.observed_screen_id().is_none() && host.window_focused();
    if cfg!(target_os = "android") && in_game {
        crate::screen::FINGER.store(finger, Relaxed);
    }
    let playing = finger && in_game && host.hud_mode() == mod_api::HudMode::AllVisible;
    crate::talk::show(TouchButton::Menu, playing);
    c.menu_pressed = playing && crate::talk::pressed(TouchButton::Menu);
    if playing && crate::talk::clicked(TouchButton::Menu) {
        MENU_WANTED.store(true, Relaxed);
    }
    let connected = c.session.as_ref().is_some_and(Session::is_connected);
    let cfg = c.config(host);
    let muted = cfg.muted;
    crate::talk::show(TouchButton::Talk, playing && connected && cfg.activation == crate::config::Activation::Ptt && cfg.onboarding_finished && !cfg.disabled);
    crate::talk::save(&host.instance_dir());
    let pressed = crate::talk::pressed(TouchButton::Talk);
    if pressed && !std::mem::replace(&mut c.talk_pressed, pressed) {
        if muted {
            overlay(host, "message.voicechat.talk_muted");
        }
        c.mic_permission.ask_again();
    }
    c.talk_pressed = pressed;
    pressed
}

/// Android's permission for the microphone, looked at once a second until we have it.
#[derive(Default, PartialEq)]
enum MicPermission {
    #[default]
    Unknown,
    /// Android's question was asked then.
    Asked(std::time::Instant),
    /// Refused, and the player was told where to allow it.
    Refused(std::time::Instant),
    Allowed,
}

impl MicPermission {
    /// The player wants to talk: refused, it is asked once more (Android stops showing it after two).
    fn ask_again(&mut self) {
        if matches!(self, Self::Refused(_)) {
            *self = Self::Unknown;
        }
    }
}

/// Asks for the microphone once voice chat or a mic test needs it, and opens it as soon as it is allowed.
fn mic_permission(host: &mut dyn ClientHost, c: &mut Client) {
    use MicPermission::{Allowed, Asked, Refused, Unknown};
    let now = std::time::Instant::now();
    let since = match c.mic_permission {
        Allowed => return,
        Unknown => None,
        Asked(at) | Refused(at) => Some(now - at),
    };
    // Android's question takes the focus: wait until it is gone.
    if (c.session.is_none() && c.mic_test.is_none()) || !host.window_focused() || since.is_some_and(|s| s.as_secs() < 1) {
        return;
    }
    if crate::talk::mic_allowed() {
        c.mic_permission = Allowed;
        if since.is_some() {
            log::info!("The microphone is allowed now");
            c.restart_audio();
            if c.mic_test.take().is_some() {
                c.mic_test = start_mic_test(c);
            }
        }
        return;
    }
    c.mic_permission = match c.mic_permission {
        Unknown => {
            log::info!("Asking Android for the microphone");
            crate::talk::ask_mic();
            Asked(now)
        }
        // Android may take a moment to show the question.
        Asked(at) if now - at < std::time::Duration::from_secs(3) => return,
        Asked(_) => {
            log::warn!("The microphone is not allowed");
            chat_error(host, "message.voicechat.microphone_not_allowed", "");
            Refused(now)
        }
        _ => Refused(now),
    };
}

/// The mouse buttons held now, one bit per GLFW button.
static MOUSE_DOWN: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Copies a folder's path, and says so in the chat.
fn open_folder(host: &mut dyn ClientHost, dir: &std::path::Path) {
    // Starling's `open_path` only knows desktop file managers, so on a phone the path is copied.
    let path = dir.display().to_string();
    let key = if host.set_clipboard_text(&path) { "message.voicechat.folder_copied" } else { "message.voicechat.folder_is" };
    let text = crate::screen::tr(&*host, key, &[&path]);
    chat(host, crate::screen::coloured(text, "gray"));
}

/// The pause menu's button or the one on the screen was pressed: the next tick opens our menu.
static MENU_WANTED: AtomicBool = AtomicBool::new(false);

const OPEN_RECORDING: &str = "voicechat_open_recording";

/// A message over the hotbar, as SVC's `sendOverlayMessage`.
fn overlay(host: &mut dyn ClientHost, key: &str) {
    overlay_coloured(host, key, "white");
}

fn overlay_coloured(host: &mut dyn ClientHost, key: &str, colour: &str) {
    let text = crate::screen::tr(&*host, key, &[]);
    let _ = host.set_overlay_message(crate::screen::coloured(text, colour), false);
}

/// SVC's `ChatUtils.sendModErrorMessage`: "[Voice Chat] <red message>", the cause on hover.
fn chat_error(host: &mut dyn ClientHost, key: &str, detail: &str) {
    let mut style = mod_api::text::TextStyle::default();
    style.color = Some(if key == "message.voicechat.connected_again" { "green" } else { "red" }.into());
    if !detail.is_empty() {
        style.hover = Some(mod_api::text::TextHover::Text(Box::new(crate::screen::coloured(detail.to_owned(), "red"))));
    }
    let msg = mod_api::Text::literal(crate::screen::tr(&*host, key, &[])).with_style(style);
    chat(host, crate::screen::coloured("[Voice Chat]", "green").append(mod_api::Text::literal(" ")).append(msg));
}

/// SVC's `ChatUtils.sendPlayerMessage`: a client-side chat line.
fn chat(host: &mut dyn ClientHost, msg: mod_api::Text) {
    let _ = host.chat_line(msg);
}

fn send(host: &mut dyn ClientHost, p: &ToServer) {
    send_raw(host, p.channel(), &p.encode());
}

/// Runs `f` on the open voice chat screen, if our mod screen is the one open.
fn with_ui<R>(host: &dyn ClientHost, f: impl FnOnce(&mut Ui, &mut Ctx) -> R) -> Option<R> {
    if host.mod_screen() != Some(MOD_ID) {
        return None;
    }
    with_client(|c| c.ctx().map(|(ui, mut ctx)| f(ui, &mut ctx)))
}

// ---------------------------------------------------------------- the secret

/// SVC's OnboardingManager: once the server turns out to have voice chat, point at the menu
/// (on a phone, the pause menu's button) until set up.
fn set_up_hint(host: &mut dyn ClientHost) {
    let name = crate::screen::tr(host, "gui.voicechat.voice_chat.title", &[]);
    let mut style = mod_api::text::TextStyle::default();
    style.bold = Some(true);
    style.underlined = Some(true);
    let template = crate::screen::tr(host, "message.voicechat.set_up", &[]);
    let (before, after) = template.split_once("%s").unwrap_or((&template, ""));
    let line = crate::screen::coloured("[Voice Chat]", "green")
        .append(mod_api::Text::literal(format!(" {before}")))
        .append(mod_api::Text::literal(name).with_style(style))
        .append(mod_api::Text::literal(after));
    let _ = host.chat_line(line);
}

/// `voicechat:secret`: the server has voice chat; open the UDP session to it.
fn on_secret(host: &mut dyn ClientHost, data: &[u8]) {
    let Ok(mut init) = InitData::decode(data) else { return log::warn!("Unreadable voice chat secret packet ({} bytes)", data.len()) };
    let asked = with_client(|c| {
        // Donut SMP sends the secret before our first tick asks for it. Left at 0 that reads as an
        // ancient server: CBC and no channel ids, so no voice is readable and a reconnect fails.
        if c.asked_version == 0 {
            c.asked_version = COMPATIBILITY_VERSION;
        }
        c.asked_version
    });
    init.cbc = init.legacy && asked < 20;
    init.no_channel_ids = init.legacy && asked < 18;
    log::info!("Got the voice chat secret: voice server port {} (protocol {})", init.server_port, if init.legacy { asked.min(20) } else { COMPATIBILITY_VERSION });
    let game_host = host.client_session().client_server().and_then(|s| s.address).unwrap_or("127.0.0.1").to_owned();
    with_client(|c| {
        c.stop();
        // An offline mic test would hold the microphone alongside the new connection.
        c.mic_test = None;
        c.server_has_voice = true;
        // The layout says 21 or older; a late answer to an earlier 21 request can follow a 20 one.
        c.answered_version = Some(if init.legacy { c.asked_version.min(20) } else { COMPATIBILITY_VERSION });
        c.legacy = init.legacy;
        if !init.legacy {
            // Our retry as 20 went unused: this server's packets are in 21's format.
            c.asked_version = COMPATIBILITY_VERSION;
        }
        c.joined_at.get_or_insert_with(std::time::Instant::now);
        c.set_own(init.player_uuid);
        c.groups_enabled = init.groups_enabled;
        if !c.config(host).onboarding_finished {
            set_up_hint(host);
        }
        c.voice = Some((init, game_host));
        c.keep_connected();
    });
}

// ---------------------------------------------------------------- HUD

/// SVC's HUD icon, in its order: our own 16x16 icons in `assets/voicechat_client/textures/gui/sprites/hud/`.
fn icon(c: &Client) -> Option<&'static str> {
    let cfg = c.config.as_ref().filter(|c| c.onboarding_finished)?;
    let joined = c.joined_at?;
    let s = c.session.as_ref().filter(|s| s.is_connected());
    let own = c.own.and_then(|id| c.states.get(&id));
    let (force_muted, force_disabled) = own.map_or((false, false), |o| (o.force_muted, o.force_disabled));
    Some(match s {
        // Not connected (no voice on this server, or it dropped): after the start-up grace.
        None if joined.elapsed() < std::time::Duration::from_secs(5) => return None,
        None => "disconnected",
        Some(_) if force_disabled => "speaker_forced_off",
        Some(_) if cfg.disabled => "speaker_off",
        Some(_) if force_muted => "microphone_forced_off",
        Some(_) if cfg.muted => "microphone_off",
        Some(s) if s.shared.talking.load(Relaxed) => {
            if s.shared.whispering.load(Relaxed) { "whisper" } else { "microphone" }
        }
        Some(_) => return None,
    })
}

/// A plugin message from the server; anything can be in it.
fn on_payload(host: &mut dyn ClientHost, name: &str, data: &[u8]) {
    if name == channel::SECRET {
        return on_secret(host, data);
    }
    if !channel::TO_CLIENT.contains(&name) && !LEGACY_CHANNELS.contains(&name) {
        if name.starts_with("voicechat:") {
            log::info!("Ignored {} packet ({} bytes)", name, data.len());
        }
        return;
    }
    // After the secret, its format says the version. Before it, the server sends states, groups
    // and categories in the version it accepted, which is the one asked, except that some 2.6
    // servers (Donut SMP) accept a request as 21 and still send 2.6's format, and a slow one
    // answers our first request, as 21, after we retried as 20.
    let version = with_client(|c| match (c.legacy, c.asked_version) {
        (true, _) => c.answered_version.unwrap_or(20).min(20),
        (false, 0) => COMPATIBILITY_VERSION,
        (false, asked) => asked,
    });
    let msg = match FromServer::decode_either(&name, data, version) {
        Ok(Some(m)) => m,
        Ok(None) => return,
        Err(_) => {
            // Once per channel and server; a busy one sends hundreds. Only the size: they carry names.
            with_client(|c| {
                if !c.unreadable.iter().any(|s| s == name) {
                    c.unreadable.push(name.to_owned());
                    log::warn!("Unreadable {} packet ({} bytes, read as version {version})", name, data.len());
                }
            });
            return;
        }
    };
    let wrong_password = with_client(|c| match msg {
        FromServer::PlayerState(s) => {
            if Some(s.uuid) == c.own {
                log::info!("The server says we are: disabled {}, muted {}, group {:?}", s.disabled_or_force_disabled(), s.muted || s.force_muted, s.group);
            }
            c.config(host).remember_name(s.uuid, &s.name, true);
            if s.disconnected {
                if let Some(session) = &c.session {
                    session.close_channel(s.uuid);
                }
            }
            c.states.insert(s.uuid, s);
            if c.apply_forced_state(host) {
                c.state_sent = false;
            }
            None
        }
        FromServer::PlayerStates(all) => {
            let cfg = c.config(host);
            for s in &all {
                cfg.remember_name(s.uuid, &s.name, false);
            }
            cfg.save_names();
            // SVC applies forced mute and deafen from a single state, not the full list.
            c.states = all.into_iter().map(|s| (s.uuid, s)).collect();
            None
        }
        FromServer::AddCategory(cat) => {
            log::debug!("Added category {}", cat.id);
            c.categories.insert(cat.id.clone(), cat);
            None
        }
        FromServer::RemoveCategory(id) => {
            c.categories.remove(&id);
            None
        }
        FromServer::RemovePlayerState(id) => {
            c.states.remove(&id);
            None
        }
        FromServer::AddGroup(g) => {
            c.groups.insert(g.id, g);
            None
        }
        FromServer::RemoveGroup(id) => {
            c.groups.remove(&id);
            None
        }
        FromServer::JoinedGroup { group, wrong_password } => {
            log::info!("Group answer: in a group {}, wrong password {wrong_password}", group.is_some());
            if !wrong_password {
                c.set_group(group);
                let known = group.is_some_and(|g| c.groups.contains_key(&g));
                if let Some(ui) = &mut c.ui {
                    ui.joined(group, known);
                }
            }
            if wrong_password { Some(c.ui.as_ref().is_some_and(Ui::closes_on_wrong_password)) } else { None }
        }
    });
    if let Some(close) = wrong_password {
        // SVC closes the join, create and password screens, and says so over the hotbar: on a phone
        // the closing keyboard covers that, so in the chat, where it stays longer.
        if close {
            host.mod_screen_close(MOD_ID);
        }
        let text = crate::screen::tr(&*host, "message.voicechat.wrong_password", &[]);
        chat(host, crate::screen::coloured(text, "red"));
    }
}

// ---------------------------------------------------------------- hooks

#[derive(Default)]
struct VoicechatClientMod;

#[mod_api::sunrise_mod]
impl Hooks for VoicechatClientMod {
    fn register(&self, r: &mut dyn Registrar, _: &RegistrationContext) {
        // SVC's keys and defaults, but push to talk and whisper have keys (SVC: unbound): a phone
        // has no key to press when binding one, and a touch button can hold these.
        for (id, key) in [
            ("push_to_talk", crate::screen::PTT_KEY),
            ("whisper", "key.keyboard.j"),
            ("mute_microphone", "key.keyboard.m"),
            ("disable_voice_chat", "key.keyboard.n"),
            ("hide_icons", "key.keyboard.h"),
            ("voice_chat", "key.keyboard.v"),
            ("voice_chat_settings", "key.keyboard.unknown"),
            ("voice_chat_group", "key.keyboard.unknown"),
            ("voice_chat_adjust_volumes", "key.keyboard.unknown"),
            ("voice_chat_toggle_recording", "key.keyboard.unknown"),
            // Ours, not SVC's: hold and scroll while looking at a player to set their volume.
            (QUICK_VOLUME, "key.keyboard.left.alt"),
        ] {
            r.register_key_mapping(
                KeyRegistration::new(id, key).label(&format!("key.{id}")).modifiers(ClientModifiers::default()).category("key.category.voicechat.voicechat").context(KeyConflictContext::InGame),
            );
        }
    }

    /// The saved-recording chat link: opens that folder in the file manager (SVC's `OpenFile` click).
    fn register_client_commands(&self, _: &mut dyn ClientHost, event: &mut RegisterClientCommandsEvent<'_>) {
        event.commands.push(Command::new(&format!("{OPEN_RECORDING} <index:integer>")).executes_client(|host, call| {
            let CommandArgumentValue::Integer(index) = call.arguments.first()?.value else { return None };
            let dir = with_client(|c| c.recordings.get(usize::try_from(index).ok()?).cloned())?;
            open_folder(host, &dir);
            Some(1)
        }));
    }

    /// The way in without a keyboard: a Voice Chat button in the pause menu's corner.
    fn screen_init_post(&self, host: &dyn ClientHost, event: &mut ScreenInitPostEvent<'_>) {
        if event.screen.id == "paused" {
            let label = crate::screen::tr(host, "gui.voicechat.voice_chat.title", &[]);
            let rect = event.screen.rect;
            event.widgets.add_button(Button::new([rect[0] + rect[2] - 104.0, rect[1] + rect[3] - 24.0, 100.0, 20.0], mod_api::Text::literal(label), |_, _| MENU_WANTED.store(true, Relaxed)));
        }
    }

    /// The quick volume wheel: with its key held, the wheel sets the looked-at player's volume
    /// instead of moving the hotbar.
    fn mouse_scrolling(&self, host: &mut dyn ClientHost, event: &mut MouseScrollingEvent) -> Flow {
        let steps = event.accumulated[1];
        // With a screen open (a chest, chat) the wheel is the screen's.
        if steps == 0 || !held(&*host, QUICK_VOLUME) || host.observed_screen_id().is_some() {
            return Flow::Continue;
        }
        with_client(|c| {
            let Some((id, _)) = quick_volume_target(&*host, c) else {
                if c.quick_volume_logged.is_none_or(|t| t.elapsed() > std::time::Duration::from_secs(5)) {
                    c.quick_volume_logged = Some(std::time::Instant::now());
                    let drawn = c.seen_players.values().filter(|(_, t)| t.elapsed() < std::time::Duration::from_millis(500)).count();
                    // No names or positions: logs get shared, and positions give bases away.
                    log::info!("Quick volume: no voice chat player in the crosshair ({} with voice chat, {drawn} drawn)", c.states.len().saturating_sub(1));
                }
                return None;
            };
            let cfg = c.config(&*host);
            let volume = ((cfg.player_volume(id) + steps as f64 * QUICK_VOLUME_STEP).clamp(0.0, crate::config::MAX_VOLUME) * 10.0).round() / 10.0;
            cfg.set_player_volume(id, volume);
            c.quick_volume_changed = Some(std::time::Instant::now());
            Some(())
        });
        // Held, the wheel is ours even with nobody in sight: no hotbar slot changes by mistake.
        Flow::Cancel
    }

    fn mouse_button_pre(&self, _: &mut dyn ClientHost, event: &mut MouseButtonPreEvent) -> Flow {
        if let Ok(b @ 0..32) = u32::try_from(event.button) {
            if event.pressed {
                MOUSE_DOWN.fetch_or(1 << b, Relaxed);
            } else {
                MOUSE_DOWN.fetch_and(!(1 << b), Relaxed);
            }
        }
        Flow::Continue
    }

    fn client_packet(&self, host: &mut dyn ClientHost, event: &mut ClientPacketEvent<'_>) {
        // A proxy (Velocity, BungeeCord) moved us to another game server: the game logs in
        // again, and the new voice server doesn't know our old secret. Start over, as SVC does
        // when Fabric's join event fires on that login. Servers also re-announce their
        // channels without moving us (Donut SMP about once a minute), so that is no sign.
        if event.packet.custom_payload.is_none() {
            if event.packet.id.namespace() == "minecraft" && event.packet.id.path() == "login" {
                with_client(|c| {
                    if c.requested {
                        log::info!("Moved to another server behind the proxy: asking for voice chat again");
                        c.reset();
                    }
                });
            }
            return;
        }
        let Some(p) = &event.packet.custom_payload else { return };
        if p.channel == "minecraft:register" {
            let names = String::from_utf8_lossy(&p.data);
            let voice = names.split('\0').filter(|n| n.starts_with("voicechat:")).count();
            log::debug!("The server listens on {voice} voice chat channels");
            if voice > 0 {
                with_client(|c| c.offers_voice = true);
            }
        }
        on_payload(host, p.channel, &p.data);
    }

    fn client_tick_pre(&self, host: &mut dyn ClientHost, _: &mut ClientTickPreEvent) {
        with_client(|c| {
            if host.local_player().is_none() {
                if c.requested {
                    c.reset();
                }
                TouchButton::ALL.into_iter().for_each(|b| crate::talk::show(b, false));
                return;
            }
            crate::screen::OLD_ICONS.store(c.config(host).old_icons, Relaxed);
            mic_permission(host, c);
            let talking = touch_buttons(host, c);
            let near = std::mem::take(&mut c.near_players);
            c.poll_connecting();
            if c.keep_connected() {
                request_secret(host, c, 1);
            }
            // A mouse button let go over another window is never reported: it would hold push to talk.
            let focused = host.window_focused();
            if std::mem::replace(&mut c.was_focused, focused) && !focused {
                MOUSE_DOWN.store(0, Relaxed);
            }
            if !c.requested {
                let address = host.client_session().client_server().and_then(|s| s.address).unwrap_or_default();
                log::info!("Joined {}", if address.is_empty() { "a world" } else { &address });
                c.requested = true;
                // In this window's own world the icons wait for the voice server's secret: the
                // server mod runs there only when installed with run_local_server on.
                let integrated = host.client_session().client_server().is_some_and(|s| s.integrated_local);
                c.joined_at = (!integrated).then(std::time::Instant::now);
                c.mute_on_join();
                request_secret(host, c, 1);
            } else if let Some((_, n)) = c.last_request.filter(|(at, n)| !c.server_has_voice && *n < SECRET_TRIES && at.elapsed() >= SECRET_RETRY) {
                // A proxy (Velocity, BungeeCord) may still be moving us to the game server when the
                // first request goes out, and the answer never comes: ask again a few times.
                request_secret(host, c, n + 1);
            } else if c.last_request.is_some_and(|(at, n)| !c.server_has_voice && n == SECRET_TRIES && at.elapsed() >= SECRET_RETRY) {
                c.last_request = (c.answered_version.is_some() || c.offers_voice).then(|| (std::time::Instant::now(), SECRET_TRIES + 1));
                log::warn!("No voice chat secret after {SECRET_TRIES} tries: the server has no voice chat, or drops our packets");
                if c.answered_version.is_some() {
                    // It has voice chat: it named its version.
                    chat_error(host, "message.voicechat.no_answer", "");
                    c.told_down = true;
                }
            } else if c.last_request.is_some_and(|(at, n)| !c.server_has_voice && n > SECRET_TRIES && at.elapsed() >= SECRET_SLOW_RETRY) {
                request_secret(host, c, SECRET_TRIES + 1);
            }
            for (key, detail) in std::mem::take(&mut *crate::audio::ERRORS.lock().unwrap_or_else(|e| e.into_inner())) {
                // Not allowed yet: `mic_permission` asks, and says so if it is refused.
                if key != "message.voicechat.microphone_unavailable" || crate::talk::mic_allowed() {
                    chat_error(host, key, &detail);
                }
            }
            let mut changed = false;
            // Clicks also count auto-repeats; a press counts once, a tap shorter than a tick included.
            let keys = ["mute_microphone", "disable_voice_chat", "hide_icons"].map(|id| {
                let mut clicked = false;
                while consume_click(host, id) {
                    clicked = true;
                }
                (clicked, is_down(host, id))
            });
            // SVC's KeyEvents while onboarding: any voice chat key opens the setup, nothing else.
            let onboarding = !c.config(host).onboarding_finished;
            let menu = MENU_WANTED.swap(false, Relaxed);
            if onboarding {
                let mut any = menu || keys.iter().any(|k| k.0);
                for id in ["push_to_talk", "whisper", "voice_chat", "voice_chat_settings", "voice_chat_group", "voice_chat_adjust_volumes", "voice_chat_toggle_recording"] {
                    while consume_click(host, id) {
                        any = true;
                    }
                }
                if any && c.ui.is_none() && host.mod_screen_open(MOD_ID) {
                    c.ui = Some(Ui::new(Page::Onboarding(crate::screen::Step::Intro)));
                }
            }
            let [mute, disable, hide] = [0, 1, 2].map(|i| (keys[i].0 || keys[i].1) && !c.keys_down[i] && !onboarding);
            c.keys_down = keys.map(|k| k.1);
            // SVC's KeyEvents: a forced mute or deafen can't be toggled, and says so.
            let (force_muted, force_disabled) = c.own.and_then(|id| c.states.get(&id)).map_or((false, false), |s| (s.force_muted, s.force_disabled));
            if mute && force_muted {
                overlay(host, "message.voicechat.mute.forced");
            } else if mute {
                let cfg = c.config(host);
                cfg.set_muted(!cfg.muted);
                changed = true;
            }
            if disable && force_disabled {
                overlay(host, "message.voicechat.disable.forced");
            } else if disable {
                let cfg = c.config(host);
                cfg.set_disabled(!cfg.disabled);
                changed = true;
            }
            if hide {
                let cfg = c.config(host);
                cfg.hide_icons = !cfg.hide_icons;
                cfg.save("hide_icons", cfg.hide_icons);
                let hidden = cfg.hide_icons;
                overlay(host, if hidden { "message.voicechat.icons_hidden" } else { "message.voicechat.icons_visible" });
            }
            let connected = c.session.as_ref().is_some_and(|s| s.is_connected());
            for id in ["push_to_talk", "whisper"] {
                let mut clicked = false;
                while consume_click(host, id) {
                    clicked = true;
                }
                if !clicked {
                    continue;
                }
                let cfg = c.config(host);
                // Ours, not SVC's: a talk button that does nothing says why.
                if !connected {
                    overlay(host, "message.voicechat.voice_chat_not_connected");
                } else if cfg.muted && !cfg.disabled && !onboarding {
                    overlay(host, "message.voicechat.talk_muted");
                } else if id == "push_to_talk" && cfg.activation == crate::config::Activation::Voice && !cfg.disabled && !onboarding {
                    overlay(host, "message.voicechat.talk_voice_activation");
                }
            }
            let group_page = if c.group.is_some_and(|g| c.groups.contains_key(&g)) { Page::Group } else { Page::JoinGroup };
            let mut open = (menu && !onboarding).then_some(Page::Main);
            // SVC: Ctrl+Alt with the menu key starts the setup again.
            let alt = ["key.keyboard.left.alt", "key.keyboard.right.alt"].iter().any(|k| host.is_key_down(k));
            let ctrl = ["key.keyboard.left.control", "key.keyboard.right.control"].iter().any(|k| host.is_key_down(k));
            // SVC: Alt alone with the menu key shows or hides the debug overlay.
            if alt && !ctrl && consume_click(host, "voice_chat") {
                while consume_click(host, "voice_chat") {}
                c.debug = !c.debug;
            }
            if alt && ctrl && consume_click(host, "voice_chat") {
                while consume_click(host, "voice_chat") {}
                let cfg = c.config(host);
                cfg.onboarding_finished = false;
                cfg.save("onboarding_finished", false);
                overlay(host, "message.voicechat.onboarding.reset");
                changed = true;
            }
            for (id, page) in [("voice_chat", Page::Main), ("voice_chat_settings", Page::Settings), ("voice_chat_group", group_page), ("voice_chat_adjust_volumes", crate::screen::volumes_page())] {
                if !consume_click(host, id) {
                    continue;
                }
                if id == "voice_chat_group" && !(c.groups_enabled && c.session.is_some()) {
                    overlay(host, "message.voicechat.groups_disabled");
                } else {
                    open = Some(page);
                }
            }
            if let Some(page) = open.filter(|_| host.mod_screen_open(MOD_ID)) {
                c.ui = Some(Ui::new(page));
            }
            let mut sends = Vec::new();
            let mut restart = false;
            let mut toggle_test = false;
            let mut finish = None;
            let mut test_speaker = false;
            let mut toggle_recording = false;
            while consume_click(host, "voice_chat_toggle_recording") {
                toggle_recording = !onboarding;
            }
            if let Some(ui) = &mut c.ui {
                for p in std::mem::take(&mut ui.pending) {
                    match p {
                        Pending::Close => host.mod_screen_close(MOD_ID),
                        Pending::Bind(id, key) => {
                            if let Err(e) = host.mod_key_mapping(MOD_ID, id).and_then(|m| m.set_binding(host, &key, ClientModifiers::default())) {
                                log::warn!("{id} not bound to {key}: {e:?}");
                            }
                        }
                        Pending::StateChanged => changed = true,
                        Pending::Send(p) => sends.push(p),
                        Pending::RestartAudio => restart = true,
                        Pending::MicTest => toggle_test = true,
                        Pending::FinishOnboarding(open_menu) => finish = Some(open_menu),
                        Pending::TestSpeaker => test_speaker = true,
                        Pending::ToggleRecording => toggle_recording = true,
                        Pending::OpenFolder(folder) => {
                            let dir = if folder.is_empty() { host.instance_dir().join("voicechat_recordings") } else { std::path::PathBuf::from(folder) };
                            match std::fs::create_dir_all(&dir) {
                                Ok(()) => open_folder(host, &dir),
                                Err(e) => log::warn!("Can't create {}: {e}", dir.display()),
                            }
                        }
                    }
                }
                if host.mod_screen() != Some(MOD_ID) {
                    // Closed (Escape or the menu key): the mic test ends with the screen, as in SVC.
                    if let Some(cfg) = &mut c.config {
                        ui.settle(cfg, true);
                    }
                    c.ui = None;
                    if let Some(s) = &c.session {
                        s.shared.mic_test.store(false, Relaxed);
                    }
                    c.mic_test = None;
                }
            }
            if let Some(ui) = &mut c.ui {
                ui.sync_fields(host);
                if let Some(cfg) = &mut c.config {
                    ui.settle(cfg, false);
                }
            }
            if toggle_recording {
                c.toggle_recording(host);
            }
            c.poll_recording(host);
            if let Some(open_menu) = finish {
                // SVC's finishOnboarding: muted for voice activation, not deafened, done.
                let cfg = c.config(host);
                let voice = cfg.activation == crate::config::Activation::Voice;
                cfg.set_muted(voice);
                cfg.set_disabled(false);
                cfg.save("microphone_activation_type", if voice { "VOICE" } else { "PTT" });
                cfg.onboarding_finished = true;
                cfg.save("onboarding_finished", true);
                changed = true;
                if open_menu {
                    c.ui = Some(Ui::new(Page::Main));
                } else {
                    host.mod_screen_close(MOD_ID);
                }
            }
            // SVC's TestSoundPlayer: one at a time, through the voice speaker or a speaker of its own.
            if c.test_sound.as_ref().is_some_and(|(_, at)| at.elapsed() > std::time::Duration::from_millis(450 + 20 * 16 + 250)) {
                c.test_sound = None;
            }
            if test_speaker && c.test_sound.is_none() {
                const TEST: Uuid = crate::audio::TEST_SOUND;
                // 2.5 times the PC's (peak 0.75): on a phone at a low media volume it was too faint to notice.
                let sound: Vec<f32> = crate::audio::test_sound().iter().map(|s| s * 2.5).collect();
                let own = match (&c.session, &c.audio) {
                    (Some(s), Some(_)) => {
                        s.mixer.lock().unwrap_or_else(|e| e.into_inner()).play(TEST, &sound);
                        None
                    }
                    _ => c.config.as_ref().map(|cfg| {
                        let mixer: std::sync::Arc<Mutex<crate::audio::Mixer>> = Default::default();
                        mixer.lock().unwrap_or_else(|e| e.into_inner()).play(TEST, &sound);
                        Audio::start("", &cfg.speaker, None, mixer)
                    }),
                };
                c.test_sound = Some((own, std::time::Instant::now()));
            }
            if toggle_test {
                c.mic_test = if c.mic_test.is_some() { None } else { start_mic_test(c) };
                if c.mic_test.is_some() {
                    c.mic_permission.ask_again();
                }
            }
            if let (Some((t, _)), Some(mic)) = (&c.mic_test, c.mic_settings()) {
                *t.shared.mic.lock().unwrap_or_else(|e| e.into_inner()) = mic;
                t.shared.set_keys(held(host, "push_to_talk"), held(host, "whisper"));
            }
            if restart {
                c.restart_audio();
            }
            for p in &sends {
                send(host, p);
            }
            let (Some(mic), Some(cfg), Some(s)) = (c.mic_settings(), c.config.as_ref(), c.session.as_ref()) else { return };
            *s.shared.mic.lock().unwrap_or_else(|e| e.into_inner()) = mic;
            s.shared.set_keys(talking || held(host, "push_to_talk"), held(host, "whisper"));
            if s.is_connected() && (changed || !c.state_sent) {
                c.state_sent = true;
                let disabled = cfg.disabled || !cfg.onboarding_finished;
                log::info!("Told the server: muted {}, disabled {disabled}, setup finished {}", cfg.muted, cfg.onboarding_finished);
                send(host, &ToServer::UpdateState { muted: cfg.muted, disabled });
                if c.legacy {
                    // SVC 2.4.x to 2.6.x's own channel: only whether we're deafened.
                    send_raw(host, LEGACY_UPDATE_STATE, &[disabled as u8]);
                }
            }
            let host = &*host;
            let eye = |p: Uuid| host.player(p.as_u128()).and_then(|p| p.entity().eye_position(host)).or_else(|| near.get(&p)?.eye_position(host));
            if cfg.disabled || !cfg.onboarding_finished {
                s.mixer.lock().unwrap_or_else(|e| e.into_inner()).clear();
            } else if let Some(cam) = host.camera() {
                s.update_positions(cam.position, cam.yaw, cfg.voice_chat_volume as f32, cfg.audio_type != crate::config::AudioType::Off, eye, |id, category| {
                    // SVC's AudioChannel: a player's own volume, else its category's, else "other".
                    (if cfg.usernames.contains_key(&id) || c.states.contains_key(&id) {
                        cfg.player_volume(id)
                    } else if let Some(cat) = category {
                        cfg.effective_category_volume(cat, &c.categories)
                    } else {
                        cfg.category_volume("other")
                    }) as f32
                });
            }
            let ears = host.camera().map(|c| c.position);
            c.log_health(|id| Some((0..3).map(|i| Some((eye(id)?[i] - ears?[i]).powi(2))).sum::<Option<f64>>()?.sqrt()));
        });
    }

    fn client_chat_received(&self, host: &mut dyn ClientHost, event: &mut ClientChatReceivedEvent<'_>) -> Flow {
        // An older SVC server said our version is incompatible, naming its own version: ask in
        // its protocol now, not in 5 s, and stay on it (see `request_secret`).
        let mod_api::text::TextContent::Translatable { key, arguments, .. } = &event.message.content else { return Flow::Continue };
        if !event.system || key != "message.voicechat.incompatible_version" {
            return Flow::Continue;
        }
        let named = arguments.first().and_then(|a| match &a.content {
            mod_api::text::TextContent::Literal(v) => protocol_of(v),
            _ => None,
        });
        let handled = with_client(|c| {
            // Unnamed: the next older protocol we speak.
            let Some(version) = named.or_else(|| PROTOCOLS.iter().copied().find(|&v| v < c.asked_version)) else {
                // None is left: asking on would only repeat this line.
                c.last_request = None;
                return c.server_has_voice;
            };
            // Asked already: this answers an earlier request.
            if c.server_has_voice || version == c.asked_version {
                return true;
            }
            log::info!("The server speaks compatibility version {version}");
            c.answered_version = Some(version);
            let n = c.last_request.map_or(0, |(_, n)| n);
            request_secret(host, c, n + 1);
            true
        });
        // Nothing for the player to do: players read this line as a switch that never ended.
        if handled { Flow::Cancel } else { Flow::Continue }
    }

    fn client_player_logging_out(&self, _: &mut dyn ClientHost, _: &mut ClientPlayerLoggingOutEvent) {
        with_client(|c| {
            c.reset();
            // Of this server only: the next one can send its secret before we ask (Donut SMP).
            (c.asked_version, c.answered_version) = (0, None);
        });
    }

    /// Under the screen's widgets, so our text boxes show on the panel.
    fn screen_render_background(&self, host: &dyn ClientHost, event: &mut ScreenRenderBackgroundEvent<'_>) {
        let mouse = event.screen.mouse;
        with_ui(host, |ui, ctx| ui.draw(&mut *event.draw, host, ctx, mouse));
    }

    fn screen_mouse_button_pressed_pre(&self, host: &mut dyn ClientHost, event: &mut ScreenMouseButtonPressedPreEvent<'_>) -> Flow {
        let (at, button) = (event.screen.mouse, event.button);
        flow(with_ui(&*host, |ui, ctx| ui.press(&*host, ctx, at, button)))
    }

    /// Not `screen_mouse_dragged_pre`: a finger dragging on the screen only fires this one.
    fn screen_mouse_moved_pre(&self, host: &mut dyn ClientHost, event: &mut ScreenMouseMovedPreEvent<'_>) -> Flow {
        let at = event.screen.mouse;
        flow(with_ui(&*host, |ui, ctx| ui.dragged(&*host, ctx, at)))
    }

    fn screen_mouse_button_released_pre(&self, host: &mut dyn ClientHost, event: &mut ScreenMouseButtonReleasedPreEvent<'_>) -> Flow {
        let button = event.button;
        flow(with_ui(&*host, |ui, ctx| ui.released(ctx, button)))
    }

    fn screen_mouse_scrolled_pre(&self, host: &mut dyn ClientHost, event: &mut ScreenMouseScrolledPreEvent<'_>) -> Flow {
        let dy = event.scroll[1];
        flow(with_ui(&*host, |ui, ctx| ui.scrolled(&*host, ctx, dy)))
    }

    fn screen_key_pressed_pre(&self, host: &mut dyn ClientHost, event: &mut ScreenKeyPressedPreEvent<'_>) -> Flow {
        let key = event.key;
        flow(with_ui(&*host, |ui, _| ui.key(&*host, key)))
    }

    // `host` is named for Starling's API repair (tools/android_compat/fixes.py), which passes it to `entity()`'s successor.
    #[allow(unused_variables)]
    fn player_tick_pre(&self, host: mod_api::HostSide<'_>, event: &mut mod_api::PlayerTickPreEvent) {
        if let mod_api::HostSide::Client(host) = host {
            with_client(|c| c.near_players.insert(Uuid::from_u128(event.player.uuid()), event.player.entity()));
        }
    }

    /// SVC's `onRenderName`: the voice icon right of another player's name tag.
    fn render_player_post(&self, host: &dyn ClientHost, event: &mut RenderPlayerPostEvent<'_>) {
        // Where each drawn player is, for the quick volume wheel.
        if !event.who.local {
            if let Some(eye) = host.entity(event.player.id).and_then(|e| e.eye_position(host)) {
                with_client(|c| {
                    if c.seen_players.len() > 256 {
                        c.seen_players.retain(|_, (_, t)| t.elapsed() < std::time::Duration::from_secs(1));
                    }
                    c.seen_players.insert(event.who.name.to_owned(), (eye, std::time::Instant::now()));
                });
            }
        }
        if event.who.local || host.hud_mode() != mod_api::HudMode::AllVisible {
            return;
        }
        let Some(icon) = with_client(|c| nametag_icon(c, event.who.name)) else { return };
        let Some(cam) = host.camera() else { return };
        // SVC draws only beside a shown name tag: vanilla's shouldShowName and the 64-block
        // name tag range.
        // shortcut: team name tag rules and see-friendly-invisibles aren't readable on the client; add when the API has them.
        let Some(entity) = host.entity(event.player.id) else { return };
        let spectating = host.local_player().and_then(|p| p.is_spectator(host)).unwrap_or(false);
        // Donut SMP seats a text display with the name and money on every player: only a living
        // rider hides the icon, as vanilla hides a name tag.
        let mut ridden = false;
        let _ = entity.visit_passengers(host, &mut |e| {
            ridden |= e.shows_vehicle_health(host) == Some(true);
            std::ops::ControlFlow::Continue(())
        });
        if (entity.is_invisible(host) == Some(true) && !spectating) || ridden {
            return;
        }
        if entity.position(host).is_some_and(|p| (0..3).map(|i| (p[i] - cam.position[i]).powi(2)).sum::<f64>() > 64.0 * 64.0) {
            return;
        }
        // The name tag sits half a block over the entity's current height (crouching, swimming,
        // scale and babies included).
        let height = entity.dimensions(host).map_or(1.8, |d| d[1]) as f32 + 0.5;
        let width = event.draw.text_width(&mod_api::Text::literal(event.who.name));
        let quad = nametag_quad(event.player.body_yaw, cam.yaw, cam.pitch, (width / 2.0).floor() + 2.0, height);
        event.draw.quad(&crate::screen::icon_path("entity/nametag", icon), quad, [0.0, 0.0, 16.0, 16.0], 0xFFFFFF);
    }

    fn render_gui_post(&self, host: &dyn ClientHost, event: &mut RenderGuiPostEvent<'_>) {
        let draw = &mut *event.draw;
        // The quick volume wheel's popup, over the hotbar: while its key is held, and a moment
        // after a change.
        let recent = with_client(|c| c.quick_volume_changed.is_some_and(|t| t.elapsed() < std::time::Duration::from_millis(1500)));
        if !recent && !held(host, QUICK_VOLUME) {
            // Let go and the popup gone: the next hold looks for a player again.
            with_client(|c| (c.quick_volume_lock, c.quick_volume_was_held) = (None, false));
        }
        if (recent || held(host, QUICK_VOLUME)) && host.hud_mode() == mod_api::HudMode::AllVisible && host.observed_screen_id().is_none() {
            // Only over a player: Alt is also held for Alt+Tab and the debug overlay.
            let target = with_client(|c| {
                let (id, name) = quick_volume_target(host, c)?;
                Some((id, name, c.config(host).player_volume(id)))
            });
            if let Some((id, name, volume)) = target {
                let hint = crate::screen::tr(host, "message.voicechat.quick_volume.hint", &[]);
                crate::screen::draw_quick_volume(draw, id, &name, &hint, volume);
            }
        }
        if let Some(lines) = with_client(|c| c.debug.then(|| debug_lines(host, c))) {
            // SVC's DebugOverlay.drawRight: right-aligned from y 25, a 1 px grey backing per line.
            let w = draw.size()[0];
            for (i, line) in lines.iter().enumerate().filter(|(_, l)| !l.is_empty()) {
                let tw = draw.text_width(line);
                let (x, y) = (w - tw - 5.0, 25.0 + i as f32 * 10.0);
                draw.fill([x - 1.0, y - 1.0, tw + 1.0, 10.0], 0x9050_5050);
                draw.text(line, [x, y], 0xFFFF_FFFF, false);
            }
        }
        for b in TouchButton::ALL {
            let Some(r) = crate::talk::rect(b, draw.size()).filter(|_| crate::talk::shown(b)) else { continue };
            let (pressed, muted) = with_client(|c| (if b == TouchButton::Talk { c.talk_pressed } else { c.menu_pressed }, c.config.as_ref().is_some_and(|c| c.muted)));
            crate::talk::draw(draw, b, r, pressed, muted);
        }
        let Some((name, pos, scale)) = with_client(|c| {
            let cfg = c.config.as_ref()?;
            if cfg.hide_icons || !cfg.show_hud_icons {
                return None;
            }
            if cfg.show_group_hud {
                let Client { config: Some(cfg), session, groups, states, group, own, groups_enabled, categories, .. } = c else { return None };
                let ctx = Ctx { cfg, session: session.as_ref(), groups, states, group: *group, own: *own, groups_enabled: *groups_enabled, categories, test: None, can_enable: true };
                crate::screen::draw_group_hud(draw, &ctx);
            }
            let cfg = c.config.as_ref()?;
            Some((icon(c)?, cfg.hud_icon_pos.map(|p| p as f32), cfg.hud_icon_scale as f32))
        }) else {
            return;
        };
        // SVC's renderIcon: a negative position counts from the right or bottom, and the icon
        // then sits on the other side of it; the scale grows it from that corner.
        let [w, h] = draw.size();
        let [x, y] = [if pos[0] < 0.0 { w + pos[0] } else { pos[0] }, if pos[1] < 0.0 { h + pos[1] } else { pos[1] }];
        let size = 16.0 * scale;
        let dst = [if pos[0] < 0.0 { x - size } else { x }, if pos[1] < 0.0 { y - size } else { y }, size, size];
        if !draw.sprite(&crate::screen::icon_path("hud", name), [0.0, 0.0, 16.0, 16.0], dst, None) {
            // No texture (resources not loaded yet): a plain marker in the same place.
            let colour = if name == "microphone" || name == "whisper" { 0xFF4CAF50 } else { 0xFFE53935 };
            draw.fill(dst, colour);
        }
    }
}

/// SVC's DebugOverlay text; an empty line is a gap.
fn debug_lines(host: &dyn ClientHost, c: &Client) -> Vec<String> {
    let key = key_name(host, &bound_key(host, "voice_chat"));
    let mut out = vec![format!("Simple Voice Chat {} debug overlay", env!("CARGO_PKG_VERSION")), format!("Press ALT + {key} to toggle"), String::new()];
    let Some(session) = &c.session else {
        out.push("Voice chat not running".into());
        return out;
    };
    out.push(format!("UUID: {}", c.own.map_or_else(|| "N/A".into(), |u| u.to_string())));
    out.push(String::new());
    out.push(format!("Groups: {}", c.groups.len()));
    out.push(match c.group.and_then(|g| c.groups.get(&g)) {
        Some(g) => format!("Group: {} Name: {} Password: {} Persistent: {} Type: {}", &g.id.to_string()[24..], g.name, g.has_password, g.persistent, format!("{:?}", g.kind).to_uppercase()),
        None => "Group: N/A".into(),
    });
    let cfg = c.config.as_ref();
    out.push(format!(
        "States: {} Disconnected: {} Disabled: {} Muted: {}",
        c.states.len(),
        !session.is_connected(),
        cfg.is_some_and(|c| c.disabled),
        cfg.is_some_and(|c| c.muted)
    ));
    out.push(String::new());
    let channels = session.channel_debug();
    out.push(format!("Audio Channels: {}", channels.len()));
    for (id, held) in channels.iter().take(4) {
        out.push(format!("ID: {} Reordering: {held}", &id.to_string()[24..]));
    }
    if channels.len() > 4 {
        out.push(format!("{} more channels", channels.len() - 4));
    }
    out
}

fn flow(handled: Option<bool>) -> Flow {
    if handled == Some(true) { Flow::Cancel } else { Flow::Continue }
}

/// Which icon SVC puts by a player's name, in its order; None for none.
fn nametag_icon(c: &Client, name: &str) -> Option<&'static str> {
    let cfg = c.config.as_ref()?;
    if cfg.hide_icons || !cfg.show_nametag_icons || !cfg.onboarding_finished || c.joined_at.is_none() {
        return None;
    }
    let Some(s) = c.states.values().find(|s| s.name == name) else {
        // A player the server never told us about: a fake player (a bot).
        return cfg.show_fake_players_disconnected.then_some("disconnected");
    };
    let session = c.session.as_ref();
    let own_group = c.own.and_then(|id| c.states.get(&id)).and_then(|o| o.group);
    Some(if session.is_some_and(|v| v.is_whispering(s.uuid)) {
        "whisper_speaker"
    } else if session.is_some_and(|v| v.is_speaking(s.uuid)) {
        "speaker"
    } else if s.disconnected {
        "disconnected"
    } else if s.group.is_some() && s.group != own_group {
        "group"
    } else if s.force_disabled {
        "speaker_forced_off"
    } else if s.disabled {
        "speaker_off"
    } else if s.force_muted {
        "microphone_forced_off"
    } else if s.muted {
        "microphone_off"
    } else {
        return None;
    })
}

/// The icon's corners in the player's render frame (feet, +z the way the body faces, +x its
/// left, +y up): 10 name-tag pixels square, `offset` pixels right of the name's centre, as SVC
/// places it 0.5 above the name tag's attachment (a standing player's 1.8), facing the camera.
fn nametag_quad(body_yaw: f32, cam_yaw: f32, cam_pitch: f32, offset: f32, height: f32) -> [[f32; 3]; 4] {
    const PX: f32 = 0.025;
    let (by, cy, cp) = (body_yaw.to_radians(), cam_yaw.to_radians(), cam_pitch.to_radians());
    let right = [-cy.cos(), 0.0, -cy.sin()];
    let fwd = [-cy.sin() * cp.cos(), -cp.sin(), cy.cos() * cp.cos()];
    let up = [right[1] * fwd[2] - right[2] * fwd[1], right[2] * fwd[0] - right[0] * fwd[2], right[0] * fwd[1] - right[1] * fwd[0]];
    // World axes into the body's: x along its left, z along its facing.
    let body = |v: [f32; 3]| [v[0] * by.cos() + v[2] * by.sin(), v[1], -v[0] * by.sin() + v[2] * by.cos()];
    let at = |x: f32, y: f32| {
        let w = [0, 1, 2].map(|i| (right[i] * x - up[i] * y) * PX);
        let b = body(w);
        [b[0], b[1] + height, b[2]]
    };
    let (x0, x1, y0, y1) = (offset, offset + 10.0, 0.25, 10.25);
    [at(x0, y0), at(x0, y1), at(x1, y1), at(x1, y0)]
}

#[cfg(test)]
mod nametag_tests {
    #[test]
    fn icon_faces_the_camera_right_of_the_name() {
        // Camera and body both facing south (+z): screen right is world -x, which is the body's -x.
        let q = super::nametag_quad(0.0, 0.0, 0.0, 10.0, 2.3);
        assert!((q[0][0] + 0.25).abs() < 1e-5 && q[2][0] < q[0][0]);
        assert!(q[0][1] > q[1][1] && (q[0][1] - 2.29375).abs() < 1e-4);
        // Body turned to face west (90): world -x is the body's forward, +z.
        let q = super::nametag_quad(90.0, 0.0, 0.0, 10.0, 2.3);
        assert!((q[0][2] - 0.25).abs() < 1e-5 && q[0][0].abs() < 1e-5);
    }
}

#[cfg(test)]
mod quick_volume_tests {
    use super::*;

    #[test]
    fn picks_the_player_in_the_crosshair() {
        let eye = [0.0, 65.62, 0.0];
        let (a, b) = (Uuid::from_u128(1), Uuid::from_u128(2));
        // Facing +Z (yaw 0, level): `a` straight ahead 10 blocks off, `b` well to the side.
        let players = [(a, [0.0, 65.62, 10.0]), (b, [5.0, 65.62, 10.0])];
        assert_eq!(aimed_at(eye, 0.0, 0.0, players), Some(a));
        // Aiming at a's chest still counts; aiming far left or behind finds nobody.
        assert_eq!(aimed_at(eye, 0.0, 4.0, [(a, [0.0, 65.62, 10.0])]), Some(a));
        assert_eq!(aimed_at(eye, 90.0, 0.0, players), None);
        assert_eq!(aimed_at(eye, 180.0, 0.0, players), None);
        // Yaw 90 faces -X.
        assert_eq!(aimed_at(eye, 90.0, 0.0, [(b, [-8.0, 65.62, 0.0])]), Some(b));
    }
}

#[cfg(test)]
mod protocol_tests {
    #[test]
    fn names_the_protocol_of_an_svc_version() {
        let p = super::protocol_of;
        assert_eq!((p("2.6.x"), p("2.5.30"), p("1.20.4-2.4.32"), p("1.21.11-2.7.0")), (Some(20), Some(18), Some(17), Some(21)));
        assert_eq!((p("2.3.1"), p("weird")), (None, None));
    }
}

#[cfg(test)]
mod group_tests {
    use super::*;

    fn init(server_port: i32) -> InitData {
        InitData { secret: [7; 16], connection_id: Uuid::nil(), server_port, player_uuid: Uuid::nil(), codec: crate::proto::Codec::Voip, mtu_size: 1275, voice_chat_distance: 48.0, keep_alive: 1000, groups_enabled: true, voice_host: String::new(), allow_recording: true, legacy: false, cbc: false, no_channel_ids: false }
    }

    #[test]
    fn a_silent_voice_server_is_tried_for_as_long_as_we_stay() {
        let server = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        server.set_read_timeout(Some(std::time::Duration::from_secs(5))).unwrap();
        let cfg = ClientConfig::load(&std::env::temp_dir().join("vc-silent-none.properties"));
        let mut c = Client { config: Some(cfg), ..Default::default() };
        assert!(!c.keep_connected(), "no secret: nothing to connect to");
        c.voice = Some((init(server.local_addr().unwrap().port() as i32), "127.0.0.1".into()));
        let mut ports = std::collections::HashSet::new();
        for n in 0..40 {
            // The first try is at once, and each later one only when its time has come.
            assert_eq!(c.keep_connected(), n > 0 && n % 3 == 0, "try {n} asks for a new secret");
            assert!(!c.keep_connected() && c.attempt == n + 1);
            assert_eq!(c.told_down, n > 0, "said after the first try failed");
            while c.connecting.is_some() {
                c.poll_connecting();
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            if n < 3 {
                while !ports.insert(server.recv_from(&mut [0; 2048]).expect("a try reaches the server").1.port()) {}
            }
            c.tried_at = Some(std::time::Instant::now() - RECONNECT);
        }
        assert_eq!(ports.len(), 3, "a new socket each time");
        // An address that can't be looked up is tried again too.
        c.stop();
        c.voice = Some((init(1), "no such host".into()));
        for n in 0..4 {
            c.keep_connected();
            while c.connecting.is_some() {
                c.poll_connecting();
            }
            assert!(c.session.is_none() && c.attempt == n + 1);
            c.tried_at = Some(std::time::Instant::now() - RECONNECT);
        }
        c.reset();
        assert!(!c.keep_connected() && c.voice.is_none() && !c.told_down, "leaving ends it");
    }

    #[test]
    fn a_slow_lookup_is_waited_for() {
        let mut c = Client { voice: Some((init(1), "127.0.0.1".into())), ..Default::default() };
        let (tx, rx) = std::sync::mpsc::channel();
        c.connecting = Some(rx);
        for _ in 0..3 {
            c.tried_at = Some(std::time::Instant::now() - RECONNECT);
            c.keep_connected();
        }
        assert!(tx.send(([127, 0, 0, 1], 1).into()).is_ok(), "the answer still has a reader");
    }

    #[test]
    fn the_group_survives_a_new_secret() {
        let (me, group) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let mut c = Client::default();
        c.set_own(me);
        c.set_group(Some(group));
        // SVC 2.6.x sends no state of ours: the group we remember stays, with us in it.
        c.stop();
        c.set_own(me);
        assert_eq!((c.group, c.states[&me].group), (Some(group), Some(group)));
        // Otherwise the server's word counts: moved to another group, or out of it, meanwhile.
        for now in [Some(Uuid::from_u128(3)), None] {
            c.stop();
            c.states.insert(me, PlayerState { group: now, ..PlayerState::default_disconnected(me, "me") });
            c.set_own(me);
            assert_eq!(c.group, now);
        }
        // A real leave forgets it.
        c.set_group(Some(group));
        c.reset();
        assert_eq!(c.group, None);
    }

    #[test]
    fn a_new_secret_saves_the_recording() {
        let dir = std::env::temp_dir().join(format!("vc-drop-{}", std::process::id()));
        let cfg = ClientConfig::load(&dir.join("c.properties"));
        let mut c = Client { config: Some(cfg), ..Default::default() };
        let s = Session::connect(init(0), "127.0.0.1:9".parse().unwrap(), c.mic_settings().unwrap()).unwrap();
        let r = crate::record::Recorder::start(&dir, "", 9).unwrap();
        r.mono(Uuid::nil(), &[0.1; 960]);
        let folder = r.dir.clone();
        *s.shared.recorder.lock().unwrap() = Some(r);
        c.session = Some(s);
        c.stop();
        let (saved, done) = c.saving.take().expect("saving");
        assert_eq!((saved, done.recv().unwrap()), (folder.clone(), Ok(())));
        assert_eq!(std::fs::read_dir(folder).unwrap().count(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[cfg(test)]
mod typing_tests {
    #[test]
    fn only_keys_that_write_text_are_ignored_while_typing() {
        assert!(["u", "7", "space"].iter().all(|k| super::types_text(&format!("key.keyboard.{k}"))));
        assert!(!["key.keyboard.left.alt", "key.keyboard.f6", "key.mouse.5"].iter().any(|k| super::types_text(k)));
    }
}

#[cfg(test)]
mod crash_tests;
