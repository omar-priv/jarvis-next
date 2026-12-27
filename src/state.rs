use crate::config;
use crossbeam_channel::{bounded, Receiver, Sender};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

// Matches Jarvis 6/7 items.json schema 100% for drop-in data compatibility.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Task {
    pub id: String,
    pub title: String,
    pub category: String,
    pub xp: u32,
    pub done: bool,
    pub xp_awarded: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Note {
    pub id: String,
    pub title: String,
    pub body: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JarvisCore {
    pub tasks: Vec<Task>,
    pub notes: Vec<Note>,
    pub streak: u32,
    pub next_id: u64,
    pub xp: u32,
}

impl Default for JarvisCore {
    fn default() -> Self {
        Self {
            tasks: Vec::new(),
            notes: Vec::new(),
            streak: 0,
            next_id: 1,
            xp: 0,
        }
    }
}

impl JarvisCore {
    pub fn load() -> Self {
        let path = config::items_path();
        if let Ok(meta) = std::fs::metadata(&path) {
            if meta.len() > 2 * 1024 * 1024 {
                return Self::default();
            }
        }
        std::fs::read_to_string(&path)
            .ok()
            .and_then(|s| serde_json::from_str::<JarvisCore>(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) -> Result<(), String> {
        let path = config::items_path();
        let data = serde_json::to_vec_pretty(self)
            .map_err(|e| format!("تعذّر تجهيز بيانات الحفظ: {e}"))?;
        config::write_atomic(&path, &data)
            .map_err(|_| "تعذّر الحفظ. تحقق من المساحة وصلاحيات المجلد ثم أعد الحفظ.".into())
    }

    pub fn level(&self) -> u32 {
        1 + (self.xp / 100)
    }

    pub fn add_task(&mut self, raw_title: &str) -> Result<String, String> {
        let title = raw_title.trim();
        if title.is_empty() {
            return Err("اكتب عنوان المهمة أولاً.".into());
        }
        if self.tasks.len() + self.notes.len() >= config::MAX_ITEMS_COUNT
            || title.chars().count() > config::MAX_TITLE_CHARS
        {
            return Err("الحد ١٠٠٠ عنصر و٢٥٦ حرفاً للعنوان.".into());
        }
        let norm = normalize_key(title);
        if let Some(existing) = self.tasks.iter().find(|t| normalize_key(&t.title) == norm) {
            return Ok(format!(
                "هذا الهدف موجود مسبقاً («{}»). ممنوع تكراره لكسب XP مرتين.",
                existing.title
            ));
        }
        let id = format!("t_{}", self.next_id);
        self.next_id += 1;
        self.tasks.push(Task {
            id: id.clone(),
            title: title.to_string(),
            category: "life".into(),
            xp: 25,
            done: false,
            xp_awarded: false,
        });
        Ok(format!("تمت إضافة المهمة ({id}): «{title}»."))
    }

    pub fn toggle_task(&mut self, id: &str) -> Result<String, String> {
        let Some(task) = self.tasks.iter_mut().find(|t| t.id == id) else {
            return Err("المهمة غير موجودة.".into());
        };
        task.done = !task.done;
        let title = task.title.clone();
        if task.done && !task.xp_awarded {
            let bonus = task.xp;
            task.xp_awarded = true;
            self.xp += bonus;
            self.streak += 1;
            Ok(format!("أحسنت! أُنجزت المهمة «{title}» (+{bonus} XP)."))
        } else if task.done {
            Ok(format!("تم تحديد المهمة «{title}» كمكتملة."))
        } else {
            Ok(format!("أُعيد فتح المهمة «{title}»."))
        }
    }

    pub fn delete_task(&mut self, id: &str) -> Result<String, String> {
        let before = self.tasks.len();
        self.tasks.retain(|t| t.id != id);
        if self.tasks.len() == before {
            return Err("المهمة غير موجودة.".into());
        }
        Ok("تم حذف المهمة.".into())
    }

    pub fn add_note(&mut self, raw_title: &str) -> Result<String, String> {
        let title = raw_title.trim();
        if title.is_empty() {
            return Err("اكتب عنوان الفكرة أولاً.".into());
        }
        if self.tasks.len() + self.notes.len() >= config::MAX_ITEMS_COUNT
            || title.chars().count() > config::MAX_TITLE_CHARS
        {
            return Err("الحد ١٠٠٠ عنصر و٢٥٦ حرفاً للعنوان.".into());
        }
        let norm = normalize_key(title);
        if let Some(existing) = self.notes.iter().find(|n| normalize_key(&n.title) == norm) {
            return Ok(format!(
                "هذه الفكرة محفوظة مسبقاً («{}»). عدّل الموجودة بدل تكرارها.",
                existing.title
            ));
        }
        let id = format!("n_{}", self.next_id);
        self.next_id += 1;
        self.notes.push(Note {
            id: id.clone(),
            title: title.to_string(),
            body: "حُفظت عبر JARVIS".into(),
        });
        self.xp += 10;
        Ok(format!("حُفظت الفكرة ({id}): «{title}» (+10 XP)."))
    }

    pub fn delete_note(&mut self, id: &str) -> Result<String, String> {
        let before = self.notes.len();
        self.notes.retain(|n| n.id != id);
        if self.notes.len() == before {
            return Err("الفكرة غير موجودة.".into());
        }
        Ok("تم حذف الفكرة.".into())
    }
}

fn normalize_key(s: &str) -> String {
    s.trim()
        .to_lowercase()
        .chars()
        .filter(|c| !matches!(c, '\u{064B}'..='\u{0652}' | '\u{0640}'))
        .map(|c| match c {
            'أ' | 'إ' | 'آ' => 'ا',
            'ة' => 'ه',
            'ى' => 'ي',
            _ => c,
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Provider {
    Local,
    Codex,
    Gemini,
}

impl Provider {
    pub fn as_str(&self) -> &'static str {
        match self {
            Provider::Local => "local",
            Provider::Codex => "codex",
            Provider::Gemini => "gemini",
        }
    }

    pub fn from_str_loose(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "codex" => Provider::Codex,
            "gemini" | "gemini_api_key" => Provider::Gemini,
            _ => Provider::Local,
        }
    }

    pub fn label_ar(&self) -> &'static str {
        match self {
            Provider::Local => "محلي",
            Provider::Codex => "ChatGPT",
            Provider::Gemini => "Gemini",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlMode {
    AskFirst,
    TimedAllow,
    Off,
}

impl ControlMode {
    pub fn from_str_loose(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "timed_allow" => ControlMode::TimedAllow,
            "off" => ControlMode::Off,
            _ => ControlMode::AskFirst,
        }
    }
    pub fn as_str(&self) -> &'static str {
        match self {
            ControlMode::AskFirst => "ask_first",
            ControlMode::TimedAllow => "timed_allow",
            ControlMode::Off => "off",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedSettings {
    pub provider: Provider,
    pub gemini_model: String,
    pub gemini_live_model: String,
    pub gemini_tts_model: String,
    pub tts_voice: String,
    pub effort: String,
    pub stt_mode: String, // "auto" | "whisper" | "gemini"
    pub tts_mode: String, // "auto" | "gemini" | "browser" | "off"
    pub control_mode: ControlMode,
    pub confirm_dialog: bool, // true = MessageBoxW, false = in-app prompt or timed_allow
    pub review_speech: bool,
    pub echo_guard: bool,
    pub remember_key_dpapi: bool,
    pub allow_no_billing: bool,
    pub auto_fallback: bool,
    pub live_send_screen: bool,
    pub mic_device: String,
}

impl Default for SavedSettings {
    fn default() -> Self {
        let provider = std::fs::read_to_string(config::provider_path())
            .ok()
            .map(|s| Provider::from_str_loose(&s))
            .unwrap_or(Provider::Local);
        Self {
            provider,
            gemini_model: config::DEFAULT_GEMINI_MODEL.into(),
            gemini_live_model: config::DEFAULT_GEMINI_LIVE_MODEL.into(),
            gemini_tts_model: config::DEFAULT_GEMINI_TTS_MODEL.into(),
            tts_voice: config::DEFAULT_TTS_VOICE.into(),
            effort: "low".into(),
            stt_mode: "auto".into(),
            tts_mode: "auto".into(),
            control_mode: ControlMode::AskFirst,
            confirm_dialog: false,
            review_speech: false,
            echo_guard: true,
            remember_key_dpapi: false,
            allow_no_billing: false,
            auto_fallback: true,
            live_send_screen: false,
            mic_device: String::new(),
        }
    }
}

impl SavedSettings {
    pub fn load() -> Self {
        let mut s = std::fs::read_to_string(config::settings_path())
            .ok()
            .and_then(|raw| serde_json::from_str::<SavedSettings>(&raw).ok())
            .unwrap_or_default();
        if !config::valid_model_name(&s.gemini_model) {
            s.gemini_model = config::DEFAULT_GEMINI_MODEL.into();
        }
        if !config::valid_model_name(&s.gemini_live_model) {
            s.gemini_live_model = config::DEFAULT_GEMINI_LIVE_MODEL.into();
        }
        if !config::valid_model_name(&s.gemini_tts_model) {
            s.gemini_tts_model = config::DEFAULT_GEMINI_TTS_MODEL.into();
        }
        if !config::valid_tts_voice(&s.tts_voice) {
            s.tts_voice = config::DEFAULT_TTS_VOICE.into();
        }
        s
    }

    pub fn save(&self) -> Result<(), String> {
        let bytes = serde_json::to_vec_pretty(self)
            .map_err(|e| format!("تعذّر حفظ الإعدادات: {e}"))?;
        config::write_atomic(&config::settings_path(), &bytes)
            .map_err(|e| format!("تعذّر كتابة settings.json: {e}"))?;
        // Keep provider.txt compatible with Jarvis 6/7
        let _ = config::write_atomic(
            &config::provider_path(),
            match self.provider {
                Provider::Codex => b"codex",
                Provider::Gemini => b"gemini",
                Provider::Local => b"local",
            },
        );
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct CodexAuthState {
    pub installed: bool,
    pub checked: bool,
    pub checking: bool,
    pub logged_in: bool,
    pub message: String,
}

impl Default for CodexAuthState {
    fn default() -> Self {
        Self {
            installed: config::codex_exe_path().is_some() || config::codex_npm_script().is_some(),
            checked: false,
            checking: false,
            logged_in: false,
            message: "لم يُفحص بعد.".into(),
        }
    }
}

#[derive(Debug, Clone)]
pub enum PillState {
    Hidden,
    Ready,
    Listening,
    Thinking,
    Speaking,
    Armed,
    Stopped,
}

impl PillState {
    pub fn label_ar(&self) -> &'static str {
        match self {
            PillState::Hidden => "",
            PillState::Ready => "جاهز",
            PillState::Listening => "سامعك…",
            PillState::Thinking => "جارٍ المعالجة…",
            PillState::Speaking => "يتحدث…",
            PillState::Armed => "تحكم مفعّل · Esc للإيقاف",
            PillState::Stopped => "متوقف",
        }
    }
}

#[derive(Clone)]
pub struct EventHub {
    clients: Arc<Mutex<Vec<Sender<String>>>>,
}

impl EventHub {
    pub fn new() -> Self {
        Self {
            clients: Arc::new(Mutex::new(Vec::new())),
        }
    }

    pub fn subscribe(&self) -> Receiver<String> {
        let (tx, rx) = bounded(64);
        if let Ok(mut list) = self.clients.lock() {
            list.push(tx);
        }
        rx
    }

    pub fn emit(&self, event: &str, data: &Value) {
        let payload = format!("event: {event}\ndata: {data}\n\n");
        if let Ok(mut list) = self.clients.lock() {
            list.retain(|tx| tx.try_send(payload.clone()).is_ok());
        }
    }

    pub fn emit_log(&self, label: &str, text: &str) {
        self.emit("log", &json!({ "label": label, "text": text }));
    }

    pub fn emit_speech(&self, kind: &str, value: &str) {
        self.emit("speech", &json!({ "kind": kind, "value": value }));
    }
}

pub struct AppState {
    pub core: Mutex<JarvisCore>,
    pub dirty: AtomicBool,
    pub disk_writes: AtomicU64,
    pub coalesced: AtomicU64,
    pub settings: Mutex<SavedSettings>,
    pub gemini_key: Mutex<String>,
    pub enabled: AtomicBool,
    pub listening: AtomicBool,
    pub speaking: AtomicBool,
    pub busy: AtomicBool,
    pub generation: AtomicU64,
    pub pill: Mutex<PillState>,
    pub codex_auth: Mutex<CodexAuthState>,
    pub events: EventHub,
    pub shutdown: AtomicBool,
}

impl AppState {
    pub fn new() -> Arc<Self> {
        let settings = SavedSettings::load();
        let initial_key = if settings.remember_key_dpapi {
            config::dpapi_load_secret(&config::dpapi_key_path()).unwrap_or_default()
        } else {
            String::new()
        };
        let enabled = settings.control_mode != ControlMode::Off;
        Arc::new(Self {
            core: Mutex::new(JarvisCore::load()),
            dirty: AtomicBool::new(false),
            disk_writes: AtomicU64::new(0),
            coalesced: AtomicU64::new(0),
            settings: Mutex::new(settings),
            gemini_key: Mutex::new(initial_key),
            enabled: AtomicBool::new(enabled),
            listening: AtomicBool::new(false),
            speaking: AtomicBool::new(false),
            busy: AtomicBool::new(false),
            generation: AtomicU64::new(1),
            pill: Mutex::new(PillState::Hidden),
            codex_auth: Mutex::new(CodexAuthState::default()),
            events: EventHub::new(),
            shutdown: AtomicBool::new(false),
        })
    }

    pub fn current_generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    pub fn bump_generation(&self) -> u64 {
        self.generation.fetch_add(1, Ordering::SeqCst) + 1
    }

    pub fn mark_dirty(&self) {
        if self.dirty.swap(true, Ordering::SeqCst) {
            self.coalesced.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn flush_core(&self) -> Result<String, String> {
        if !self.dirty.load(Ordering::SeqCst) {
            return Ok("كل المهام والأفكار محفوظة مسبقاً.".into());
        }
        let snapshot = self.core.lock().map_err(|_| "خطأ داخلي في القفل.")?.clone();
        snapshot.save()?;
        self.dirty.store(false, Ordering::SeqCst);
        self.disk_writes.fetch_add(1, Ordering::Relaxed);
        Ok("تم حفظ المهام والأفكار والنقاط.".into())
    }

    pub fn set_pill(&self, next: PillState) {
        let label = next.label_ar();
        if let Ok(mut p) = self.pill.lock() {
            *p = next.clone();
        }
        self.events.emit("pill", &json!({ "text": label }));
        crate::tray::refresh_pill();
    }

    pub fn status_json(&self) -> Value {
        let s = self.settings.lock().map(|x| x.clone()).unwrap_or_default();
        let has_key = self
            .gemini_key
            .lock()
            .map(|k| !k.trim().is_empty())
            .unwrap_or(false);
        let core = self.core.lock().map(|c| c.clone()).unwrap_or_default();
        let auth = self.codex_auth.lock().map(|a| a.clone()).unwrap_or_default();
        let pill_text = self
            .pill
            .lock()
            .map(|p| p.label_ar().to_string())
            .unwrap_or_default();
        let engine = config::whisper_engine_path()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_string()));
        let model = config::whisper_model_path()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_string()));

        json!({
            "pill": pill_text,
            "provider": s.provider.as_str(),
            "model": s.gemini_model,
            "liveModel": s.gemini_live_model,
            "ttsModel": s.gemini_tts_model,
            "ttsVoice": s.tts_voice,
            "effort": s.effort,
            "sttMode": s.stt_mode,
            "ttsMode": s.tts_mode,
            "mode": if self.enabled.load(Ordering::SeqCst) { s.control_mode.as_str() } else { "off" },
            "confirmDialog": s.confirm_dialog,
            "reviewSpeech": s.review_speech,
            "echoGuard": s.echo_guard,
            "rememberKeyDpapi": s.remember_key_dpapi,
            "allowNoBilling": s.allow_no_billing,
            "autoFallback": s.auto_fallback,
            "liveSendScreen": s.live_send_screen,
            "micDevice": s.mic_device,
            "freeGeminiModels": config::FREE_GEMINI_MODELS,
            "hasGeminiKey": has_key,
            "listening": self.listening.load(Ordering::SeqCst),
            "speaking": self.speaking.load(Ordering::SeqCst),
            "busy": self.busy.load(Ordering::SeqCst),
            "enabled": self.enabled.load(Ordering::SeqCst),
            "codex": auth,
            "level": core.level(),
            "xp": core.xp,
            "streak": core.streak,
            "tasksCount": core.tasks.len(),
            "notesCount": core.notes.len(),
            "tasks": core.tasks,
            "notes": core.notes,
            "diskWrites": self.disk_writes.load(Ordering::Relaxed),
            "coalesced": self.coalesced.load(Ordering::Relaxed),
            "whisperEngine": engine,
            "whisperModel": model,
            "browserExtId": config::EXTENSION_ID,
            "dirty": self.dirty.load(Ordering::SeqCst),
        })
    }
}
