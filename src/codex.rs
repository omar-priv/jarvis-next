use crate::config::{self, TempGuard};
use crate::intent::LLM_SYSTEM_PROMPT;
use crate::state::AppState;
use serde_json::json;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

static ACTIVE_PID: AtomicU32 = AtomicU32::new(0);
static CHECK_LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug)]
pub enum CodexError {
    Quota(String),
    Message(String),
}

fn build_codex_cmd() -> Option<Command> {
    if let Some(exe) = config::codex_exe_path() {
        let mut c = Command::new(exe);
        strip_secret_envs(&mut c);
        return Some(c);
    }
    if let Some(script) = config::codex_npm_script() {
        let mut c = Command::new("node.exe");
        c.arg(script);
        strip_secret_envs(&mut c);
        return Some(c);
    }
    None
}

fn strip_secret_envs(cmd: &mut Command) {
    for k in [
        "CODEX_ACCESS_TOKEN",
        "GEMINI_API_KEY",
        "OPENAI_API_KEY",
        "CODEX_API_KEY",
    ] {
        cmd.env_remove(k);
    }
}

/// Kill any active Codex child tree cleanly (called on emergency Stop or timeout).
pub fn cancel_active() {
    let pid = ACTIVE_PID.swap(0, Ordering::SeqCst);
    if pid != 0 {
        kill_tree(pid);
    }
}

fn kill_tree(pid: u32) {
    let mut c = Command::new("taskkill.exe");
    c.args(["/PID", &pid.to_string(), "/T", "/F"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    c.creation_flags(CREATE_NO_WINDOW);
    let _ = c.status();
}

/// Non-blocking async login check — NEVER blocks save-settings for 36 seconds on HDD!
pub fn refresh_login_status_async(state: Arc<AppState>) {
    thread::spawn(move || {
        let Ok(_guard) = CHECK_LOCK.try_lock() else {
            return;
        };
        let installed = config::codex_exe_path().is_some() || config::codex_npm_script().is_some();
        if !installed {
            if let Ok(mut a) = state.codex_auth.lock() {
                a.installed = false;
                a.checked = true;
                a.checking = false;
                a.logged_in = false;
                a.message = "ثبّت Codex CLI أو تأكد من وجود مجلد codex بجوار البرنامج.".into();
            }
            state.events.emit("status", &state.status_json());
            return;
        }
        if let Ok(mut a) = state.codex_auth.lock() {
            a.installed = true;
            a.checking = true;
            a.message = "جارٍ التحقق من جلسة ChatGPT في الخلفية…".into();
        }
        state.events.emit("status", &state.status_json());

        let (logged_in, msg) = check_login_blocking();
        if let Ok(mut a) = state.codex_auth.lock() {
            a.checked = true;
            a.checking = false;
            a.logged_in = logged_in;
            a.message = msg;
        }
        state.events.emit("status", &state.status_json());
    });
}

fn check_login_blocking() -> (bool, String) {
    let Some(mut cmd) = build_codex_cmd() else {
        return (false, "لم يُعثر على Codex CLI.".into());
    };
    cmd.args(["login", "status"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let Ok(mut child) = cmd.spawn() else {
        return (false, "تعذّر تشغيل Codex CLI.".into());
    };
    let start = Instant::now();
    // Generous 65s timeout because codex.exe (407MB) loads slowly on HDD + 4GB RAM!
    while start.elapsed() < Duration::from_secs(65) {
        match child.try_wait() {
            Ok(Some(_)) => {
                return match child.wait_with_output() {
                    Ok(out) => {
                        let combined = format!(
                            "{}\n{}",
                            String::from_utf8_lossy(&out.stdout),
                            String::from_utf8_lossy(&out.stderr)
                        )
                        .to_ascii_lowercase();
                        if combined.contains("logged in using chatgpt")
                            || combined.contains("logged in with chatgpt")
                        {
                            (true, "تم التحقق من تسجيل الدخول بحساب ChatGPT عبر Codex.".into())
                        } else {
                            (false, "اختر تسجيل الدخول بحساب ChatGPT في Codex.".into())
                        }
                    }
                    Err(_) => (false, "تعذّرت قراءة مخرجات Codex.".into()),
                };
            }
            Ok(None) => thread::sleep(Duration::from_millis(200)),
            Err(_) => {
                kill_tree(child.id());
                let _ = child.wait();
                return (false, "خطأ أثناء فحص حالة Codex.".into());
            }
        }
    }
    kill_tree(child.id());
    let _ = child.wait();
    (false, "انتهت مهلة فحص حالة Codex. أعد المحاولة.".into())
}

/// Interactive browser sign-in flow using the bundled Codex CLI.
pub fn run_login_interactive(state: Arc<AppState>) -> Result<String, String> {
    let Some(mut cmd) = build_codex_cmd() else {
        return Err("ثبّت Codex CLI أولاً ثم أعد تشغيل JARVIS.".into());
    };
    cmd.args(["login"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let mut child = cmd.spawn().map_err(|e| format!("تعذّر فتح تسجيل دخول Codex: {e}"))?;
    let pid = child.id();
    ACTIVE_PID.store(pid, Ordering::SeqCst);
    let start = Instant::now();
    let res = loop {
        if state.shutdown.load(Ordering::SeqCst) {
            kill_tree(pid);
            break Err("أُلغي تسجيل الدخول.".into());
        }
        match child.try_wait() {
            Ok(Some(st)) => {
                if st.success() {
                    break Ok("تم تسجيل الدخول بنجاح! جارٍ تحديث الحالة…".into());
                }
                break Err("لم يكتمل تسجيل الدخول عبر Codex.".into());
            }
            Ok(None) => {
                if start.elapsed() >= Duration::from_secs(160) {
                    kill_tree(pid);
                    break Err("انتهت مهلة تسجيل الدخول (١٦٠ ثانية).".into());
                }
                thread::sleep(Duration::from_millis(250));
            }
            Err(_) => break Err("خطأ أثناء انتظار تسجيل الدخول.".into()),
        }
    };
    ACTIVE_PID.store(0, Ordering::SeqCst);
    if res.is_ok() {
        refresh_login_status_async(state);
    }
    res
}

/// Execute a text prompt through Codex CLI with RAII temp directory cleanup (zero jarvis_text_* leaks!).
pub fn ask_text(state: &Arc<AppState>, prompt: &str) -> Result<String, CodexError> {
    let Some(mut cmd) = build_codex_cmd() else {
        return Err(CodexError::Message(
            "لم يُعثر على Codex CLI داخل مجلد codex.".into(),
        ));
    };

    let pid = std::process::id();
    let stamp = config::now_unix();
    let temp_dir = std::env::temp_dir().join(format!("jarvis_next_codex_{pid}_{stamp}"));
    if let Err(e) = std::fs::create_dir_all(&temp_dir) {
        return Err(CodexError::Message(format!("تعذّر إنشاء مجلد مؤقت لـ Codex: {e}")));
    }
    let _guard = TempGuard::dir(temp_dir.clone());
    let out_file = temp_dir.join("last.txt");

    let full_prompt = format!("{LLM_SYSTEM_PROMPT}\nالطلب هو: {prompt}");
    cmd.current_dir(&temp_dir)
        .args([
            "exec",
            "--ignore-user-config",
            "--disable",
            "shell_tool",
            "--ephemeral",
            "--skip-git-repo-check",
            "--sandbox",
            "read-only",
            "-o",
            &out_file.to_string_lossy(),
            &full_prompt,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    state.events.emit(
        "progress",
        &json!({ "text": "جارٍ تشغيل ChatGPT عبر Codex (قد يستغرق ٣٠-٦٠ ثانية على القرص الميكانيكي)…" }),
    );

    let mut child: Child = cmd
        .spawn()
        .map_err(|_| CodexError::Message("تعذّر تشغيل Codex CLI.".into()))?;
    let cpid = child.id();
    ACTIVE_PID.store(cpid, Ordering::SeqCst);

    let start = Instant::now();
    let gen = state.current_generation();
    let result = loop {
        if state.current_generation() != gen || state.shutdown.load(Ordering::SeqCst) {
            kill_tree(cpid);
            let _ = child.wait();
            break Err(CodexError::Message("أُلغي طلب Codex.".into()));
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                let output = child.wait_with_output().ok();
                let stderr = output
                    .as_ref()
                    .map(|o| String::from_utf8_lossy(&o.stderr).to_string())
                    .unwrap_or_default();
                let stdout = output
                    .as_ref()
                    .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
                    .unwrap_or_default();
                let file_text = std::fs::read_to_string(&out_file).unwrap_or_default();

                let merged_lower = format!("{stderr}\n{stdout}").to_ascii_lowercase();
                if merged_lower.contains("usage limit")
                    || merged_lower.contains("usage_limit_reached")
                    || merged_lower.contains("rate limit")
                    || merged_lower.contains("rate_limit")
                    || merged_lower.contains("429 too many requests")
                    || merged_lower.contains("out of credits")
                {
                    break Err(CodexError::Quota(
                        "بلغت حدّ استخدام Codex/ChatGPT.".into(),
                    ));
                }

                let text = if !file_text.trim().is_empty() {
                    file_text.trim().to_string()
                } else {
                    stdout.trim().to_string()
                };
                if status.success() && !text.is_empty() {
                    break Ok(text);
                }
                break Err(CodexError::Message(
                    "تعذّر إكمال طلب Codex. تحقّق من تسجيل الدخول وحصة الحساب.".into(),
                ));
            }
            Ok(None) => {
                if start.elapsed() >= Duration::from_secs(120) {
                    kill_tree(cpid);
                    let _ = child.wait();
                    break Err(CodexError::Message(
                        "انتهت مهلة Codex (١٢٠ ثانية). جرّب Gemini للاستجابة السريعة.".into(),
                    ));
                }
                thread::sleep(Duration::from_millis(200));
            }
            Err(_) => {
                kill_tree(cpid);
                break Err(CodexError::Message("خطأ أثناء انتظار Codex.".into()));
            }
        }
    };
    ACTIVE_PID.store(0, Ordering::SeqCst);
    result
}
