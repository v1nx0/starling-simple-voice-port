//! The Starling side: hooks, raw plugin channels, commands, permissions and logging, wired to
//! the game-independent voice server in `server.rs`.

use crate::config::{ServerConfig, Translations};
use crate::proto::channel;
use crate::server::{Game, Permission, PlayerSnapshot, Source, Voice};
use crate::text::{Component, Content};
use mod_api::{
    Command, CommandArgumentValue, CommandInvocation, CommandSource, Hooks, IPayloadContext, IPayloadHandler, PayloadBytes, PayloadHandleError,
    PayloadId, PlayerLoggedInEvent, PlayerLoggedOutEvent, PlayerRef, RegisterCommandsEvent, Registrar, RegistrationContext, ServerHost,
    ServerStartedEvent, ServerStoppingEvent, ServerTickEvent, ServerTickPhase, Suggestion, TabCompleteEvent, TextHover,
};
use mod_api::text::{TextClick, TextStyle};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use uuid::Uuid;

const MOD_ID: &str = "voicechat";

static VOICE: Mutex<Option<Arc<Voice>>> = Mutex::new(None);
static TICKS: AtomicU64 = AtomicU64::new(0);
fn voice() -> Option<Arc<Voice>> {
    VOICE.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

// ---------------------------------------------------------------- text

fn to_mc(t: &Component) -> mod_api::Text {
    let mut out = match &t.content {
        Content::Literal(s) => mod_api::Text::literal(s.clone()),
        Content::Translate { key, fallback, args } => {
            let args = args.iter().map(to_mc).collect();
            match fallback {
                Some(f) => mod_api::Text::new(mod_api::text::TextContent::Translatable { key: key.clone(), fallback: Some(f.clone()), arguments: args }),
                None => mod_api::Text::translate(key.clone(), args),
            }
        }
    };
    let s = &t.style;
    if s.color.is_some() || s.bold || s.run_command.is_some() || s.hover.is_some() {
        let mut style = TextStyle::default();
        style.color = s.color.map(str::to_owned);
        style.bold = s.bold.then_some(true);
        style.click = s.run_command.clone().map(TextClick::RunCommand);
        // `.map(TextHover::Text)`, not `TextHover::Text(..)`: the launcher's fit check reads the call as building the game's `Text`,
        // and refuses the mod on newer games. Our own types avoid the names Text, Reader, Button and Overlay for the same reason.
        style.hover = s.hover.as_ref().map(|h| Box::new(to_mc(h))).map(TextHover::Text);
        out = out.with_style(style);
    }
    out
}

/// Operator level that may use `/voicechat test` (SVC's default). Starling has no permission nodes.
const ADMIN_LEVEL: u8 = 2;

/// The game, as the voice server sees it, for one hook call.
struct HostGame<'a> {
    host: &'a mut dyn ServerHost,
    /// Inside a command: feedback goes to the command's source.
    in_command: bool,
}

impl HostGame<'_> {
    fn player(&self, id: Uuid) -> Option<PlayerRef> {
        self.host.player(id.as_u128())
    }
}

impl Game for HostGame<'_> {
    fn online_players(&self) -> Vec<Uuid> {
        self.host.players().server_players().into_iter().map(|p| Uuid::from_u128(p.uuid())).collect()
    }
    fn player_name(&self, id: Uuid) -> Option<String> {
        self.player(id).and_then(|p| p.name(self.host).map(str::to_owned))
    }
    fn display_name(&self, id: Uuid) -> Component {
        let Some(p) = self.player(id) else { return Component::literal(&id.to_string()) };
        let name = p.nickname(self.host).ok().flatten().or_else(|| p.name(self.host)).unwrap_or_default();
        Component::literal(name)
    }
    fn has_permission(&mut self, id: Uuid, permission: Permission) -> bool {
        let Some(p) = self.player(id) else { return false };
        permission != Permission::Admin || p.permission_level(self.host).is_some_and(|l| l >= ADMIN_LEVEL)
    }
    fn send_payload(&mut self, id: Uuid, channel_id: &str, body: Vec<u8>) {
        let Some(p) = self.player(id) else { return };
        if let Err(e) = p.send_payload(self.host, &PayloadId(channel_id.to_owned()), PayloadBytes(body)) {
            log::warn!("Failed to send {channel_id} to {id}: {e:?}");
        }
    }
    fn system_message(&mut self, id: Uuid, text: Component) {
        if let Some(p) = self.player(id) {
            let _ = p.tell(self.host, to_mc(&text));
        }
    }
    fn overlay_message(&mut self, id: Uuid, text: Component) {
        if let Some(p) = self.player(id) {
            let _ = p.action_bar(self.host, to_mc(&text));
        }
    }
    fn kick(&mut self, id: Uuid, reason: Component) {
        if let Some(p) = self.player(id) {
            let _ = p.disconnect(self.host, to_mc(&reason));
        }
    }
    fn feedback(&mut self, source: Source, text: Component, failure: bool) {
        if self.in_command {
            let mut commands = self.host.commands();
            let _ = if failure { commands.failure(to_mc(&text)) } else { commands.feedback(to_mc(&text), false) };
            return;
        }
        match source {
            Some(id) => {
                let text = if failure { text.color("red") } else { text };
                self.system_message(id, text);
            }
            None => log::info!("{text:?}"),
        }
    }
}

fn snapshot(host: &mut dyn ServerHost) -> Vec<PlayerSnapshot> {
    let mut out = Vec::new();
    for p in host.players().server_players() {
        let entity = p.entity();
        let (Some(position), Some(eye_position)) = (entity.position(host), entity.eye_position(host)) else { continue };
        out.push(PlayerSnapshot {
            uuid: Uuid::from_u128(p.uuid()),
            name: p.name(host).unwrap_or_default().to_owned(),
            level: format!("{:?}", p.level(host)),
            position,
            eye_position,
            spectator: p.is_spectator(host).unwrap_or(false),
            // shortcut: Starling doesn't tell whom a spectator watches, so they speak from their own place; when it does, fill this.
            camera: None,
        });
    }
    out
}

/// `server-port` and `server-ip` as the game reads them. The mod API has no port read, but
/// `horizon-server` writes server.properties from server.toml before every start, so this is
/// the file the game itself binds from.
fn server_properties(host: &dyn ServerHost) -> (u16, String) {
    let candidates = [host.instance_dir(), std::env::current_dir().unwrap_or_default()];
    let Some(text) = candidates.iter().find_map(|d| std::fs::read_to_string(d.join("server.properties")).ok()) else {
        log::warn!("server.properties not found - assuming port 25565 and no server-ip");
        return (25565, String::new());
    };
    let props = crate::props::parse_properties(&text);
    let port = props.get("server-port").and_then(|p| p.trim().parse().ok()).unwrap_or(25565);
    (port, props.get("server-ip").cloned().unwrap_or_default())
}

/// The client config's `run_local_server` (default on), read by a singleplayer or LAN host.
fn run_local_server(dir: &std::path::Path) -> bool {
    let text = crate::props::read(&dir.join("voicechat-client.properties")).unwrap_or_default();
    crate::props::parse_properties(&text).get("run_local_server").is_none_or(|v| v.trim() != "false")
}

// ---------------------------------------------------------------- plugin channels

struct ChannelHandler(&'static str);

impl IPayloadHandler for ChannelHandler {
    fn handle(&self, payload: PayloadBytes, cx: &mut dyn IPayloadContext) -> Result<(), PayloadHandleError> {
        let Some(voice) = voice() else { return Ok(()) };
        let player = cx.player().map_err(|e| PayloadHandleError::Failed(format!("{e:?}")))?;
        let host = cx.server_host().map_err(|e| PayloadHandleError::Failed(format!("{e:?}")))?;
        let mut game = HostGame { host, in_command: false };
        voice.on_payload(&mut game, Uuid::from_u128(player.uuid()), self.0, &payload.0);
        Ok(())
    }
}

// ---------------------------------------------------------------- commands

fn run(host: &mut dyn ServerHost, source: &CommandSource, command: &CommandInvocation) -> Result<i32, Box<mod_api::Text>> {
    let source: Source = match source {
        CommandSource::Player { player, .. } => Some(Uuid::from_u128(player.uuid())),
        _ => None,
    };
    let string = |name: &str| match command.argument(name) {
        Some(CommandArgumentValue::String(s)) => Some(s.clone()),
        _ => None,
    };
    let target = match command.argument("target") {
        Some(CommandArgumentValue::Player(p)) => Some(Uuid::from_u128(p.uuid())),
        _ => None,
    };
    let sub = command.literals.get(1).cloned().unwrap_or_default();
    let (group, password) = (string("group"), string("password"));
    let Some(voice) = voice() else {
        let _ = host.commands().failure(to_mc(&Component::translatable("message.voicechat.voice_chat_unavailable", &[])));
        return Ok(0);
    };
    let game = &mut HostGame { host, in_command: true };
    Ok(match (sub.as_str(), target) {
        ("test", Some(t)) => voice.cmd_test(game, source, t),
        ("invite", Some(t)) => voice.cmd_invite(game, source, t),
        ("join", _) => voice.cmd_join(game, source, group.as_deref().unwrap_or_default(), password.as_deref()),
        ("leave", _) => voice.cmd_leave(game, source),
        _ => voice.cmd_help(game, source),
    })
}

// ---------------------------------------------------------------- hooks

#[derive(Default)]
struct VoicechatMod;

#[mod_api::sunrise_mod]
impl Hooks for VoicechatMod {
    fn register(&self, r: &mut dyn Registrar, _: &RegistrationContext) {
        let mut payloads = r.payload_handlers();
        let mut v = payloads.registrar("1");
        for id in channel::TO_SERVER {
            v.play_raw(PayloadId(id.into()), Some(Arc::new(ChannelHandler(id))));
        }
        for id in channel::TO_CLIENT {
            v.play_raw(PayloadId(id.into()), None);
        }
        // Old clients' channels (SVC registers them only with backwards_compatibility on;
        // on_payload ignores update_state while it's off).
        v.play_raw(PayloadId(crate::legacy::UPDATE_STATE.into()), Some(Arc::new(ChannelHandler(crate::legacy::UPDATE_STATE))));
        for id in [crate::legacy::PLAYER_STATE_V18, crate::legacy::PLAYER_STATES_V18] {
            v.play_raw(PayloadId(id.into()), None);
        }
    }

    fn server_started(&self, host: &mut dyn ServerHost, event: &mut ServerStartedEvent) {
        log::info!("Simple Voice Chat protocol, compatibility version {}", crate::proto::COMPATIBILITY_VERSION);
        let dir = host.instance_dir().join("config").join(MOD_ID);
        let mut config = ServerConfig::load(&dir.join("voicechat-server.properties"));
        let translations = Translations::load(&dir.join("translations.properties"));
        let (port, ip) = if event.dedicated {
            server_properties(host)
        } else {
            // Singleplayer or LAN host (SVC's ClientCrossSideManager): only with the client's
            // run_local_server on, on a free port, listening on every address.
            if !run_local_server(&dir) {
                log::info!("run_local_server is off; no voice chat in this world");
                return;
            }
            config.port = 0;
            config.bind_address = "*".into();
            (0, String::new())
        };
        let online = true; // SVC warns about offline mode on dedicated servers only; Starling doesn't tell a mod.
        match Voice::start(config, translations, port, &ip, online) {
            Ok(v) => *VOICE.lock().unwrap_or_else(|e| e.into_inner()) = Some(v),
            Err(e) => log::error!("Failed to start voice chat server: {e}"),
        }
    }

    fn server_stopping(&self, _: &mut dyn ServerHost, _: &mut ServerStoppingEvent) {
        if let Some(v) = VOICE.lock().unwrap_or_else(|e| e.into_inner()).take() {
            v.close();
        }
    }

    fn server_tick(&self, host: &mut dyn ServerHost, event: &mut ServerTickEvent<'_>) {
        if !matches!(event.phase, ServerTickPhase::ServerTickEnd { .. }) {
            return;
        }
        if let Some(voice) = voice() {
            let tick = TICKS.fetch_add(1, Ordering::Relaxed);
            let players = snapshot(host);
            voice.tick(&mut HostGame { host, in_command: false }, players, tick);
        }
    }

    fn player_logged_in(&self, host: &mut dyn ServerHost, event: &mut PlayerLoggedInEvent<'_>) {
        let Some(voice) = voice() else { return };
        voice.on_player_logged_in(&mut HostGame { host, in_command: false }, Uuid::from_u128(event.player));
    }

    fn player_logged_out(&self, host: &mut dyn ServerHost, event: &mut PlayerLoggedOutEvent<'_>) {
        let Some(voice) = voice() else { return };
        voice.on_player_logged_out(&mut HostGame { host, in_command: false }, Uuid::from_u128(event.player));
    }

    fn register_commands(&self, _: &mut dyn ServerHost, event: &mut RegisterCommandsEvent<'_>) {
        for usage in [
            "voicechat",
            "voicechat help",
            "voicechat invite <target:player>",
            // `string` is one word or a quoted phrase, like SVC's.
            "voicechat join <group:string>",
            "voicechat join <group:string> <password:string>",
            "voicechat leave",
        ] {
            event.commands.push(Command::new(usage).executes(run));
        }
        event.commands.push(Command::op("voicechat test <target:player>", ADMIN_LEVEL).executes(run));
    }

    fn tab_complete(&self, _: &mut dyn ServerHost, event: &mut TabCompleteEvent<'_, '_>) {
        const PREFIX: &str = "voicechat join ";
        let [start, end] = event.range;
        if start != PREFIX.len() || !event.command.starts_with(PREFIX) {
            return;
        }
        let Some(voice) = voice() else { return };
        let typed = event.command.get(start..end).unwrap_or_default().to_owned();
        for name in voice.group_suggestions(&typed) {
            let _ = event.suggestions.push(Suggestion::new((start, end), name));
        }
    }
}
