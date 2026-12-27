use crate::audio;
use crate::config::{self, TempGuard};
use crate::gemini;
use crate::state::AppState;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Arabic vocabulary bias prompt — dramatically improves accuracy even on Whisper Tiny!
const WHISPER_AR_PROMPT: &str = "أوامر جارفس باللهجة الأردنية والفلسطينية: افتح يوتيوب، شغّل أغنية، شغّل فيديو، ابحث عن، أضف مهمة، احفظ فكرة، ارفع الصوت، علي الصوت، وطي الصوت، اكتم الصوت، إيقاف مؤقت، الحاسبة، المفكرة، انزل لتحت، اطلع فوق، اضغط رقم، اكتب، حرّك الماوس، شوف الشاشة، دلني على، توقف، كمّل، إلغاء.";

pub fn transcribe(state: &Arc<AppState>, samples: &[i16]) -> Result<String, String> {
    let (stt_mode, gemini_model) = state
        .settings
        .lock()
        .map(|s| (s.stt_mode.clone(), s.gemini_model.clone()))
        .unwrap_or_else(|_| ("auto".into(), config::DEFAULT_GEMINI_MODEL.into()));
    let key = state
        .gemini_key
        .lock()
        .map(|k| k.trim().to_string())
        .unwrap_or_default();

    // Auto prefers Gemini Audio STT when user configured a Gemini API key (near-100% Arabic dialect, zero CPU/HDD!),
    // with automatic fallback to local Whisper on any error or quota limit.
    let try_gemini = match stt_mode.as_str() {
        "gemini" => !key.is_empty(),
        "whisper" => false,
        _ => !key.is_empty(),
    };

    if try_gemini {
        let wav = audio::encode_wav_pcm16(samples, audio::CAPTURE_SAMPLE_RATE);
        match gemini::transcribe_audio(&key, &gemini_model, &wav) {
            Ok(text) => return Ok(text),
            Err(gemini::GeminiError::Quota(msg)) => {
                state
                    .events
                    .emit_log("الصوت", &format!("{msg} تم التحويل تلقائياً إلى Whisper المحلي."));
            }
            Err(_) => {
                if stt_mode == "gemini" {
                    return Err("تعذّر تفريغ الصوت عبر Gemini. تحقّق من الإنترنت والمفتاح.".into());
                }
            }
        }
    }

    transcribe_local_whisper(samples)
}

fn transcribe_local_whisper(samples: &[i16]) -> Result<String, String> {
    let Some(engine) = config::whisper_engine_path() else {
        return Err("لم يتم العثور على محرك Whisper داخل مجلد voice (speech7.exe أو whisper-cli.exe).".into());
    };
    let Some(model) = config::whisper_model_path() else {
        return Err("ملف نموذج الصوت مفقود داخل مجلد voice (ggml-*.bin).".into());
    };

    let pid = std::process::id();
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let wav_path = std::env::temp_dir().join(format!("jarvis_next_{pid}_{stamp}.wav"));
    let _wav_guard = TempGuard::file(wav_path.clone());

    let wav = audio::encode_wav_pcm16(samples, audio::CAPTURE_SAMPLE_RATE);
    std::fs::write(&wav_path, &wav).map_err(|e| format!("تعذّر تجهيز ملف الصوت المؤقت: {e}"))?;

    let mut cmd = Command::new(&engine);
    cmd.args([
        "-m",
        &model.to_string_lossy(),
        "-l",
        "ar",
        "-t",
        "2",
        "-bs",
        "1",
        "-bo",
        "1",
        "-ng",
        "-nf",
        "-np",
        "-nt",
        "-sns",
        "--prompt",
        WHISPER_AR_PROMPT,
        "-f",
        &wav_path.to_string_lossy(),
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::null());

    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("تعذّر تشغيل محرك Whisper ({e}). تحقّق من مجلد voice."))?;

    let start = Instant::now();
    let timeout = Duration::from_secs(28);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let output = child
                    .wait_with_output()
                    .map_err(|_| "تعذّرت قراءة نتيجة Whisper.".to_string())?;
                if !status.success() {
                    return Err(format!(
                        "تعذّر تشغيل محرك الصوت (رمز {:?}). تحقّق من مجلد voice.",
                        status.code()
                    ));
                }
                let raw = String::from_utf8_lossy(&output.stdout);
                return Ok(clean_whisper_output(&raw));
            }
            Ok(None) => {
                if start.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("تأخر التعرّف الصوتي. جرّب تفعيل تفريغ Gemini أو جملة أقصر.".into());
                }
                std::thread::sleep(Duration::from_millis(80));
            }
            Err(_) => {
                let _ = child.kill();
                return Err("خطأ أثناء انتظار Whisper.".into());
            }
        }
    }
}

fn clean_whisper_output(raw: &str) -> String {
    let mut parts = Vec::new();
    for line in raw.lines() {
        let mut s = line.trim();
        // Strip optional timestamp prefix like [00:00:00.000 --> 00:00:03.000]
        if s.starts_with('[') {
            if let Some(end) = s.find(']') {
                s = s[end + 1..].trim();
            }
        }
        // Ignore common Whisper noise tokens on silence
        if s.is_empty()
            || matches!(
                s,
                "[BLANK_AUDIO]" | "(صمت)" | "[موسيقى]" | "[Music]" | "اشتركوا في القناة" | "شكراً للمشاهدة"
            )
        {
            continue;
        }
        parts.push(s);
    }
    parts.join(" ").trim().to_string()
}
