//! SVC's voice chat screens on Starling's mod screen: the menu (`key.voice_chat`, V), settings,
//! the device pickers, and the group screens (join, create, password, members). SVC's sizes,
//! layout and behaviour, drawn with our own textures and wording.

use crate::talk::Button as TouchButton;
use crate::config::{Activation, AudioType, ClientConfig, MAX_VOLUME};
use crate::proto::{CategoryId, ClientGroup, GroupType, MAX_GROUP_NAME_LENGTH, MAX_GROUP_PASSWORD_LENGTH, PlayerState, ToServer, VolumeCategory, category_id, category_str, valid_group_name, valid_group_password};
use crate::voice::{Session, Shared};
use mod_api::client::widgets::{ScreenWidgetId, TextField};
use mod_api::text::TextStyle;
use mod_api::{ClientHost, DrawContext, SoundPlay, Text};
use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex};
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};
use uuid::Uuid;

const MOD_ID: &str = "voicechat_client";
/// The quick player volume key: held, the wheel sets the volume of the player looked at.
pub const QUICK_VOLUME: &str = "voice_chat_quick_volume";
/// SVC's `VoiceChatScreenBase.FONT_COLOR` (-12566464).
const FONT_COLOR: u32 = 0xFF40_4040;
const WHITE: u32 = 0xFFFF_FFFF;
const GREY: u32 = 0xFFA0_A0A0;
const RED: u32 = 0xFFFF_5555;
const DARK_RED: u32 = 0xFFAA_0000;
/// SVC's `voice_activation_slider.png` width.
const METER_WIDTH: f32 = 226.0;
/// SVC's list screens: a 16 px header, 18 px units of list, a 32 px footer; 36 px rows.
const HEADER: f32 = 16.0;
const UNIT: f32 = 18.0;
const FOOTER: f32 = 32.0;
const ROW: f32 = 36.0;
/// Row fills (SVC's `BG_FILL`, hovered, and a selected device).
const ROW_FILL: u32 = 0xFF4A_4A4A;
const ROW_HOVER: u32 = 0xFF5A_5A5A;
const ROW_SELECTED: u32 = 0xFF28_2828;
/// SVC's `MAX_CREATE_GROUP_PASSWORD_LENGTH` (joining takes up to 256).
const CREATE_PASSWORD_LENGTH: usize = 24;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Main,
    Settings,
    JoinGroup,
    CreateGroup,
    Password(Uuid),
    Group,
    Devices { mic: bool },
    /// SVC's adjust volumes screen: the players tab, or other sounds.
    Volumes { players: bool },
    /// SVC's first-run setup, one screen per step.
    Onboarding(Step),
    /// Where recordings are saved (SVC's `recording_destination`, from its config screen).
    RecordingFolder,
    /// Ours: the touch screen's talk and menu buttons, where they go and how big they are.
    TouchButtons,
}

/// SVC's onboarding screens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Intro,
    Skip,
    Speaker,
    Mic,
    Activation,
    Ptt,
    Voice,
    Final,
}

impl Step {
    /// The screen Back returns to (SVC's `previous`); None for the first, whose button cancels.
    fn previous(self, activation: Activation) -> Option<Step> {
        Some(match self {
            Step::Intro => return None,
            Step::Skip | Step::Speaker => Step::Intro,
            Step::Mic => Step::Speaker,
            Step::Activation => Step::Mic,
            Step::Ptt | Step::Voice => Step::Activation,
            Step::Final if activation == Activation::Voice => Step::Voice,
            Step::Final => Step::Ptt,
        })
    }
    /// The screen Next opens (SVC's `getNextScreen`).
    fn next(self) -> Step {
        match self {
            Step::Intro => Step::Speaker,
            Step::Speaker => Step::Mic,
            Step::Mic => Step::Activation,
            _ => Step::Final,
        }
    }
}

impl Page {
    /// The screen the back button returns to.
    fn parent(self) -> Option<Page> {
        match self {
            Page::Main => None,
            Page::Devices { .. } | Page::RecordingFolder | Page::TouchButtons => Some(Page::Settings),
            Page::CreateGroup | Page::Password(_) => Some(Page::JoinGroup),
            Page::Settings | Page::JoinGroup | Page::Group | Page::Volumes { .. } => Some(Page::Main),
            Page::Onboarding(_) => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slider {
    Volume,
    Gain,
    Threshold,
    /// A player's volume (SVC's `AdjustVolumeSlider`).
    Player(Uuid),
    /// A plugin category's volume, or `other` for sounds outside any category.
    Category(CategoryId),
}

/// Whether the player plays with a finger. Kept up to date during play: only a mouse player's mouse
/// is grabbed then. (How long a tap lasts doesn't tell: it's longer when the game stutters.)
pub static FINGER: AtomicBool = AtomicBool::new(cfg!(target_os = "android"));

/// A finger sliding on the screen. Starling 0.9.3 sends a mod's screen only its moves (no press,
/// no release), so a slider is taken here once the finger went clearly sideways on it.
struct FingerDrag {
    start: [f32; 2],
    at: [f32; 2],
    moved: Instant,
    /// The slider under the finger where it landed.
    on: Option<(Slider, [f32; 4])>,
    taken: bool,
}

impl FingerDrag {
    /// The finger is at `at` now; `under` finds the active slider at a point. The slider it moves.
    fn step(this: &mut Option<Self>, at: [f32; 2], now: Instant, under: impl FnOnce([f32; 2]) -> Option<(Slider, [f32; 4])>) -> Option<(Slider, [f32; 4])> {
        let near = |f: &Self| (f.at[0] - at[0]).hypot(f.at[1] - at[1]) < 12.0;
        // After a pause it's another finger, unless one holding a slider just rested.
        let f = match this {
            Some(f) if now.duration_since(f.moved) < Duration::from_millis(100) || (f.taken && near(f)) => f,
            _ => this.insert(Self { start: at, at, moved: now, on: under(at), taken: false }),
        };
        (f.at, f.moved) = (at, now);
        let (dx, dy) = ((at[0] - f.start[0]).abs(), (at[1] - f.start[1]).abs());
        f.taken |= f.on.is_some() && dx > 4.0 && dx > 2.0 * dy;
        f.on.filter(|_| f.taken)
    }
}

/// The volumes tab and the opened categories, kept for the session (SVC's static fields).
static VOLUMES_PLAYERS: AtomicBool = AtomicBool::new(true);
static EXPANDED: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

/// The volumes screen on the tab last shown.
pub fn volumes_page() -> Page {
    Page::Volumes { players: VOLUMES_PLAYERS.load(Relaxed) }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Act {
    Settings,
    Groups,
    Mute,
    Disable,
    Hide,
    MicTest,
    Activation,
    Ptt,
    QuickVolumeKey,
    /// Ours: the page that places the touch buttons, and its own buttons.
    TouchButtons,
    TouchPick,
    TouchShow,
    TouchSize(bool),
    TouchReset,
    OldIcons,
    AudioType,
    Devices(bool),
    Back,
    Close,
    OpenCreate,
    GroupType,
    Create,
    Join,
    Leave,
    GroupHud,
    Volumes,
    Tab(bool),
    Onboard(Step),
    Denoiser,
    Agc,
    Record,
    RecordingFolder,
    OpenFolder,
    DefaultFolder,
    Vad,
    /// Pick push to talk or voice activation, then its screen.
    Choose(Activation),
    /// SVC's `finishOnboarding`.
    Finish,
    /// Not ported yet: player volumes, the noise filter.
    None,
}

/// What the screen hooks (which can't change the game) leave for the next tick.
#[derive(Debug, PartialEq)]
pub enum Pending {
    Close,
    /// Bind push to talk to this key name (`key.keyboard.unknown` unbinds).
    /// Bind key mapping `.0` to key `.1`.
    Bind(&'static str, String),
    /// Muted or disabled changed: tell the server.
    StateChanged,
    Send(ToServer),
    /// The microphone or speaker changed: reopen the audio devices.
    RestartAudio,
    /// Start or stop the mic test that runs without a connection.
    MicTest,
    /// SVC's `finishOnboarding`; true opens the voice chat menu after.
    FinishOnboarding(bool),
    /// Play the speaker test sound (SVC's TestSoundPlayer).
    TestSpeaker,
    /// SVC's `toggleRecording`.
    ToggleRecording,
    /// Open this recording folder (empty: the default one) in the file manager.
    OpenFolder(String),
}

enum Kind {
    Button(String),
    /// A button with styled text.
    Label(Text),
    /// The title bar's back button: a 15x13 button with an 11x9 arrow.
    Back,
    Close,
    /// A 20x20 button with a 16x16 icon; sheets are 32x32: (0,0) off, (16,0) on, (0,16) inactive.
    Icon(&'static str, bool),
    Slider(Slider, f64, String, u32),
}

struct Widget {
    rect: [f32; 4],
    kind: Kind,
    act: Act,
    active: bool,
    tooltip: Option<Text>,
}

/// A chat colour by name, as SVC's `withStyle(ChatFormatting.X)`.
pub fn coloured(s: impl Into<String>, colour: &str) -> Text {
    let mut style = TextStyle::default();
    style.color = Some(colour.to_owned());
    Text::literal(s).with_style(style)
}

#[derive(Clone, Debug, PartialEq)]
enum RowAct {
    Join(Uuid, bool),
    Device(String),
    /// Opens or closes a category's children (SVC's `ExpandableCategoryVolumeEntry`).
    Expand(String),
    None,
}

/// One entry of a list screen.
struct Row {
    label: String,
    /// The group has a password (the lock icon).
    lock: bool,
    /// Members (join list) or the player themself (group list), for their faces.
    heads: Vec<(Uuid, String)>,
    /// The row's volume slider (volumes screen; other group members).
    volume: Option<Slider>,
    /// A device row's icon, and whether it's the one in use.
    icon: Option<&'static str>,
    selected: bool,
    talking: bool,
    deafened: bool,
    act: RowAct,
    tooltip: Vec<Text>,
    /// The plugin category shown (its icon), drawn indented under its parent if `indented`.
    category: Option<String>,
    indented: bool,
    /// Room for the expand arrow (SVC's `offset`), and the arrow if the category has children.
    offset: bool,
    arrow: Option<bool>,
}

/// What the screens read and change of the client.
pub struct Ctx<'a> {
    pub cfg: &'a mut ClientConfig,
    pub session: Option<&'a Session>,
    pub groups: &'a HashMap<Uuid, ClientGroup>,
    pub states: &'a HashMap<Uuid, PlayerState>,
    /// The group we're in, as the server last said.
    pub group: Option<Uuid>,
    pub own: Option<Uuid>,
    pub groups_enabled: bool,
    pub categories: &'a HashMap<String, VolumeCategory>,
    /// The mic test running without a connection.
    pub test: Option<&'a Shared>,
    /// SVC's `canEnable`: connected with a speaker.
    pub can_enable: bool,
}

impl Ctx<'_> {
    fn shared(&self) -> Option<&Shared> {
        self.session.map(|s| &*s.shared).or(self.test)
    }
    /// The running recording's time and disk estimate.
    fn recording(&self) -> Option<(String, String)> {
        let r = self.session?.shared.recorder.lock().unwrap_or_else(|e| e.into_inner());
        r.as_ref().map(|r| (r.duration(), r.storage()))
    }
    /// Whether a channel is a player's (their volume) or other sounds (SVC's username cache test).
    pub fn is_player(&self, id: Uuid) -> bool {
        self.states.contains_key(&id) || self.cfg.usernames.contains_key(&id)
    }
    fn talking(&self, id: Uuid) -> bool {
        let Some(s) = self.session else { return false };
        if Some(id) == self.own { s.shared.talking.load(Relaxed) } else { s.is_speaking(id) }
    }
    fn members(&self, group: Uuid) -> Vec<&PlayerState> {
        let mut m: Vec<_> = self.states.values().filter(|s| s.group == Some(group)).collect();
        m.sort_by(|a, b| a.name.cmp(&b.name));
        m
    }
}

/// A text box: the game's own, mounted on our screen, so tapping it opens the phone's keyboard.
struct Field {
    rect: [f32; 4],
    max_length: usize,
    /// Whether it has a box of its own; the search row's is drawn by the panel.
    bordered: bool,
    hint: &'static str,
    value: Arc<Mutex<String>>,
    mounted: Option<ScreenWidgetId>,
}

impl Field {
    fn new(max_length: usize, hint: &'static str, value: &str) -> Self {
        Self { rect: [0.0; 4], max_length, bordered: true, hint, value: Arc::new(Mutex::new(value.to_owned())), mounted: None }
    }
}

pub struct Ui {
    pub page: Page,
    /// The GUI size at the last draw: the input hooks don't carry it.
    screen: [f32; 2],
    /// The slider being dragged, and where it is.
    drag: Option<(Slider, [f32; 4])>,
    /// The finger sliding, and whether a mouse button is down.
    finger: Option<FingerDrag>,
    pressed: bool,
    /// Starling's own touch controls, read when the page that places ours opened.
    controls: Vec<([f32; 2], f32)>,
    /// The button being placed there.
    picked: TouchButton,
    /// The scroll bar being dragged: how far down its thumb it was grabbed.
    bar_grab: Option<f32>,
    /// The list rows' sliders as last drawn, for clicks.
    row_sliders: Vec<(Slider, [f32; 4])>,
    search_field: Option<usize>,
    /// The key button waiting for a key: the key mapping's id.
    listening: Option<&'static str>,
    scroll: f32,
    /// The text fields of the create and password screens.
    fields: Vec<Field>,
    /// Text boxes of a page left behind, to take off the screen.
    stale: Vec<ScreenWidgetId>,
    name_field: Option<usize>,
    password_field: Option<usize>,
    group_type: GroupType,
    /// The folder the recording folder page starts with.
    recording_destination: String,
    /// The device picker's list, read when it opened.
    devices: Vec<String>,
    pub pending: Vec<Pending>,
}

/// The selected language's text for `key`, its `%s` filled from `args`.
pub fn tr(host: &dyn ClientHost, key: &str, args: &[&str]) -> String {
    let mut s = host.translate(key).unwrap_or_else(|| key.to_owned());
    for a in args {
        s = s.replacen("%s", a, 1);
    }
    s
}

/// A key's name as the controls screen shows it: `key.keyboard.v` is "V".
pub fn key_name(host: &dyn ClientHost, key: &str) -> String {
    // Vanilla's "Button 5": a bare "5" reads as the number key.
    if let Some(n) = key.strip_prefix("key.mouse.").filter(|n| n.parse::<u8>().is_ok()) {
        return host.translate("key.mouse").map_or_else(|| format!("Button {n}"), |t| t.replace("%1$s", n).replace("%s", n));
    }
    host.translate(key).unwrap_or_else(|| key.rsplit('.').next().unwrap_or(key).to_uppercase())
}

/// Push to talk's first key.
pub const PTT_KEY: &str = "key.keyboard.u";

/// The key bound to one of our key mappings, `key.keyboard.unknown` when unbound.
pub fn bound_key(host: &dyn ClientHost, id: &str) -> String {
    let key = host.mod_key_mapping(MOD_ID, id).and_then(|m| m.binding(host));
    key.map_or_else(|_| "key.keyboard.unknown".to_owned(), |k| k.0.to_owned())
}

/// The speaker test button in a device row: 20 px, 4 in from the right, centred.
fn test_button(r: [f32; 4]) -> [f32; 4] {
    [r[0] + r[2] - 24.0, r[1] + ((r[3] - 20.0) / 2.0).floor(), 20.0, 20.0]
}

/// Where SVC's PttOnboardingScreen puts its key button.
fn ptt_button_y(top: f32, height: f32) -> f32 {
    top + height - 20.0 * 3.0 - 16.0 - 40.0
}

/// How far a list of `rows` scrolls.
fn max_scroll(area: [f32; 4], rows: usize) -> f32 {
    (rows as f32 * ROW + 4.0 - area[3]).max(0.0)
}

/// The vanilla list's scroll bar and its thumb, once the rows overflow. The thumb's y is exact, for
/// dragging: in a long list the fraction lost to whole pixels is rows. It's drawn at the floor.
/// shortcut: x is vanilla's old `width / 2 + 124`; check against 26.3's list if it looks off.
fn scroll_bar(area: [f32; 4], rows: usize, scroll: f32) -> Option<([f32; 4], [f32; 4])> {
    let max = max_scroll(area, rows);
    // Too short for a thumb: the setup page in a tiny window.
    if max <= 0.0 || area[3] < 40.0 {
        return None;
    }
    let x = area[0] + area[2] / 2.0 + 124.0;
    let thumb = (area[3] * area[3] / (max + area[3])).clamp(32.0, area[3] - 8.0).floor();
    Some(([x, area[1], 6.0, area[3]], [x, area[1] + scroll / max * (area[3] - thumb), 6.0, thumb]))
}

/// The scroll that puts the thumb's top at `y`.
fn scroll_at(area: [f32; 4], rows: usize, y: f32) -> f32 {
    let Some((_, thumb)) = scroll_bar(area, rows, 0.0) else { return 0.0 };
    ((y - area[1]) / (area[3] - thumb[3])).clamp(0.0, 1.0) * max_scroll(area, rows)
}

/// What a finger moving `by` down adds to the scroll: the list follows it, or, from `start` on the
/// scroll bar (a little wider for a finger), the thumb does.
fn finger_scroll(area: [f32; 4], rows: usize, start: Option<[f32; 2]>, by: f32) -> f32 {
    match scroll_bar(area, rows, 0.0) {
        Some(([x, y, w, h], thumb)) if start.is_some_and(|at| over([x - 3.0, y, w + 10.0, h], at)) => by / (h - thumb[3]) * max_scroll(area, rows),
        _ => -by,
    }
}

fn over(r: [f32; 4], at: [f32; 2]) -> bool {
    at[0] >= r[0] && at[0] < r[0] + r[2] && at[1] >= r[1] && at[1] < r[1] + r[3]
}

/// `AbstractSliderButton.setValueFromMouse`: the handle's 8 pixels stay inside the track.
fn slider_value(r: [f32; 4], x: f32) -> f64 {
    (((x - (r[0] + 4.0)) / (r[2] - 8.0)) as f64).clamp(0.0, 1.0)
}

fn slider_of(cfg: &ClientConfig, s: Slider) -> f64 {
    match s {
        Slider::Volume => cfg.voice_chat_volume / 3.0,
        Slider::Gain => (cfg.microphone_gain + 40.0) / 64.0,
        Slider::Threshold => (cfg.voice_activation_threshold + 127.0) / 127.0,
        Slider::Player(id) => cfg.player_volume(id) / MAX_VOLUME,
        Slider::Category(id) => cfg.category_volume(category_str(&id)) / MAX_VOLUME,
    }
}

/// Moves a slider's config value (saved when the drag ends, as SVC's `DebouncedSlider`).
fn set_slider(cfg: &mut ClientConfig, s: Slider, v: f64) {
    match s {
        Slider::Volume => cfg.voice_chat_volume = v * 3.0,
        Slider::Gain => cfg.microphone_gain = v * 64.0 - 40.0,
        Slider::Threshold => cfg.voice_activation_threshold = v * 127.0 - 127.0,
        Slider::Player(id) => {
            cfg.player_volumes.insert(id, v * MAX_VOLUME);
        }
        Slider::Category(id) => {
            cfg.category_volumes.insert(category_str(&id).to_owned(), v * MAX_VOLUME);
        }
    }
}

fn save_slider(cfg: &mut ClientConfig, s: Slider) {
    match s {
        Slider::Player(id) => cfg.set_player_volume(id, cfg.player_volume(id)),
        Slider::Category(id) => {
            let id = category_str(&id);
            cfg.set_category_volume(id, cfg.category_volume(id));
        }
        Slider::Volume => cfg.save("voice_chat_volume", cfg.voice_chat_volume),
        Slider::Gain => cfg.save("microphone_gain", cfg.microphone_gain),
        Slider::Threshold => cfg.save("voice_activation_threshold", cfg.voice_activation_threshold),
    }
}

fn type_key(t: GroupType) -> &'static str {
    match t {
        GroupType::Normal => "message.voicechat.group_type.normal",
        GroupType::Open => "message.voicechat.group_type.open",
        GroupType::Isolated => "message.voicechat.group_type.isolated",
    }
}

/// SVC's group title: the name, and the type unless it's a normal group.
fn group_title(host: &dyn ClientHost, g: &ClientGroup) -> String {
    if g.kind == GroupType::Normal {
        tr(host, "message.voicechat.group_title", &[&g.name])
    } else {
        tr(host, "message.voicechat.group_type_title", &[&g.name, &tr(host, type_key(g.kind), &[])])
    }
}

/// A player's face with the hat layer. The client fetches the skin by profile, showing the
/// default skin until it arrives.
fn head(draw: &mut dyn DrawContext, id: Uuid, r: [f32; 4]) {
    let _ = draw.draw_gui(&mut |g| g.player_face(id.as_u128(), [r[0], r[1]], r[2], true, false, WHITE));
}

/// A styled line of text.
fn styled(draw: &mut dyn DrawContext, text: &Text, at: [f32; 2], shadow: bool) {
    let _ = draw.draw_gui(&mut |g| g.text(text, at.map(|v| v.trunc()), WHITE, shadow));
}

/// A vanilla button's look: its sprite and the label, sliding when it doesn't fit.
fn button(draw: &mut dyn DrawContext, r: [f32; 4], label: &Text, active: bool, highlighted: bool) {
    let sprite = if !active { "widget/button_disabled" } else if highlighted { "widget/button_highlighted" } else { "widget/button" };
    draw.gui_nine_slice(sprite, r, WHITE);
    let _ = draw.scrolling_text(label, [r[0] + 2.0, r[1], r[2] - 4.0, r[3]], if active { WHITE } else { GREY });
}

/// SVC's AdjustVolumeSlider: "Muted" at zero, else the change in percent, with the channel's
/// level as a 1 px green, yellow (-20 dB) and red (-6 dB) bar along the top.
fn draw_volume_slider(draw: &mut dyn DrawContext, host: &dyn ClientHost, c: &Ctx, s: Slider, r: [f32; 4], mouse: [f32; 2], dragging: bool) {
    let value = slider_of(c.cfg, s);
    let highlighted = over(r, mouse) || dragging;
    draw.gui_nine_slice(if highlighted { "widget/slider_highlighted" } else { "widget/slider" }, r, WHITE);
    let handle = if highlighted { "widget/slider_handle_highlighted" } else { "widget/slider_handle" };
    draw.gui_nine_slice(handle, [r[0] + (value as f32 * (r[2] - 8.0)).floor(), r[1], 8.0, 20.0], WHITE);
    let label = volume_label(&|k, a| tr(host, k, a), value);
    let lw = draw.text_width(&label);
    draw.text(&label, [r[0] + ((r[2] - lw) / 2.0).floor(), r[1] + 6.0], WHITE, true);
    let Some(session) = c.session else { return };
    // SVC's AudioUtils.applyVolume: silence stays silent, else the level plus the gain in dB.
    let heard = |db: f64, volume: f64| if db <= -127.0 { -127.0 } else { db + 20.0 * volume.log10() };
    let db = match s {
        Slider::Player(id) => heard(session.audio_level(id), c.cfg.player_volume(id)),
        Slider::Category(id) => {
            // The category and, for a parent, its children: the loudest one heard.
            let id = category_str(&id);
            let children = c.categories.values().filter(|k| k.parent.as_deref() == Some(id) && crate::config::category_parent(&k.id, c.categories).is_some());
            std::iter::once(id)
                .chain(children.map(|k| k.id.as_str()))
                .map(|k| heard(session.category_level(k, |p| c.is_player(p)), c.cfg.effective_category_volume(k, c.categories)))
                .fold(-127.0, f64::max)
        }
        _ => return,
    };
    if db <= -127.0 {
        return;
    }
    let perc = |db: f64| ((db.clamp(-127.0, 0.0) + 127.0) / 127.0) as f32;
    let w = r[2];
    let bar = (w * perc(db)).floor();
    let (green, yellow_end) = ((w * perc(-20.0)).floor(), (w * perc(-6.0)).floor());
    draw.fill([r[0], r[1], bar.min(green), 1.0], 0xFF00_FF00);
    if bar > green {
        draw.fill([r[0] + green, r[1], bar.min(yellow_end) - green, 1.0], 0xFFFF_FF00);
    }
    if bar > yellow_end {
        draw.fill([r[0] + yellow_end, r[1], bar.min(w) - yellow_end, 1.0], 0xFFFF_0000);
    }
}

/// SVC's slider text: `message.voicechat.muted` at zero, else `volume_amplification` with "+50%".
fn volume_label(tr: &dyn Fn(&str, &[&str]) -> String, value: f64) -> String {
    if value <= 0.0 {
        return tr("message.voicechat.muted", &[]);
    }
    let amp = (value * MAX_VOLUME * 100.0 - 100.0).round() as i64;
    tr("message.voicechat.volume_amplification", &[&format!("{}{amp}%", if amp > 0 { "+" } else { "" })])
}

/// The devices to pick from. Android's audio library names every device for both directions, as
/// `product:type[:address]`: without speakers as microphones, the phone line and such.
fn device_names(input: bool) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    crate::audio::device_names(input).into_iter().filter(|name| usable(name, input) && seen.insert(name.clone())).collect()
}

fn usable(name: &str, input: bool) -> bool {
    let wrong: &[&str] = if input {
        &["BuiltinSpeaker", "BuiltinSpeakerSafe", "BuiltinEarpiece", "BluetoothA2DP", "BleSpeaker", "BleBroadcast", "WiredHeadphones", "HdmiArc", "HdmiEarc"]
    } else {
        &["BuiltinMic"]
    };
    !name.split(':').skip(1).any(|part| wrong.contains(&part) || ["Telephony", "RemoteSubmix", "FmTuner", "TvTuner", "Fm"].contains(&part))
}

/// The `old_icons` setting, as of the last tick.
pub static OLD_ICONS: AtomicBool = AtomicBool::new(false);

/// The texture of icon `name` in `dir`: the old one, in `old/` there, if so set.
pub fn icon_path(dir: &str, name: &str) -> String {
    format!("{MOD_ID}:{dir}/{}{name}", if OLD_ICONS.load(Relaxed) { "old/" } else { "" })
}

fn icon_sprite(name: &str) -> String {
    icon_path("icons", name)
}

impl Ui {
    pub fn new(page: Page) -> Self {
        let mut ui = Self {
            page,
            screen: [0.0; 2],
            drag: None,
            finger: None,
            pressed: false,
            controls: Vec::new(),
            picked: TouchButton::Talk,
            bar_grab: None,
            row_sliders: Vec::new(),
            search_field: None,
            listening: None,
            scroll: 0.0,
            fields: Vec::new(),
            stale: Vec::new(),
            name_field: None,
            password_field: None,
            group_type: GroupType::Normal,
            recording_destination: String::new(),
            devices: Vec::new(),
            pending: Vec::new(),
        };
        ui.open(page);
        ui
    }

    /// Switches to `page`, starting its fields and lists afresh.
    pub fn open(&mut self, page: Page) {
        self.page = page;
        self.drag = None;
        self.finger = None;
        self.bar_grab = None;
        self.listening = None;
        self.scroll = 0.0;
        self.stale.extend(self.fields.drain(..).filter_map(|f| f.mounted));
        self.name_field = None;
        self.password_field = None;
        self.search_field = None;
        self.row_sliders.clear();
        self.group_type = GroupType::Normal;
        match page {
            Page::CreateGroup => {
                self.name_field = Some(self.add_field(Field::new(MAX_GROUP_NAME_LENGTH, "", "")));
                self.password_field = Some(self.add_field(Field::new(CREATE_PASSWORD_LENGTH, "", "")));
            }
            Page::Password(_) => {
                self.password_field = Some(self.add_field(Field::new(MAX_GROUP_PASSWORD_LENGTH, "", "")));
            }
            Page::RecordingFolder => {
                self.name_field = Some(self.add_field(Field::new(1024, "message.voicechat.default_folder", &self.recording_destination)));
            }
            Page::Devices { mic } => self.devices = device_names(mic),
            Page::Onboarding(s @ (Step::Speaker | Step::Mic)) => self.devices = device_names(s == Step::Mic),
            Page::Volumes { .. } => {
                self.search_field = Some(self.add_field(Field { bordered: false, ..Field::new(16, "message.voicechat.search_hint", "") }));
            }
            _ => {}
        }
    }

    fn add_field(&mut self, field: Field) -> usize {
        self.fields.push(field);
        self.fields.len() - 1
    }

    /// Puts this page's text boxes on the open screen, where the layout wants them, and takes the
    /// last page's off. From the tick: a draw hook can't change the screen's widgets.
    pub fn sync_fields(&mut self, host: &mut dyn ClientHost) {
        // Before the first draw the GUI's size, so every place, is unknown.
        if self.screen[0] <= 0.0 {
            return;
        }
        self.place_fields();
        let hints: Vec<Text> = self
            .fields
            .iter()
            .map(|f| {
                let mut style = TextStyle::default();
                style.color = Some("gray".into());
                style.italic = Some(true);
                Text::literal(if f.hint.is_empty() { String::new() } else { tr(&*host, f.hint, &[]) }).with_style(style)
            })
            .collect();
        let Some(widgets) = host.screen_widgets() else { return };
        for id in self.stale.drain(..) {
            widgets.remove(id);
        }
        for (f, hint) in self.fields.iter_mut().zip(hints) {
            // A resize can rebuild the screen without our box: mount it again with its text.
            match f.mounted.and_then(|id| widgets.child(id)).map(|c| (c.id, c.rect)) {
                Some((_, rect)) if rect == f.rect => {}
                Some((id, _)) => drop(widgets.set_bounds(id, f.rect)),
                None => {
                    let (text, value) = (f.value.lock().unwrap_or_else(|e| e.into_inner()).clone(), f.value.clone());
                    let field = TextField::new(f.rect, f.max_length)
                        .value(text)
                        .hint(hint)
                        .bordered(f.bordered)
                        .on_change(move |text, _| text.clone_into(&mut value.lock().unwrap_or_else(|e| e.into_inner())));
                    f.mounted = Some(widgets.add_text_field(field));
                }
            }
        }
    }

    /// Replaces a box's text: the mounted one can't be written to, so the tick mounts a new one.
    pub(crate) fn set_field(&mut self, id: Option<usize>, text: &str) {
        if let Some(f) = id.and_then(|id| self.fields.get_mut(id)) {
            text.clone_into(&mut f.value.lock().unwrap_or_else(|e| e.into_inner()));
            self.stale.extend(f.mounted.take());
        }
    }

    fn is_list(&self) -> bool {
        matches!(self.page, Page::JoinGroup | Page::Group | Page::Devices { .. } | Page::Volumes { .. }) || self.device_page().is_some()
    }

    /// Whether this screen picks a microphone (true) or speaker (false).
    fn device_page(&self) -> Option<bool> {
        match self.page {
            Page::Devices { mic } => Some(mic),
            Page::Onboarding(s @ (Step::Speaker | Step::Mic)) => Some(s == Step::Mic),
            _ => None,
        }
    }

    /// Where the panel is, how big, and (list screens) how many list units it has.
    fn layout(&self) -> ([f32; 2], [f32; 2], f32) {
        let [sw, sh] = self.screen;
        if let Page::Onboarding(_) = self.page {
            // SVC's OnboardingScreenBase: half the screen wide, 20 from the top and bottom.
            let cw = (sw / 2.0).floor();
            return ([((sw - cw) / 2.0).floor(), 20.0], [cw, sh - 40.0], 0.0);
        }
        if matches!(self.page, Page::Volumes { .. }) {
            // SVC's AdjustVolumesScreen: an 8 px footer, room for the search row and one cell.
            let units = ((sh - HEADER - 8.0 - 64.0) / UNIT).floor().max(4.0);
            return ([((sw - 236.0) / 2.0).floor() + 2.0, 32.0], [236.0, HEADER + units * UNIT + 8.0], units);
        }
        if self.is_list() {
            // SVC: two pixels right of centre, 32 from the top, as many units as fit (3 at least).
            let units = ((sh - HEADER - FOOTER - 64.0) / UNIT).floor().max(3.0);
            return ([((sw - 236.0) / 2.0).floor() + 2.0, 32.0], [236.0, HEADER + units * UNIT + FOOTER], units);
        }
        let size = match self.page {
            Page::Main => [195.0, 76.0],
            Page::Settings => [248.0, 240.0],
            Page::RecordingFolder => [248.0, 100.0],
            Page::CreateGroup => [195.0, 124.0],
            Page::TouchButtons => [202.0, 62.0],
            _ => [195.0, 74.0],
        };
        // The phone's keyboard covers the lower 70% of the screen: pages with a text box go to the
        // top. shortcut: always there, as mods aren't told the keyboard's height.
        let top = if matches!(self.page, Page::Main | Page::Settings | Page::TouchButtons) { ((sh - size[1]) / 2.0).floor() } else { 2.0 };
        ([((sw - size[0]) / 2.0).floor(), top], size, 0.0)
    }

    /// The list's visible area.
    fn list_area(&self) -> [f32; 4] {
        let (o, [_, h], units) = self.layout();
        if let Page::Onboarding(_) = self.page {
            // SVC's DeviceOnboardingScreen: under the title, above the buttons.
            return [self.screen[0] / 2.0 - 110.0, o[1] + 9.0 + 8.0, 220.0, h - 9.0 - 20.0 - 16.0];
        }
        if matches!(self.page, Page::Volumes { .. }) {
            // Below the 16 px search row; SVC's rows start 6 in from the panel, 224 wide.
            return [o[0] + 6.0, o[1] + HEADER + 16.0, 224.0, units * UNIT - 16.0];
        }
        [self.screen[0] / 2.0 - 110.0, o[1] + HEADER, 220.0, units * UNIT]
    }

    fn place_fields(&mut self) {
        let (o, [w, _], _) = self.layout();
        let at = |y: f32| [o[0] + 7.0, o[1] + y, w - 14.0, 14.0];
        let (name_rect, password_rect) = match self.page {
            Page::CreateGroup => (at(30.0), at(56.0)),
            Page::RecordingFolder => (at(30.0), [0.0; 4]),
            _ => ([0.0; 4], at(30.0)),
        };
        let search_rect = [o[0] + 28.0, o[1] + HEADER + 6.0, 196.0, 16.0];
        for (id, rect) in [(self.name_field, name_rect), (self.password_field, password_rect), (self.search_field, search_rect)] {
            if let Some(f) = id.and_then(|id| self.fields.get_mut(id)) {
                f.rect = rect;
            }
        }
    }

    fn field_value(&self, id: Option<usize>) -> String {
        id.and_then(|id| self.fields.get(id)).map(|f| f.value.lock().unwrap_or_else(|e| e.into_inner()).clone()).unwrap_or_default()
    }

    fn rows(&self, host: &dyn ClientHost, c: &Ctx) -> Vec<Row> {
        let row = |label: String, act| Row { label, lock: false, heads: Vec::new(), volume: None, icon: None, selected: false, talking: false, deafened: false, act, tooltip: Vec::new(), category: None, indented: false, offset: false, arrow: None };
        match self.page {
            Page::JoinGroup => {
                let mut groups: Vec<&ClientGroup> = c.groups.values().filter(|g| !g.hidden).collect();
                groups.sort_by(|a, b| a.name.cmp(&b.name));
                groups
                    .into_iter()
                    .map(|g| {
                        let members = c.members(g.id);
                        let mut tooltip = vec![Text::literal(group_title(host, g))];
                        if members.is_empty() {
                            tooltip.push(coloured(tr(host, "message.voicechat.no_group_members", &[]), "gray"));
                        } else {
                            tooltip.push(coloured(tr(host, "message.voicechat.group_members", &[]), "gray"));
                            tooltip.extend(members.iter().take(10).map(|m| coloured(format!("  {}", m.name), "gray")));
                            if members.len() > 10 {
                                tooltip.push(coloured(tr(host, "message.voicechat.more_members", &[&(members.len() - 10).to_string()]), "gray"));
                            }
                        }
                        Row { lock: g.has_password, heads: members.iter().map(|m| (m.uuid, m.name.clone())).collect(), tooltip, ..row(g.name.clone(), RowAct::Join(g.id, g.has_password)) }
                    })
                    .collect()
            }
            Page::Group => c
                .group
                .map(|g| c.members(g))
                .unwrap_or_default()
                .into_iter()
                .map(|m| Row {
                    heads: vec![(m.uuid, m.name.clone())],
                    volume: (Some(m.uuid) != c.own).then_some(Slider::Player(m.uuid)),
                    talking: !m.disabled_or_force_disabled() && c.talking(m.uuid),
                    deafened: m.disabled_or_force_disabled(),
                    ..row(m.name.clone(), RowAct::None)
                })
                .collect(),
            _ if self.device_page().is_some() => {
                let mic = self.device_page() == Some(true);
                let current = if mic { &c.cfg.microphone } else { &c.cfg.speaker };
                let icon = if mic { "microphone" } else { "speaker" };
                std::iter::once((String::new(), tr(host, if mic { "message.voicechat.default_microphone" } else { "message.voicechat.default_speaker" }, &[])))
                    .chain(self.devices.iter().map(|d| (d.clone(), d.clone())))
                    .map(|(id, label)| Row { icon: Some(icon), selected: *current == id, ..row(label, RowAct::Device(id)) })
                    .collect()
            }
            Page::Volumes { players: true } => {
                let filter = self.field_value(self.search_field).to_lowercase();
                let mut players: Vec<(Uuid, String)> = c.states.values().filter(|s| Some(s.uuid) != c.own).map(|s| (s.uuid, s.name.clone())).collect();
                if c.cfg.offline_player_volume_adjustment {
                    // SVC's offline players: anyone with a saved volume and a cached name.
                    let offline = c.cfg.player_volumes.keys().filter(|id| !id.is_nil() && !c.states.contains_key(id) && Some(**id) != c.own);
                    players.extend(offline.filter_map(|id| Some((*id, c.cfg.usernames.get(id)?.clone()))));
                }
                players.retain(|(_, name)| name.to_lowercase().contains(&filter));
                players.sort_by_key(|(_, name)| name.to_lowercase());
                players.into_iter().map(|(id, name)| Row { heads: vec![(id, name.clone())], volume: Some(Slider::Player(id)), ..row(name, RowAct::None) }).collect()
            }
            Page::Volumes { players: false } => {
                // SVC's createOtherEntries: "other" (unless searching), then each top-level
                // category with its children, opened ones only, or every match when searching.
                let filter = self.field_value(self.search_field).to_lowercase();
                let mut out = Vec::new();
                if filter.is_empty() {
                    let tooltip = vec![Text::literal(tr(host, "message.voicechat.other_volume.description", &[]))];
                    let other = Slider::Category(category_id("other").unwrap_or_default());
                    out.push(Row { volume: Some(other), icon: Some("other_volume"), tooltip, offset: true, ..row(tr(host, "message.voicechat.other_volume", &[]), RowAct::None) });
                }
                let name = |k: &VolumeCategory| k.name_key.as_deref().and_then(|key| host.translate(key)).unwrap_or_else(|| k.name.clone());
                let entry = |k: &VolumeCategory, indented: bool, arrow: Option<bool>| {
                    let tooltip = match (&k.description, &k.description_key) {
                        (Some(d), key) => vec![Text::literal(key.as_deref().and_then(|key| host.translate(key)).unwrap_or_else(|| d.clone()))],
                        _ => Vec::new(),
                    };
                    let act = if arrow.is_some() { RowAct::Expand(k.id.clone()) } else { RowAct::None };
                    Row { volume: category_id(&k.id).map(Slider::Category), category: Some(k.id.clone()), tooltip, indented, offset: !indented, arrow, ..row(name(k), act) }
                };
                let mut sorted: Vec<&VolumeCategory> = c.categories.values().collect();
                sorted.sort_by_key(|k| name(k).to_lowercase());
                let expanded = EXPANDED.lock().unwrap_or_else(|e| e.into_inner()).clone();
                for top in sorted.iter().filter(|k| crate::config::category_parent(&k.id, c.categories).is_none()) {
                    let children: Vec<&&VolumeCategory> = sorted.iter().filter(|k| crate::config::category_parent(&k.id, c.categories).is_some_and(|p| p.id == top.id)).collect();
                    if filter.is_empty() {
                        let open = expanded.contains(&top.id);
                        out.push(entry(top, false, (!children.is_empty()).then_some(open)));
                        if open {
                            out.extend(children.iter().map(|k| entry(k, true, None)));
                        }
                    } else {
                        let matching: Vec<_> = children.iter().filter(|k| name(k).to_lowercase().contains(&filter)).collect();
                        if name(top).to_lowercase().contains(&filter) || !matching.is_empty() {
                            out.push(entry(top, false, None));
                            out.extend(matching.iter().map(|k| entry(k, true, None)));
                        }
                    }
                }
                out
            }
            _ => Vec::new(),
        }
    }

    fn widgets(&self, host: &dyn ClientHost, c: &Ctx) -> Vec<Widget> {
        let ([l, t], [xs, ys], _) = self.layout();
        let cfg = &*c.cfg;
        let w = |rect: [f32; 4], kind, act, active, tooltip: Option<String>| Widget { rect, kind, act, active, tooltip: tooltip.map(Text::literal) };
        let on_off_word = |key: &str, on: bool| tr(host, &format!("{key}.{}", if on { "on" } else { "off" }), &[]);
        let on_off = |key: &str, on: bool| Some(tr(host, &format!("{key}.{}", if on { "enabled" } else { "disabled" }), &[]));
        let own = c.own.and_then(|id| c.states.get(&id));
        let (force_muted, force_disabled) = own.map_or((false, false), |s| (s.force_muted, s.force_disabled));
        let mute = |x: f32, y: f32| w([x, y, 20.0, 20.0], Kind::Icon("microphone_button", cfg.muted), Act::Mute, !force_muted, if force_muted { Some(tr(host, "message.voicechat.mute.forced", &[])) } else { on_off("message.voicechat.mute", cfg.muted) });
        let disable = |x: f32, y: f32| {
            // SVC's DisableTooltipSupplier and checkButtons: forced, then no speaker, then on/off.
            let tooltip = if force_disabled {
                Some(tr(host, "message.voicechat.disable.forced", &[]))
            } else if !c.can_enable {
                Some(tr(host, "message.voicechat.disable.speaker_unavailable", &[]))
            } else {
                on_off("message.voicechat.disable", cfg.disabled)
            };
            w([x, y, 20.0, 20.0], Kind::Icon("speaker_button", cfg.disabled || !c.can_enable), Act::Disable, c.can_enable && !force_disabled, tooltip)
        };
        // The microphone widgets the settings and the voice activation setup share.
        let gain = cfg.microphone_gain.round();
        let gain_slider = |r| Widget {
            tooltip: (gain > 10.0).then(|| coloured(tr(host, "message.voicechat.microphone_gain.warning", &["10"]), "red")),
            ..w(r, Kind::Slider(Slider::Gain, slider_of(cfg, Slider::Gain), tr(host, "message.voicechat.microphone_gain", &[&gain.to_string()]), if gain > 10.0 { RED } else { WHITE }), Act::None, true, None)
        };
        // SVC's AgcButton (80 wide) beside the gain slider, which it greys while Auto.
        let gain_row = |[x, y, ww, h]: [f32; 4]| {
            let auto = tr(host, "message.voicechat.gain.auto", &[]);
            let label = if cfg.automatic_gain_control {
                Text::literal(tr(host, "message.voicechat.gain", &[&auto]))
            } else {
                coloured(tr(host, "message.voicechat.gain", &[&tr(host, "message.voicechat.gain.manual", &[])]), "red")
            };
            let warning = (!cfg.automatic_gain_control).then(|| coloured(tr(host, "message.voicechat.gain.manual.warning", &[]), "red"));
            let mut slider = gain_slider([x + 81.0, y, ww - 81.0, h]);
            slider.active = !cfg.automatic_gain_control;
            vec![Widget { tooltip: warning, ..w([x, y, 80.0, h], Kind::Label(label), Act::Agc, true, None) }, slider]
        };
        let denoiser = |r| w(r, Kind::Button(tr(host, "message.voicechat.denoiser", &[&on_off_word("message.voicechat.denoiser", cfg.denoiser)])), Act::Denoiser, true, None);
        let testing = c.shared().is_some_and(|s| s.mic_test.load(Relaxed));
        // SVC: `client == null || client.getSoundManager() != null`.
        let mic_test_ok = c.session.is_none() || c.can_enable;
        let mic_test = |r| Widget {
            tooltip: Some(if !mic_test_ok {
                coloured(tr(host, "message.voicechat.mic_test_unavailable", &[]), "red")
            } else {
                Text::literal(tr(host, if testing { "message.voicechat.mic_test.enabled" } else { "message.voicechat.mic_test.disabled" }, &[]))
            }),
            ..w(r, Kind::Icon("microphone_button", !testing), Act::MicTest, mic_test_ok, None)
        };
        let vad_word = tr(host, if cfg.vad { "message.voicechat.voice_activation_detection.auto" } else { "message.voicechat.voice_activation_detection.manual" }, &[]);
        let vad = |r| w(r, Kind::Button(tr(host, "message.voicechat.voice_activation_detection", &[&vad_word])), Act::Vad, true, None);
        let voice = cfg.activation == Activation::Voice;
        let threshold_slider = |r, active: bool| {
            let db = cfg.voice_activation_threshold.round();
            let threshold = slider_of(cfg, Slider::Threshold);
            Widget {
                tooltip: (active && threshold >= 1.0).then(|| coloured(tr(host, "message.voicechat.voice_activation.disabled", &[]), "red")),
                ..w(r, Kind::Slider(Slider::Threshold, threshold, tr(host, "message.voicechat.voice_activation", &[&db.to_string()]), if db >= -10.0 { RED } else { WHITE }), Act::None, active, None)
            }
        };
        let key_label = |id: &'static str, label_key: &str| {
            let name = key_name(host, &bound_key(host, id));
            let ptt = tr(host, label_key, &[]);
            if self.listening == Some(id) {
                let mut key = TextStyle::default();
                key.color = Some("white".into());
                key.underlined = Some(true);
                Text::literal(format!("{ptt}: ")).append(coloured("> ", "yellow").append(Text::literal(name).with_style(key)).append(Text::literal(" <")))
            } else {
                Text::literal(format!("{ptt}: {name}"))
            }
        };
        let mut out = match self.page {
            Page::Main => {
                let y = t + ys - 26.0;
                let groups = c.groups_enabled && c.session.is_some();
                let recording = c.recording().is_some();
                let record = c.session.filter(|s| recording || s.init.allow_recording).map(|_| {
                    let tip = tr(host, if recording { "message.voicechat.recording.enabled" } else { "message.voicechat.recording.disabled" }, &[]);
                    w([l + xs - 48.0, y, 20.0, 20.0], Kind::Icon("record_button", recording), Act::Record, true, Some(tip))
                });
                record.into_iter().chain([
                    mute(l + 6.0, y),
                    disable(l + 28.0, y),
                    w([l + 50.0, y, 20.0, 20.0], Kind::Icon("adjust_volumes", false), Act::Volumes, true, Some(tr(host, "message.voicechat.adjust_volumes", &[]))),
                    w([l + xs - 26.0, y, 20.0, 20.0], Kind::Icon("hide_button", cfg.hide_icons), Act::Hide, true, on_off("message.voicechat.hide_icons", cfg.hide_icons)),
                    w([l + 6.0, t + 21.0, 75.0, 20.0], Kind::Button(tr(host, "message.voicechat.settings", &[])), Act::Settings, true, None),
                    w([l + xs - 80.0, t + 21.0, 75.0, 20.0], Kind::Button(tr(host, "message.voicechat.group", &[])), Act::Groups, groups, None),
                ])
                .collect()
            }
            Page::Settings => {
                let (x, width) = (l + 10.0, 228.0);
                let row = |i: f32| t + 20.0 + 21.0 * i;
                let pct = format!("{}%", (cfg.voice_chat_volume * 100.0).round());
                let mut out = vec![
                    w([x, row(0.0), width, 20.0], Kind::Slider(Slider::Volume, slider_of(cfg, Slider::Volume), tr(host, "message.voicechat.voice_chat_volume", &[&pct]), WHITE), Act::None, true, None),
                    denoiser([x, row(2.0), width, 20.0]),
                    mic_test([x, row(3.0), 20.0, 20.0]),
                    w(
                        [x + 21.0, row(3.0), width - 21.0, 20.0],
                        Kind::Button(tr(host, "message.voicechat.activation_type", &[&tr(host, if voice { "message.voicechat.activation_type.voice" } else { "message.voicechat.activation_type.ptt" }, &[])])),
                        Act::Activation,
                        true,
                        None,
                    ),
                ];
                out.extend(gain_row([x, row(1.0), width, 20.0]));
                if voice {
                    out.push(vad([x, row(4.0), width, 20.0]));
                } else {
                    out.push(w([x, row(4.0), width, 20.0], Kind::Label(key_label("push_to_talk", "message.voicechat.activation_type.ptt")), Act::Ptt, true, Some(tr(host, "message.voicechat.press_to_reassign_key", &[]))));
                }
                out.push(threshold_slider([x, row(5.0), width, 20.0], voice && !cfg.vad));
                let kind = tr(host, &format!("message.voicechat.audio_type.{}", cfg.audio_type.name().to_lowercase()), &[]);
                out.push(w([x, row(6.0), width, 20.0], Kind::Button(tr(host, "message.voicechat.audio_type", &[&kind])), Act::AudioType, true, None));
                let half = width / 2.0 - 1.0;
                out.push(w([x, row(7.0), half, 20.0], Kind::Button(tr(host, "message.voicechat.select_microphone", &[])), Act::Devices(true), true, None));
                out.push(w([l + 248.0 / 2.0 + 1.0, row(7.0), half, 20.0], Kind::Button(tr(host, "message.voicechat.select_speaker", &[])), Act::Devices(false), true, None));
                out.push(w([x, row(8.0), half, 20.0], Kind::Button(tr(host, "cloth_config.voicechat.config.recording_destination", &[])), Act::RecordingFolder, true, None));
                // Ours: the quick player volume key, beside it.
                out.push(w([l + 248.0 / 2.0 + 1.0, row(8.0), half, 20.0], Kind::Label(key_label(QUICK_VOLUME, "message.voicechat.quick_volume_key")), Act::QuickVolumeKey, true, Some(tr(host, "message.voicechat.quick_volume_key.tooltip", &[]))));
                out.push(w([x, row(9.0), half, 20.0], Kind::Button(tr(host, "message.voicechat.touch_buttons", &[])), Act::TouchButtons, true, None));
                let icons = tr(host, if cfg.old_icons { "message.voicechat.icons.old" } else { "message.voicechat.icons.new" }, &[]);
                out.push(w([l + 248.0 / 2.0 + 1.0, row(9.0), half, 20.0], Kind::Button(tr(host, "message.voicechat.icons", &[&icons])), Act::OldIcons, true, None));
                out
            }
            Page::JoinGroup => vec![w([l + 7.0, t + ys - 27.0, xs - 14.0, 20.0], Kind::Button(tr(host, "message.voicechat.create_group_button", &[])), Act::OpenCreate, true, None)],
            Page::Group => {
                let y = t + ys - 27.0;
                vec![
                    mute(l + 7.0, y),
                    disable(l + 30.0, y),
                    w([l + 53.0, y, 20.0, 20.0], Kind::Icon("group_hud_button", cfg.show_group_hud), Act::GroupHud, !cfg.hide_icons, on_off("message.voicechat.show_group_hud", cfg.show_group_hud)),
                    w([l + xs - 27.0, y, 20.0, 20.0], Kind::Icon("leave", false), Act::Leave, true, Some(tr(host, "message.voicechat.leave_group", &[]))),
                ]
            }
            Page::TouchButtons => {
                let word = |key: &str| tr(host, &format!("message.voicechat.touch_buttons.{key}"), &[]);
                let place = crate::talk::place(self.picked);
                let size = tr(host, "message.voicechat.touch_buttons.size", &[&format!("{:.0}%", place.scale * 100.0)]);
                let b = |x: f32, y: f32, ww: f32, label, act, active| w([l + x, t + y, ww, 20.0], Kind::Button(label), act, active, None);
                vec![
                    b(0.0, 20.0, 100.0, word(if self.picked == TouchButton::Talk { "talk" } else { "menu" }), Act::TouchPick, true),
                    b(102.0, 20.0, 100.0, word(if place.on { "on" } else { "off" }), Act::TouchShow, true),
                    b(0.0, 42.0, 20.0, "-".into(), Act::TouchSize(false), place.on),
                    b(22.0, 42.0, 56.0, size, Act::None, false),
                    b(80.0, 42.0, 20.0, "+".into(), Act::TouchSize(true), place.on),
                    b(102.0, 42.0, 49.0, word("reset"), Act::TouchReset, true),
                    b(153.0, 42.0, 49.0, word("done"), Act::Back, true),
                ]
            }
            Page::Devices { .. } => vec![w([l + 7.0, t + ys - 27.0, xs - 14.0, 20.0], Kind::Button(tr(host, "message.voicechat.back", &[])), Act::Back, true, None)],
            Page::Volumes { players } => {
                // SVC's tabs above the panel; the one showing is greyed.
                let (y, tw) = (t - 22.0, (xs - 2.0) / 2.0);
                vec![
                    w([l, y, tw, 20.0], Kind::Button(tr(host, "message.voicechat.volume_tab.players", &[])), Act::Tab(true), !players, None),
                    w([l + xs - tw, y, tw, 20.0], Kind::Button(tr(host, "message.voicechat.volume_tab.other", &[])), Act::Tab(false), players, None),
                ]
            }
            Page::CreateGroup => {
                                let kind = tr(host, type_key(self.group_type), &[]);
                vec![
                    w(
                        [l + 6.0, t + 74.0, xs - 12.0, 20.0],
                        Kind::Button(format!("{}: {kind}", tr(host, "message.voicechat.group_type", &[]))),
                        Act::GroupType,
                        true,
                        Some(tr(host, &format!("{}.description", type_key(self.group_type)), &[])),
                    ),
                    w([l + 6.0, t + ys - 27.0, xs - 12.0, 20.0], Kind::Button(tr(host, "message.voicechat.create", &[])), Act::Create, self.can_submit(), None),
                ]
            }
            Page::RecordingFolder => {
                let (y, half) = (t + ys - 27.0, (xs - 14.0) / 3.0 - 2.0);
                vec![
                    w([l + 7.0, y, half, 20.0], Kind::Button(tr(host, "message.voicechat.open_folder", &[])), Act::OpenFolder, true, None),
                    w([l + 7.0 + half + 3.0, y, half, 20.0], Kind::Button(tr(host, "message.voicechat.default_folder", &[])), Act::DefaultFolder, !self.field_value(self.name_field).is_empty(), None),
                    w([l + 7.0 + 2.0 * (half + 3.0), y, half, 20.0], Kind::Button(tr(host, "gui.done", &[])), Act::Back, true, None),
                ]
            }
            Page::Password(_) => {
                vec![w([l + 7.0, t + ys - 27.0, xs - 14.0, 20.0], Kind::Button(tr(host, "message.voicechat.join_group", &[])), Act::Join, self.can_submit(), None)]
            }
            Page::Onboarding(step) => {
                // SVC's OnboardingScreenBase: Back (Cancel on the first) on the left, the next step on the right.
                let (bottom, half) = (t + ys - 20.0, xs / 2.0 - 4.0);
                let back_label = tr(host, if step == Step::Intro { "message.voicechat.onboarding.cancel" } else { "message.voicechat.onboarding.back" }, &[]);
                let back = |wide: bool| w([l, bottom, if wide { xs } else { half }, 20.0], Kind::Button(back_label.clone()), Act::Back, true, None);
                let positive = |key: &str, act| w([l + xs / 2.0 + 4.0, bottom, half, 20.0], Kind::Button(tr(host, key, &[])), act, true, None);
                let next = positive("message.voicechat.onboarding.next", Act::Onboard(step.next()));
                match step {
                    Step::Intro => vec![
                        w([l, bottom - 48.0, xs, 20.0], Kind::Button(tr(host, "message.voicechat.onboarding.introduction.skip", &[])), Act::Onboard(Step::Skip), true, None),
                        back(false),
                        next,
                    ],
                    Step::Skip => vec![back(false), positive("message.voicechat.onboarding.confirm", Act::Finish)],
                    Step::Speaker | Step::Mic => vec![back(false), next],
                    Step::Activation => vec![
                        w([l, bottom - 28.0, half, 20.0], Kind::Button(tr(host, "message.voicechat.onboarding.activation.ptt.name", &[])), Act::Choose(Activation::Ptt), true, None),
                        w([l + xs / 2.0 + 4.0, bottom - 28.0, half, 20.0], Kind::Button(tr(host, "message.voicechat.onboarding.activation.voice.name", &[])), Act::Choose(Activation::Voice), true, None),
                        back(true),
                    ],
                    Step::Ptt => vec![w([l + 40.0, ptt_button_y(t, ys), xs - 80.0, 20.0], Kind::Label(key_label("push_to_talk", "message.voicechat.activation_type.ptt")), Act::Ptt, true, None), back(false), next],
                    Step::Voice => {
                        // SVC's VoiceActivationOnboardingScreen.
                        let b = t + ys - 16.0 - 20.0 - 15.0;
                        let mut out = gain_row([l, b - 66.0, xs - 1.0, 20.0]);
                        out.extend([
                            denoiser([l, b - 44.0, xs, 20.0]),
                            vad([l + 22.0, b - 22.0, xs - 22.0, 20.0]),
                            mic_test([l, b - 22.0, 20.0, 20.0]),
                            threshold_slider([l, b, xs, 20.0], !cfg.vad),
                            back(false),
                            next,
                        ]);
                        out
                    }
                    Step::Final => vec![back(false), positive("message.voicechat.onboarding.final.finish_setup", Act::Finish)],
                }
            }
        };
        // Our addition: a small back button in the title bar, level with the title (device lists
        // already have SVC's Back button).
        if self.page.parent().is_some() && self.device_page().is_none() && self.page != Page::TouchButtons {
            let (x, y) = if self.is_list() { (l + 4.0, t + 2.0) } else { (l + 5.0, t + 4.0) };
            out.push(w([x, y, 15.0, 13.0], Kind::Back, Act::Back, true, Some(tr(host, "message.voicechat.back", &[]))));
        }
        // Ours too: a phone has no Escape key.
        if self.page == Page::Main {
            out.push(w([l + xs - 20.0, t + 4.0, 15.0, 13.0], Kind::Close, Act::Close, true, Some(tr(host, "message.voicechat.close", &[]))));
        }
        out
    }

    fn draw_panel(&self, draw: &mut dyn DrawContext) {
        if let Page::Onboarding(_) | Page::TouchButtons = self.page {
            return;
        }
        let (o, [w, h], units) = self.layout();
        if self.is_list() {
            // Our list panel: a header, one list unit repeated, a footer.
            let volumes = matches!(self.page, Page::Volumes { .. });
            let (name, footer) = if volumes { (format!("{MOD_ID}:gui/volumes_panel"), 8.0) } else { (format!("{MOD_ID}:gui/list_panel"), FOOTER) };
            let mut ok = draw.sprite(&name, [0.0, 0.0, w, HEADER], [o[0], o[1], w, HEADER], None);
            for i in 0..units as usize {
                ok &= draw.sprite(&name, [0.0, HEADER, w, UNIT], [o[0], o[1] + HEADER + UNIT * i as f32, w, UNIT], None);
            }
            ok &= draw.sprite(&name, [0.0, HEADER + UNIT, w, footer], [o[0], o[1] + HEADER + UNIT * units, w, footer], None);
            if volumes {
                draw.sprite(&icon_sprite("search"), [0.0, 0.0, 12.0, 12.0], [o[0] + 10.0, o[1] + HEADER + 4.0, 12.0, 12.0], None);
            }
            if ok {
                return;
            }
        } else {
            let bg = match self.page {
                Page::Main => "voice_chat",
                Page::Settings => "voice_chat_settings",
                Page::RecordingFolder => "recording_folder",
                Page::CreateGroup => "create_group",
                _ => "enter_password",
            };
            if draw.sprite(&format!("{MOD_ID}:gui/{bg}"), [0.0, 0.0, w, h], [o[0], o[1], w, h], None) {
                return;
            }
        }
        draw.fill([o[0], o[1], w, h], 0xFFC6_C6C6);
    }

    pub fn draw(&mut self, draw: &mut dyn DrawContext, host: &dyn ClientHost, c: &Ctx, mouse: [f32; 2]) {
        let screen = draw.size();
        self.screen = screen;
        self.place_fields();
        if self.page == Page::TouchButtons {
            // The game stays in sight, with Starling's controls as plain squares.
            draw.fill([0.0, 0.0, screen[0], screen[1]], 0x6000_0000);
            for &control in &self.controls {
                draw.fill(crate::talk::other_rect(control, screen), 0x60C0_C0C0);
            }
        } else {
            draw.draw_menu_background([0.0, 0.0, screen[0], screen[1]], true);
        }
        self.draw_panel(draw);
        let (o, [w, _], _) = self.layout();
        let centred = |draw: &mut dyn DrawContext, s: &str, y: f32| {
            let tw = draw.text_width(s);
            draw.text(s, [o[0] + ((w - tw) / 2.0).floor(), o[1] + y], FONT_COLOR, false);
        };
        match self.page {
            Page::Main => centred(draw, &tr(host, "gui.voicechat.voice_chat.title", &[]), 7.0),
            Page::TouchButtons => {
                let hint = tr(host, "message.voicechat.touch_buttons.hint", &[]);
                draw.text(&hint, [((screen[0] - draw.text_width(&hint)) / 2.0).floor(), o[1] + 4.0], WHITE, true);
            }
            Page::Settings => centred(draw, &tr(host, "gui.voicechat.voice_chat_settings.title", &[]), 7.0),
            Page::JoinGroup => centred(draw, &tr(host, "message.voicechat.join_create_group", &[]), 5.0),
            Page::Group => {
                let title = c.group.and_then(|g| c.groups.get(&g)).map_or_else(|| tr(host, "gui.voicechat.group.title", &[]), |g| group_title(host, g));
                centred(draw, &title, 5.0);
            }
            Page::Devices { mic } => centred(draw, &tr(host, if mic { "gui.voicechat.select_microphone.title" } else { "gui.voicechat.select_speaker.title" }, &[]), 5.0),
            Page::Volumes { .. } => {
                centred(draw, &tr(host, "gui.voicechat.adjust_volume.title", &[]), 5.0);
            }
            Page::CreateGroup => {
                centred(draw, &tr(host, "message.voicechat.create_group", &[]), 7.0);
                draw.text(&tr(host, "message.voicechat.group_name", &[]), [o[0] + 8.0, o[1] + 21.0], FONT_COLOR, false);
                draw.text(&tr(host, "message.voicechat.optional_password", &[]), [o[0] + 8.0, o[1] + 47.0], FONT_COLOR, false);
            }
            Page::Password(_) => {
                centred(draw, &tr(host, "message.voicechat.enter_group_password", &[]), 7.0);
                draw.text(&tr(host, "message.voicechat.password", &[]), [o[0] + 8.0, o[1] + 21.0], FONT_COLOR, false);
            }
            Page::Onboarding(step) => self.draw_onboarding(draw, host, &*c.cfg, step),
            Page::RecordingFolder => {
                centred(draw, &tr(host, "cloth_config.voicechat.config.recording_destination", &[]), 7.0);
                draw.text(&tr(host, "message.voicechat.recording_folder.hint", &[]), [o[0] + 8.0, o[1] + 50.0], FONT_COLOR, false);
            }
        }
        let mut tooltip: Vec<Text> = Vec::new();
        if self.is_list() {
            // Rows can go while scrolled down (a group removed, a player leaving).
            let rows = self.rows(host, c);
            self.scroll = self.scroll.min(max_scroll(self.list_area(), rows.len()));
            let (t, sliders) = self.draw_rows(draw, host, c, mouse, rows);
            tooltip = t;
            self.row_sliders = sliders;
        }
        for wd in self.widgets(host, c) {
            let hovered = over(wd.rect, mouse);
            let [x, y, ww, wh] = wd.rect;
            match &wd.kind {
                Kind::Button(label) => {
                    button(draw, wd.rect, &Text::literal(label.clone()), wd.active, wd.active && hovered);
                }
                Kind::Label(label) => {
                    button(draw, wd.rect, label, wd.active, wd.active && hovered);
                }
                Kind::Back => {
                    button(draw, wd.rect, &Text::literal(""), true, hovered);
                    draw.sprite(&icon_sprite("back"), [0.0, 0.0, 11.0, 9.0], [x + 2.0, y + 2.0, 11.0, 9.0], None);
                }
                Kind::Close => {
                    button(draw, wd.rect, &Text::literal(""), true, hovered);
                    draw.sprite(&format!("{MOD_ID}:icons/close"), [0.0, 0.0, 9.0, 9.0], [x + 3.0, y + 2.0, 9.0, 9.0], None);
                }
                Kind::Icon(name, on) => {
                    button(draw, wd.rect, &Text::literal(""), wd.active, wd.active && hovered);
                    let sheet = !matches!(*name, "adjust_volumes" | "leave");
                    let src = match (sheet, wd.active, on) {
                        (false, ..) => [0.0, 0.0, 16.0, 16.0],
                        (true, false, _) => [0.0, 16.0, 16.0, 16.0],
                        (true, true, true) => [16.0, 0.0, 16.0, 16.0],
                        (true, true, false) => [0.0, 0.0, 16.0, 16.0],
                    };
                    let tint = (!sheet && !wd.active).then_some(0xFF80_8080);
                    draw.sprite(&icon_sprite(name), src, [x + 2.0, y + 2.0, 16.0, 16.0], tint);
                }
                Kind::Slider(id, value, label, colour) => {
                    let highlighted = wd.active && (hovered || self.drag.is_some_and(|d| d.0 == *id));
                    draw.gui_nine_slice(if highlighted { "widget/slider_highlighted" } else { "widget/slider" }, wd.rect, WHITE);
                    if *id == Slider::Threshold {
                        // The microphone's level under the threshold handle (SVC's VoiceActivationSlider).
                        let level = c.shared().map_or(0.0, |s| f32::from_bits(s.level.load(Relaxed))).clamp(0.0, 1.0);
                        if level > 0.0 {
                            draw.sprite(&format!("{MOD_ID}:gui/voice_activation_slider"), [0.0, 0.0, METER_WIDTH * level, 18.0], [x + 1.0, y + 1.0, (ww - 2.0) * level, 18.0], None);
                        }
                        if !wd.active {
                            continue;
                        }
                    }
                    let handle = if highlighted { "widget/slider_handle_highlighted" } else { "widget/slider_handle" };
                    draw.gui_nine_slice(handle, [x + (*value as f32 * (ww - 8.0)).floor(), y, 8.0, 20.0], WHITE);
                    let lw = draw.text_width(label);
                    draw.text(label, [x + ((ww - lw) / 2.0).floor(), y + (wh - 8.0) / 2.0], if wd.active { *colour } else { GREY }, true);
                }
            }
            if hovered && let Some(t) = wd.tooltip {
                tooltip = vec![t];
            }
        }
        if self.page == Page::TouchButtons {
            for b in TouchButton::ALL {
                let Some(r) = crate::talk::rect(b, screen) else { continue };
                if b == self.picked {
                    draw.fill([r[0] - 2.0, r[1] - 2.0, r[2] + 4.0, r[3] + 4.0], 0xA0FF_FFFF);
                }
                crate::talk::draw(draw, b, r, false, false);
            }
        }
        // SVC's recording time between the buttons, with the disk estimate on hover.
        if let (Page::Main, Some((time, storage))) = (self.page, c.recording()) {
            let (o, [w, h], _) = self.layout();
            let area = [o[0] + 72.0, o[1] + h - 26.0, w - 122.0, 20.0];
            let tw = draw.text_width(&time);
            draw.text(&time, [area[0] + ((area[2] - tw) / 2.0).floor(), area[1] + 6.0], DARK_RED, false);
            if over(area, mouse) {
                tooltip = vec![Text::literal(tr(host, "message.voicechat.storage_size", &[&storage]))];
            }
        }
        if !tooltip.is_empty() {
            let _ = draw.gui_tooltip(&tooltip, mouse);
        }
    }

    /// SVC's onboarding text: the bold title at the top, the description wrapped under it.
    fn draw_onboarding(&self, draw: &mut dyn DrawContext, host: &dyn ClientHost, cfg: &ClientConfig, step: Step) {
        let ([_, top], [width, height], _) = self.layout();
        let mid = self.screen[0] / 2.0;
        let key = |id: &str| key_name(host, &bound_key(host, id));
        let k = |s: &str, args: &[&str]| tr(host, s, args);
        let (title, description) = match step {
            Step::Intro => (k("message.voicechat.onboarding.introduction.title", &["Voice Chat"]), k("message.voicechat.onboarding.introduction.description", &[])),
            Step::Skip => (k("message.voicechat.onboarding.skip.title", &[]), k("message.voicechat.onboarding.skip.description", &[])),
            Step::Speaker => (k("message.voicechat.onboarding.speaker", &[]), String::new()),
            Step::Mic => (k("message.voicechat.onboarding.microphone", &[]), String::new()),
            Step::Activation => (
                k("message.voicechat.onboarding.activation.title", &[]),
                format!(
                    "{}\n\n{}\n\n{}",
                    k("message.voicechat.onboarding.activation", &[]),
                    k("message.voicechat.onboarding.activation.ptt", &[&k("message.voicechat.onboarding.activation.ptt.name", &[])]),
                    k("message.voicechat.onboarding.activation.voice", &[&k("message.voicechat.onboarding.activation.voice.name", &[])]),
                ),
            ),
            Step::Ptt => (k("message.voicechat.onboarding.ptt.title", &[]), k("message.voicechat.onboarding.ptt.description", &[])),
            Step::Voice => (k("message.voicechat.onboarding.voice.title", &[]), k("message.voicechat.onboarding.voice.description", &[])),
            Step::Final => {
                let how = if cfg.activation == Activation::Voice {
                    k("message.voicechat.onboarding.final.description.voice", &[&key("mute_microphone")])
                } else {
                    k("message.voicechat.onboarding.final.description.ptt", &[&key("push_to_talk")])
                };
                let success = k("message.voicechat.onboarding.final.description.success", &[&key("voice_chat")]);
                (k("message.voicechat.onboarding.final", &[]), format!("{success}\n\n{how}\n\n{}", k("message.voicechat.onboarding.final.description.configuration", &[])))
            }
        };
        let mut bold = TextStyle::default();
        bold.bold = Some(true);
        // Bold glyphs are a pixel wider each.
        let tw = draw.text_width(&title) + title.chars().count() as f32;
        let title = Text::literal(title).with_style(bold);
        styled(draw, &title, [mid - (tw / 2.0).floor(), top], true);
        for (i, line) in wrap(&description, width, |s| draw.text_width(s)).into_iter().enumerate() {
            let lw = draw.text_width(&line);
            styled(draw, &Text::literal(line), [mid - (lw / 2.0).floor(), top + 9.0 + 20.0 + i as f32 * 10.0], true);
        }
        if step == Step::Ptt {
            let label = k("message.voicechat.onboarding.ptt.button_description", &[]);
            let lw = draw.text_width(&label);
            styled(draw, &Text::literal(label), [mid - (lw / 2.0).floor(), ptt_button_y(top, height) - 9.0 - 8.0], true);
        }
    }

    /// Draws the list rows; answers the hovered row's tooltip.
    fn draw_rows(&self, draw: &mut dyn DrawContext, host: &dyn ClientHost, c: &Ctx, mouse: [f32; 2], rows: Vec<Row>) -> (Vec<Text>, Vec<(Slider, [f32; 4])>) {
        let area = self.list_area();
        if rows.is_empty() {
            let empty = match self.page {
                Page::JoinGroup => tr(host, "message.voicechat.no_groups", &[]),
                Page::Volumes { .. } if !self.field_value(self.search_field).is_empty() => tr(host, "message.voicechat.search_empty", &[]),
                Page::Volumes { players: true } => tr(host, "message.voicechat.no_players", &[]),
                _ => String::new(),
            };
            let tw = draw.text_width(&empty);
            let y = match self.page {
                // SVC centres it on the whole list, search row included.
                Page::Volumes { .. } => { let (o, _, units) = self.layout(); o[1] + HEADER + (units * UNIT / 2.0).floor() - 4.0 }
                _ => area[1] + area[3] / 2.0 - 4.0,
            };
            draw.text(&empty, [((self.screen[0] - tw) / 2.0).floor(), y.floor()], GREY, true);
            return (Vec::new(), Vec::new());
        }
        let bar = scroll_bar(area, rows.len(), self.scroll);
        let mut tooltip = Vec::new();
        let mut sliders = Vec::new();
        let mut rows = Some(rows);
        let _ = draw.with_scissor(area, &mut |draw| for (i, row) in rows.take().into_iter().flatten().enumerate() {
            let r = [area[0], area[1] + 4.0 + ROW * i as f32 - self.scroll, area[2], ROW - 4.0];
            if r[1] > area[1] + area[3] || r[1] + r[3] < area[1] {
                continue;
            }
            let hovered = over(area, mouse) && over(r, mouse);
            if matches!(self.page, Page::Volumes { .. }) {
                if hovered {
                    tooltip = row.tooltip.clone();
                }
                sliders.extend(self.draw_volume_row(draw, host, c, &row, r, mouse));
                continue;
            }
            let clickable = row.act != RowAct::None;
            draw.fill(r, if row.selected { ROW_SELECTED } else if hovered && clickable { ROW_HOVER } else { ROW_FILL });
            let mid = r[1] + r[3] / 2.0;
            let mut x = r[0] + 4.0;
            if self.page == Page::Group {
                // The member's head, outlined while they talk, with a speaker-off badge when deafened.
                let size = r[3] - 8.0;
                member_icon(draw, row.heads[0].0, [x, r[1] + 4.0], size / 10.0, row.talking, row.deafened);
                x += size + 4.0;
                // SVC's GroupEntry: another member's volume slider on the right. Always: a finger can't hover.
                if let Some(s) = row.volume {
                    let sw = (r[2] - (4.0 + size + 4.0 + draw.text_width(&row.label) + 4.0 + 4.0)).min(100.0);
                    if sw > 16.0 {
                        let sr = [r[0] + r[2] - sw - 4.0, mid - 10.0, sw, 20.0];
                        draw_volume_slider(draw, host, c, s, sr, mouse, self.drag.is_some_and(|d| d.0 == s));
                        sliders.push((s, sr));
                    }
                }
            }
            if let Some(icon) = row.icon {
                draw.sprite(&icon_sprite(icon), [0.0, 0.0, 16.0, 16.0], [x, mid - 8.0, 16.0, 16.0], None);
                if row.selected {
                    draw.sprite(&icon_sprite("device_selected"), [0.0, 0.0, 16.0, 16.0], [x, mid - 8.0, 16.0, 16.0], None);
                }
                x += 20.0;
            }
            if row.lock {
                draw.sprite(&icon_sprite("lock"), [0.0, 0.0, 16.0, 16.0], [x, mid - 8.0, 16.0, 16.0], None);
                x += 20.0;
            }
            draw.text(&row.label, [x, (mid - 4.0).floor()], WHITE, false);
            // SVC's SpeakerAudioDeviceEntry: a test button on the chosen speaker. Always: a finger can't hover.
            if row.selected && self.device_page() == Some(false) {
                let b = test_button(r);
                let on = over(b, mouse);
                button(draw, b, &Text::literal(""), true, on);
                draw.sprite(&icon_sprite("test_speaker"), [0.0, 0.0, 16.0, 16.0], [b[0] + 2.0, b[1] + 2.0, 16.0, 16.0], None);
                if on {
                    tooltip = vec![Text::literal(tr(host, "message.voicechat.test_speaker", &[]))];
                    continue;
                }
            }
            if self.page == Page::JoinGroup {
                // Members' heads from the right, two rows of 12 px, as many as fit beside the name.
                let name_end = x + draw.text_width(&row.label) + 4.0;
                let per_row = ((r[0] + r[2] - 4.0 - name_end) / 13.0).floor().max(0.0) as usize;
                for (j, (id, _)) in row.heads.iter().take(per_row * 2).enumerate() {
                    let hx = r[0] + r[2] - 16.0 - (j / 2) as f32 * 13.0;
                    let hy = mid - 13.0 + (j % 2) as f32 * 13.0;
                    head(draw, *id, [hx, hy, 12.0, 12.0]);
                }
            }
            if hovered {
                tooltip = row.tooltip;
            }
        });
        if let Some((track, thumb)) = bar {
            draw.gui_nine_slice("widget/scroller_background", track, WHITE);
            draw.gui_nine_slice("widget/scroller", [thumb[0], thumb[1].floor(), thumb[2], thumb[3]], WHITE);
        }
        (tooltip, sliders)
    }

    /// SVC's VolumeEntry: a 24 px face (or the other-sounds icon), the name, and a 90 px slider.
    fn draw_volume_row(&self, draw: &mut dyn DrawContext, host: &dyn ClientHost, c: &Ctx, row: &Row, r: [f32; 4], mouse: [f32; 2]) -> Option<(Slider, [f32; 4])> {
        // SVC's VolumeEntry: children sit 4 px in, joined to the row above by a grey line.
        let r = if row.indented {
            draw.fill([r[0], r[1] - 4.0, 4.0, r[3] + 4.0], 0xFFA0_A0A0);
            [r[0] + 4.0, r[1], r[2] - 4.0, r[3]]
        } else {
            r
        };
        draw.fill(r, ROW_FILL);
        let sr = [r[0] + r[2] - 90.0 - 4.0, r[1] + ((r[3] - 20.0) / 2.0).floor(), 90.0, 20.0];
        let skin = [r[0] + if row.offset { 8.0 } else { 4.0 }, r[1] + ((r[3] - 24.0) / 2.0).floor(), 24.0, 24.0];
        let icon = row.category.as_ref().and_then(|id| c.categories.get(id)?.icon.as_ref());
        match (icon, row.icon.or(row.category.as_ref().map(|_| "other_volume")), row.heads.first()) {
            // A plugin's 16x16 icon at 24 px, pixel by pixel (`icon[x * 16 + y]`, ARGB).
            (Some(px), ..) => {
                let edge = |i: usize| skin[0] + (i as f32 * 1.5).floor();
                for (i, argb) in px.iter().enumerate().filter(|(_, p)| **p >> 24 != 0) {
                    let (x, y) = (i / 16, i % 16);
                    draw.fill([edge(x), skin[1] + (y as f32 * 1.5).floor(), edge(x + 1) - edge(x), ((y + 1) as f32 * 1.5).floor() - (y as f32 * 1.5).floor()], *argb);
                }
            }
            (None, Some(name), _) => {
                draw.sprite(&icon_sprite(name), [0.0, 0.0, 24.0, 24.0], skin, None);
            }
            (None, None, Some((id, _))) => head(draw, *id, skin),
            _ => {}
        }
        if let Some(open) = row.arrow {
            // 6x6 arrows: right when closed, down when open; lighter while the row (not its slider) is hovered.
            let lit = over(r, mouse) && !over(sr, mouse);
            let src = [if lit { 6.0 } else { 0.0 }, if open { 6.0 } else { 0.0 }, 6.0, 6.0];
            draw.sprite(&icon_sprite("category_arrow"), src, [r[0] + 1.0, r[1] + ((r[3] - 6.0) / 2.0).floor(), 6.0, 6.0], None);
        }
        let s = row.volume?;
        // The name, cut to the room left of the slider (SVC scrolls it instead).
        let text_x = skin[0] + 24.0 + 4.0;
        let room = sr[0] - 4.0 - text_x;
        let text_y = r[1] + ((r[3] - 8.0) / 2.0).floor();
        let over_by = draw.text_width(&row.label) - room;
        if over_by > 0.0 {
            // Vanilla's scrolling text: eases back and forth over the hidden part.
            let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64());
            let period = (over_by as f64 * 0.5).max(3.0);
            let f = (std::f64::consts::FRAC_PI_2 * (std::f64::consts::TAU * secs / period).cos()).sin() / 2.0 + 0.5;
            let _ = draw.with_scissor([text_x, text_y - 1.0, room, 10.0], &mut |draw| draw.text(&row.label, [text_x - (f * over_by as f64).round() as f32, text_y], WHITE, false));
        } else {
            draw.text(&row.label, [text_x, text_y], WHITE, false);
        }
        draw_volume_slider(draw, host, c, s, sr, mouse, self.drag.is_some_and(|d| d.0 == s));
        Some((s, sr))
    }

    /// Whether the server would take the group name and password typed (SVC's `GroupEditBox` rules).
    fn can_submit(&self) -> bool {
        let (name, password) = (self.field_value(self.name_field), self.field_value(self.password_field));
        match self.page {
            Page::CreateGroup => !name.is_empty() && valid_group_name(&name) && (password.is_empty() || valid_group_password(&password)),
            _ => !password.is_empty() && valid_group_password(&password),
        }
    }

    fn submit(&mut self) {
        if !self.can_submit() {
            return;
        }
        match self.page {
            Page::CreateGroup => {
                let name = self.field_value(self.name_field);
                if name.is_empty() {
                    return;
                }
                let password = self.field_value(self.password_field);
                self.pending.push(Pending::Send(ToServer::CreateGroup { name, password: (!password.is_empty()).then_some(password), kind: self.group_type }));
            }
            Page::Password(group) => {
                let password = self.field_value(self.password_field);
                if !password.is_empty() {
                    self.pending.push(Pending::Send(ToServer::JoinGroup { group, password: Some(password) }));
                }
            }
            _ => {}
        }
    }

    /// A mouse button went down. True when the screen took it.
    pub fn press(&mut self, host: &dyn ClientHost, c: &mut Ctx, at: [f32; 2], button: i32) -> bool {
        self.pressed = true;
        self.settle(c.cfg, true);
        if let Some(id) = self.listening.take() {
            if button == 0 {
                return true;
            }
            let name = match button {
                1 => "key.mouse.right".to_owned(),
                2 => "key.mouse.middle".to_owned(),
                n => format!("key.mouse.{}", n + 1),
            };
            self.pending.push(Pending::Bind(id, name));
            return true;
        }
        if button != 0 {
            return false;
        }
        if let Some(&(s, rect)) = self.row_sliders.iter().find(|(_, r)| over(*r, at) && over(self.list_area(), at)) {
            host.play_local_sound(&SoundPlay::ui("minecraft:ui.button.click"), 0);
            self.drag = Some((s, rect));
            set_slider(c.cfg, s, slider_value(rect, at[0]));
            return true;
        }
        if self.is_list() {
            let (area, rows) = (self.list_area(), self.rows(host, c).len());
            if let Some((_, thumb)) = scroll_bar(area, rows, self.scroll).filter(|(track, _)| over(*track, at)) {
                // Beside the thumb: it jumps to the mouse, held by its middle.
                self.bar_grab = Some(if over([thumb[0], thumb[1].floor(), thumb[2], thumb[3]], at) { at[1] - thumb[1] } else { thumb[3] / 2.0 });
                self.drag_bar(rows, at[1]);
                return true;
            }
        }
        if self.is_list() && over(self.list_area(), at) {
            let area = self.list_area();
            let i = ((at[1] - area[1] - 4.0 + self.scroll) / ROW).floor();
            let in_row = (at[1] - area[1] - 4.0 + self.scroll) - i * ROW < ROW - 4.0;
            if let Some(row) = (i >= 0.0 && in_row).then(|| self.rows(host, c).into_iter().nth(i as usize)).flatten() {
                match row.act {
                    RowAct::Join(id, true) => self.open(Page::Password(id)),
                    RowAct::Join(id, false) => self.pending.push(Pending::Send(ToServer::JoinGroup { group: id, password: None })),
                    RowAct::Device(_) if self.device_page() == Some(false) && row.selected && over(test_button([area[0], area[1] + 4.0 + ROW * i - self.scroll, area[2], ROW - 4.0]), at) => {
                        self.pending.push(Pending::TestSpeaker);
                    }
                    RowAct::Device(name) => {
                        let mic = self.device_page() == Some(true);
                        let (key, slot) = if mic { ("microphone", &mut c.cfg.microphone) } else { ("speaker", &mut c.cfg.speaker) };
                        if *slot != name {
                            *slot = name;
                            c.cfg.save(key, if mic { &c.cfg.microphone } else { &c.cfg.speaker });
                            self.pending.push(Pending::RestartAudio);
                        }
                    }
                    RowAct::Expand(id) => {
                        let mut open = EXPANDED.lock().unwrap_or_else(|e| e.into_inner());
                        if !open.remove(&id) {
                            open.insert(id);
                        }
                    }
                    RowAct::None => return false,
                }
                host.play_local_sound(&SoundPlay::ui("minecraft:ui.button.click"), 0);
                return true;
            }
            return false;
        }
        // The title bar's small buttons also take a finger that lands just beside them.
        let beside = |w: &Widget| matches!(w.kind, Kind::Back | Kind::Close) && over([w.rect[0] - 8.0, w.rect[1] - 8.0, w.rect[2] + 16.0, w.rect[3] + 16.0], at);
        let mut widgets = self.widgets(host, c);
        let Some(hit) = widgets.iter().position(|w| w.active && over(w.rect, at)).or_else(|| widgets.iter().position(beside)).map(|i| widgets.swap_remove(i)) else {
            if self.page == Page::TouchButtons {
                self.pick_at(at);
                if !crate::talk::rect(self.picked, self.screen).is_some_and(|r| over(r, at)) {
                    crate::talk::move_to(self.picked, at, self.screen);
                }
            }
            return self.page == Page::TouchButtons;
        };
        host.play_local_sound(&SoundPlay::ui("minecraft:ui.button.click"), 0);
        if let Kind::Slider(id, ..) = hit.kind {
            self.drag = Some((id, hit.rect));
            set_slider(c.cfg, id, slider_value(hit.rect, at[0]));
            return true;
        }
        let cfg = &mut *c.cfg;
        match hit.act {
            Act::Settings => self.open(Page::Settings),
            Act::Groups => self.open(if c.group.is_some_and(|g| c.groups.contains_key(&g)) { Page::Group } else { Page::JoinGroup }),
            Act::Mute => {
                cfg.set_muted(!cfg.muted);
                self.pending.push(Pending::StateChanged);
            }
            Act::Disable => {
                cfg.set_disabled(!cfg.disabled);
                self.pending.push(Pending::StateChanged);
            }
            Act::Hide => {
                cfg.hide_icons = !cfg.hide_icons;
                cfg.save("hide_icons", cfg.hide_icons);
            }
            Act::GroupHud => {
                cfg.show_group_hud = !cfg.show_group_hud;
                cfg.save("show_group_hud", cfg.show_group_hud);
            }
            Act::MicTest => match c.session {
                Some(s) => {
                    s.shared.mic_test.fetch_xor(true, Relaxed);
                }
                None => self.pending.push(Pending::MicTest),
            },
            Act::Activation => {
                cfg.activation = if cfg.activation == Activation::Ptt { Activation::Voice } else { Activation::Ptt };
                cfg.save("microphone_activation_type", if cfg.activation == Activation::Voice { "VOICE" } else { "PTT" });
            }
            Act::Ptt => self.listening = Some("push_to_talk"),
            Act::QuickVolumeKey => self.listening = Some(QUICK_VOLUME),
            Act::TouchButtons => {
                self.controls = crate::talk::others(&host.instance_dir());
                self.open(Page::TouchButtons);
            }
            Act::OldIcons => {
                cfg.old_icons = !cfg.old_icons;
                cfg.save("old_icons", cfg.old_icons);
            }
            Act::TouchPick => self.picked = if self.picked == TouchButton::Talk { TouchButton::Menu } else { TouchButton::Talk },
            Act::TouchShow => crate::talk::toggle(self.picked),
            Act::TouchSize(larger) => crate::talk::resize(self.picked, larger),
            Act::TouchReset => crate::talk::reset(self.picked),
            Act::AudioType => {
                let i = AudioType::ALL.iter().position(|a| *a == cfg.audio_type).unwrap_or(0);
                cfg.audio_type = AudioType::ALL[(i + 1) % AudioType::ALL.len()];
                cfg.save("audio_type", cfg.audio_type.name());
            }
            Act::Devices(mic) => {
                if let Some(s) = c.session {
                    s.shared.mic_test.store(false, Relaxed);
                }
                self.open(Page::Devices { mic });
            }
            Act::RecordingFolder => {
                self.recording_destination = cfg.recording_destination.clone();
                self.open(Page::RecordingFolder);
            }
            Act::OpenFolder => self.pending.push(Pending::OpenFolder(self.field_value(self.name_field).trim().to_owned())),
            Act::DefaultFolder => {
                self.set_field(self.name_field, "");
            }
            Act::Back => match self.page {
                Page::RecordingFolder => {
                    let folder = self.field_value(self.name_field).trim().to_owned();
                    if folder != cfg.recording_destination {
                        cfg.save("recording_destination", &folder);
                        cfg.recording_destination = folder;
                    }
                    self.open(Page::Settings);
                }
                Page::Onboarding(step) => match step.previous(cfg.activation) {
                    Some(prev) => self.open(Page::Onboarding(prev)),
                    None => self.pending.push(Pending::Close),
                },
                page => self.open(page.parent().unwrap_or(Page::Main)),
            },
            Act::Close => self.pending.push(Pending::Close),
            Act::OpenCreate => self.open(Page::CreateGroup),
            Act::GroupType => {
                self.group_type = match self.group_type {
                    GroupType::Normal => GroupType::Open,
                    GroupType::Open => GroupType::Isolated,
                    GroupType::Isolated => GroupType::Normal,
                }
            }
            Act::Create | Act::Join => self.submit(),
            Act::Leave => self.pending.push(Pending::Send(ToServer::LeaveGroup)),
            Act::Volumes => self.open(volumes_page()),
            Act::Tab(players) => {
                VOLUMES_PLAYERS.store(players, Relaxed);
                let search = self.field_value(self.search_field);
                self.open(Page::Volumes { players });
                self.set_field(self.search_field, &search);
            }
            Act::Onboard(step) => self.open(Page::Onboarding(step)),
            Act::Choose(a) => {
                cfg.activation = a;
                cfg.save("microphone_activation_type", if a == Activation::Voice { "VOICE" } else { "PTT" });
                self.open(Page::Onboarding(if a == Activation::Voice { Step::Voice } else { Step::Ptt }));
            }
            Act::Finish => self.pending.push(Pending::FinishOnboarding(false)),
            Act::Denoiser => {
                cfg.denoiser = !cfg.denoiser;
                cfg.save("denoiser", cfg.denoiser);
            }
            Act::Record => self.pending.push(Pending::ToggleRecording),
            Act::Agc => {
                cfg.automatic_gain_control = !cfg.automatic_gain_control;
                cfg.save("automatic_gain_control", cfg.automatic_gain_control);
            }
            Act::Vad => {
                cfg.vad = !cfg.vad;
                cfg.save("voice_activity_detection", cfg.vad);
            }
            Act::None => {}
        }
        true
    }

    /// A finger on the other touch button picks that one.
    fn pick_at(&mut self, at: [f32; 2]) {
        let under = |b: TouchButton| crate::talk::rect(b, self.screen).is_some_and(|r| over(r, at));
        if !under(self.picked) && let Some(b) = TouchButton::ALL.into_iter().find(|b| under(*b)) {
            self.picked = b;
        }
    }

    fn drag_bar(&mut self, rows: usize, y: f32) {
        if let Some(grab) = self.bar_grab {
            self.scroll = scroll_at(self.list_area(), rows, y - grab);
        }
    }

    pub fn dragged(&mut self, host: &dyn ClientHost, c: &mut Ctx, at: [f32; 2]) -> bool {
        if self.bar_grab.is_some() {
            let rows = self.rows(host, c).len();
            self.drag_bar(rows, at[1]);
            return true;
        }
        if self.page == Page::TouchButtons {
            // A finger sends only its moves (see `FingerDrag`). One that landed on a button presses it.
            if FINGER.load(Relaxed) {
                FingerDrag::step(&mut self.finger, at, Instant::now(), |_| None);
                let start = self.finger.as_ref().map_or(at, |f| f.start);
                if start == at {
                    self.pick_at(at);
                }
                if (start[0] - at[0]).hypot(start[1] - at[1]) > 4.0 && !self.widgets(host, c).iter().any(|w| over(w.rect, start)) {
                    crate::talk::move_to(self.picked, at, self.screen);
                }
            }
            return true;
        }
        let Some((id, rect)) = self.drag.or_else(|| self.finger_drag(host, c, at)) else { return false };
        set_slider(c.cfg, id, slider_value(rect, at[0]));
        true
    }

    fn finger_drag(&mut self, host: &dyn ClientHost, c: &mut Ctx, at: [f32; 2]) -> Option<(Slider, [f32; 4])> {
        // `pressed`: a mouse button is down on something that isn't a slider.
        if !FINGER.load(Relaxed) || self.pressed {
            return None;
        }
        let mut finger = self.finger.take();
        // It rested, or another finger lands on it before `settle` saved.
        if let Some((id, _)) = finger.as_ref().filter(|f| f.taken && f.moved.elapsed() >= Duration::from_millis(100)).and_then(|f| f.on) {
            save_slider(c.cfg, id);
        }
        let slider = FingerDrag::step(&mut finger, at, Instant::now(), |at| {
            self.row_sliders.iter().copied().find(|(_, r)| over(*r, at) && over(self.list_area(), at)).or_else(|| {
                self.widgets(host, c).into_iter().find(|w| w.active && over(w.rect, at)).and_then(|w| if let Kind::Slider(id, ..) = w.kind { Some((id, w.rect)) } else { None })
            })
        });
        self.finger = finger;
        slider
    }

    /// Saves the slider a finger moved, once it rests (there's no release) or `now`.
    pub fn settle(&mut self, cfg: &mut ClientConfig, now: bool) {
        if let Some((id, _)) = self.finger.as_ref().filter(|f| f.taken && (now || f.moved.elapsed() > Duration::from_millis(300))).and_then(|f| f.on) {
            save_slider(cfg, id);
            self.finger = None;
        }
    }

    pub fn released(&mut self, c: &mut Ctx, button: i32) -> bool {
        self.pressed = false;
        if button == 0 && self.bar_grab.take().is_some() {
            return true;
        }
        let Some((id, _)) = self.drag.take() else { return false };
        save_slider(c.cfg, id);
        true
    }

    pub fn scrolled(&mut self, host: &dyn ClientHost, c: &Ctx, dy: f64) -> bool {
        if !self.is_list() {
            return false;
        }
        // The finger holds a slider: its ups and downs don't scroll the list too.
        if self.finger.as_ref().is_some_and(|f| f.taken) {
            return true;
        }
        let (area, rows) = (self.list_area(), self.rows(host, c).len());
        let start = self.finger.as_ref().filter(|f| f.moved.elapsed() < Duration::from_millis(100)).map(|f| f.start);
        self.scroll = (self.scroll + finger_scroll(area, rows, start, dy as f32 * UNIT)).clamp(0.0, max_scroll(area, rows));
        true
    }

    /// A key went down over the screen. True when the screen took it (Escape then doesn't close).
    pub fn key(&mut self, host: &dyn ClientHost, key: &str) -> bool {
        if let Some(id) = self.listening.take() {
            // SVC's Escape unbinds. A phone's Back is Escape, and with no keyboard the key could never
            // be set again: here it cancels, and gives an unbound push to talk its key back.
            if key != "key.keyboard.escape" {
                self.pending.push(Pending::Bind(id, key.to_owned()));
            } else if id == "push_to_talk" && bound_key(host, id) == "key.keyboard.unknown" {
                self.pending.push(Pending::Bind(id, PTT_KEY.to_owned()));
            }
            return true;
        }
        if matches!(self.page, Page::CreateGroup | Page::Password(_)) && matches!(key, "key.keyboard.enter" | "key.keyboard.keypad.enter") {
            self.submit();
            return true;
        }
        // SVC's final setup screen: Escape finishes, the menu key finishes and opens the menu.
        if self.page == Page::Onboarding(Step::Final) {
            if key == "key.keyboard.escape" {
                self.pending.push(Pending::FinishOnboarding(false));
                return true;
            }
            if key == bound_key(host, "voice_chat") {
                self.pending.push(Pending::FinishOnboarding(true));
                return true;
            }
        }
        // The menu key closes the menu it opened.
        if self.page == Page::Main && key == bound_key(host, "voice_chat") {
            self.pending.push(Pending::Close);
            return true;
        }
        false
    }

    /// The server answered a join or create (SVC's `joinedGroupChannel` listener).
    pub fn joined(&mut self, group: Option<Uuid>, known: bool) {
        let group_screen = matches!(self.page, Page::JoinGroup | Page::CreateGroup | Page::Password(_) | Page::Group);
        if group.is_some() && known && group_screen {
            self.open(Page::Group);
        } else if group.is_none() && matches!(self.page, Page::Group | Page::Password(_)) {
            // Out of the group, or the one we typed the password for is gone.
            self.open(Page::JoinGroup);
        }
    }

    /// SVC closes these on a wrong password.
    pub fn closes_on_wrong_password(&self) -> bool {
        matches!(self.page, Page::JoinGroup | Page::CreateGroup | Page::Password(_))
    }
}

/// A member's icon as SVC draws it in a 10x10 cell scaled by `scale`: the talk outline (a white
/// ring one cell unit thick round the cell), the face at (1,1) 8x8, and the speaker-off badge on
/// the face's top-left corner.
fn member_icon(draw: &mut dyn DrawContext, id: Uuid, at: [f32; 2], scale: f32, talking: bool, deafened: bool) {
    let [x, y] = at;
    let face = [(x + scale).round(), (y + scale).round(), (8.0 * scale).round(), (8.0 * scale).round()];
    if talking && !deafened {
        // SVC's talk_outline: a white ring one cell unit thick round the face, in whole pixels
        // (a scaled sprite smears at GUI scales that aren't multiples of its size).
        let t = scale.round().max(1.0);
        let [fx, fy, fw, fh] = face;
        draw.fill([fx - t, fy - t, fw + 2.0 * t, t], WHITE);
        draw.fill([fx - t, fy + fh, fw + 2.0 * t, t], WHITE);
        draw.fill([fx - t, fy, t, fh], WHITE);
        draw.fill([fx + fw, fy, t, fh], WHITE);
    }
    head(draw, id, face);
    if deafened {
        // SVC: the 9x9 speaker-off badge at half a cell unit per pixel, on the face's top-left corner.
        let size = (4.5 * scale).round().max(5.0);
        draw.sprite(&icon_sprite("speaker_small_off"), [0.0, 0.0, 9.0, 9.0], [face[0], face[1], size, size], None);
    }
}

/// SVC's group HUD (`GroupChatManager.renderIcons`): one 11-unit step per member, sorted by name,
/// from `group_player_icon_pos` (negative counts from the far edge), scaled by `group_hud_icon_scale`.
/// The quick player volume panel over the hotbar, drawn like a vanilla inventory panel (light
/// grey, bevelled, black outline with cut corners): the player's head in a slot, their name and
/// `hint`, a speaker and their volume, and a 0 to 400% bar in a sunken slot, notched each 100%.
pub fn draw_quick_volume(draw: &mut dyn DrawContext, id: Uuid, name: &str, hint: &str, volume: f64) {
    let [sw, sh] = draw.size();
    let percent = format!("{:.0}%", volume * 100.0);
    let (nw, hw, pw) = (draw.text_width(name), draw.text_width(hint), draw.text_width(&percent));
    let (w, h) = ((nw.max(hw) + pw + 56.0).max(140.0), 38.0);
    let (x, y) = (((sw - w) / 2.0).floor(), sh - 60.0 - h);
    // Outline, corners left out.
    for r in [[x + 2.0, y, w - 4.0, 1.0], [x + 2.0, y + h - 1.0, w - 4.0, 1.0], [x, y + 2.0, 1.0, h - 4.0], [x + w - 1.0, y + 2.0, 1.0, h - 4.0]] {
        draw.fill(r, 0xFF00_0000);
    }
    for [a, b] in [[1.0, 1.0], [w - 2.0, 1.0], [1.0, h - 2.0], [w - 2.0, h - 2.0]] {
        draw.fill([x + a, y + b, 1.0, 1.0], 0xFF00_0000);
    }
    // Body, lit from the top left.
    draw.fill([x + 1.0, y + 1.0, w - 2.0, h - 2.0], 0xFFC6_C6C6);
    draw.fill([x + 2.0, y + 1.0, w - 4.0, 2.0], 0xFFFF_FFFF);
    draw.fill([x + 1.0, y + 2.0, 2.0, h - 5.0], 0xFFFF_FFFF);
    draw.fill([x + 3.0, y + h - 3.0, w - 5.0, 2.0], 0xFF55_5555);
    draw.fill([x + w - 3.0, y + 3.0, 2.0, h - 5.0], 0xFF55_5555);
    // A sunken slot: dark top and left, white bottom and right, as the inventory's.
    let sunken = |draw: &mut dyn DrawContext, r: [f32; 4]| {
        draw.fill(r, 0xFF8B_8B8B);
        draw.fill([r[0], r[1], r[2] - 1.0, 1.0], 0xFF37_3737);
        draw.fill([r[0], r[1], 1.0, r[3] - 1.0], 0xFF37_3737);
        draw.fill([r[0] + 1.0, r[1] + r[3] - 1.0, r[2] - 1.0, 1.0], 0xFFFF_FFFF);
        draw.fill([r[0] + r[2] - 1.0, r[1] + 1.0, 1.0, r[3] - 1.0], 0xFFFF_FFFF);
    };
    sunken(draw, [x + 6.0, y + 6.0, 14.0, 14.0]);
    head(draw, id, [x + 7.0, y + 7.0, 12.0, 12.0]);
    draw.text(name, [x + 24.0, y + 5.0], 0xFF40_4040, false);
    draw.text(hint, [x + 24.0, y + 14.0], 0xFF70_7070, false);
    let (colour, light) = volume_colours(volume);
    draw.text(&percent, [x + w - 6.0 - pw, y + 9.0], colour, false);
    let speaker = if volume <= 0.0 { "speaker_small_off" } else { "speaker" };
    let size = if volume <= 0.0 { 9.0 } else { 16.0 };
    let at = [x + w - 9.0 - pw - size, y + 13.0 - size / 2.0, size, size];
    draw.sprite(&icon_sprite(speaker), [0.0, 0.0, size, size], at, None);
    // The bar: a lighter top row for depth, notched at each 100%.
    let slot = [x + 6.0, y + 24.0, w - 12.0, 8.0];
    sunken(draw, slot);
    let r = [slot[0] + 1.0, slot[1] + 1.0, slot[2] - 2.0, slot[3] - 2.0];
    let filled = (r[2] * (volume / MAX_VOLUME).clamp(0.0, 1.0) as f32).round();
    if filled > 0.0 {
        draw.fill([r[0], r[1], filled, r[3]], colour);
        draw.fill([r[0], r[1], filled, 2.0], light);
    }
    for n in 1..MAX_VOLUME as i32 {
        let nx = r[0] + (r[2] * n as f32 / MAX_VOLUME as f32).round();
        // 100% stands out: it's where everyone starts.
        let (top, height, c) = if n == 1 { (slot[1] - 2.0, slot[3] + 4.0, 0xFF20_2020) } else { (r[1], r[3], 0x6020_2020) };
        draw.fill([nx, top, 1.0, height], c);
    }
}

/// The quick volume panel's colour for `volume`, and a lighter one for the bar's top: aqua
/// quieter, grey at 100%, then green to 200%, yellow to 300% and red to 400%. Dark enough for
/// the grey panel.
fn volume_colours(volume: f64) -> (u32, u32) {
    match volume {
        v if v < 0.995 => (0xFF00_8A8A, 0xFF40_C0C0),
        v if v <= 1.005 => (0xFF40_4040, 0xFF70_7070),
        v if v <= 2.005 => (0xFF00_8A00, 0xFF40_C040),
        v if v <= 3.005 => (0xFFB0_A000, 0xFFE0_D040),
        _ => (0xFFC0_2020, 0xFFFF_5050),
    }
}

pub fn draw_group_hud(draw: &mut dyn DrawContext, c: &Ctx) {
    let Some(group) = c.group else { return };
    let cfg = &*c.cfg;
    let [sw, sh] = draw.size();
    let [px, py] = cfg.group_player_icon_pos.map(|p| p as f32);
    let origin = [if px < 0.0 { sw + px } else { px }, if py < 0.0 { sh + py } else { py }];
    let scale = cfg.group_hud_icon_scale as f32;
    let members = c.members(group).into_iter().filter(|m| cfg.show_own_group_icon || Some(m.uuid) != c.own);
    for (i, m) in members.enumerate() {
        let step = i as f32 * 11.0;
        let (dx, dy) = if cfg.group_icons_vertical { (0.0, if py < 0.0 { -step } else { step }) } else { (if px < 0.0 { -step } else { step }, 0.0) };
        // Counted from the far edge, the cell grows back towards the screen (SVC's -10 offsets).
        let cell = [dx + if px < 0.0 { -10.0 } else { 0.0 }, dy + if py < 0.0 { -10.0 } else { 0.0 }];
        let at = [origin[0] + cell[0] * scale, origin[1] + cell[1] * scale];
        member_icon(draw, m.uuid, at, scale, c.talking(m.uuid), m.disabled_or_force_disabled());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quick_volume_colours_by_level() {
        let c = |v| volume_colours(v).0;
        assert_eq!((c(0.5), c(1.0), c(1.5), c(2.0)), (0xFF00_8A8A, 0xFF40_4040, 0xFF00_8A00, 0xFF00_8A00));
        assert_eq!((c(2.1), c(3.0), c(3.1), c(4.0)), (0xFFB0_A000, 0xFFB0_A000, 0xFFC0_2020, 0xFFC0_2020));
    }

    #[test]
    fn sliders_map_svc_ranges() {
        let r = [10.0, 0.0, 228.0, 20.0];
        assert_eq!(slider_value(r, 0.0), 0.0);
        assert_eq!(slider_value(r, 14.0 + 110.0), 0.5);
        assert_eq!(slider_value(r, 999.0), 1.0);
        let mut cfg = ClientConfig::load(&std::env::temp_dir().join("vc-ui-test.properties"));
        set_slider(&mut cfg, Slider::Gain, 0.625);
        assert_eq!(cfg.microphone_gain, 0.0);
        set_slider(&mut cfg, Slider::Threshold, 0.0);
        assert_eq!(cfg.voice_activation_threshold, -127.0);
        assert_eq!(slider_of(&cfg, Slider::Threshold), 0.0);
    }

    #[test]
    fn a_finger_takes_a_slider_only_sideways() {
        let rect = [10.0, 10.0, 100.0, 20.0];
        let under = |at| over(rect, at).then_some((Slider::Volume, rect));
        let t0 = Instant::now();
        let ms = |n| t0 + Duration::from_millis(n);
        let mut f = None;
        let mut step = |x, y, n| FingerDrag::step(&mut f, [x, y], ms(n), under).is_some();
        assert!(!step(20.0, 20.0, 0) && !step(23.0, 20.0, 16), "not far enough yet");
        assert!(step(30.0, 21.0, 32) && step(90.0, 60.0, 48), "taken: it follows wherever the finger goes");
        assert!(step(95.0, 60.0, 900), "it rested, then went on");
        assert!(!step(20.0, 20.0, 1100) && !step(22.0, 30.0, 1116) && !step(26.0, 60.0, 1132), "another finger, up and down: the list's");
        assert!(!step(200.0, 20.0, 2000) && !step(50.0, 20.0, 2016), "landed beside the slider");
    }

    #[test]
    fn the_scroll_bar_can_be_dragged() {
        let mut ui = Ui::new(Page::JoinGroup);
        ui.screen = [427.0, 240.0];
        let area = ui.list_area();
        assert!(scroll_bar(area, 1, 0.0).is_none(), "all rows fit");
        // A finger moves the list with it, but on the bar the thumb.
        let (_, thumb) = scroll_bar(area, 30, 0.0).unwrap();
        let on_bar = finger_scroll(area, 30, Some([thumb[0], thumb[1]]), 10.0);
        assert!((scroll_bar(area, 30, on_bar).unwrap().1[1] - thumb[1] - 10.0).abs() < 0.01);
        assert_eq!((finger_scroll(area, 30, Some([area[0], area[1]]), 10.0), finger_scroll(area, 30, None, 10.0)), (-10.0, -10.0));
        // A tiny window's setup page: no bar, no crash.
        for h in [-45.0, 0.0, 39.0] {
            assert!(scroll_bar([0.0, 0.0, 220.0, h], 30, 0.0).is_none() && scroll_at([0.0, 0.0, 220.0, h], 30, 5.0) == 0.0);
        }
        for rows in [5, 12, 200] {
            let max = max_scroll(area, rows);
            let (track, thumb) = scroll_bar(area, rows, 0.0).unwrap();
            // Held 3 px down the thumb: it stays put, then follows to the end and no further.
            ui.bar_grab = Some(3.0);
            ui.drag_bar(rows, thumb[1] + 3.0);
            assert_eq!(ui.scroll, 0.0);
            ui.drag_bar(rows, 9999.0);
            assert_eq!(ui.scroll, max);
            let end = scroll_bar(area, rows, max).unwrap().1;
            assert_eq!(end[1] + end[3], track[1] + track[3]);
            ui.drag_bar(rows, -9999.0);
            assert_eq!(ui.scroll, 0.0);
            // Halfway down the track's free room is halfway through the list, thumb under the mouse.
            let half = area[1] + (area[3] - thumb[3]) / 2.0;
            ui.drag_bar(rows, half + 3.0);
            assert!((ui.scroll - max / 2.0).abs() < 0.01);
            assert!((scroll_bar(area, rows, ui.scroll).unwrap().1[1] - half).abs() < 0.01);
            // Grabbed and not moved: the list stays where it was.
            for part in 0..50 {
                let before = max * part as f32 / 49.0;
                ui.bar_grab = Some(7.0 - scroll_bar(area, rows, before).unwrap().1[1]);
                ui.drag_bar(rows, 7.0);
                assert!((ui.scroll - before).abs() < 0.1);
            }
        }
        ui.open(Page::Group);
        assert!(ui.bar_grab.is_none() && ui.scroll == 0.0);
    }

    /// SVC servers send these as translation keys only: a missing one shows as its key in the chat,
    /// and takes the invite's button with it.
    #[test]
    fn server_messages_have_a_text() {
        let lang = include_str!("../assets/voicechat_client/lang/en_us.json");
        let args = |key: &str| lang.lines().find(|l| l.contains(&format!("\"message.voicechat.{key}\":"))).map(|l| l.matches("%s").count());
        for (key, n) in [("invite", 3), ("accept_invite", 0), ("join_successful", 1), ("player_no_voicechat", 2), ("no_group_permission", 0), ("groups_disabled", 0), ("ping_received_attempt", 2), ("test_packet_loss", 3)] {
            assert_eq!(args(key), Some(n), "{key}");
        }
    }

    #[test]
    fn list_screens_follow_svc_sizes() {
        let mut ui = Ui::new(Page::JoinGroup);
        ui.screen = [427.0, 240.0];
        let (o, size, units) = ui.layout();
        assert_eq!((o, units), ([97.0, 32.0], 7.0));
        assert_eq!(size, [236.0, 16.0 + 7.0 * 18.0 + 32.0]);
        ui.joined(Some(Uuid::nil()), true);
        assert_eq!(ui.page, Page::Group);
        ui.joined(None, false);
        assert_eq!(ui.page, Page::JoinGroup);
        ui.open(Page::Password(Uuid::nil()));
        ui.joined(None, false);
        assert_eq!(ui.page, Page::JoinGroup);
        assert!(!valid_group_name(" Team") && valid_group_name("Team 1"));
    }

    #[test]
    fn back_leads_to_the_main_menu() {
        let pages = [Page::Settings, Page::JoinGroup, Page::CreateGroup, Page::Password(Uuid::nil()), Page::Group, Page::Devices { mic: true }, Page::Volumes { players: false }];
        for page in pages {
            let (mut p, mut steps) = (page, 0);
            while let Some(up) = p.parent() {
                (p, steps) = (up, steps + 1);
            }
            assert!(p == Page::Main && steps <= 2, "{page:?}");
        }
        assert_eq!(Page::Devices { mic: false }.parent(), Some(Page::Settings));
        assert_eq!(Page::CreateGroup.parent(), Some(Page::JoinGroup));
    }

    #[test]
    fn every_old_icon_fits_where_the_new_one_goes() {
        for dir in ["entity/nametag", concat!("gui/", "sprites/hud"), concat!("gui/", "sprites/icons")] {
            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/voicechat_client/textures").join(dir);
            // A PNG's width and height: the code draws parts of them by pixel.
            let size = |p: std::path::PathBuf| std::fs::read(&p).unwrap_or_else(|e| panic!("{p:?}: {e}"))[16..24].to_vec();
            // Drawn once, whatever the setting.
            let ours = |n: &str| n == "old" || n == "close.png" || n.starts_with("talk_button") || n.starts_with("menu_button");
            let icons: Vec<_> = std::fs::read_dir(&path).unwrap().map(|f| f.unwrap().file_name()).filter(|n| !ours(&n.to_string_lossy())).collect();
            assert!(icons.len() >= 7);
            for icon in icons {
                assert_eq!(size(path.join(&icon)), size(path.join("old").join(&icon)), "{dir} {icon:?}");
            }
        }
        assert_eq!(icon_path("hud", "whisper"), "voicechat_client:hud/whisper");
        OLD_ICONS.store(true, Relaxed);
        let old = icon_path("hud", "whisper");
        OLD_ICONS.store(false, Relaxed);
        assert_eq!(old, "voicechat_client:hud/old/whisper");
    }

    #[test]
    fn volume_sliders_follow_svc() {
        let tr = |k: &str, a: &[&str]| format!("{k}{}", a.join(","));
        assert_eq!(volume_label(&tr, 0.0), "message.voicechat.muted");
        assert_eq!(volume_label(&tr, 0.25), "message.voicechat.volume_amplification0%");
        assert_eq!(volume_label(&tr, 0.375), "message.voicechat.volume_amplification+50%");
        let dir = std::env::temp_dir().join("vc-volumes-test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut cfg = ClientConfig::load(&dir.join("voicechat-client.properties"));
        let id = Uuid::from_u128(7);
        assert_eq!(slider_of(&cfg, Slider::Player(id)), 0.25);
        set_slider(&mut cfg, Slider::Player(id), 0.5);
        save_slider(&mut cfg, Slider::Player(id));
        let again = ClientConfig::load(&dir.join("voicechat-client.properties"));
        assert_eq!(again.player_volume(id), 2.0);
    }
}

/// Splits `text` into lines no wider than `width` at spaces, keeping its line breaks.
fn wrap(text: &str, width: f32, measure: impl Fn(&str) -> f32) -> Vec<String> {
    let mut out = Vec::new();
    for para in text.split('\n') {
        let mut line = String::new();
        for word in para.split(' ') {
            let candidate = if line.is_empty() { word.to_owned() } else { format!("{line} {word}") };
            if !line.is_empty() && measure(&candidate) > width {
                out.push(std::mem::replace(&mut line, word.to_owned()));
            } else {
                line = candidate;
            }
        }
        out.push(line);
    }
    out
}

#[cfg(test)]
mod onboarding_tests {
    #[test]
    fn device_lists_show_only_what_fits() {
        assert!(super::usable("Pixel:BuiltinMic:bottom", true) && !super::usable("Pixel:BuiltinMic:bottom", false));
        assert!(super::usable("Pixel:BuiltinSpeaker", false) && !super::usable("Pixel:BuiltinSpeaker", true));
        assert!(super::usable("Buds:BluetoothSCO:00", true) && super::usable("Buds:BluetoothSCO:00", false));
        assert!(!super::usable("Pixel:Telephony", true) && !super::usable("Pixel:Telephony", false));
    }

    /// Seen on a 600x270 GUI: the phone's keyboard starts at y 76.
    #[test]
    fn text_boxes_stay_above_the_phone_keyboard() {
        for page in [super::Page::CreateGroup, super::Page::RecordingFolder, super::Page::Password(uuid::Uuid::nil()), super::Page::Volumes { players: true }] {
            let mut ui = super::Ui::new(page);
            ui.screen = [600.0, 270.0];
            ui.place_fields();
            assert!(!ui.fields.is_empty());
            for f in &ui.fields {
                assert!(f.rect[3] > 0.0 && f.rect[1] + f.rect[3] <= 76.0, "{:?}", f.rect);
            }
        }
    }

    /// Starling looks GUI sprites up by id: a name with the `gui/sprites/` folder draws the missing texture.
    #[test]
    fn sprites_are_named_by_id_and_exist() {
        let assets = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/voicechat_client/textures/gui/sprites");
        for source in [include_str!("screen.rs"), include_str!("horizon.rs")] {
            assert!(!source.contains(concat!("\"gui/", "sprites/")) && !source.contains(concat!(":gui/", "sprites/")));
            for name in source.split("icon_sprite(\"").skip(1).filter_map(|s| s.split('"').next()) {
                assert!(name.contains('\\') || assets.join(format!("icons/{name}.png")).is_file(), "{name}");
            }
        }
        for name in ["microphone", "microphone_off", "microphone_forced_off", "whisper", "speaker_off", "speaker_forced_off", "disconnected"] {
            assert!(assets.join(format!("hud/{name}.png")).is_file(), "{name}");
        }
    }

    #[test]
    fn group_fields_must_be_valid_to_submit() {
        let mut ui = super::Ui::new(super::Page::CreateGroup);
        assert!(!ui.can_submit());
        ui.set_field(ui.name_field, "Friends");
        assert!(ui.can_submit());
        ui.set_field(ui.password_field, "a b\n");
        assert!(!ui.can_submit());
        ui.set_field(ui.name_field, " x");
        ui.set_field(ui.password_field, "");
        assert!(!ui.can_submit());
        ui.submit();
        assert!(ui.pending.is_empty());
    }

    use super::*;

    #[test]
    fn wrap_keeps_breaks_and_width() {
        let lines = wrap("aa bb cc\n\ndd", 5.0, |s| s.len() as f32);
        assert_eq!(lines, ["aa bb", "cc", "", "dd"]);
    }

    #[test]
    fn onboarding_goes_back_the_way_it_came() {
        assert_eq!(Step::Final.previous(Activation::Voice), Some(Step::Voice));
        assert_eq!(Step::Final.previous(Activation::Ptt), Some(Step::Ptt));
        assert_eq!(Step::Intro.previous(Activation::Ptt), None);
        let mut s = Step::Intro;
        let mut seen = vec![s];
        while s != Step::Activation {
            s = s.next();
            seen.push(s);
        }
        assert_eq!(seen, [Step::Intro, Step::Speaker, Step::Mic, Step::Activation]);
    }
}
