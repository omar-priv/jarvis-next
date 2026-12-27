use crate::audio;
use crate::browser::BrowserBridge;
use crate::codex;
use crate::config;
use crate::desktop::{self, DesktopAction, DesktopController};
use crate::live::LiveManager;
use crate::state::{AppState, ControlMode, PillState, Provider};
use crate::tts;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

const INDEX_HTML: &str = include_str!("../ui/index.html");
const APP_JS: &str = include_str!("../ui/app.js");

pub struct ServerCtx {
    pub state: Arc<AppState>,
    pub desktop: Arc<DesktopController>,
    pub browser: Arc<BrowserBridge>,
    pub mic: Arc<audio::MicManager>,
    pub live: Arc<LiveManager>,
    pub command_runner: Arc<dyn Fn(String, bool) + Send + Sync>,
    pub mic_starter: Arc<dyn Fn(String, bool) + Send + Sync>,
    pub halt_fn: Arc<dyn Fn() + Send + Sync>,
}

pub fn spawn_server(ctx: Arc<ServerCtx>) -> Result<(), String> {
    let listener = TcpListener::bind(config::SERVER_ADDR).map_err(|_| {
        "تعذّر فتح المنفذ 127.0.0.1:8787. أغلق نسخة JARVIS السابقة ثم أعد المحاولة.".to_string()
    })?;
    listener
        .set_nonblocking(false)
        .map_err(|e| format!("خطأ في إعداد الخادم: {e}"))?;

    thread::spawn(move || {
        for incoming in listener.incoming() {
            if ctx.state.shutdown.load(Ordering::SeqCst) {
                break;
            }
            if let Ok(stream) = incoming {
                let c = ctx.clone();
                thread::spawn(move || {
                    let _ = handle_conn(stream, c);
                });
            }
        }
    });
    Ok(())
}

fn handle_conn(mut stream: TcpStream, ctx: Arc<ServerCtx>) -> std::io::Result<()> {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));

    let mut reader = BufReader::new(stream.try_clone()?);
    let mut request_line = String::new();
    if reader.read_line(&mut request_line)? == 0 {
        return Ok(());
    }
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let raw_path = parts.next().unwrap_or("/");
    let path = raw_path.split('?').next().unwrap_or("/");

    let mut headers: HashMap<String, String> = HashMap::new();
    let mut content_len = 0usize;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            break;
        }
        let trimmed = line.trim_end_matches(|c| c == '\r' || c == '\n');
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            let kl = k.trim().to_ascii_lowercase();
            let val = v.trim().to_string();
            if kl == "content-length" {
                content_len = val.parse::<usize>().unwrap_or(0).min(128 * 1024);
            }
            headers.insert(kl, val);
        }
    }

    // Security checks: block DNS rebinding & cross-origin browser CSRF.
    if let Some(host) = headers.get("host") {
        let hl = host.to_ascii_lowercase();
        if hl != "127.0.0.1:8787" && hl != "localhost:8787" {
            return write_json(&mut stream, "403 Forbidden", &json!({ "ok": false, "message": "مضيف غير مسموح." }));
        }
    }
    if let Some(origin) = headers.get("origin") {
        let ol = origin.to_ascii_lowercase();
        let allowed = ol == config::SERVER_ORIGIN
            || ol == "http://localhost:8787"
            || ol == config::EXTENSION_ORIGIN;
        if !allowed {
            return write_json(&mut stream, "403 Forbidden", &json!({ "ok": false, "message": "مصدر غير مسموح." }));
        }
    }

    let mut body = vec![0u8; content_len];
    if content_len > 0 {
        reader.read_exact(&mut body)?;
    }

    if method == "OPTIONS" {
        return write_raw(
            &mut stream,
            "204 No Content",
            "text/plain",
            b"",
            headers.get("origin").map(|s| s.as_str()),
        );
    }

    // SSE stream (zero polling!)
    if method == "GET" && path == "/api/events" {
        return handle_sse(stream, ctx);
    }

    if method == "GET" {
        return match path {
            "/" | "/index.html" => write_raw(
                &mut stream,
                "200 OK",
                "text/html",
                INDEX_HTML.as_bytes(),
                None,
            ),
            "/app.js" | "/voice.js" => write_raw(
                &mut stream,
                "200 OK",
                "text/javascript",
                APP_JS.as_bytes(),
                None,
            ),
            "/api/status" => write_json(&mut stream, "200 OK", &ctx.state.status_json()),
            "/api/devices" => write_json(
                &mut stream,
                "200 OK",
                &json!({ "ok": true, "devices": audio::list_input_devices() }),
            ),
            "/api/screen-preview" => {
                if let Some((jpeg, _)) = crate::live::capture_primary_screen_jpeg(640, 58) {
                    write_raw(&mut stream, "200 OK", "image/jpeg", &jpeg, None)
                } else {
                    write_json(
                        &mut stream,
                        "503 Service Unavailable",
                        &json!({ "ok": false, "message": "تعذّر التقاط الشاشة." }),
                    )
                }
            }
            _ => write_raw(&mut stream, "404 Not Found", "text/plain", b"404", None),
        };
    }

    if method != "POST" {
        return write_raw(&mut stream, "405 Method Not Allowed", "text/plain", b"405", None);
    }

    let form = parse_form(&body);
    let origin = headers.get("origin").map(|s| s.as_str());

    // Extension bridge endpoints (compatible with Browser/worker.js & youtube.js)
    if path.starts_with("/extension/") {
        let resp = match path {
            "/extension/poll" => json!({ "ok": true, "message": ctx.browser.poll() }),
            "/extension/reply" => {
                let id = form.get("id").map(|s| s.as_str()).unwrap_or("");
                let result = form.get("result").map(|s| s.as_str()).unwrap_or("");
                let ok = ctx.browser.reply(id, result);
                json!({ "ok": ok, "message": if ok { "ok" } else { "expired" } })
            }
            "/extension/verify" => {
                let id = form.get("id").map(|s| s.as_str()).unwrap_or("");
                let query = form.get("query").map(|s| s.as_str()).unwrap_or("");
                let ok = ctx.browser.verify(id, query);
                json!({ "ok": true, "message": if ok { "ok" } else { "denied" } })
            }
            _ => json!({ "ok": false, "message": "مسار إضافة غير معروف." }),
        };
        return write_json_cors(&mut stream, "200 OK", &resp, origin);
    }

    let resp = match path {
        "/api/save-settings" => handle_save_settings(&ctx, &form),
        "/api/login" => {
            let st = ctx.state.clone();
            thread::spawn(move || {
                st.events.emit_log("Codex", "افتح المتصفح لإكمال تسجيل الدخول إلى ChatGPT…");
                match codex::run_login_interactive(st.clone()) {
                    Ok(msg) => st.events.emit_log("Codex", &msg),
                    Err(msg) => st.events.emit_log("Codex", &msg),
                }
            });
            json!({ "ok": true, "message": "بدأ تسجيل الدخول في المتصفح الافتراضي. أكمل الخطوات هناك." })
        }
        "/api/codex-check" => {
            codex::refresh_login_status_async(ctx.state.clone());
            json!({ "ok": true, "message": "جارٍ التحقق من حالة ChatGPT في الخلفية…" })
        }
        "/api/mic" => {
            let op = form.get("op").map(|s| s.as_str()).unwrap_or("stop");
            let dev = form.get("device").cloned().unwrap_or_default();
            match op {
                "start" => {
                    (ctx.mic_starter)(dev, false);
                    json!({ "ok": true, "message": "جارٍ فتح المايك…" })
                }
                "test" => {
                    (ctx.mic_starter)(dev, true);
                    json!({ "ok": true, "message": "بدأ اختبار المايك لمدة ٥ ثوانٍ…" })
                }
                _ => {
                    ctx.mic.stop(&ctx.state);
                    json!({ "ok": true, "message": "تم إيقاف المايك." })
                }
            }
        }
        "/api/command" => {
            let cmd = form.get("command").map(|s| s.trim().to_string()).unwrap_or_default();
            if cmd.is_empty() || cmd.chars().count() > config::MAX_COMMAND_CHARS {
                json!({ "ok": false, "message": "أدخل أمراً صالحاً (الحد ٤٠٠٠ حرف)." })
            } else {
                (ctx.command_runner)(cmd, false);
                json!({ "ok": true, "message": "تم استلام الأمر." })
            }
        }
        "/api/youtube" => {
            let id = form.get("id").map(|s| s.as_str()).unwrap_or("");
            let query = form.get("query").map(|s| s.as_str()).unwrap_or("");
            let play = form.get("play").map(|s| s == "yes").unwrap_or(false);
            match ctx.browser.open_youtube(id, query, play) {
                Ok(m) => {
                    ctx.state.events.emit_log("يوتيوب", &m);
                    json!({ "ok": true, "message": m })
                }
                Err(m) => json!({ "ok": false, "message": m }),
            }
        }
        "/api/open-app" => {
            let app = form.get("app").map(|s| s.as_str()).unwrap_or("");
            match desktop::open_app(app) {
                Ok(m) => json!({ "ok": true, "message": m }),
                Err(m) => json!({ "ok": false, "message": m }),
            }
        }
        "/api/task" => handle_task_op(&ctx.state, &form),
        "/api/note" => handle_note_op(&ctx.state, &form),
        "/api/arm" => {
            let token = form
                .get("token")
                .cloned()
                .filter(|t| !t.trim().is_empty())
                .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
            match ctx.desktop.arm(ctx.state.clone(), token.clone()) {
                Ok(m) => json!({ "ok": true, "token": token, "message": m }),
                Err(m) => json!({ "ok": false, "message": m }),
            }
        }
        "/api/disarm" => {
            let m = ctx.desktop.disarm(&ctx.state, None);
            json!({ "ok": true, "message": m })
        }
        "/api/input" => {
            let token = form.get("token").map(|s| s.as_str()).unwrap_or("");
            let action_raw = form.get("action").map(|s| s.as_str()).unwrap_or("");
            if action_raw.is_empty() {
                let ok = ctx.desktop.is_valid_token(token);
                json!({ "ok": ok, "message": if ok { "active" } else { "disarmed" } })
            } else {
                match serde_json::from_str::<DesktopAction>(action_raw) {
                    Ok(action) => {
                        let (ok, code, msg) = ctx.desktop.execute(&ctx.state, token, &action);
                        json!({ "ok": ok, "code": code, "message": msg })
                    }
                    Err(_) => json!({ "ok": false, "code": "invalid", "message": "طلب إجراء غير صالح." }),
                }
            }
        }
        "/api/live" => {
            let op = form.get("op").map(|s| s.as_str()).unwrap_or("stop");
            match op {
                "start" => match ctx.live.start(
                    ctx.state.clone(),
                    ctx.desktop.clone(),
                    ctx.browser.clone(),
                    ctx.mic.clone(),
                ) {
                    Ok(()) => {
                        if !ctx.mic.is_running() {
                            (ctx.mic_starter)(String::new(), false);
                        }
                        json!({ "ok": true, "message": "جارٍ تشغيل Gemini Live الصوتي المباشر مع المايك…" })
                    }
                    Err(m) => json!({ "ok": false, "message": m }),
                },
                "ask" => {
                    let text = form.get("text").cloned().unwrap_or_default();
                    let point = form.get("point").map(|s| s == "yes").unwrap_or(false);
                    match ctx.live.ask(text, point) {
                        Ok(()) => json!({ "ok": true, "message": "أُرسل سؤال الشاشة." }),
                        Err(m) => json!({ "ok": false, "message": m }),
                    }
                }
                _ => {
                    ctx.live.stop(&ctx.state);
                    json!({ "ok": true, "message": "تم إيقاف بث Gemini Live." })
                }
            }
        }
        "/api/point-confirm" => {
            let ok = form.get("ok").map(|s| s == "yes").unwrap_or(false);
            let token = form.get("token").map(|s| s.as_str()).unwrap_or("");
            if let Some((x, y)) = ctx.live.take_pending_point() {
                if ok {
                    let (done, code, msg) = ctx.desktop.execute(
                        &ctx.state,
                        token,
                        &DesktopAction {
                            op: "move".into(),
                            x: Some(x),
                            y: Some(y),
                            text: None,
                            delta: None,
                        },
                    );
                    json!({ "ok": done, "code": code, "message": msg })
                } else {
                    json!({ "ok": true, "message": "أُلغي تحريك المؤشر." })
                }
            } else {
                json!({ "ok": false, "message": "لا يوجد موضع مقترح حالياً." })
            }
        }
        "/api/browser" => {
            let op = form.get("op").map(|s| s.as_str()).unwrap_or("");
            let r = form.get("ref").map(|s| s.as_str()).unwrap_or("");
            match ctx.browser.request(op, r) {
                Ok(m) => json!({ "ok": true, "message": m }),
                Err(m) => json!({ "ok": false, "message": m }),
            }
        }
        "/api/tts-stop" => {
            tts::stop();
            json!({ "ok": true, "message": "أُوقف النطق." })
        }
        "/api/speech-settings" => match tts::open_windows_speech_settings() {
            Ok(()) => json!({ "ok": true, "message": "فُتحت إعدادات أصوات ويندوز. نزّل حزمة صوت عربية." }),
            Err(m) => json!({ "ok": false, "message": m }),
        },
        "/api/flush" => match ctx.state.flush_core() {
            Ok(m) => {
                ctx.state.events.emit("status", &ctx.state.status_json());
                json!({ "ok": true, "message": m })
            }
            Err(m) => json!({ "ok": false, "message": m }),
        },
        "/api/clean-temp" => {
            let removed = config::clean_stale_temp_dirs();
            json!({ "ok": true, "message": format!("تم تنظيف {removed} مجلد مؤقت فارغ.") })
        }
        "/api/organize-desktop" => {
            let st = ctx.state.clone();
            thread::spawn(move || {
                let msg = crate::files::organize_desktop().unwrap_or_else(|e| e);
                st.events.emit_log("سطح المكتب", &msg);
                tts::speak(st, msg);
            });
            json!({ "ok": true, "message": "راجع نافذة تأكيد ويندوز لترتيب سطح المكتب." })
        }
        "/api/undo-desktop" => {
            match crate::files::undo_organize_desktop() {
                Ok(m) => json!({ "ok": true, "message": m }),
                Err(m) => json!({ "ok": false, "message": m }),
            }
        }
        "/api/system-info" => {
            json!({ "ok": true, "message": crate::files::system_info() })
        }
        "/api/halt" => {
            (ctx.halt_fn)();
            json!({ "ok": true, "message": "تم إيقاف كل العمليات." })
        }
        _ => json!({ "ok": false, "message": "مسار غير موجود." }),
    };

    write_json(&mut stream, "200 OK", &resp)
}

fn handle_save_settings(ctx: &Arc<ServerCtx>, form: &HashMap<String, String>) -> Value {
    let provider = Provider::from_str_loose(form.get("provider").map(|s| s.as_str()).unwrap_or("local"));
    let allow = form.get("allow").map(|s| s == "yes").unwrap_or(false);
    let api_key_in = form.get("api_key").map(|s| s.trim().to_string()).unwrap_or_default();
    let remember_dpapi = form
        .get("remember_key_dpapi")
        .map(|s| s == "yes")
        .unwrap_or(false);

    if provider == Provider::Gemini && !allow {
        return json!({ "ok": false, "message": "أكّد أن حسابك بلا فوترة أو رصيد مدفوع قبل تفعيل Gemini." });
    }

    let existing_key = ctx
        .state
        .gemini_key
        .lock()
        .map(|k| k.clone())
        .unwrap_or_default();
    let effective_key = if !api_key_in.is_empty() {
        api_key_in
    } else {
        existing_key
    };
    if provider == Provider::Gemini && effective_key.len() < 12 {
        return json!({ "ok": false, "message": "أدخل مفتاح Gemini API صالحاً." });
    }

    let model = form
        .get("model")
        .map(|s| s.trim().to_string())
        .filter(|s| config::valid_model_name(s))
        .unwrap_or_else(|| config::DEFAULT_GEMINI_MODEL.into());
    let live_model = form
        .get("live_model")
        .map(|s| s.trim().to_string())
        .filter(|s| config::valid_model_name(s))
        .unwrap_or_else(|| config::DEFAULT_GEMINI_LIVE_MODEL.into());
    let tts_model = form
        .get("tts_model")
        .map(|s| s.trim().to_string())
        .filter(|s| config::valid_model_name(s))
        .unwrap_or_else(|| config::DEFAULT_GEMINI_TTS_MODEL.into());
    let tts_voice = form
        .get("tts_voice")
        .map(|s| s.trim().to_string())
        .filter(|s| config::valid_tts_voice(s))
        .unwrap_or_else(|| config::DEFAULT_TTS_VOICE.into());
    let effort = form
        .get("effort")
        .cloned()
        .filter(|e| matches!(e.as_str(), "minimal" | "low" | "medium" | "high"))
        .unwrap_or_else(|| "low".into());
    let stt_mode = form
        .get("stt_mode")
        .cloned()
        .filter(|m| matches!(m.as_str(), "auto" | "whisper" | "gemini"))
        .unwrap_or_else(|| "auto".into());
    let tts_mode = form
        .get("tts_mode")
        .cloned()
        .filter(|m| matches!(m.as_str(), "auto" | "gemini" | "browser" | "off"))
        .unwrap_or_else(|| "auto".into());
    let control_mode = ControlMode::from_str_loose(
        form.get("control_mode").map(|s| s.as_str()).unwrap_or("ask_first"),
    );
    let confirm_dialog = form.get("confirm_dialog").map(|s| s == "yes").unwrap_or(false);
    let review_speech = form.get("review_speech").map(|s| s == "yes").unwrap_or(false);
    let echo_guard = form.get("echo_guard").map(|s| s != "no").unwrap_or(true);
    let auto_fallback = form.get("auto_fallback").map(|s| s != "no").unwrap_or(true);
    let live_send_screen = form
        .get("live_send_screen")
        .map(|s| s == "yes")
        .unwrap_or(false);
    let mic_device = form.get("mic_device").cloned().unwrap_or_default();

    // Handle optional DPAPI encrypted storage vs session-only key
    if remember_dpapi && !effective_key.is_empty() {
        if let Err(e) = config::dpapi_save_secret(&config::dpapi_key_path(), &effective_key) {
            return json!({ "ok": false, "message": e });
        }
    } else if !remember_dpapi {
        config::delete_secret(&config::dpapi_key_path());
    }

    if let Ok(mut k) = ctx.state.gemini_key.lock() {
        *k = effective_key;
    }

    if let Ok(mut s) = ctx.state.settings.lock() {
        s.provider = provider.clone();
        s.gemini_model = model;
        s.gemini_live_model = live_model;
        s.gemini_tts_model = tts_model;
        s.tts_voice = tts_voice;
        s.effort = effort;
        s.stt_mode = stt_mode;
        s.tts_mode = tts_mode;
        s.control_mode = control_mode;
        s.confirm_dialog = confirm_dialog;
        s.review_speech = review_speech;
        s.echo_guard = echo_guard;
        s.remember_key_dpapi = remember_dpapi;
        s.allow_no_billing = allow;
        s.auto_fallback = auto_fallback;
        s.live_send_screen = live_send_screen;
        s.mic_device = mic_device;
        let _ = s.save();
    }

    ctx.live.stop(&ctx.state);
    ctx.state.enabled.store(true, Ordering::SeqCst);
    ctx.state.bump_generation();
    ctx.state.set_pill(PillState::Hidden);
    ctx.state.events.emit("status", &ctx.state.status_json());

    // Non-blocking background check for Codex so save-settings returns in <50ms!
    if provider == Provider::Codex {
        codex::refresh_login_status_async(ctx.state.clone());
    }

    json!({
        "ok": true,
        "message": format!("طُبّقت الإعدادات ({}) بنجاح.", provider.label_ar())
    })
}

fn handle_task_op(state: &Arc<AppState>, form: &HashMap<String, String>) -> Value {
    let op = form.get("op").map(|s| s.as_str()).unwrap_or("");
    let id = form.get("id").map(|s| s.as_str()).unwrap_or("");
    let title = form.get("title").map(|s| s.as_str()).unwrap_or("");
    let res = match state.core.lock() {
        Ok(mut c) => match op {
            "toggle" => c.toggle_task(id),
            "delete" => c.delete_task(id),
            "add" => c.add_task(title),
            _ => Err("إجراء مهمة غير مدعوم.".into()),
        },
        Err(_) => Err("خطأ داخلي.".into()),
    };
    match res {
        Ok(m) => {
            state.mark_dirty();
            let _ = state.flush_core();
            state.events.emit("status", &state.status_json());
            json!({ "ok": true, "message": m })
        }
        Err(m) => json!({ "ok": false, "message": m }),
    }
}

fn handle_note_op(state: &Arc<AppState>, form: &HashMap<String, String>) -> Value {
    let op = form.get("op").map(|s| s.as_str()).unwrap_or("");
    let id = form.get("id").map(|s| s.as_str()).unwrap_or("");
    let title = form.get("title").map(|s| s.as_str()).unwrap_or("");
    let res = match state.core.lock() {
        Ok(mut c) => match op {
            "delete" => c.delete_note(id),
            "add" => c.add_note(title),
            _ => Err("إجراء فكرة غير مدعوم.".into()),
        },
        Err(_) => Err("خطأ داخلي.".into()),
    };
    match res {
        Ok(m) => {
            state.mark_dirty();
            let _ = state.flush_core();
            state.events.emit("status", &state.status_json());
            json!({ "ok": true, "message": m })
        }
        Err(m) => json!({ "ok": false, "message": m }),
    }
}

fn handle_sse(mut stream: TcpStream, ctx: Arc<ServerCtx>) -> std::io::Result<()> {
    let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
    let headers = "HTTP/1.1 200 OK\r\n\
Content-Type: text/event-stream; charset=utf-8\r\n\
Cache-Control: no-cache\r\n\
Connection: keep-alive\r\n\
X-Frame-Options: DENY\r\n\r\n";
    stream.write_all(headers.as_bytes())?;
    let init = format!("event: status\ndata: {}\n\n", ctx.state.status_json());
    stream.write_all(init.as_bytes())?;
    stream.flush()?;

    let rx = ctx.state.events.subscribe();
    while !ctx.state.shutdown.load(Ordering::SeqCst) {
        match rx.recv_timeout(Duration::from_secs(15)) {
            Ok(msg) => {
                if stream.write_all(msg.as_bytes()).is_err() || stream.flush().is_err() {
                    break;
                }
            }
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                if stream.write_all(b": keepalive\n\n").is_err() || stream.flush().is_err() {
                    break;
                }
            }
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
        }
    }
    Ok(())
}

fn parse_form(body: &[u8]) -> HashMap<String, String> {
    url::form_urlencoded::parse(body)
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect()
}

fn write_json(stream: &mut TcpStream, status: &str, value: &Value) -> std::io::Result<()> {
    let body = value.to_string();
    write_raw(stream, status, "application/json", body.as_bytes(), None)
}

fn write_json_cors(
    stream: &mut TcpStream,
    status: &str,
    value: &Value,
    origin: Option<&str>,
) -> std::io::Result<()> {
    let body = value.to_string();
    write_raw(stream, status, "application/json", body.as_bytes(), origin)
}

fn write_raw(
    stream: &mut TcpStream,
    status: &str,
    mime: &str,
    body: &[u8],
    cors_origin: Option<&str>,
) -> std::io::Result<()> {
    let ct = if mime.starts_with("text/") || mime == "application/json" {
        format!("{mime}; charset=utf-8")
    } else {
        mime.to_string()
    };
    let mut header = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nX-Frame-Options: DENY\r\nX-Content-Type-Options: nosniff\r\nCache-Control: no-store\r\nConnection: close\r\n",
        body.len()
    );
    if let Some(org) = cors_origin {
        if org == config::EXTENSION_ORIGIN || org == config::SERVER_ORIGIN {
            header.push_str(&format!("Access-Control-Allow-Origin: {org}\r\n"));
            header.push_str("Vary: Origin\r\n");
        }
    }
    header.push_str("\r\n");
    stream.write_all(header.as_bytes())?;
    stream.write_all(body)?;
    stream.flush()
}
