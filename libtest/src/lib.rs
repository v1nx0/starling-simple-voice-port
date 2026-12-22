//! Checks on a phone that Starling's build service takes the libraries of our voice chat client, and that they and
//! the phone's microphone and speaker work: the result is told in chat on joining a world. What the microphone hears
//! stays in memory for the test and is only played back to the player.
//!
//! `audio`, `agc`, `secret` and `proto` are the PC client's files, unchanged.
#[allow(dead_code)]
mod agc;
#[allow(dead_code)]
mod audio;
#[allow(dead_code)]
mod proto;
#[allow(dead_code)]
mod secret;

use mod_api::{ClientHost, ClientTickPreEvent, Hooks, Text};
use std::sync::mpsc::{Receiver, Sender, channel, sync_channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const RECORD: Duration = Duration::from_secs(5);

#[derive(Default)]
struct Mod {
    /// The running test's lines for the chat; None out of a world.
    lines: Mutex<Option<Receiver<String>>>,
}

#[mod_api::sunrise_mod]
impl Hooks for Mod {
    fn client_tick_pre(&self, host: &mut dyn ClientHost, _: &mut ClientTickPreEvent) {
        let mut lines = self.lines.lock().unwrap_or_else(|e| e.into_inner());
        if host.local_player().is_none() {
            *lines = None;
            return;
        }
        let running = lines.get_or_insert_with(|| {
            let (say, said) = channel();
            let _ = std::thread::Builder::new().name("VoiceLibTest".into()).spawn(move || test(&say));
            said
        });
        while let Ok(line) = running.try_recv() {
            let _ = host.chat_line(Text::literal(format!("[Voice test] {line}")));
        }
    }
}

/// Runs every check, telling each result; stops early when the player left the world (nobody listens).
fn test(say: &Sender<String>) {
    let tone: Vec<f32> = audio::test_sound();
    match chain(&tone) {
        Ok(out) if out.iter().any(|s| s.abs() > 0.01) => drop(say.send("Libraries: OK (encryption, Opus, noise removal, auto volume)".into())),
        Ok(_) => drop(say.send("Libraries: FAILED (the sound came out silent)".into())),
        Err(e) => drop(say.send(format!("Libraries: FAILED ({e})"))),
    }
    audio::ERRORS.lock().unwrap_or_else(|e| e.into_inner()).clear();
    let mixer = Arc::new(Mutex::new(audio::Mixer::default()));
    let play = |pcm: &[f32]| mixer.lock().unwrap_or_else(|e| e.into_inner()).play(audio::TEST_SOUND, pcm);
    let (mic, heard) = sync_channel(64);
    let devices = audio::Audio::start("", "", Some(mic), mixer.clone());
    play(&tone);
    if say.send("You should hear three notes. Then talk for 5 seconds.".into()).is_err() {
        return;
    }
    let (start, mut voice) = (Instant::now(), Vec::new());
    while let Some(left) = RECORD.checked_sub(start.elapsed()) {
        match heard.recv_timeout(left) {
            Ok(frame) => voice.extend(frame),
            // Without a microphone its end is gone at once: the notes still get their time.
            Err(_) => std::thread::sleep(RECORD.saturating_sub(start.elapsed())),
        }
    }
    for (what, detail) in audio::ERRORS.lock().unwrap_or_else(|e| e.into_inner()).drain(..) {
        let _ = say.send(format!("{}: {detail}", what.rsplit('.').next().unwrap_or(what)));
    }
    let _ = say.send(format!("Speaker: {}", if devices.speaker_ok() { "opened" } else { "FAILED to open" }));
    let peak = voice.iter().fold(0f32, |m, s| m.max(s.abs()));
    let _ = say.send(match (voice.is_empty(), peak > 0.001) {
        (true, _) => "Microphone: FAILED, no sound arrived. Allow the microphone, then join again.".into(),
        (_, false) => "Microphone: opened, but only silence arrived".into(),
        _ => format!("Microphone: OK (loudest {:.0}%)", peak * 100.0),
    });
    if voice.is_empty() {
        return;
    }
    match chain(&voice) {
        Ok(out) => {
            play(&out);
            let _ = say.send("Now playing your voice back, as others would hear it.".into());
            std::thread::sleep(RECORD + Duration::from_secs(1));
            let _ = say.send("Test done.".into());
        }
        Err(e) => drop(say.send(format!("Voice through the libraries: FAILED ({e})"))),
    }
}

/// The client's way for a voice, sender to listener: noise removal, automatic volume, Opus, encryption and back.
fn chain(pcm: &[f32]) -> Result<Vec<f32>, String> {
    const N: usize = nnnoiseless::DenoiseState::FRAME_SIZE;
    let mut denoiser = nnnoiseless::DenoiseState::new();
    let mut agc = agc::Agc::new(audio::FRAME, audio::RATE);
    let secret = secret::Secret::random();
    let mut encoder = rusty_opus::OpusEncoder::new(audio::RATE as i32, 1, rusty_opus::Application::Voip).map_err(|e| format!("Opus encoder: {e:?}"))?;
    let mut decoder = rusty_opus::OpusDecoder::new(audio::RATE as i32, 1).map_err(|e| format!("Opus decoder: {e:?}"))?;
    let mut out = Vec::with_capacity(pcm.len());
    for frame in pcm.as_chunks::<{ audio::FRAME }>().0 {
        let mut frame = frame.to_vec();
        for part in frame.as_chunks_mut::<N>().0 {
            // RNNoise works on 16-bit sample values.
            let input = part.map(|s| s * 32768.0);
            let mut clean = [0f32; N];
            denoiser.process_frame(&mut clean, &input);
            *part = clean.map(|s| (s / 32768.0).clamp(-1.0, 1.0));
        }
        agc.process(&mut frame, 1.0, 12.0);
        let mut packet = [0u8; 1024];
        let size = encoder.encode(&frame, audio::FRAME, &mut packet).map_err(|e| format!("Opus encode: {e:?}"))?;
        let sealed = secret.encrypt(&packet[..size]);
        let opened = secret.decrypt(&sealed).filter(|p| p[..] == packet[..size]).ok_or("encryption round trip")?;
        let mut heard = vec![0f32; audio::FRAME];
        decoder.decode(&opened, audio::FRAME, &mut heard).map_err(|e| format!("Opus decode: {e:?}"))?;
        out.extend(heard);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_sound_survives_the_whole_chain() {
        let tone: Vec<f32> = crate::audio::test_sound().repeat(4);
        let out = super::chain(&tone).unwrap();
        assert_eq!(out.len(), tone.len() / crate::audio::FRAME * crate::audio::FRAME);
        assert!(out.iter().any(|s| s.abs() > 0.01) && out.iter().all(|s| s.is_finite()));
    }
}
