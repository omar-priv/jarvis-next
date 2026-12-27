#![cfg_attr(all(target_os = "windows", not(debug_assertions)), windows_subsystem = "windows")]

mod audio;
mod browser;
mod codex;
mod config;
mod desktop;
mod files;
mod gemini;
mod intent;
mod live;
mod server;
mod state;
mod stt;
mod system;
mod tray;
mod tts;

use browser::BrowserBridge;
use desktop::{DesktopAction, DesktopController};
use intent::Intent;
use live::LiveManager;
use serde_json::json;
use server::ServerCtx;
use state::{AppState, PillState, Provider};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

struct App {
    state: Arc<AppState>,
    desktop: Arc<DesktopController>,
    browser: Arc<BrowserBridge>,
    mic: Arc<audio::MicManager>,
    live: Arc<LiveManager>,
    youtube_until: AtomicU64,
}

impl App {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            state: AppState::new(),
            desktop: DesktopController::new(),
            browser: BrowserBridge::new(),
            mic: Arc::new(audio::MicManager::new()),
            live: LiveManager::new(),
            youtube_until: AtomicU64::new(0),
        })
    }

    fn report(&self, label: &str, text: &str, speak_it: bool) {
        self.state.events.emit_log(label, text);
        if speak_it {
            tts::speak(self.state.clone(), text.to_string());
        }
    }

    fn halt(&self) {
        self.state.bump_generation();
        self.state.enabled.store(false, Ordering::SeqCst);
        self.state.busy.store(false, Ordering::SeqCst);
        self.mic.stop(&self.state);
        self.live.stop(&self.state);
        tts::stop();
        codex::cancel_active();
        self.browser.cancel_pending();
        self.desktop.disarm(&self.state, None);
        self.state.set_pill(PillState::Stopped);
        self.state.events.emit("status", &self.state.status_json());
        self.state.events.emit_log(
            "جارفس",
            "توقفت كل العمليات. اضغط «تطبيق الإعدادات» للاستئناف.",
        );
    }

    fn start_mic(self: &Arc<Self>, device: String, test_mode: bool) {
        let me = self.clone();
        let dev = if device.is_empty() {
            self.state
                .settings
                .lock()
                .map(|s| s.mic_device.clone())
                .unwrap_or_default()
        } else {
            device
        };
        self.mic.start(self.state.clone(), dev, test_mode, move |samples, is_test| {
            let gen = me.state.current_generation();
            me.state.events.emit_speech("thinking", "أحوّل كلامك إلى نص…");
            if !is_test {
                me.state.set_pill(PillState::Thinking);
            }
            match stt::transcribe(&me.state, &samples) {
                Ok(text) => {
                    if me.state.current_generation() != gen {
                        return;
                    }
                    let clean = text.trim().to_string();
                    if clean.is_empty() {
                        if is_test {
                            me.state
                                .events
                                .emit_speech("sample", "لم يُسمع كلام واضح. تحقّق من مستوى المايك.");
                        } else {
                            me.state.events.emit_speech("ready", "لم أفهم الكلام. أعد المحاولة.");
                            if me.state.listening.load(Ordering::SeqCst) {
                                me.state.set_pill(PillState::Listening);
                            }
                        }
                        return;
                    }
                    if is_test {
                        me.state.events.emit_speech("sample", &clean);
                        return;
                    }
                    me.state.events.emit_speech("text", &clean);

                    let review = me
                        .state
                        .settings
                        .lock()
                        .map(|s| s.review_speech)
                        .unwrap_or(false);
                    let is_stop = matches!(
                        intent::parse_intent(&clean, false),
                        Some(Intent::StopAll)
                    );
                    if review && !is_stop {
                        me.state.events.emit("review", &json!({ "text": clean }));
                        if me.state.listening.load(Ordering::SeqCst) {
                            me.state.set_pill(PillState::Listening);
                        }
                        return;
                    }
                    me.run_command(clean, true);
                }
                Err(msg) => {
                    if is_test {
                        me.state.events.emit_speech("sample", &msg);
                    } else {
                        me.state.events.emit_speech("hint", &msg);
                        me.state.events.emit_log("الصوت", &msg);
                        if me.state.listening.load(Ordering::SeqCst) {
                            me.state.set_pill(PillState::Listening);
                        }
                    }
                }
            }
        });
    }

    fn run_command(self: &Arc<Self>, raw: String, from_voice: bool) {
        let trimmed = raw.trim().to_string();
        if trimmed.is_empty() {
            return;
        }
        let yt_ctx = config::now_unix() < self.youtube_until.load(Ordering::Relaxed);
        let parsed = intent::parse_intent(&trimmed, yt_ctx);

        if matches!(parsed, Some(Intent::StopAll)) {
            self.halt();
            return;
        }
        if !self.state.enabled.load(Ordering::SeqCst) {
            self.state
                .events
                .emit_log("جارفس", "اضغط «تطبيق الإعدادات» للاستئناف.");
            return;
        }

        if let Some(ref intent) = parsed {
            if !matches!(intent, Intent::TypeText { .. }) {
                self.state
                    .events
                    .emit_log(if from_voice { "أنت (صوت)" } else { "أنت" }, &trimmed);
            } else {
                self.state
                    .events
                    .emit_log(if from_voice { "أنت (صوت)" } else { "أنت" }, "كتابة نص");
            }
            if self.execute_local_intent(intent.clone()) {
                return;
            }
        } else {
            self.state
                .events
                .emit_log(if from_voice { "أنت (صوت)" } else { "أنت" }, &trimmed);
        }

        // Route natural questions / dialect requests to selected AI provider
        let provider = self
            .state
            .settings
            .lock()
            .map(|s| s.provider.clone())
            .unwrap_or(Provider::Local);

        if provider == Provider::Local {
            self.report(
                "جارفس",
                "لم أفهم هذا الشيء محلياً. جرّب أمراً أوضح أو اختر Gemini / ChatGPT من الإعدادات.",
                true,
            );
            return;
        }

        if self.state.busy.swap(true, Ordering::SeqCst) {
            self.state
                .events
                .emit_log("جارفس", "يوجد طلب سابق قيد التنفيذ. انتظر لحظة أو اضغط إيقاف.");
            return;
        }

        let me = self.clone();
        let gen = self.state.current_generation();
        thread::spawn(move || {
            me.state.set_pill(PillState::Thinking);
            me.state.events.emit("status", &me.state.status_json());

            let reply = match provider {
                Provider::Gemini => {
                    let key = me
                        .state
                        .gemini_key
                        .lock()
                        .map(|k| k.clone())
                        .unwrap_or_default();
                    let (model, effort, auto_fallback) = me
                        .state
                        .settings
                        .lock()
                        .map(|s| (s.gemini_model.clone(), s.effort.clone(), s.auto_fallback))
                        .unwrap_or_else(|_| {
                            (config::DEFAULT_GEMINI_MODEL.into(), "low".into(), true)
                        });
                    match gemini::ask_text_with_fallback(&key, &model, &effort, &trimmed, auto_fallback) {
                        Ok((t, used)) => {
                            if used != model {
                                me.state.events.emit_log(
                                    "Gemini",
                                    &format!("تم التحويل تلقائياً إلى {used} لتجاوز الحد/عدم التوفر."),
                                );
                            }
                            Ok(t)
                        }
                        Err(gemini::GeminiError::Quota(msg)) => {
                            me.state.events.emit("quota", &json!({ "from": "gemini", "cmd": trimmed }));
                            Err(msg)
                        }
                        Err(gemini::GeminiError::Message(msg)) => Err(msg),
                    }
                }
                Provider::Codex => match codex::ask_text(&me.state, &trimmed) {
                    Ok(t) => Ok(t),
                    Err(codex::CodexError::Quota(msg)) => {
                        me.state.events.emit("quota", &json!({ "from": "codex", "cmd": trimmed }));
                        Err(msg)
                    }
                    Err(codex::CodexError::Message(msg)) => Err(msg),
                },
                Provider::Local => unreachable!(),
            };

            me.state.busy.store(false, Ordering::SeqCst);
            if me.state.current_generation() != gen {
                return;
            }
            match reply {
                Ok(text) => {
                    if let Some((op, val)) = intent::parse_llm_action(&text) {
                        me.execute_llm_action(&op, &val);
                    } else {
                        me.report("جارفس", &text, true);
                    }
                }
                Err(msg) => {
                    me.report("جارفس", &msg, false);
                }
            }
            if me.state.listening.load(Ordering::SeqCst) {
                me.state.set_pill(PillState::Listening);
            } else if !me.state.speaking.load(Ordering::SeqCst) {
                me.state.set_pill(PillState::Hidden);
            }
            me.state.events.emit("status", &me.state.status_json());
        });
    }

    fn execute_llm_action(&self, op: &str, val: &str) {
        match op {
            "youtube" => {
                let _ = self.execute_local_intent(Intent::Youtube {
                    query: String::new(),
                    play: false,
                    browser: None,
                });
            }
            "search" => {
                let _ = self.execute_local_intent(Intent::Youtube {
                    query: val.to_string(),
                    play: false,
                    browser: None,
                });
            }
            "play" => {
                let _ = self.execute_local_intent(Intent::Youtube {
                    query: val.to_string(),
                    play: true,
                    browser: None,
                });
            }
            "task" => {
                let _ = self.execute_local_intent(Intent::AddTask {
                    text: val.to_string(),
                });
            }
            "note" => {
                let _ = self.execute_local_intent(Intent::AddNote {
                    text: val.to_string(),
                });
            }
            "app" => {
                let _ = self.execute_local_intent(Intent::OpenApp {
                    app: val.to_string(),
                });
            }
            "key" => {
                let _ = self.execute_local_intent(Intent::Key {
                    key: val.to_string(),
                });
            }
            "open_file" => {
                let _ = self.execute_local_intent(Intent::OpenFile {
                    target: val.to_string(),
                });
            }
            "list_folder" => {
                let _ = self.execute_local_intent(Intent::ListFolder {
                    target: val.to_string(),
                });
            }
            "create_folder" => {
                let _ = self.execute_local_intent(Intent::CreateFolder {
                    name: val.to_string(),
                });
            }
            "delete_file" => {
                let _ = self.execute_local_intent(Intent::DeleteFile {
                    target: val.to_string(),
                });
            }
            "organize_desktop" => {
                let _ = self.execute_local_intent(Intent::OrganizeDesktop);
            }
            "undo_organize_desktop" => {
                let _ = self.execute_local_intent(Intent::UndoOrganizeDesktop);
            }
            "system_info" => {
                let _ = self.execute_local_intent(Intent::SystemInfo);
            }
            "screenshot" => {
                let _ = self.execute_local_intent(Intent::Screenshot);
            }
            "list_windows" => {
                let _ = self.execute_local_intent(Intent::ListWindows);
            }
            "focus_window" => {
                let _ = self.execute_local_intent(Intent::FocusWindow {
                    target: val.to_string(),
                });
            }
            "close_window" => {
                let _ = self.execute_local_intent(Intent::CloseWindow {
                    target: val.to_string(),
                });
            }
            "window_op" => {
                let _ = self.execute_local_intent(Intent::WindowOp {
                    op: val.to_string(),
                });
            }
            "power" => {
                let _ = self.execute_local_intent(Intent::PowerAction {
                    action: val.to_string(),
                });
            }
            "empty_recycle_bin" => {
                let _ = self.execute_local_intent(Intent::EmptyRecycleBin);
            }
            "run_cmd" => {
                let cmd = val.to_string();
                let me_state = self.state.clone();
                thread::spawn(move || {
                    let msg = files::run_confirmed_command(&cmd).unwrap_or_else(|e| e);
                    me_state.events.emit_log("أمر النظام", &msg);
                    tts::speak(me_state, msg);
                });
            }
            _ => self.report("جارفس", "لم أفهم هذا الإجراء.", false),
        }
    }

    fn execute_local_intent(&self, intent: Intent) -> bool {
        match intent {
            Intent::StopAll => {
                self.halt();
                true
            }
            Intent::ConfirmYes | Intent::ConfirmNo | Intent::Continue => {
                // Delegate confirmation responses to UI (if pending dialog exists)
                self.state
                    .events
                    .emit("confirm_voice", &json!({ "yes": !matches!(intent, Intent::ConfirmNo) }));
                true
            }
            Intent::Status => {
                let msg = if let Ok(c) = self.state.core.lock() {
                    let prov = self
                        .state
                        .settings
                        .lock()
                        .map(|s| s.provider.label_ar())
                        .unwrap_or("محلي");
                    format!(
                        "مستواك {} | XP: {} | سلسلة: {} | مهام: {} | أفكار: {} | المزوّد: {}",
                        c.level(),
                        c.xp,
                        c.streak,
                        c.tasks.len(),
                        c.notes.len(),
                        prov
                    )
                } else {
                    "تعذّرت قراءة الحالة.".into()
                };
                self.report("جارفس", &msg, true);
                true
            }
            Intent::ListTasks => {
                let msg = if let Ok(c) = self.state.core.lock() {
                    if c.tasks.is_empty() {
                        "لا توجد مهام حالياً.".into()
                    } else {
                        c.tasks
                            .iter()
                            .take(6)
                            .map(|t| format!("{} {}", if t.done { "✓" } else { "•" }, t.title))
                            .collect::<Vec<_>>()
                            .join(" | ")
                    }
                } else {
                    "تعذّرت قراءة المهام.".into()
                };
                self.report("مهامك", &msg, true);
                true
            }
            Intent::CleanTemp => {
                let removed = config::clean_stale_temp_dirs();
                self.report("النظام", &format!("تم تنظيف {removed} مجلد مؤقت فارغ."), true);
                true
            }
            Intent::SystemInfo => {
                let info = files::system_info();
                self.report("النظام", &info, true);
                true
            }
            Intent::OpenFile { target } => {
                let msg = files::open_target(&target).unwrap_or_else(|e| e);
                self.report("الملفات", &msg, true);
                true
            }
            Intent::ListFolder { target } => {
                let msg = files::list_folder(&target).unwrap_or_else(|e| e);
                self.report("الملفات", &msg, false);
                true
            }
            Intent::CreateFolder { name } => {
                let msg = files::create_folder(&name, None).unwrap_or_else(|e| e);
                self.report("الملفات", &msg, true);
                true
            }
            Intent::DeleteFile { target } => {
                // Run in thread so the Windows confirmation dialog never stalls the caller!
                let st = self.state.clone();
                thread::spawn(move || {
                    let msg = files::delete_to_recycle_bin(&target).unwrap_or_else(|e| e);
                    st.events.emit_log("الحذف", &msg);
                    tts::speak(st, msg);
                });
                true
            }
            Intent::OrganizeDesktop => {
                let st = self.state.clone();
                thread::spawn(move || {
                    let msg = files::organize_desktop().unwrap_or_else(|e| e);
                    st.events.emit_log("سطح المكتب", &msg);
                    tts::speak(st, msg);
                });
                true
            }
            Intent::UndoOrganizeDesktop => {
                let msg = files::undo_organize_desktop().unwrap_or_else(|e| e);
                self.report("سطح المكتب", &msg, true);
                true
            }
            Intent::Screenshot => {
                let msg = system::save_screenshot().unwrap_or_else(|e| e);
                self.report("لقطة شاشة", &msg, true);
                true
            }
            Intent::ListWindows => {
                let msg = system::list_windows_text();
                self.report("النوافذ", &msg, false);
                true
            }
            Intent::FocusWindow { target } => {
                let msg = system::focus_window(&target).unwrap_or_else(|e| e);
                self.report("النوافذ", &msg, true);
                true
            }
            Intent::CloseWindow { target } => {
                let msg = system::close_window_by_name(&target).unwrap_or_else(|e| e);
                self.report("النوافذ", &msg, true);
                true
            }
            Intent::WindowOp { op } => {
                let msg = system::active_window_op(&op).unwrap_or_else(|e| e);
                self.report("النوافذ", &msg, true);
                true
            }
            Intent::PowerAction { action } => {
                let st = self.state.clone();
                thread::spawn(move || {
                    let msg = system::power_action(&action).unwrap_or_else(|e| e);
                    st.events.emit_log("الطاقة", &msg);
                    tts::speak(st, msg);
                });
                true
            }
            Intent::EmptyRecycleBin => {
                let st = self.state.clone();
                thread::spawn(move || {
                    let msg = system::empty_recycle_bin().unwrap_or_else(|e| e);
                    st.events.emit_log("السلة", &msg);
                    tts::speak(st, msg);
                });
                true
            }
            Intent::AddTask { text } => {
                let res = self.state.core.lock().map(|mut c| c.add_task(&text));
                match res {
                    Ok(Ok(m)) => {
                        self.state.mark_dirty();
                        let _ = self.state.flush_core();
                        self.state.events.emit("status", &self.state.status_json());
                        self.report("المهام", &m, true);
                    }
                    Ok(Err(m)) => self.report("المهام", &m, true),
                    Err(_) => {}
                }
                true
            }
            Intent::AddNote { text } => {
                let res = self.state.core.lock().map(|mut c| c.add_note(&text));
                match res {
                    Ok(Ok(m)) => {
                        self.state.mark_dirty();
                        let _ = self.state.flush_core();
                        self.state.events.emit("status", &self.state.status_json());
                        self.report("الأفكار", &m, true);
                    }
                    Ok(Err(m)) => self.report("الأفكار", &m, true),
                    Err(_) => {}
                }
                true
            }
            Intent::Youtube { query, play, browser } => {
                self.youtube_until
                    .store(config::now_unix() + 90, Ordering::Relaxed);
                let id = uuid::Uuid::new_v4().to_string();
                match self
                    .browser
                    .open_youtube_in(&id, &query, play, browser.as_deref())
                {
                    Ok(m) => self.report("يوتيوب", &m, true),
                    Err(m) => self.report("يوتيوب", &m, true),
                }
                true
            }
            Intent::SearchWeb { query, browser } => {
                match self.browser.search_web(&query, browser.as_deref()) {
                    Ok(m) => self.report("بحث", &m, true),
                    Err(m) => self.report("بحث", &m, true),
                }
                true
            }
            Intent::OpenApp { app } => {
                if matches!(app.as_str(), "brave" | "chrome") {
                    self.browser.set_preferred_browser(Some(&app));
                }
                match desktop::open_app(&app) {
                    Ok(m) => self.report("التطبيقات", &m, true),
                    Err(m) => self.report("التطبيقات", &m, true),
                }
                true
            }
            Intent::ScreenAsk { text, point } => {
                if !self.live.is_active() {
                    self.report(
                        "الشاشة",
                        "ابدأ بث Gemini Live أولاً من لوحة الشاشة ثم أعد سؤالك.",
                        true,
                    );
                    return true;
                }
                if let Err(m) = self.live.ask(text, point) {
                    self.report("الشاشة", &m, false);
                }
                true
            }
            Intent::BrowserClickRef { r } => {
                let br = self.browser.clone();
                let st = self.state.clone();
                thread::spawn(move || {
                    match br.request("click", &r) {
                        Ok(raw) => {
                            let val: serde_json::Value =
                                serde_json::from_str(&raw).unwrap_or_default();
                            if val.get("ok").and_then(|v| v.as_bool()).unwrap_or(false) {
                                st.events.emit_log("المتصفح", &format!("تم تفعيل {r}."));
                            } else {
                                let err = val
                                    .get("error")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("تعذّر تفعيل العنصر.");
                                st.events.emit_log("المتصفح", err);
                            }
                        }
                        Err(m) => st.events.emit_log("المتصفح", &m),
                    }
                });
                true
            }
            Intent::BrowserClickName { name } => {
                let br = self.browser.clone();
                let st = self.state.clone();
                thread::spawn(move || match br.request("list", "") {
                    Ok(raw) => {
                        let val: serde_json::Value = serde_json::from_str(&raw).unwrap_or_default();
                        let target_norm = intent::normalize_ar(&name);
                        let mut matches = Vec::new();
                        if let Some(items) = val.get("items").and_then(|v| v.as_array()) {
                            for pair in items {
                                if let (Some(rf), Some(label)) = (
                                    pair.get(0).and_then(|v| v.as_str()),
                                    pair.get(1).and_then(|v| v.as_str()),
                                ) {
                                    if intent::normalize_ar(label) == target_norm {
                                        matches.push(rf.to_string());
                                    }
                                }
                            }
                        }
                        if matches.len() == 1 {
                            let rf = &matches[0];
                            match br.request("click", rf) {
                                Ok(_) => st.events.emit_log("المتصفح", &format!("تم طلب تفعيل {rf}.")),
                                Err(e) => st.events.emit_log("المتصفح", &e),
                            }
                        } else {
                            st.events.emit_log(
                                "المتصفح",
                                "لم أحدد زراً فريداً بهذا الاسم. قل «اضغط رقم …».",
                            );
                        }
                    }
                    Err(m) => st.events.emit_log("المتصفح", &m),
                });
                true
            }
            Intent::TypeText { text } => self.run_desktop_action(DesktopAction {
                op: "type".into(),
                x: None,
                y: None,
                text: Some(text),
                delta: None,
            }),
            Intent::MoveMouse { x, y } => self.run_desktop_action(DesktopAction {
                op: "move".into(),
                x: Some(x),
                y: Some(y),
                text: None,
                delta: None,
            }),
            Intent::ClickHere => self.run_desktop_action(DesktopAction {
                op: "here".into(),
                x: None,
                y: None,
                text: None,
                delta: None,
            }),
            Intent::DoubleClickHere => self.run_desktop_action(DesktopAction {
                op: "double".into(),
                x: None,
                y: None,
                text: None,
                delta: None,
            }),
            Intent::RightClickHere => self.run_desktop_action(DesktopAction {
                op: "right".into(),
                x: None,
                y: None,
                text: None,
                delta: None,
            }),
            Intent::Scroll { delta } => self.run_desktop_action(DesktopAction {
                op: "scroll".into(),
                x: None,
                y: None,
                text: None,
                delta: Some(delta),
            }),
            Intent::Key { key } => self.run_desktop_action(DesktopAction {
                op: "key".into(),
                x: None,
                y: None,
                text: Some(key),
                delta: None,
            }),
        }
    }

    fn run_desktop_action(&self, action: DesktopAction) -> bool {
        let Some(token) = self.desktop.active_token() else {
            self.report(
                "التحكم",
                "فعّل التحكم بالماوس ولوحة المفاتيح أولاً من الواجهة.",
                true,
            );
            return true;
        };
        let (ok, code, msg) = self.desktop.execute(&self.state, &token, &action);
        if code == "moved" {
            self.state
                .events
                .emit("moved_prompt", &json!({ "action": action, "message": msg }));
            self.report("التحكم", &msg, true);
        } else {
            self.report(if ok { "التحكم" } else { "تنبيه" }, &msg, !ok);
        }
        true
    }
}

#[cfg(windows)]
fn ensure_single_instance() -> bool {
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
    use windows_sys::Win32::System::Threading::CreateMutexW;
    let name: Vec<u16> = "Local\\JarvisNextSingleInstanceMutex\0"
        .encode_utf16()
        .collect();
    unsafe {
        let h = CreateMutexW(std::ptr::null(), 1, name.as_ptr());
        if h.is_null() {
            return true;
        }
        GetLastError() != ERROR_ALREADY_EXISTS
    }
}

#[cfg(not(windows))]
fn ensure_single_instance() -> bool {
    true
}

fn open_ui_in_browser() {
    let _ = desktop::open_url(config::SERVER_ORIGIN);
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let no_browser = args.iter().any(|a| a == "--no-browser");

    if !ensure_single_instance() {
        open_ui_in_browser();
        return;
    }

    let app = App::new();

    // Background coalesced disk writer (writes only when dirty, minimal HDD wear!)
    {
        let st = app.state.clone();
        thread::spawn(move || {
            let mut last = Instant::now();
            while !st.shutdown.load(Ordering::SeqCst) {
                thread::sleep(Duration::from_secs(2));
                if last.elapsed() >= Duration::from_secs(10) && st.dirty.load(Ordering::SeqCst) {
                    let _ = st.flush_core();
                    last = Instant::now();
                }
            }
            let _ = st.flush_core();
        });
    }

    // Build HTTP + SSE server
    let a1 = app.clone();
    let a2 = app.clone();
    let a3 = app.clone();
    let ctx = Arc::new(ServerCtx {
        state: app.state.clone(),
        desktop: app.desktop.clone(),
        browser: app.browser.clone(),
        mic: app.mic.clone(),
        live: app.live.clone(),
        command_runner: Arc::new(move |cmd, from_voice| a1.run_command(cmd, from_voice)),
        mic_starter: Arc::new(move |dev, is_test| a2.start_mic(dev, is_test)),
        halt_fn: Arc::new(move || a3.halt()),
    });

    if let Err(err) = server::spawn_server(ctx) {
        #[cfg(windows)]
        {
            use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};
            let t: Vec<u16> = format!("{err}\0").encode_utf16().collect();
            let cap: Vec<u16> = "JARVIS Next\0".encode_utf16().collect();
            unsafe {
                MessageBoxW(std::ptr::null_mut(), t.as_ptr(), cap.as_ptr(), MB_OK | MB_ICONERROR);
            }
        }
        return;
    }

    // If Codex is the persisted provider, warm login status check asynchronously in background
    if app
        .state
        .settings
        .lock()
        .map(|s| s.provider == Provider::Codex)
        .unwrap_or(false)
    {
        codex::refresh_login_status_async(app.state.clone());
    }

    if !no_browser {
        open_ui_in_browser();
    }

    let app_tray = app.clone();
    tray::run_ui_loop(app.state.clone(), move |act| match act {
        tray::TrayAction::OpenUi => open_ui_in_browser(),
        tray::TrayAction::ToggleMic => {
            if app_tray.state.listening.load(Ordering::SeqCst) {
                app_tray.mic.stop(&app_tray.state);
            } else {
                app_tray.start_mic(String::new(), false);
            }
        }
        tray::TrayAction::Disarm => {
            app_tray
                .desktop
                .disarm(&app_tray.state, Some("تم سحب التحكم من أيقونة النظام."));
        }
        tray::TrayAction::StopAll => app_tray.halt(),
        tray::TrayAction::SpeechSettings => {
            let _ = tts::open_windows_speech_settings();
        }
        tray::TrayAction::Quit => {
            app_tray.state.shutdown.store(true, Ordering::SeqCst);
            app_tray.halt();
            let _ = app_tray.state.flush_core();
        }
    });

    app.state.shutdown.store(true, Ordering::SeqCst);
    codex::cancel_active();
    let _ = app.state.flush_core();
}
