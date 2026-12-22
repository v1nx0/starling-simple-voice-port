//! The mod's own buttons on a touch screen: one to hold and talk (push to talk), one that opens the
//! menu. Starling tells a mod nothing of a finger during play, so the game's HUD draws them
//! (`horizon.rs`) and an empty Android view over each feels the finger.

use mod_api::DrawContext;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    Talk,
    Menu,
}

impl Button {
    pub const ALL: [Self; 2] = [Self::Talk, Self::Menu];

    /// Clear of Starling's default controls.
    const fn first(self) -> Place {
        match self {
            Self::Talk => Place { on: true, at: [0.8, 0.42], scale: 1.0 },
            Self::Menu => Place { on: true, at: [0.92, 0.2], scale: 1.0 },
        }
    }

    /// The size at 100%, as a share of the screen's height: Starling's attack and shield buttons'.
    fn size(self) -> f32 {
        if self == Self::Talk { 0.16 } else { 0.12 }
    }

    /// Before its keys in the file.
    fn prefix(self) -> &'static str {
        if self == Self::Talk { "" } else { "menu_" }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Place {
    pub on: bool,
    /// The middle, as shares of the screen's width and height.
    at: [f32; 2],
    pub scale: f32,
}

/// The places, and when one last changed if that isn't saved yet.
static PLACES: Mutex<([Place; 2], Option<Instant>)> = Mutex::new(([Button::Talk.first(), Button::Menu.first()], None));

/// Not in SVC's own file, which keeps only SVC's entries.
fn file(instance: &Path) -> PathBuf {
    instance.join("config/voicechat/talk-button.properties")
}

fn parse(text: &str, b: Button) -> Place {
    let saved = crate::props::parse_properties(text);
    let get = |key: &str| saved.get(&format!("{}{key}", b.prefix())).map(String::as_str);
    let first = b.first();
    // "left": the first version had two fixed places.
    let at = if get("position") == Some("left") { [0.13, 0.42] } else { first.at };
    let number = |key, range: std::ops::RangeInclusive<f32>, or| get(key).and_then(|v| v.parse().ok()).filter(|v| range.contains(v)).unwrap_or(or);
    Place { on: get("position") != Some("off"), at: [number("x", 0.0..=1.0, at[0]), number("y", 0.0..=1.0, at[1])], scale: number("size", SCALES, 1.0) }
}

const SCALES: std::ops::RangeInclusive<f32> = 0.5..=2.5;

/// The tests that move the buttons take turns.
#[cfg(test)]
pub static TURN: Mutex<()> = Mutex::new(());

fn state() -> std::sync::MutexGuard<'static, ([Place; 2], Option<Instant>)> {
    PLACES.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn load(instance: &Path) {
    let text = crate::props::read(&file(instance)).unwrap_or_default();
    *state() = (Button::ALL.map(|b| parse(&text, b)), None);
}

pub fn place(b: Button) -> Place {
    state().0[b as usize]
}

fn change(b: Button, f: impl FnOnce(&mut Place)) {
    let mut s = state();
    f(&mut s.0[b as usize]);
    s.1 = Some(Instant::now());
}

pub fn toggle(b: Button) {
    change(b, |p| p.on = !p.on);
}

pub fn reset(b: Button) {
    change(b, |p| *p = b.first());
}

/// A step of 10% larger, or smaller.
pub fn resize(b: Button, larger: bool) {
    change(b, |p| p.scale = (((p.scale * 10.0).round() + if larger { 1.0 } else { -1.0 }) / 10.0).clamp(*SCALES.start(), *SCALES.end()));
}

/// Puts the button's middle at a point of a screen this big. A closed window has no size: 0 / 0 is no place.
pub fn move_to(b: Button, at: [f32; 2], [w, h]: [f32; 2]) {
    change(b, |p| (p.on, p.at) = (true, [(at[0] / w.max(1.0)).clamp(0.0, 1.0), (at[1] / h.max(1.0)).clamp(0.0, 1.0)]));
}

/// Saves a change once the finger rests, not at every step of a slide. From every tick.
pub fn save(instance: &Path) {
    let mut s = state();
    if s.1.is_none_or(|t| t.elapsed() < Duration::from_millis(300)) {
        return;
    }
    s.1 = None;
    let (places, file) = (s.0, file(instance));
    drop(s);
    for b in Button::ALL {
        let p = places[b as usize];
        let set = |key: &str, value: &str| crate::props::set(&file, &format!("{}{key}", b.prefix()), value);
        set("position", if p.on { "on" } else { "off" });
        set("x", &p.at[0].to_string());
        set("y", &p.at[1].to_string());
        set("size", &p.scale.to_string());
    }
}

/// A square control, its size a share of the height as Starling's are, kept on the screen.
fn square([x, y]: [f32; 2], size: f32, [w, h]: [f32; 2]) -> [f32; 4] {
    let size = (h * size).min(w).min(h).max(0.0);
    [(w * x - size / 2.0).clamp(0.0, w - size), (h * y - size / 2.0).clamp(0.0, h - size), size, size]
}

/// The button on a screen this big; None when off.
pub fn rect(b: Button, screen: [f32; 2]) -> Option<[f32; 4]> {
    let p = place(b);
    p.on.then(|| square(p.at, b.size() * p.scale, screen))
}

pub fn draw(draw: &mut dyn DrawContext, b: Button, r: [f32; 4], pressed: bool, muted: bool) {
    let name = if b == Button::Talk { "talk" } else { "menu" };
    let look = if muted && b == Button::Talk { "_muted" } else if pressed { "_pressed" } else { "" };
    draw.sprite(&format!("voicechat_client:hud/{name}_button{look}"), [0.0, 0.0, 20.0, 20.0], r, None);
}

/// Starling's own touch controls, to place the buttons beside them: Starling hides them while a
/// screen is open. Its file isn't an API: anything unexpected in it is left out.
pub fn others(instance: &Path) -> Vec<([f32; 2], f32)> {
    parse_others(&std::fs::read_to_string(instance.join("sunrise-touch.json")).unwrap_or_default())
}

fn parse_others(text: &str) -> Vec<([f32; 2], f32)> {
    let Ok(s) = serde_json::from_str::<serde_json::Value>(text) else { return Vec::new() };
    let is = |key: &str| s[key].as_bool() == Some(true);
    let mode = ["crosshair", "tap", "dpad"].iter().position(|m| s["mode"] == *m).unwrap_or(0);
    let scale = s["button_scale"].as_f64().unwrap_or(1.0);
    let shown = |i: usize| match s["button_visibility"][i].as_u64() {
        _ if s["control_style"] == "goy-control" => i == 0,
        Some(1) => true,
        Some(2) => false,
        _ => match i {
            1 => is("sprint_button") && mode != 2 && !is("sprint_with_joystick"),
            4 | 5 => mode == 0 || is("split_controls"),
            12 => is("offhand_button"),
            13 => false, // the shield button, there only with a shield in hand
            _ => true,
        },
    };
    let own = s["layouts"][mode].as_array().into_iter().flatten().enumerate().filter(|(i, _)| shown(*i)).map(|(_, p)| p);
    let added = s["custom_buttons"].as_array().into_iter().flatten().map(|b| &b["layouts"][mode]);
    own.chain(added)
        .filter_map(|p| {
            let (x, y) = (p["center"][0].as_f64()? as f32, p["center"][1].as_f64()? as f32);
            let (x, y) = (x.clamp(0.0, 1.0), y.clamp(0.0, 1.0));
            Some(([if is("left_handed") { 1.0 - x } else { x }, y], (p["size"].as_f64()? * scale) as f32))
        })
        .collect()
}

/// Where one of `others` is on a screen this big.
pub fn other_rect((at, size): ([f32; 2], f32), screen: [f32; 2]) -> [f32; 4] {
    square(at, size, screen)
}

#[cfg(target_os = "android")]
pub use touch::{ask_mic, clicked, mic_allowed, pressed, show, shown};

#[cfg(not(target_os = "android"))]
mod other {
    use super::Button;
    pub fn show(_: Button, _: bool) {}
    pub fn shown(_: Button) -> bool {
        false
    }
    pub fn pressed(_: Button) -> bool {
        false
    }
    pub fn clicked(_: Button) -> bool {
        false
    }
    pub fn mic_allowed() -> bool {
        true
    }
    pub fn ask_mic() {}
}
#[cfg(not(target_os = "android"))]
pub use other::{ask_mic, clicked, mic_allowed, pressed, show, shown};

#[cfg(target_os = "android")]
mod touch {
    use super::Button;
    use jni::objects::{GlobalRef, JObject, JValue};
    use jni::{JNIEnv, JavaVM};
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    use std::sync::{Arc, Mutex, OnceLock};

    /// One touch area, on a thread of its own: Android wants a view used from the thread that made it.
    struct Area {
        place: super::Place,
        /// The view, and its thread's `Looper`, whose `quit` works from any thread.
        view: Arc<OnceLock<(GlobalRef, GlobalRef)>>,
        closed: Arc<AtomicBool>,
        /// What `isChecked` said last: a tap flips it.
        checked: bool,
    }

    static AREAS: Mutex<[Option<Area>; 2]> = Mutex::new([None, None]);
    /// Android refused it: not tried again until the game restarts.
    static FAILED: AtomicBool = AtomicBool::new(false);

    fn vm() -> Result<JavaVM, jni::errors::Error> {
        // SAFETY: Starling gives every mod its process's JavaVM before any of the mod's code runs.
        unsafe { JavaVM::from_raw(ndk_context::android_context().vm().cast()) }
    }

    /// Runs `f`, logging an error and clearing the Java exception it left.
    fn java<R>(what: &str, f: impl FnOnce(&mut JNIEnv) -> jni::errors::Result<R>) -> Option<R> {
        let vm = vm().ok()?;
        let mut env = vm.attach_current_thread().ok()?;
        let result = f(&mut env);
        if env.exception_check().unwrap_or(false) {
            let _ = env.exception_describe();
            let _ = env.exception_clear();
        }
        result.map_err(|e| log::warn!("Talk button: {what}: {e}")).ok()
    }

    /// Puts the touch area on the screen, or takes it off. From every tick.
    pub fn show(b: Button, on: bool) {
        let mut areas = AREAS.lock().unwrap_or_else(|e| e.into_inner());
        let area = &mut areas[b as usize];
        let place = super::place(b);
        let on = on && place.on && !FAILED.load(SeqCst);
        if area.as_ref().is_some_and(|a| on && a.place == place) || (area.is_none() && !on) {
            return;
        }
        if let Some(a) = area.take() {
            a.closed.store(true, SeqCst);
            if let Some((_, looper)) = a.view.get() {
                java("close", |env| env.call_method(looper, "quit", "()V", &[]).map(drop));
            }
        }
        if !on {
            return;
        }
        let new = Area { place, view: Arc::default(), closed: Arc::default(), checked: false };
        let (view, closed) = (new.view.clone(), new.closed.clone());
        let started = std::thread::Builder::new().name("VoiceChatTalkButton".into()).spawn(move || {
            if java("open", move |env| run(env, b, &view, &closed)).is_none() {
                FAILED.store(true, SeqCst);
            }
        });
        match started {
            Ok(_) => *area = Some(new),
            Err(e) => log::warn!("Talk button: {e}"),
        }
    }

    /// Whether the touch area is up, so the button should be drawn.
    pub fn shown(b: Button) -> bool {
        !FAILED.load(SeqCst) && AREAS.lock().unwrap_or_else(|e| e.into_inner())[b as usize].as_ref().is_some_and(|a| a.view.get().is_some())
    }

    fn ask(area: &Area, question: &str) -> Option<bool> {
        let (view, _) = area.view.get()?;
        java("read", |env| env.call_method(view, question, "()Z", &[])?.z())
    }

    /// Whether a finger holds it. Android lets go of it itself when the app leaves the screen.
    pub fn pressed(b: Button) -> bool {
        AREAS.lock().unwrap_or_else(|e| e.into_inner())[b as usize].as_ref().and_then(|a| ask(a, "isPressed")).unwrap_or(false)
    }

    /// Whether it was tapped since the last call, even between two ticks.
    pub fn clicked(b: Button) -> bool {
        let mut areas = AREAS.lock().unwrap_or_else(|e| e.into_inner());
        let Some(area) = &mut areas[b as usize] else { return false };
        let now = ask(area, "isChecked").unwrap_or(area.checked);
        std::mem::replace(&mut area.checked, now) != now
    }

    const RECORD_AUDIO: &str = "android.permission.RECORD_AUDIO";

    /// Whether Android lets the app use the microphone; true when it can't be asked.
    pub fn mic_allowed() -> bool {
        java("microphone permission", |env| {
            // A frame of its own: the game's thread never returns to Java, which would free these.
            env.with_local_frame(8, |env| {
                // SAFETY: the application, which Starling keeps for as long as the process runs.
                let app = unsafe { JObject::from_raw(ndk_context::android_context().context().cast()) };
                let name = env.new_string(RECORD_AUDIO)?;
                env.call_method(&app, "checkSelfPermission", "(Ljava/lang/String;)I", &[(&name).into()])?.i()
            })
        }) != Some(-1) // PERMISSION_DENIED
    }

    /// Android's own question. Starling 0.9.3 asks only for builds made as one library, not for a
    /// mod from its store.
    pub fn ask_mic() {
        java("ask for the microphone", |env| {
            env.with_local_frame(64, |env| -> jni::errors::Result<()> {
                let activity = activity(env)?;
                let name = env.new_string(RECORD_AUDIO)?;
                let names = env.new_object_array(1, "java/lang/String", &name)?;
                const REQUEST: i32 = 0x5643; // Starling's own are 1 to 3
                env.call_method(&activity, "requestPermissions", "([Ljava/lang/String;I)V", &[(&names).into(), JValue::Int(REQUEST)])?;
                Ok(())
            })
        });
    }

    /// The game's screen. Starling gives mods only the application, so this asks Android's list of
    /// the app's open activities, which has no public way in; without it there is no button.
    fn activity<'a>(env: &mut JNIEnv<'a>) -> jni::errors::Result<JObject<'a>> {
        let thread = env.call_static_method("android/app/ActivityThread", "currentActivityThread", "()Landroid/app/ActivityThread;", &[])?.l()?;
        let list = env.get_field(&thread, "mActivities", "Landroid/util/ArrayMap;")?.l()?;
        for i in 0..env.call_method(&list, "size", "()I", &[])?.i()? {
            let record = env.call_method(&list, "valueAt", "(I)Ljava/lang/Object;", &[JValue::Int(i)])?.l()?;
            let activity = env.get_field(&record, "activity", "Landroid/app/Activity;")?.l()?;
            if !activity.is_null() && env.call_method(&activity, "hasWindowFocus", "()Z", &[])?.z()? {
                return Ok(activity);
            }
        }
        Err(jni::errors::Error::NullPtr("no activity in front"))
    }

    fn run(env: &mut JNIEnv, b: Button, slot: &OnceLock<(GlobalRef, GlobalRef)>, closed: &AtomicBool) -> jni::errors::Result<()> {
        // Another window is in front (a permission question, the notifications): wait for ours.
        let activity = loop {
            // A frame of its own: each try leaves references, and Android stops the game at too many.
            match env.with_local_frame_returning_local(16, |env| activity(env)) {
                Err(jni::errors::Error::NullPtr(_)) if !closed.load(SeqCst) => std::thread::sleep(std::time::Duration::from_millis(250)),
                Err(jni::errors::Error::NullPtr(_)) => return Ok(()),
                found => break found?,
            }
        };
        env.call_static_method("android/os/Looper", "prepare", "()V", &[])?;
        let looper = env.call_static_method("android/os/Looper", "myLooper", "()Landroid/os/Looper;", &[])?.l()?;

        // The game fills the activity's window: the button's place in it is a share of its size.
        let window = env.call_method(&activity, "getWindow", "()Landroid/view/Window;", &[])?.l()?;
        let decor = env.call_method(&window, "getDecorView", "()Landroid/view/View;", &[])?.l()?;
        let size = [env.call_method(&decor, "getWidth", "()I", &[])?.i()? as f32, env.call_method(&decor, "getHeight", "()I", &[])?.i()? as f32];
        let Some(r) = super::rect(b, size) else { return Ok(()) };

        // A check box, unseen: it remembers a tap too short for a tick to see it pressed.
        let view = env.new_object("android/widget/CheckBox", "(Landroid/content/Context;)V", &[(&activity).into()])?;
        env.call_method(&view, "setAlpha", "(F)V", &[JValue::Float(0.0)])?;
        env.call_method(&view, "setSoundEffectsEnabled", "(Z)V", &[false.into()])?;

        const PANEL: i32 = 1000; // TYPE_APPLICATION_PANEL: belongs to the game's window, hidden with it
        // NOT_FOCUSABLE, NOT_TOUCH_MODAL, LAYOUT_NO_LIMITS, SPLIT_TOUCH: the keys and every other
        // finger stay the game's.
        const FLAGS: i32 = 0x8 | 0x20 | 0x200 | 0x80_0000;
        const TRANSPARENT: i32 = -2;
        let int = |v: f32| JValue::Int(v as i32);
        let params = env.new_object(
            "android/view/WindowManager$LayoutParams",
            "(IIIIIII)V",
            &[int(r[2]), int(r[3]), int(r[0]), int(r[1]), JValue::Int(PANEL), JValue::Int(FLAGS), JValue::Int(TRANSPARENT)],
        )?;
        env.set_field(&params, "gravity", "I", JValue::Int(0x33))?; // TOP | LEFT
        // LAYOUT_IN_DISPLAY_CUTOUT_MODE_ALWAYS: beside a camera hole too. Not on old Androids.
        if env.set_field(&params, "layoutInDisplayCutoutMode", "I", JValue::Int(3)).is_err() {
            env.exception_clear()?;
        }
        let windows = env.call_method(&activity, "getWindowManager", "()Landroid/view/WindowManager;", &[])?.l()?;
        env.call_method(&windows, "addView", "(Landroid/view/View;Landroid/view/ViewGroup$LayoutParams;)V", &[(&view).into(), (&params).into()])?;
        let _ = slot.set((env.new_global_ref(&view)?, env.new_global_ref(&looper)?));
        log::info!("{b:?} button on the screen");
        // Closed before there was a looper to quit: don't wait for a quit that never comes.
        let looped = if closed.load(SeqCst) { Ok(()) } else { env.call_static_method("android/os/Looper", "loop", "()V", &[]).map(drop) };
        if looped.is_err() {
            env.exception_describe()?;
            env.exception_clear()?;
        }
        // Android took it off itself when the game's window went away: no reason to give up.
        if env.call_method(&windows, "removeViewImmediate", "(Landroid/view/View;)V", &[(&view).into()]).is_err() {
            env.exception_clear()?;
        }
        looped
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_button_keeps_its_place_and_stays_on_the_screen() {
        let (first, screen) = (Button::Talk.first(), [600.0, 270.0]);
        let at = |t: &str| (parse(t, Button::Talk).on, parse(t, Button::Talk).at);
        assert_eq!(["", "position=right", "position=left", "position=off"].map(at), [(true, first.at), (true, first.at), (true, [0.13, 0.42]), (false, first.at)]);
        assert_eq!(at("position=on\nx=0.25\ny=0.5"), (true, [0.25, 0.5]));
        assert_eq!(at("x=NaN\ny=7"), (true, first.at));

        let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
        move_to(Button::Talk, [0.0, 0.0], [0.0, 0.0]);
        assert_eq!(place(Button::Talk).at, [0.0, 0.0]);
        let dir = std::env::temp_dir().join(format!("talk-button-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("config/voicechat")).unwrap();
        for b in Button::ALL {
            for larger in [false, true] {
                (0..30).for_each(|_| resize(b, larger));
                assert_eq!(place(b).scale, if larger { 2.5 } else { 0.5 });
                for screen in [screen, [480.0, 360.0]] {
                    for to in [[0.0, 0.0], screen, [-50.0, 9999.0]] {
                        move_to(b, to, screen);
                        let [x, y, w, h] = rect(b, screen).unwrap();
                        assert!(x >= 0.0 && y >= 0.0 && x + w <= screen[0] && y + h <= screen[1] && w == h && w > 15.0);
                    }
                }
            }
            reset(b);
        }
        move_to(Button::Talk, [150.0, 135.0], screen);
        resize(Button::Talk, true);
        toggle(Button::Menu);
        save(&dir); // too soon: the finger may still be sliding
        assert!(!file(&dir).exists());
        std::thread::sleep(Duration::from_millis(320));
        save(&dir);
        Button::ALL.into_iter().for_each(reset);
        load(&dir);
        assert_eq!(place(Button::Talk), Place { on: true, at: [0.25, 0.5], scale: 1.1 });
        assert_eq!(place(Button::Menu), Place { on: false, ..Button::Menu.first() });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn starlings_controls_are_read_from_its_file() {
        let json = r#"{"mode":"tap","left_handed":true,"button_scale":2.0,"button_visibility":[0,2,0],"sprint_button":true,
            "layouts":[[],[{"center":[0.25,0.5],"size":0.1},{"center":[0.5,0.5],"size":0.1},{"size":0.1}],[]],
            "custom_buttons":[{"key":"key.keyboard.u","layouts":[{},{"center":[0.0,1.0],"size":0.2},{}]},7]}"#;
        assert_eq!(parse_others(json), [([0.75, 0.5], 0.2), ([1.0, 1.0], 0.4)]);
        assert!(["", "[]", "{\"layouts\":3}"].iter().all(|t| parse_others(t).is_empty()));
        // Wider than the screen is high: an odd file must not stop the game.
        assert_eq!(other_rect(([0.5, 0.5], 9.0), [600.0, 270.0]), [165.0, 0.0, 270.0, 270.0]);
    }
}
