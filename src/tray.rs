use crate::config;
use crate::desktop;
use crate::state::{AppState, PillState};
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Arc, OnceLock};

#[derive(Clone)]
pub enum TrayAction {
    OpenUi,
    ToggleMic,
    Disarm,
    StopAll,
    SpeechSettings,
    Quit,
}

static PILL_HWND: AtomicIsize = AtomicIsize::new(0);
static TRAY_STATE: OnceLock<Arc<AppState>> = OnceLock::new();
static TRAY_CB: OnceLock<Box<dyn Fn(TrayAction) + Send + Sync>> = OnceLock::new();

#[cfg(windows)]
const WM_TRAY_ICON: u32 = 0x8000 + 42;
#[cfg(windows)]
const WM_REFRESH_PILL: u32 = 0x8000 + 43;
#[cfg(windows)]
const HOTKEY_TOGGLE_MIC: i32 = 1;
#[cfg(windows)]
const HOTKEY_STOP_ALL: i32 = 2;

#[cfg(windows)]
const CMD_OPEN_UI: usize = 1001;
#[cfg(windows)]
const CMD_TOGGLE_MIC: usize = 1002;
#[cfg(windows)]
const CMD_DISARM: usize = 1003;
#[cfg(windows)]
const CMD_STOP_ALL: usize = 1004;
#[cfg(windows)]
const CMD_SPEECH_SETTINGS: usize = 1005;
#[cfg(windows)]
const CMD_QUIT: usize = 1006;

pub fn refresh_pill() {
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW;
        let hwnd = PILL_HWND.load(Ordering::SeqCst) as *mut core::ffi::c_void;
        if !hwnd.is_null() {
            unsafe {
                PostMessageW(hwnd, WM_REFRESH_PILL, 0, 0);
            }
        }
    }
}

/// Runs the native Win32 Tray Icon + Floating Click-Through Top Pill + Global Hotkeys message loop.
/// Uses almost ZERO RAM (~1-2 MB) and ZERO Chromium/WebView2 overhead!
#[cfg(windows)]
pub fn run_ui_loop<F>(state: Arc<AppState>, on_action: F)
where
    F: Fn(TrayAction) + Send + Sync + 'static,
{
    use std::ptr;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows_sys::Win32::Graphics::Gdi::{
        BeginPaint, CreateFontW, CreatePen, CreateSolidBrush, DeleteObject, DrawTextW, EndPaint,
        FillRect, InvalidateRect, RoundRect, SelectObject, SetBkMode, SetTextColor, DT_CENTER, DT_SINGLELINE,
        DT_VCENTER, PAINTSTRUCT, PS_SOLID, TRANSPARENT,
    };
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        RegisterHotKey, UnregisterHotKey, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, VK_SPACE,
    };
    use windows_sys::Win32::UI::Shell::{
        Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::*;

    let _ = TRAY_STATE.set(state.clone());
    let _ = TRAY_CB.set(Box::new(on_action));

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    unsafe extern "system" fn pill_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_REFRESH_PILL => {
                if let Some(st) = TRAY_STATE.get() {
                    let show = !matches!(
                        st.pill.lock().map(|p| p.clone()).unwrap_or(PillState::Hidden),
                        PillState::Hidden
                    );
                    if show {
                        let (sw, _) = desktop::primary_screen_size();
                        let w = 276;
                        let h = 40;
                        SetWindowPos(
                            hwnd,
                            HWND_TOPMOST,
                            (sw - w) / 2,
                            14,
                            w,
                            h,
                            SWP_NOACTIVATE | SWP_SHOWWINDOW,
                        );
                        InvalidateRect(hwnd, ptr::null(), 1);
                    } else {
                        ShowWindow(hwnd, SW_HIDE);
                    }
                }
                0
            }
            WM_PAINT => {
                let mut ps: PAINTSTRUCT = std::mem::zeroed();
                let hdc = BeginPaint(hwnd, &mut ps);
                let mut rc = ps.rcPaint;
                rc.left = 0;
                rc.top = 0;
                rc.right = 276;
                rc.bottom = 40;

                // Dark ink background matching Studio UI (#172c2c -> BGR 0x002c2c17)
                let bg = CreateSolidBrush(0x002C_2C17);
                FillRect(hdc, &rc, bg);
                DeleteObject(bg);

                let (label, dot_color) = if let Some(st) = TRAY_STATE.get() {
                    let p = st.pill.lock().map(|x| x.clone()).unwrap_or(PillState::Hidden);
                    let col = match p {
                        PillState::Listening => 0x0069_94FF, // coral #ff9469 in BGR
                        PillState::Thinking => 0x0054_B3F0,  // amber #f0b354 in BGR
                        PillState::Speaking => 0x00B5_C79C,  // sage  #9cc7b5 in BGR
                        PillState::Armed => 0x0054_B3F0,     // amber
                        PillState::Stopped => 0x0033_33B8,   // red
                        _ => 0x00B5_C79C,
                    };
                    (p.label_ar().to_string(), col)
                } else {
                    ("JARVIS".into(), 0x00B5_C79C)
                };

                // Status dot
                let pen = CreatePen(PS_SOLID, 1, dot_color);
                let dot_brush = CreateSolidBrush(dot_color);
                let old_pen = SelectObject(hdc, pen);
                let old_br = SelectObject(hdc, dot_brush);
                RoundRect(hdc, 244, 14, 258, 28, 14, 14);
                SelectObject(hdc, old_br);
                SelectObject(hdc, old_pen);
                DeleteObject(dot_brush);
                DeleteObject(pen);

                let font_name = wide("Segoe UI");
                let hfont = CreateFontW(
                    18, 0, 0, 0, 600, 0, 0, 0, 1, 0, 0, 0, 0, font_name.as_ptr(),
                );
                let old_font = SelectObject(hdc, hfont);
                SetBkMode(hdc, TRANSPARENT as i32);
                SetTextColor(hdc, 0x00EF_F5F6); // paper #f6f5ef in BGR
                let mut text_rc = rc;
                text_rc.right = 236;
                text_rc.left = 12;
                let mut wtext = wide(&label);
                DrawTextW(
                    hdc,
                    wtext.as_mut_ptr(),
                    -1,
                    &mut text_rc,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                );
                SelectObject(hdc, old_font);
                DeleteObject(hfont);

                EndPaint(hwnd, &mut ps);
                0
            }
            WM_HOTKEY => {
                if let Some(cb) = TRAY_CB.get() {
                    if wparam as i32 == HOTKEY_TOGGLE_MIC {
                        cb(TrayAction::ToggleMic);
                    } else if wparam as i32 == HOTKEY_STOP_ALL {
                        cb(TrayAction::StopAll);
                    }
                }
                0
            }
            WM_TRAY_ICON => {
                let ev = lparam as u32;
                if ev == WM_LBUTTONDBLCLK {
                    if let Some(cb) = TRAY_CB.get() {
                        cb(TrayAction::OpenUi);
                    }
                } else if ev == WM_RBUTTONUP || ev == WM_CONTEXTMENU {
                    let menu = CreatePopupMenu();
                    let listening = TRAY_STATE
                        .get()
                        .map(|s| s.listening.load(Ordering::SeqCst))
                        .unwrap_or(false);
                    let m_open = wide("فتح واجهة JARVIS");
                    let m_mic = wide(if listening {
                        "إيقاف الاستماع (Ctrl+Shift+Space)"
                    } else {
                        "بدء الاستماع (Ctrl+Shift+Space)"
                    });
                    let m_disarm = wide("إيقاف التحكم بالماوس والكيبورد");
                    let m_stop = wide("إيقاف الكل (Ctrl+Shift+X)");
                    let m_speech = wide("فتح إعدادات أصوات ويندوز");
                    let m_quit = wide("خروج");

                    AppendMenuW(menu, MF_STRING, CMD_OPEN_UI, m_open.as_ptr());
                    AppendMenuW(menu, MF_STRING, CMD_TOGGLE_MIC, m_mic.as_ptr());
                    AppendMenuW(menu, MF_STRING, CMD_DISARM, m_disarm.as_ptr());
                    AppendMenuW(menu, MF_STRING, CMD_STOP_ALL, m_stop.as_ptr());
                    AppendMenuW(menu, MF_SEPARATOR, 0, ptr::null());
                    AppendMenuW(menu, MF_STRING, CMD_SPEECH_SETTINGS, m_speech.as_ptr());
                    AppendMenuW(menu, MF_SEPARATOR, 0, ptr::null());
                    AppendMenuW(menu, MF_STRING, CMD_QUIT, m_quit.as_ptr());

                    let mut pt = POINT { x: 0, y: 0 };
                    GetCursorPos(&mut pt);
                    SetForegroundWindow(hwnd);
                    TrackPopupMenu(
                        menu,
                        TPM_RIGHTBUTTON | TPM_BOTTOMALIGN,
                        pt.x,
                        pt.y,
                        0,
                        hwnd,
                        ptr::null(),
                    );
                    DestroyMenu(menu);
                }
                0
            }
            WM_COMMAND => {
                let id = wparam & 0xFFFF;
                if let Some(cb) = TRAY_CB.get() {
                    match id {
                        CMD_OPEN_UI => cb(TrayAction::OpenUi),
                        CMD_TOGGLE_MIC => cb(TrayAction::ToggleMic),
                        CMD_DISARM => cb(TrayAction::Disarm),
                        CMD_STOP_ALL => cb(TrayAction::StopAll),
                        CMD_SPEECH_SETTINGS => cb(TrayAction::SpeechSettings),
                        CMD_QUIT => {
                            cb(TrayAction::Quit);
                            PostQuitMessage(0);
                        }
                        _ => {}
                    }
                }
                0
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                0
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }

    unsafe {
        let hinst = GetModuleHandleW(ptr::null());
        let cls_name = wide("JarvisNextPillWnd");
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(pill_wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: LoadIconW(ptr::null_mut(), IDI_APPLICATION),
            hCursor: LoadCursorW(ptr::null_mut(), IDC_ARROW),
            hbrBackground: ptr::null_mut(),
            lpszMenuName: ptr::null(),
            lpszClassName: cls_name.as_ptr(),
            hIconSm: ptr::null_mut(),
        };
        RegisterClassExW(&wc);

        let (sw, _) = desktop::primary_screen_size();
        let w = 276;
        let h = 40;
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            cls_name.as_ptr(),
            wide("JARVIS").as_ptr(),
            WS_POPUP,
            (sw - w) / 2,
            14,
            w,
            h,
            ptr::null_mut(),
            ptr::null_mut(),
            hinst,
            ptr::null(),
        );
        if hwnd.is_null() {
            return;
        }
        SetLayeredWindowAttributes(hwnd, 0, 232, LWA_ALPHA);
        PILL_HWND.store(hwnd as isize, Ordering::SeqCst);

        // Register global hotkeys: Ctrl+Shift+Space (mic toggle) & Ctrl+Shift+X (emergency stop)
        RegisterHotKey(
            hwnd,
            HOTKEY_TOGGLE_MIC,
            MOD_CONTROL | MOD_SHIFT | MOD_NOREPEAT,
            VK_SPACE as u32,
        );
        RegisterHotKey(
            hwnd,
            HOTKEY_STOP_ALL,
            MOD_CONTROL | MOD_SHIFT | MOD_NOREPEAT,
            b'X' as u32,
        );

        // System tray icon
        let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = hwnd;
        nid.uID = 1;
        nid.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
        nid.uCallbackMessage = WM_TRAY_ICON;
        nid.hIcon = LoadIconW(ptr::null_mut(), IDI_APPLICATION);
        let tip = format!("JARVIS Next ({})", config::SERVER_ORIGIN);
        let tip_u16: Vec<u16> = tip.encode_utf16().take(127).collect();
        nid.szTip[..tip_u16.len()].copy_from_slice(&tip_u16);
        Shell_NotifyIconW(NIM_ADD, &nid);

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        UnregisterHotKey(hwnd, HOTKEY_TOGGLE_MIC);
        UnregisterHotKey(hwnd, HOTKEY_STOP_ALL);
        Shell_NotifyIconW(NIM_DELETE, &nid);
        DestroyWindow(hwnd);
        PILL_HWND.store(0, Ordering::SeqCst);
    }
}

#[cfg(not(windows))]
pub fn run_ui_loop<F>(state: Arc<AppState>, _on_action: F)
where
    F: Fn(TrayAction) + Send + Sync + 'static,
{
    while !state.shutdown.load(Ordering::SeqCst) {
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
}
