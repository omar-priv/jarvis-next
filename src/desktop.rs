use crate::config::{self, ARM_DURATION_SECS};
use crate::state::{AppState, ControlMode, PillState};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct DesktopAction {
    pub op: String,
    #[serde(default)]
    pub x: Option<i32>,
    #[serde(default)]
    pub y: Option<i32>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub delta: Option<i32>,
}

struct ArmSession {
    token: String,
    expires_at: Instant,
    last_pos: Option<(i32, i32)>,
}

pub struct DesktopController {
    session: Mutex<Option<ArmSession>>,
}

impl DesktopController {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            session: Mutex::new(None),
        })
    }

    pub fn arm(self: &Arc<Self>, state: Arc<AppState>, token: String) -> Result<String, String> {
        if token.trim().is_empty() || token.len() > 80 {
            return Err("رمز الجلسة غير صالح.".into());
        }
        let pos = cursor_pos();
        if let Ok(mut s) = self.session.lock() {
            *s = Some(ArmSession {
                token: token.clone(),
                expires_at: Instant::now() + Duration::from_secs(ARM_DURATION_SECS),
                last_pos: pos,
            });
        }
        state.set_pill(PillState::Armed);
        state.events.emit("armed", &json!({ "armed": true, "token": token }));

        // Spawn lightweight Esc-key watchdog ONLY while armed (never hijacks global Esc!).
        let me = self.clone();
        let st = state.clone();
        let watch_token = token;
        thread::spawn(move || {
            loop {
                thread::sleep(Duration::from_millis(50));
                if st.shutdown.load(std::sync::atomic::Ordering::SeqCst) {
                    break;
                }
                let active = me
                    .session
                    .lock()
                    .ok()
                    .map(|g| {
                        g.as_ref()
                            .map(|sess| sess.token == watch_token && Instant::now() < sess.expires_at)
                            .unwrap_or(false)
                    })
                    .unwrap_or(false);
                if !active {
                    break;
                }
                if is_escape_pressed() {
                    me.disarm(&st, Some("تم سحب التحكم بالماوس والكيبورد بزر Esc."));
                    break;
                }
            }
        });

        Ok("التحكم نشط لعشر دقائق. اضغط Esc في أي لحظة لإيقافه فوراً.".into())
    }

    pub fn disarm(&self, state: &Arc<AppState>, reason: Option<&str>) -> String {
        let was_active = if let Ok(mut s) = self.session.lock() {
            s.take().is_some()
        } else {
            false
        };
        if was_active {
            state.events.emit("armed", &json!({ "armed": false }));
            if !state.listening.load(std::sync::atomic::Ordering::SeqCst) {
                state.set_pill(PillState::Hidden);
            } else {
                state.set_pill(PillState::Listening);
            }
            if let Some(msg) = reason {
                state.events.emit_log("التحكم", msg);
            }
        }
        "تم إيقاف التحكم بالماوس ولوحة المفاتيح.".into()
    }

    pub fn is_valid_token(&self, token: &str) -> bool {
        if let Ok(mut s) = self.session.lock() {
            if let Some(sess) = s.as_ref() {
                if Instant::now() >= sess.expires_at {
                    *s = None;
                    return false;
                }
                return sess.token == token;
            }
        }
        false
    }

    pub fn is_armed(&self) -> bool {
        if let Ok(mut s) = self.session.lock() {
            if let Some(sess) = s.as_ref() {
                if Instant::now() >= sess.expires_at {
                    *s = None;
                    return false;
                }
                return true;
            }
        }
        false
    }

    pub fn active_token(&self) -> Option<String> {
        if let Ok(mut s) = self.session.lock() {
            if let Some(sess) = s.as_ref() {
                if Instant::now() >= sess.expires_at {
                    *s = None;
                    return None;
                }
                return Some(sess.token.clone());
            }
        }
        None
    }

    /// Execute a desktop action safely. Returns `(ok, code, message)`.
    pub fn execute(
        &self,
        state: &Arc<AppState>,
        token: &str,
        action: &DesktopAction,
    ) -> (bool, &'static str, String) {
        if !self.is_valid_token(token) {
            return (
                false,
                "disarmed",
                "فعّل التحكم بالماوس ولوحة المفاتيح أولاً.".into(),
            );
        }

        // Pause if the human moved the mouse significantly since our last move.
        if matches!(action.op.as_str(), "move" | "here" | "click" | "double" | "right") {
            if let (Some(cur), Ok(g)) = (cursor_pos(), self.session.lock()) {
                if let Some(sess) = g.as_ref() {
                    if let Some((lx, ly)) = sess.last_pos {
                        let dist = (cur.0 - lx).abs() + (cur.1 - ly).abs();
                        if dist > 90 && action.op == "move" {
                            drop(g);
                            if let Ok(mut mut_g) = self.session.lock() {
                                if let Some(s) = mut_g.as_mut() {
                                    s.last_pos = Some(cur);
                                }
                            }
                            return (
                                false,
                                "moved",
                                "لاحظت حركة الماوس بيدك. هل تريد المتابعة أم الإلغاء؟".into(),
                            );
                        }
                    }
                }
            }
        }

        let (ctrl_mode, confirm_dialog) = state
            .settings
            .lock()
            .map(|s| (s.control_mode.clone(), s.confirm_dialog))
            .unwrap_or((ControlMode::AskFirst, false));

        let needs_confirm = confirm_dialog
            && ctrl_mode == ControlMode::AskFirst
            && matches!(
                action.op.as_str(),
                "click" | "double" | "right" | "here" | "type"
            );

        if needs_confirm {
            let desc = describe_action(action);
            if !confirm_win32_dialog(&desc) {
                return (false, "cancelled", "أُلغي الإجراء.".into());
            }
        }

        let res = match action.op.as_str() {
            "move" => {
                let x = action.x.unwrap_or(500).clamp(0, 1000);
                let y = action.y.unwrap_or(500).clamp(0, 1000);
                let (px, py) = norm_to_screen(x, y);
                let ok = set_cursor_pos(px, py);
                if ok {
                    if let Ok(mut g) = self.session.lock() {
                        if let Some(sess) = g.as_mut() {
                            sess.last_pos = Some((px, py));
                        }
                    }
                    Ok("تم تحريك المؤشر.".into())
                } else {
                    Err("تعذّر تحريك المؤشر.".into())
                }
            }
            "here" | "click" => mouse_click(false, false),
            "double" => mouse_click(true, false),
            "right" => mouse_click(false, true),
            "scroll_down" => mouse_scroll(-480),
            "scroll_up" => mouse_scroll(480),
            "scroll" => mouse_scroll(action.delta.unwrap_or(-480).clamp(-1200, 1200)),
            "type" => {
                let text = action.text.as_deref().unwrap_or("");
                if text.is_empty() || text.chars().count() > 600 {
                    Err("النص غير صالح للكتابة.".into())
                } else {
                    type_unicode(text)
                }
            }
            "key" => {
                let k = action.text.as_deref().unwrap_or("");
                send_named_key(k)
            }
            _ => Err("إجراء غير مدعوم.".into()),
        };

        // Update tracked cursor position after any move
        if let Some(pos) = cursor_pos() {
            if let Ok(mut g) = self.session.lock() {
                if let Some(sess) = g.as_mut() {
                    sess.last_pos = Some(pos);
                }
            }
        }

        match res {
            Ok(msg) => (true, "ok", msg),
            Err(msg) => (false, "error", msg),
        }
    }
}

fn describe_action(a: &DesktopAction) -> String {
    match a.op.as_str() {
        "here" | "click" => "نقرة ماوس في الموضع الحالي".into(),
        "double" => "نقرة مزدوجة في الموضع الحالي".into(),
        "right" => "نقرة زر يمين في الموضع الحالي".into(),
        "type" => {
            let preview: String = a.text.as_deref().unwrap_or("").chars().take(48).collect();
            format!("كتابة النص: {preview}")
        }
        "move" => format!(
            "تحريك المؤشر إلى X={}  Y={}",
            a.x.unwrap_or(500),
            a.y.unwrap_or(500)
        ),
        _ => a.op.clone(),
    }
}

/// Safe allow-listed built-in Windows apps & installed browsers launcher.
pub fn open_app(app: &str) -> Result<String, String> {
    match app.trim().to_ascii_lowercase().as_str() {
        "brave" => {
            if let Some(exe) = find_brave_exe() {
                Command::new(exe)
                    .spawn()
                    .map(|_| ())
                    .map_err(|_| "تعذّر فتح متصفح Brave.".to_string())?;
                Ok("تم فتح متصفح Brave.".into())
            } else {
                open_url("https://www.youtube.com/")?;
                Ok("لم يُعثر على Brave، تم فتح المتصفح الافتراضي.".into())
            }
        }
        "chrome" => {
            if let Some(exe) = find_chrome_exe() {
                Command::new(exe)
                    .spawn()
                    .map(|_| ())
                    .map_err(|_| "تعذّر فتح متصفح Chrome.".to_string())?;
                Ok("تم فتح متصفح Chrome.".into())
            } else {
                open_url("https://www.youtube.com/")?;
                Ok("لم يُعثر على Chrome، تم فتح المتصفح الافتراضي.".into())
            }
        }
        "calculator" => {
            spawn_win_exe("calc.exe", &[])?;
            Ok("تم فتح الحاسبة.".into())
        }
        "notepad" => {
            spawn_win_exe("notepad.exe", &[])?;
            Ok("تم فتح المفكرة.".into())
        }
        "paint" => {
            spawn_win_exe("mspaint.exe", &[])?;
            Ok("تم فتح الرسام.".into())
        }
        "explorer" => {
            spawn_win_exe("explorer.exe", &[])?;
            Ok("تم فتح مستكشف الملفات.".into())
        }
        "taskmgr" => {
            spawn_win_exe("taskmgr.exe", &[])?;
            Ok("تم فتح مدير المهام.".into())
        }
        "cmd" => {
            spawn_win_exe("cmd.exe", &[])?;
            Ok("تم فتح موجه الأوامر.".into())
        }
        "settings" => {
            open_url("ms-settings:")?;
            Ok("تم فتح إعدادات ويندوز.".into())
        }
        "speech_settings" => {
            open_url("ms-settings:speech")?;
            Ok("تم فتح إعدادات أصوات ويندوز. نزّل حزمة صوت عربية من هناك.".into())
        }
        _ => Err("هذا التطبيق غير مدعوم في قائمة الفتح الآمنة.".into()),
    }
}

pub fn find_brave_exe() -> Option<std::path::PathBuf> {
    let mut candidates = vec![
        std::path::PathBuf::from(r"C:\Program Files\BraveSoftware\Brave-Browser\Application\brave.exe"),
        std::path::PathBuf::from(r"C:\Program Files (x86)\BraveSoftware\Brave-Browser\Application\brave.exe"),
    ];
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        candidates.push(
            std::path::PathBuf::from(local)
                .join(r"BraveSoftware\Brave-Browser\Application\brave.exe"),
        );
    }
    candidates.into_iter().find(|p| p.is_file())
}

pub fn find_chrome_exe() -> Option<std::path::PathBuf> {
    let mut candidates = vec![
        std::path::PathBuf::from(r"C:\Program Files\Google\Chrome\Application\chrome.exe"),
        std::path::PathBuf::from(r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe"),
    ];
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        candidates.push(
            std::path::PathBuf::from(local)
                .join(r"Google\Chrome\Application\chrome.exe"),
        );
    }
    candidates.into_iter().find(|p| p.is_file())
}

/// Open a URL specifically in Brave or Chrome when requested, otherwise the system default browser.
pub fn open_url_in_browser(url: &str, preferred: Option<&str>) -> Result<(), String> {
    match preferred.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("brave") => {
            if let Some(exe) = find_brave_exe() {
                return Command::new(exe)
                    .arg(url)
                    .spawn()
                    .map(|_| ())
                    .map_err(|_| "تعذّر فتح الرابط في Brave.".to_string());
            }
        }
        Some("chrome") => {
            if let Some(exe) = find_chrome_exe() {
                return Command::new(exe)
                    .arg(url)
                    .spawn()
                    .map(|_| ())
                    .map_err(|_| "تعذّر فتح الرابط في Chrome.".to_string());
            }
        }
        _ => {}
    }
    open_url(url)
}

fn spawn_win_exe(exe: &str, args: &[&str]) -> Result<(), String> {
    let sys_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let candidate = std::path::PathBuf::from(&sys_root).join("System32").join(exe);
    let path = if candidate.is_file() {
        candidate
    } else {
        let root_cand = std::path::PathBuf::from(&sys_root).join(exe);
        if root_cand.is_file() {
            root_cand
        } else {
            std::path::PathBuf::from(exe)
        }
    };
    Command::new(path)
        .args(args)
        .spawn()
        .map(|_| ())
        .map_err(|_| format!("تعذّر فتح {exe}."))
}

#[cfg(windows)]
pub fn open_url(url: &str) -> Result<(), String> {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let op: Vec<u16> = "open\0".encode_utf16().collect();
    let target: Vec<u16> = format!("{url}\0").encode_utf16().collect();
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
        Err("تعذّر فتح الرابط في المتصفح الافتراضي.".into())
    }
}

#[cfg(not(windows))]
pub fn open_url(_url: &str) -> Result<(), String> {
    Err("متاح على ويندوز فقط.".into())
}

#[cfg(windows)]
pub fn primary_screen_size() -> (i32, i32) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};
    let w = unsafe { GetSystemMetrics(SM_CXSCREEN) }.max(1);
    let h = unsafe { GetSystemMetrics(SM_CYSCREEN) }.max(1);
    (w, h)
}

#[cfg(not(windows))]
pub fn primary_screen_size() -> (i32, i32) {
    (1366, 768)
}

fn norm_to_screen(x: i32, y: i32) -> (i32, i32) {
    let (w, h) = primary_screen_size();
    let px = ((x as i64) * (w as i64 - 1) / 1000) as i32;
    let py = ((y as i64) * (h as i64 - 1) / 1000) as i32;
    (px, py)
}

#[cfg(windows)]
fn cursor_pos() -> Option<(i32, i32)> {
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos;
    let mut pt = POINT { x: 0, y: 0 };
    if unsafe { GetCursorPos(&mut pt) } != 0 {
        Some((pt.x, pt.y))
    } else {
        None
    }
}

#[cfg(not(windows))]
fn cursor_pos() -> Option<(i32, i32)> {
    None
}

#[cfg(windows)]
fn set_cursor_pos(x: i32, y: i32) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::SetCursorPos;
    unsafe { SetCursorPos(x, y) != 0 }
}

#[cfg(not(windows))]
fn set_cursor_pos(_x: i32, _y: i32) -> bool {
    false
}

#[cfg(windows)]
fn is_escape_pressed() -> bool {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_ESCAPE};
    unsafe { (GetAsyncKeyState(VK_ESCAPE as i32) as u16 & 0x8000) != 0 }
}

#[cfg(not(windows))]
fn is_escape_pressed() -> bool {
    false
}

#[cfg(windows)]
fn confirm_win32_dialog(desc: &str) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        MessageBoxW, IDYES, MB_DEFBUTTON2, MB_ICONQUESTION, MB_TOPMOST, MB_YESNO,
    };
    let text: Vec<u16> = format!("هل توافق على هذا الإجراء؟\n\n{desc}\n\nراجع الهدف قبل الموافقة.\0")
        .encode_utf16()
        .collect();
    let title: Vec<u16> = "JARVIS\0".encode_utf16().collect();
    let rc = unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            title.as_ptr(),
            MB_YESNO | MB_ICONQUESTION | MB_TOPMOST | MB_DEFBUTTON2,
        )
    };
    rc == IDYES
}

#[cfg(not(windows))]
fn confirm_win32_dialog(_desc: &str) -> bool {
    false
}

#[cfg(windows)]
fn mouse_click(double: bool, right: bool) -> Result<String, String> {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
        MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEINPUT,
    };
    let (down, up) = if right {
        (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP)
    } else {
        (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP)
    };
    let count = if double { 2 } else { 1 };
    for i in 0..count {
        let inputs = [
            INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        dx: 0,
                        dy: 0,
                        mouseData: 0,
                        dwFlags: down,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            },
            INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        dx: 0,
                        dy: 0,
                        mouseData: 0,
                        dwFlags: up,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            },
        ];
        let sent = unsafe { SendInput(2, inputs.as_ptr(), std::mem::size_of::<INPUT>() as i32) };
        if sent != 2 {
            return Err("تعذّر إرسال نقرة الماوس إلى ويندوز.".into());
        }
        if i + 1 < count {
            thread::sleep(Duration::from_millis(60));
        }
    }
    Ok("أُرسلت النقرة إلى ويندوز.".into())
}

#[cfg(not(windows))]
fn mouse_click(_double: bool, _right: bool) -> Result<String, String> {
    Err("متاح على ويندوز فقط.".into())
}

#[cfg(windows)]
fn mouse_scroll(delta: i32) -> Result<String, String> {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_WHEEL, MOUSEINPUT,
    };
    let inp = INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: 0,
                dy: 0,
                mouseData: delta as u32,
                dwFlags: MOUSEEVENTF_WHEEL,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    let sent = unsafe { SendInput(1, &inp, std::mem::size_of::<INPUT>() as i32) };
    if sent == 1 {
        Ok("تم تمرير الصفحة.".into())
    } else {
        Err("تعذّر التمرير.".into())
    }
}

#[cfg(not(windows))]
fn mouse_scroll(_delta: i32) -> Result<String, String> {
    Err("متاح على ويندوز فقط.".into())
}

#[cfg(windows)]
fn type_unicode(text: &str) -> Result<String, String> {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE,
    };
    let mut inputs = Vec::new();
    for code in text.encode_utf16() {
        inputs.push(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: 0,
                    wScan: code,
                    dwFlags: KEYEVENTF_UNICODE,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        });
        inputs.push(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: 0,
                    wScan: code,
                    dwFlags: KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        });
    }
    if inputs.is_empty() {
        return Err("لا يوجد نص للكتابة.".into());
    }
    let sent = unsafe {
        SendInput(
            inputs.len() as u32,
            inputs.as_ptr(),
            std::mem::size_of::<INPUT>() as i32,
        )
    };
    if sent == inputs.len() as u32 {
        Ok("تمت كتابة النص.".into())
    } else {
        Err("تعذّرت كتابة كامل النص.".into())
    }
}

#[cfg(not(windows))]
fn type_unicode(_text: &str) -> Result<String, String> {
    Err("متاح على ويندوز فقط.".into())
}

#[cfg(windows)]
fn send_vk_combo(vks: &[u16]) -> Result<(), String> {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP,
    };
    let mut inputs = Vec::with_capacity(vks.len() * 2);
    for &vk in vks {
        inputs.push(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: 0,
                    dwFlags: 0,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        });
    }
    for &vk in vks.iter().rev() {
        inputs.push(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: 0,
                    dwFlags: KEYEVENTF_KEYUP,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        });
    }
    let sent = unsafe {
        SendInput(
            inputs.len() as u32,
            inputs.as_ptr(),
            std::mem::size_of::<INPUT>() as i32,
        )
    };
    if sent == inputs.len() as u32 {
        Ok(())
    } else {
        Err("تعذّر إرسال مفتاح لوحة المفاتيح.".into())
    }
}

#[cfg(windows)]
fn send_named_key(name: &str) -> Result<String, String> {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
    let key = name.trim().to_ascii_lowercase();
    match key.as_str() {
        "volume_up" => {
            // Send 3 ticks (~6%) for noticeable volume adjustment
            for _ in 0..3 {
                send_vk_combo(&[VK_VOLUME_UP])?;
            }
            Ok("تم رفع الصوت.".into())
        }
        "volume_down" => {
            for _ in 0..3 {
                send_vk_combo(&[VK_VOLUME_DOWN])?;
            }
            Ok("تم خفض الصوت.".into())
        }
        "mute" => {
            send_vk_combo(&[VK_VOLUME_MUTE])?;
            Ok("تم تبديل كتم الصوت.".into())
        }
        "play_pause" => {
            send_vk_combo(&[VK_MEDIA_PLAY_PAUSE])?;
            Ok("تم تبديل التشغيل/الإيقاف المؤقت.".into())
        }
        "next_track" => {
            send_vk_combo(&[VK_MEDIA_NEXT_TRACK])?;
            Ok("تم الانتقال للمقطع التالي.".into())
        }
        "prev_track" => {
            send_vk_combo(&[VK_MEDIA_PREV_TRACK])?;
            Ok("تم الرجوع للمقطع السابق.".into())
        }
        "enter" => {
            send_vk_combo(&[VK_RETURN])?;
            Ok("تم الضغط على Enter.".into())
        }
        "tab" => {
            send_vk_combo(&[VK_TAB])?;
            Ok("تم الضغط على Tab.".into())
        }
        "space" => {
            send_vk_combo(&[VK_SPACE])?;
            Ok("تم الضغط على Space.".into())
        }
        "backspace" => {
            send_vk_combo(&[VK_BACK])?;
            Ok("تم الضغط على Backspace.".into())
        }
        "esc" => {
            send_vk_combo(&[VK_ESCAPE])?;
            Ok("تم الضغط على Esc.".into())
        }
        "left" => {
            send_vk_combo(&[VK_LEFT])?;
            Ok("تم الضغط على سهم يسار.".into())
        }
        "right" => {
            send_vk_combo(&[VK_RIGHT])?;
            Ok("تم الضغط على سهم يمين.".into())
        }
        "up" => {
            send_vk_combo(&[VK_UP])?;
            Ok("تم الضغط على سهم فوق.".into())
        }
        "down" => {
            send_vk_combo(&[VK_DOWN])?;
            Ok("تم الضغط على سهم تحت.".into())
        }
        "win" => {
            send_vk_combo(&[VK_LWIN])?;
            Ok("تم فتح قائمة ابدأ.".into())
        }
        "copy" => {
            send_vk_combo(&[VK_CONTROL, b'C' as u16])?;
            Ok("تم إرسال أمر النسخ.".into())
        }
        "paste" => {
            send_vk_combo(&[VK_CONTROL, b'V' as u16])?;
            Ok("تم إرسال أمر اللصق.".into())
        }
        "undo" => {
            send_vk_combo(&[VK_CONTROL, b'Z' as u16])?;
            Ok("تم إرسال أمر التراجع.".into())
        }
        "alt_tab" => {
            send_vk_combo(&[VK_MENU, VK_TAB])?;
            Ok("تم تبديل النافذة.".into())
        }
        "close_window" => {
            send_vk_combo(&[VK_MENU, VK_F4])?;
            Ok("تم إرسال أمر إغلاق النافذة.".into())
        }
        "minimize_all" => {
            send_vk_combo(&[VK_LWIN, b'D' as u16])?;
            Ok("تم إظهار سطح المكتب.".into())
        }
        _ => {
            let _ = config::ARM_DURATION_SECS;
            Err("مفتاح غير مدعوم.".into())
        }
    }
}

#[cfg(not(windows))]
fn send_named_key(_name: &str) -> Result<String, String> {
    Err("متاح على ويندوز فقط.".into())
}
