use crate::config;
use crate::intent::LLM_SYSTEM_PROMPT;
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use serde_json::{json, Value};
use std::time::Duration;

#[derive(Debug)]
pub enum GeminiError {
    Quota(String),
    Message(String),
}

fn agent(read_timeout_secs: u64) -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(8))
        .timeout_read(Duration::from_secs(read_timeout_secs))
        .build()
}

fn is_quota_error(status: u16, body: &str) -> bool {
    status == 429
        || body.contains("RESOURCE_EXHAUSTED")
        || body.to_ascii_lowercase().contains("quota")
        || body.to_ascii_lowercase().contains("rate limit")
}

fn thinking_level(effort: &str) -> &'static str {
    match effort.trim().to_ascii_lowercase().as_str() {
        "high" => "HIGH",
        "medium" => "MEDIUM",
        "minimal" => "MINIMAL",
        _ => "LOW",
    }
}

/// Try the selected Gemini model, and optionally rotate through free Flash models on 429/quota/404.
pub fn ask_text_with_fallback(
    key: &str,
    preferred_model: &str,
    effort: &str,
    prompt: &str,
    auto_fallback: bool,
) -> Result<(String, String), GeminiError> {
    let first = if config::valid_model_name(preferred_model) {
        preferred_model.trim()
    } else {
        config::DEFAULT_GEMINI_MODEL
    };
    let mut candidates: Vec<&str> = vec![first];
    if auto_fallback {
        for &m in config::FREE_GEMINI_MODELS {
            if !candidates.contains(&m) {
                candidates.push(m);
            }
        }
    }
    let mut last_err = GeminiError::Message("تعذّر الاتصال بـ Gemini.".into());
    for (idx, model) in candidates.iter().enumerate() {
        match ask_text(key, model, effort, prompt) {
            Ok(text) => return Ok((text, (*model).to_string())),
            Err(GeminiError::Quota(msg)) => {
                last_err = GeminiError::Quota(msg);
                if idx + 1 < candidates.len() {
                    continue;
                }
            }
            Err(GeminiError::Message(msg)) => {
                // Retry next model only if this model ID returned 404/unavailable.
                if auto_fallback && msg.contains("رقم 404") && idx + 1 < candidates.len() {
                    last_err = GeminiError::Message(msg);
                    continue;
                }
                return Err(GeminiError::Message(msg));
            }
        }
    }
    Err(last_err)
}

/// Native HTTPS Gemini text generation (no curl.exe spawn, no temp config files!).
pub fn ask_text(key: &str, model: &str, effort: &str, prompt: &str) -> Result<String, GeminiError> {
    let key = key.trim();
    if key.len() < 12 {
        return Err(GeminiError::Message("مفتاح Gemini API قصير أو غير صالح.".into()));
    }
    let model = if config::valid_model_name(model) {
        model.trim()
    } else {
        config::DEFAULT_GEMINI_MODEL
    };
    let url = format!(
        "https://generativelanguage.googleapis.com/v1beta/models/{model}:generateContent"
    );

    let mut gen_cfg = json!({
        "maxOutputTokens": 650,
    });
    // Gemini 3.x+ uses thinkingConfig.thinkingLevel instead of deprecated thinkingBudget.
    if model.starts_with("gemini-3") || model.starts_with("gemini-4") {
        gen_cfg["thinkingConfig"] = json!({
            "thinkingLevel": thinking_level(effort),
            "includeThoughts": false
        });
    }

    let body = json!({
        "systemInstruction": {
            "parts": [{ "text": LLM_SYSTEM_PROMPT }]
        },
        "contents": [{
            "role": "user",
            "parts": [{ "text": prompt }]
        }],
        "generationConfig": gen_cfg
    });

    let resp = agent(30)
        .post(&url)
        .set("Content-Type", "application/json")
        .set("x-goog-api-key", key)
        .send_json(body);

    let val: Value = match resp {
        Ok(r) => r
            .into_json()
            .map_err(|_| GeminiError::Message("تعذّر قراءة رد Gemini.".into()))?,
        Err(ureq::Error::Status(code, r)) => {
            let txt = r.into_string().unwrap_or_default();
            if is_quota_error(code, &txt) {
                return Err(GeminiError::Quota(
                    "وصلت إلى حدّ استخدام Gemini المجاني أو سرعة الطلبات.".into(),
                ));
            }
            return Err(GeminiError::Message(format!(
                "خطأ Gemini رقم {code}. تحقّق من المفتاح واسم النموذج ({model})."
            )));
        }
        Err(_) => {
            return Err(GeminiError::Message(
                "تعذّر الاتصال بـ Gemini. تحقّق من الإنترنت أو المفتاح.".into(),
            ));
        }
    };

    let parts = val
        .pointer("/candidates/0/content/parts")
        .and_then(|v| v.as_array())
        .ok_or_else(|| GeminiError::Message("لم يرجع Gemini نصاً.".into()))?;

    let mut text = String::new();
    for p in parts {
        if p.get("thought").and_then(|v| v.as_bool()).unwrap_or(false) {
            continue;
        }
        if let Some(t) = p.get("text").and_then(|v| v.as_str()) {
            text.push_str(t);
        }
    }
    let final_text = text.trim().to_string();
    if final_text.is_empty() {
        Err(GeminiError::Message("لم يرجع Gemini نصاً مفيداً.".into()))
    } else {
        Ok(final_text)
    }
}

/// Optional ultra-accurate Arabic STT via Gemini audio input (zero CPU/HDD load!).
pub fn transcribe_audio(key: &str, model: &str, wav_bytes: &[u8]) -> Result<String, GeminiError> {
    let key = key.trim();
    if key.len() < 12 {
        return Err(GeminiError::Message("مفتاح Gemini غير صالح لتفريغ الصوت.".into()));
    }
    let model = if config::valid_model_name(model) {
        model.trim()
    } else {
        config::DEFAULT_GEMINI_MODEL
    };
    let url = format!(
        "https://generativelanguage.googleapis.com/v1beta/models/{model}:generateContent"
    );
    let b64 = B64.encode(wav_bytes);
    let body = json!({
        "contents": [{
            "parts": [
                {
                    "text": "فرّغ الكلام العربي (قد يكون باللهجة الأردنية أو الفلسطينية) كنص فقط بدون شرح أو علامات تنسيق إضافية. إذا كان الصوت صمتاً أو غير مفهوم أعد نصاً فارغاً فقط."
                },
                {
                    "inlineData": {
                        "mimeType": "audio/wav",
                        "data": b64
                    }
                }
            ]
        }],
        "generationConfig": {
            "maxOutputTokens": 200,
            "temperature": 0.0
        }
    });

    let resp = agent(20)
        .post(&url)
        .set("Content-Type", "application/json")
        .set("x-goog-api-key", key)
        .send_json(body);

    let val: Value = match resp {
        Ok(r) => r
            .into_json()
            .map_err(|_| GeminiError::Message("تعذّر قراءة رد تفريغ Gemini.".into()))?,
        Err(ureq::Error::Status(code, r)) => {
            let txt = r.into_string().unwrap_or_default();
            if is_quota_error(code, &txt) {
                return Err(GeminiError::Quota("وصلت لحدّ استخدام تفريغ Gemini.".into()));
            }
            return Err(GeminiError::Message(format!("خطأ تفريغ Gemini رقم {code}.")));
        }
        Err(_) => return Err(GeminiError::Message("تعذّر الاتصال بـ Gemini للتفريغ.".into())),
    };

    let text = val
        .pointer("/candidates/0/content/parts/0/text")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    Ok(text)
}

/// Native Arabic TTS using Gemini Flash-Lite TTS (`gemini-3.8-flash-lite-tts` on v1beta).
/// Returns `(mime_type, raw_audio_bytes)`.
pub fn synthesize_speech(
    key: &str,
    tts_model: &str,
    voice_name: &str,
    text: &str,
) -> Result<(String, Vec<u8>), GeminiError> {
    let key = key.trim();
    if key.len() < 12 {
        return Err(GeminiError::Message("مفتاح Gemini غير صالح للنطق.".into()));
    }
    let model = if config::valid_model_name(tts_model) {
        tts_model.trim()
    } else {
        config::DEFAULT_GEMINI_TTS_MODEL
    };
    let voice = if config::valid_tts_voice(voice_name) {
        voice_name
    } else {
        config::DEFAULT_TTS_VOICE
    };
    let clipped: String = text.chars().take(420).collect();
    let url = format!(
        "https://generativelanguage.googleapis.com/v1beta/models/{model}:generateContent"
    );
    let body = json!({
        "contents": [{
            "parts": [{ "text": clipped }]
        }],
        "generationConfig": {
            "responseModalities": ["AUDIO"],
            "speechConfig": {
                "voiceConfig": {
                    "prebuiltVoiceConfig": {
                        "voiceName": voice
                    }
                }
            }
        }
    });

    let resp = agent(25)
        .post(&url)
        .set("Content-Type", "application/json")
        .set("x-goog-api-key", key)
        .send_json(body);

    let val: Value = match resp {
        Ok(r) => r
            .into_json()
            .map_err(|_| GeminiError::Message("تعذّر قراءة صوت Gemini.".into()))?,
        Err(ureq::Error::Status(code, r)) => {
            let txt = r.into_string().unwrap_or_default();
            if is_quota_error(code, &txt) {
                return Err(GeminiError::Quota("وصلت لحدّ استخدام نطق Gemini.".into()));
            }
            return Err(GeminiError::Message(format!("خطأ نطق Gemini رقم {code}.")));
        }
        Err(_) => return Err(GeminiError::Message("تعذّر الاتصال بخدمة نطق Gemini.".into())),
    };

    let parts = val
        .pointer("/candidates/0/content/parts")
        .and_then(|v| v.as_array())
        .ok_or_else(|| GeminiError::Message("لم يرجع Gemini بيانات صوتية.".into()))?;

    for p in parts {
        if let Some(inline) = p.get("inlineData") {
            let mime = inline
                .get("mimeType")
                .and_then(|v| v.as_str())
                .unwrap_or("audio/pcm;rate=24000")
                .to_string();
            if let Some(b64) = inline.get("data").and_then(|v| v.as_str()) {
                let bytes = B64
                    .decode(b64)
                    .map_err(|_| GeminiError::Message("بيانات الصوت غير صالحة.".into()))?;
                if !bytes.is_empty() {
                    return Ok((mime, bytes));
                }
            }
        }
    }
    Err(GeminiError::Message("رد TTS لم يحتوِ على صوت.".into()))
}
