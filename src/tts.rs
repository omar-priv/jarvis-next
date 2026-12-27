use crate::audio;
use crate::config;
use crate::gemini;
use crate::state::AppState;
use serde_json::json;
use std::sync::Arc;
use std::thread;

/// Speak text out loud using the best available Arabic voice:
/// 1. Gemini TTS (`gemini-3.8-flash-lite-tts` -> native Windows waveOut, works with ZERO Windows Arabic voice pack!)
/// 2. Browser SpeechSynthesis (waits for `voiceschanged`, only when Arabic voice exists or explicitly selected)
pub fn speak(state: Arc<AppState>, text: String) {
    let clean = text.trim().to_string();
    if clean.is_empty() {
        return;
    }
    let (tts_mode, tts_model, tts_voice) = state
        .settings
        .lock()
        .map(|s| (s.tts_mode.clone(), s.gemini_tts_model.clone(), s.tts_voice.clone()))
        .unwrap_or_else(|_| {
            (
                "auto".into(),
                config::DEFAULT_GEMINI_TTS_MODEL.into(),
                config::DEFAULT_TTS_VOICE.into(),
            )
        });
    if tts_mode == "off" {
        return;
    }
    let key = state
        .gemini_key
        .lock()
        .map(|k| k.trim().to_string())
        .unwrap_or_default();

    let use_gemini = match tts_mode.as_str() {
        "gemini" => !key.is_empty(),
        "browser" => false,
        _ => !key.is_empty(),
    };

    if use_gemini {
        let gen = state.current_generation();
        thread::spawn(move || {
            match gemini::synthesize_speech(&key, &tts_model, &tts_voice, &clean) {
                Ok((mime, bytes)) => {
                    if state.current_generation() != gen {
                        return;
                    }
                    let (rate, pcm) = audio::parse_audio_payload(&mime, &bytes);
                    // Feed in ~4KB-8KB chunks for smooth playback & instant interruptibility
                    for chunk in pcm.chunks(9600) {
                        if state.current_generation() != gen {
                            break;
                        }
                        audio::play_pcm_chunk(rate, chunk.to_vec(), state.clone());
                    }
                }
                Err(gemini::GeminiError::Quota(_)) => {
                    state.events.emit(
                        "speak_browser",
                        &json!({ "text": clean, "reason": "quota" }),
                    );
                }
                Err(_) => {
                    if tts_mode == "auto" {
                        state.events.emit(
                            "speak_browser",
                            &json!({ "text": clean, "reason": "fallback" }),
                        );
                    }
                }
            }
        });
    } else {
        state
            .events
            .emit("speak_browser", &json!({ "text": clean, "reason": "browser" }));
    }
}

pub fn stop() {
    audio::stop_playback();
}

/// Open Windows 10/11 Speech Settings so the user can install an Arabic voice pack in one click.
#[cfg(windows)]
pub fn open_windows_speech_settings() -> Result<(), String> {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let op: Vec<u16> = "open\0".encode_utf16().collect();
    let target: Vec<u16> = "ms-settings:speech\0".encode_utf16().collect();
    let res = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            op.as_ptr(),
            target.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    if (res as isize) > 32 {
        Ok(())
    } else {
        Err("تعذّر فتح إعدادات الكلام في ويندوز.".into())
    }
}

#[cfg(not(windows))]
pub fn open_windows_speech_settings() -> Result<(), String> {
    Err("متاح على ويندوز فقط.".into())
}
