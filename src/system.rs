use crate::config;
use crate::intent::normalize_ar;
use crate::live;
use std::path::PathBuf;
use std::process::Command;

/// Save a high-res primary-monitor screenshot to Pictures (or Desktop fallback).
pub fn save_screenshot() -> Result<String, String> {
    let (jpeg, _) = live::capture_primary_screen_jpeg(1920, 88)
        .ok_or_else(|| "تعذّر التقاط الشاشة.".to_string())?;
    let home = std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .ok_or_else(|| "تعذّر تحديد مجلد المستخدم.".to_string())?;
    let dir = if home.join("Pictures").is_dir() {
        home.join("Pictures")
    } else {
        home.join("Desktop")
    };
    let name = format!("Jarvis_Shot_{}.jpg", config::now_unix());
    let path = dir.join(&name);
    std::fs::write(&path, &jpeg).map_err(|e| format!("تعذّر حفظ لقطة الشاشة: {e}"))?;
    Ok(format!("تم حفظ لقطة الشاشة: {}", path.display()))
}

/// Lock Windows workstation immediately.
#[cfg(windows)]
pub fn lock_screen() -> Result<String, String> {
    use windows_sys::Win32::System::Shutdown::LockWorkStation;
    if unsafe { LockWorkStation() } != 0 {
        Ok("تم قفل الشاشة.".into())
    } else {
        Err("تعذّر قفل الشاشة.".into())
    }
}

#[cfg(not(windows))]
pub fn lock_screen() -> Result<String, String> {
    Err("متاح على ويندوز فقط.".into())
}

/// Empty Recycle Bin ONLY after explicit Windows confirmation (default = No).
#[cfg(windows)]
pub fn empty_recycle_bin() -> Result<String, String> {
    use windows_sys::Win32::UI::Shell::SHEmptyRecycleBinW;
    if !confirm_box(
        "JARVIS · إفراغ سلة المحذوفات",
        "هل تريد إفراغ سلة المحذوفات نهائياً؟\n\nلا يمكن التراجع عن هذه العملية!",
    ) {
        return Ok("أُلغي إفراغ سلة المحذوفات.".into());
    }
    // SHERB_NOCONFIRMATION (1) | SHERB_NOPROGRESSUI (2) | SHERB_NOSOUND (4)
    let hr = unsafe { SHEmptyRecycleBinW(std::ptr::null_mut(), std::ptr::null(), 1 | 2 | 4) };
    if hr == 0 {
        Ok("تم إفراغ سلة المحذوفات.".into())
    } else {
        Ok("سلة المحذوفات فارغة أو تعذّر إفراغها.".into())
    }
}

#[cfg(not(windows))]
pub fn empty_recycle_bin() -> Result<String, String> {
    Err("متاح على ويندوز فقط.".into())
}

/// Sleep / Restart / Shutdown ALWAYS require explicit confirmation dialog (default = No).
pub fn power_action(action: &str) -> Result<String, String> {
    match action.trim().to_ascii_lowercase().as_str() {
        "lock" => lock_screen(),
        "sleep" => {
            if !confirm_box("JARVIS · وضع السكون", "هل تريد إدخال الجهاز في وضع السكون؟") {
                return Ok("أُلغي وضع السكون.".into());
            }
            let _ = Command::new("rundll32.exe")
                .args(["powrprof.dll,SetSuspendState", "0,1,0"])
                .spawn();
            Ok("جارٍ وضع الجهاز في السكون…".into())
        }
        "restart" => {
            if !confirm_box("JARVIS · إعادة التشغيل", "هل تريد إعادة تشغيل الجهاز الآن؟") {
                return Ok("أُلغيت إعادة التشغيل.".into());
            }
            let _ = Command::new("shutdown.exe").args(["/r", "/t", "5"]).spawn();
            Ok("سيُعاد تشغيل الجهاز خلال ٥ ثوانٍ.".into())
        }
        "shutdown" => {
            if !confirm_box("JARVIS · إيقاف التشغيل", "هل تريد إطفاء الجهاز الآن؟") {
                return Ok("أُلغي إيقاف التشغيل.".into());
            }
            let _ = Command::new("shutdown.exe").args(["/s", "/t", "5"]).spawn();
            Ok("سيتم إيقاف تشغيل الجهاز خلال ٥ ثوانٍ.".into())
        }
        _ => Err("إجراء طاقة غير مدعوم.".into()),
    }
}

/// Maximize / minimize / restore / close the currently active window.
#[cfg(windows)]
pub fn active_window_op(op: &str) -> Result<String, String> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, PostMessageW, ShowWindow, SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE,
        WM_CLOSE,
    };
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.is_null() {
        return Err("لا توجد نافذة نشطة.".into());
    }
    match op {
        "maximize" => {
            unsafe { ShowWindow(hwnd, SW_MAXIMIZE) };
            Ok("تم تكبير النافذة الحالية.".into())
        }
        "minimize" => {
            unsafe { ShowWindow(hwnd, SW_MINIMIZE) };
            Ok("تم تصغير النافذة الحالية.".into())
        }
        "restore" => {
            unsafe { ShowWindow(hwnd, SW_RESTORE) };
            Ok("تمت استعادة حجم النافذة.".into())
        }
        "close" => {
            unsafe { PostMessageW(hwnd, WM_CLOSE, 0, 0) };
            Ok("أُرسل أمر إغلاق للنافذة الحالية.".into())
        }
        _ => Err("عملية نافذة غير مدعومة.".into()),
    }
}

#[cfg(not(windows))]
pub fn active_window_op(_op: &str) -> Result<String, String> {
    Err("متاح على ويندوز فقط.".into())
}

/// List open titled desktop windows.
#[cfg(windows)]
pub fn list_windows() -> Vec<(isize, String)> {
    use windows_sys::Win32::Foundation::{BOOL, HWND, LPARAM};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowTextLengthW, GetWindowTextW, IsWindowVisible,
    };

    unsafe extern "system" fn callback(hwnd: HWND, lparam: LPARAM) -> BOOL {
        if IsWindowVisible(hwnd) == 0 {
            return 1;
        }
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 || len > 256 {
            return 1;
        }
        let mut buf = vec![0u16; (len + 1) as usize];
        let copied = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
        if copied > 0 {
            let title = String::from_utf16_lossy(&buf[..copied as usize]).trim().to_string();
            if !title.is_empty() && title != "Program Manager" && title != "JARVIS" {
                let list = &mut *(lparam as *mut Vec<(isize, String)>);
                list.push((hwnd as isize, title));
            }
        }
        1
    }

    let mut list: Vec<(isize, String)> = Vec::new();
    unsafe {
        EnumWindows(Some(callback), &mut list as *mut _ as LPARAM);
    }
    list
}

#[cfg(not(windows))]
pub fn list_windows() -> Vec<(isize, String)> {
    Vec::new()
}

pub fn list_windows_text() -> String {
    let wins = list_windows();
    if wins.is_empty() {
        return "لا توجد نوافذ ظاهرة حالياً.".into();
    }
    let names: Vec<String> = wins.into_iter().take(12).map(|(_, t)| t).collect();
    format!("النوافذ المفتوحة:\n{}", names.join(" • "))
}

fn match_window(query: &str) -> Option<(isize, String)> {
    let q = normalize_ar(query);
    if q.is_empty() {
        return None;
    }
    // Map common Arabic app names to English window titles too!
    let aliases: Vec<&str> = match q.as_str() {
        "بريف" | "متصفح بريف" => vec!["brave"],
        "كروم" | "متصفح كروم" => vec!["chrome"],
        "المفكره" | "مفكره" => vec!["notepad", "المفكرة"],
        "الحاسبه" | "حاسبه" => vec!["calculator", "الحاسبة"],
        "المستكشف" | "الملفات" => vec!["explorer", "file explorer"],
        "الرسام" => vec!["paint"],
        "يوتيوب" => vec!["youtube"],
        "مدير المهام" => vec!["task manager", "مدير المهام"],
        _ => vec![],
    };

    let wins = list_windows();
    for (hwnd, title) in &wins {
        let tn = normalize_ar(title);
        if tn.contains(&q) {
            return Some((*hwnd, title.clone()));
        }
        for a in &aliases {
            if tn.contains(a) {
                return Some((*hwnd, title.clone()));
            }
        }
    }
    None
}

#[cfg(windows)]
pub fn focus_window(query: &str) -> Result<String, String> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        IsIconic, SetForegroundWindow, ShowWindow, SW_RESTORE,
    };
    let (hwnd_raw, title) =
        match_window(query).ok_or_else(|| format!("لم أجد نافذة مفتوحة باسم «{query}»."))?;
    let hwnd = hwnd_raw as *mut core::ffi::c_void;
    unsafe {
        if IsIconic(hwnd) != 0 {
            ShowWindow(hwnd, SW_RESTORE);
        }
        SetForegroundWindow(hwnd);
    }
    Ok(format!("انتقلت إلى نافذة «{title}»."))
}

#[cfg(not(windows))]
pub fn focus_window(_query: &str) -> Result<String, String> {
    Err("متاح على ويندوز فقط.".into())
}

#[cfg(windows)]
pub fn close_window_by_name(query: &str) -> Result<String, String> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_CLOSE};
    let (hwnd_raw, title) =
        match_window(query).ok_or_else(|| format!("لم أجد نافذة مفتوحة باسم «{query}»."))?;
    let hwnd = hwnd_raw as *mut core::ffi::c_void;
    unsafe {
        PostMessageW(hwnd, WM_CLOSE, 0, 0);
    }
    Ok(format!("أرسلت أمر إغلاق لنافذة «{title}»."))
}

#[cfg(not(windows))]
pub fn close_window_by_name(_query: &str) -> Result<String, String> {
    Err("متاح على ويندوز فقط.".into())
}

#[cfg(windows)]
fn confirm_box(title: &str, body: &str) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        MessageBoxW, IDYES, MB_DEFBUTTON2, MB_ICONWARNING, MB_TOPMOST, MB_YESNO,
    };
    let wt: Vec<u16> = format!("{title}\0").encode_utf16().collect();
    let wb: Vec<u16> = format!("{body}\0").encode_utf16().collect();
    let rc = unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            wb.as_ptr(),
            wt.as_ptr(),
            MB_YESNO | MB_ICONWARNING | MB_TOPMOST | MB_DEFBUTTON2,
        )
    };
    rc == IDYES
}

#[cfg(not(windows))]
fn confirm_box(_title: &str, _body: &str) -> bool {
    false
}
