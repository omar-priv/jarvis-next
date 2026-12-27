use crate::config;
use crate::desktop;
use crate::intent::normalize_ar;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const SORT_UNDO_FILE: &str = "last_desktop_sort.json";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct MoveRecord {
    from: String,
    to: String,
}

fn user_home() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE").map(PathBuf::from)
}

fn folder_alias(hint: &str) -> Option<PathBuf> {
    let home = user_home()?;
    let n = normalize_ar(hint);
    let sub = match n.as_str() {
        "سطح المكتب" | "الديسك توب" | "ديسك توب" | "المكتب" | "desktop" => "Desktop",
        "التنزيلات" | "تنزيلات" | "داونلود" | "downloads" | "download" => "Downloads",
        "المستندات" | "مستندات" | "الملفات" | "documents" | "docs" => "Documents",
        "الصور" | "صور" | "pictures" | "photos" => "Pictures",
        "الفيديو" | "فيديو" | "الفيديوهات" | "videos" => "Videos",
        "الموسيقي" | "موسيقي" | "الاغاني" | "music" => "Music",
        "المستخدم" | "مجلد المستخدم" | "home" => "",
        _ => return None,
    };
    let p = if sub.is_empty() {
        home
    } else {
        home.join(sub)
    };
    if p.exists() { Some(p) } else { None }
}

fn is_protected_path(path: &Path) -> bool {
    let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let s = canonical.to_string_lossy().to_ascii_lowercase();
    let s = s.trim_start_matches(r"\\?\");

    // Never allow deleting drive roots, Windows, Program Files, or ProgramData
    if s.len() <= 3 && s.ends_with('\\') {
        return true;
    }
    for sys in [
        r"\windows",
        r"\program files",
        r"\program files (x86)",
        r"\programdata",
        r"\system volume information",
    ] {
        if s.len() >= 2 && s[2..].starts_with(sys) {
            return true;
        }
    }

    if let Some(home) = user_home() {
        let hc = std::fs::canonicalize(&home).unwrap_or(home);
        let hs = hc.to_string_lossy().to_ascii_lowercase();
        let hs = hs.trim_start_matches(r"\\?\");
        if s == hs {
            return true;
        }
        for protected_sub in [
            "desktop",
            "downloads",
            "documents",
            "pictures",
            "videos",
            "music",
            r"desktop\jarvis-6",
            r"desktop\jarvis-5",
        ] {
            if s == format!(r"{hs}\{protected_sub}") {
                return true;
            }
        }
    }
    false
}

fn is_inside_user_home(path: &Path) -> bool {
    let Some(home) = user_home() else {
        return false;
    };
    let hc = std::fs::canonicalize(&home).unwrap_or(home);
    let pc = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let hs = hc.to_string_lossy().to_ascii_lowercase();
    let ps = pc.to_string_lossy().to_ascii_lowercase();
    ps.starts_with(hs.trim_start_matches(r"\\?\"))
        || ps.trim_start_matches(r"\\?\").starts_with(hs.trim_start_matches(r"\\?\"))
}

/// Resolve an Arabic/English filename or folder hint across user directories (HDD-friendly depth <= 2).
pub fn resolve_target(raw_hint: &str) -> Result<PathBuf, String> {
    let hint = raw_hint
        .trim()
        .trim_matches(|c: char| matches!(c, '"' | '\'' | '«' | '»'));
    if hint.is_empty() {
        return Err("اذكر اسم الملف أو المجلد.".into());
    }

    // 1. Direct path check
    let direct = PathBuf::from(hint);
    if direct.is_absolute() && direct.exists() {
        return Ok(direct);
    }

    // 2. Folder alias check ("سطح المكتب", "التنزيلات", ...)
    if let Some(alias) = folder_alias(hint) {
        return Ok(alias);
    }

    let Some(home) = user_home() else {
        return Err("تعذّر تحديد مجلد المستخدم.".into());
    };
    let target_norm = normalize_ar(hint);
    if target_norm.is_empty() {
        return Err("اسم الملف غير واضح.".into());
    }

    let roots = [
        home.join("Desktop"),
        home.join("Downloads"),
        home.join("Documents"),
        home.join("Pictures"),
        home.join("Videos"),
        home.join("Music"),
    ];

    let mut inspected = 0usize;
    let mut best: Option<(u8, PathBuf)> = None;

    for root in roots {
        if !root.is_dir() {
            continue;
        }
        let mut stack = vec![(root, 0u8)];
        while let Some((dir, depth)) = stack.pop() {
            if inspected >= 500 {
                break;
            }
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                if inspected >= 500 {
                    break;
                }
                inspected += 1;
                let path = entry.path();
                let name = entry.file_name().to_string_lossy().to_string();
                let name_norm = normalize_ar(&name);
                let stem_norm = path
                    .file_stem()
                    .map(|s| normalize_ar(&s.to_string_lossy()))
                    .unwrap_or_default();

                let score = if name_norm == target_norm || stem_norm == target_norm {
                    3
                } else if name_norm.starts_with(&target_norm) || stem_norm.starts_with(&target_norm) {
                    2
                } else if target_norm.len() >= 2
                    && (name_norm.contains(&target_norm) || stem_norm.contains(&target_norm))
                {
                    1
                } else {
                    0
                };

                if score > 0 {
                    match &best {
                        Some((bs, _)) if *bs >= score => {}
                        _ => best = Some((score, path.clone())),
                    }
                    if score == 3 {
                        return Ok(path);
                    }
                }

                if depth < 1 && path.is_dir() {
                    // Skip giant app/dev folders so HDD stays fast
                    let lower = name.to_ascii_lowercase();
                    if !matches!(
                        lower.as_str(),
                        "node_modules" | ".git" | "target" | "codex" | "voice" | "jarvis-6" | "jarvis-5"
                    ) {
                        stack.push((path, depth + 1));
                    }
                }
            }
        }
    }

    best.map(|(_, p)| p)
        .ok_or_else(|| format!("لم أجد ملفاً أو مجلداً باسم «{hint}» في سطح المكتب أو التنزيلات أو المستندات."))
}

pub fn list_folder(hint: &str) -> Result<String, String> {
    let dir = if hint.trim().is_empty() {
        folder_alias("سطح المكتب").ok_or("تعذّر فتح سطح المكتب.")?
    } else {
        resolve_target(hint)?
    };
    if !dir.is_dir() {
        return Err("هذا المسار ليس مجلداً.".into());
    }
    let mut dirs = Vec::new();
    let mut files = Vec::new();
    for entry in std::fs::read_dir(&dir)
        .map_err(|_| "تعذّرت قراءة المجلد.")?
        .flatten()
    {
        let name = entry.file_name().to_string_lossy().to_string();
        if entry.path().is_dir() {
            dirs.push(format!("[مجلد] {name}"));
        } else {
            files.push(name);
        }
        if dirs.len() + files.len() >= 25 {
            break;
        }
    }
    let mut items = dirs;
    items.extend(files);
    if items.is_empty() {
        Ok(format!("المجلد «{}» فارغ.", dir.display()))
    } else {
        Ok(format!("محتويات «{}»:\n{}", dir.display(), items.join(" • ")))
    }
}

pub fn open_target(hint: &str) -> Result<String, String> {
    let path = resolve_target(hint)?;
    desktop::open_url(&path.to_string_lossy())?;
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| path.display().to_string());
    Ok(format!("فتحت «{name}»."))
}

pub fn create_folder(name: &str, parent_hint: Option<&str>) -> Result<String, String> {
    let clean = sanitize_filename(name);
    if clean.is_empty() {
        return Err("اكتب اسماً صالحاً للمجلد.".into());
    }
    let parent = match parent_hint.filter(|s| !s.trim().is_empty()) {
        Some(h) => {
            let p = resolve_target(h)?;
            if p.is_dir() { p } else { user_home().ok_or("تعذّر تحديد المجلد.")?.join("Desktop") }
        }
        None => user_home().ok_or("تعذّر تحديد المجلد.")?.join("Desktop"),
    };
    if !is_inside_user_home(&parent) {
        return Err("يمكن إنشاء المجلدات داخل مجلدات المستخدم فقط.".into());
    }
    let target = parent.join(&clean);
    std::fs::create_dir_all(&target).map_err(|e| format!("تعذّر إنشاء المجلد: {e}"))?;
    Ok(format!("أنشأت المجلد «{clean}» داخل {}.", parent.display()))
}

pub fn rename_target(old_hint: &str, new_name: &str) -> Result<String, String> {
    let path = resolve_target(old_hint)?;
    if is_protected_path(&path) || !is_inside_user_home(&path) {
        return Err("غير مسموح إعادة تسمية هذا المسار.".into());
    }
    let clean = sanitize_filename(new_name);
    if clean.is_empty() {
        return Err("الاسم الجديد غير صالح.".into());
    }
    let parent = path.parent().ok_or("تعذّر تحديد المجلد الأب.")?;
    // Preserve extension if user omitted it for a file
    let final_name = if path.is_file() && Path::new(&clean).extension().is_none() {
        if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            format!("{clean}.{ext}")
        } else {
            clean
        }
    } else {
        clean
    };
    let dest = unique_dest(parent, &final_name);
    std::fs::rename(&path, &dest).map_err(|e| format!("تعذّرت إعادة التسمية: {e}"))?;
    Ok(format!(
        "تم تغيير الاسم إلى «{}».",
        dest.file_name().unwrap_or_default().to_string_lossy()
    ))
}

pub fn move_target(file_hint: &str, dest_folder_hint: &str) -> Result<String, String> {
    let src = resolve_target(file_hint)?;
    let dst_dir = resolve_target(dest_folder_hint)?;
    if is_protected_path(&src) || !is_inside_user_home(&src) || !is_inside_user_home(&dst_dir) {
        return Err("النقل مسموح داخل مجلدات المستخدم فقط.".into());
    }
    if !dst_dir.is_dir() {
        return Err("الوجهة ليست مجلداً.".into());
    }
    let name = src
        .file_name()
        .ok_or("اسم غير صالح.")?
        .to_string_lossy()
        .to_string();
    let dst = unique_dest(&dst_dir, &name);
    std::fs::rename(&src, &dst).map_err(|e| format!("تعذّر نقل الملف: {e}"))?;
    Ok(format!(
        "نقلت «{name}» إلى {}.",
        dst_dir.file_name().unwrap_or_default().to_string_lossy()
    ))
}

/// Safely move any user file/folder to the Windows Recycle Bin AFTER explicit Win32 confirmation.
pub fn delete_to_recycle_bin(hint: &str) -> Result<String, String> {
    let path = resolve_target(hint)?;
    if is_protected_path(&path) {
        return Err("هذا مسار نظام محمي — لن يُحذف لحماية جهازك.".into());
    }
    let display = path.display().to_string();
    let prompt = format!(
        "هل تريد نقل هذا العنصر إلى سلة المحذوفات؟\n\n{display}\n\n(يمكنك استرجاعه لاحقاً من السلة)"
    );
    if !confirm_warning("JARVIS · تأكيد الحذف", &prompt) {
        return Ok("أُلغي الحذف.".into());
    }
    send_to_recycle_bin(&path)?;
    Ok(format!(
        "نُقل «{}» إلى سلة المحذوفات بأمان.",
        path.file_name().unwrap_or_default().to_string_lossy()
    ))
}

/// Organize loose Desktop files into Desktop\منظم\<category>\ (leaves shortcuts, folders, Jarvis untouched!).
pub fn organize_desktop() -> Result<String, String> {
    let desktop_dir = user_home()
        .ok_or("تعذّر تحديد سطح المكتب.")?
        .join("Desktop");
    if !desktop_dir.is_dir() {
        return Err("مجلد سطح المكتب غير موجود.".into());
    }

    let mut plan: Vec<(PathBuf, &'static str)> = Vec::new();
    for entry in std::fs::read_dir(&desktop_dir)
        .map_err(|_| "تعذّرت قراءة سطح المكتب.")?
        .flatten()
    {
        let p = entry.path();
        if !p.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        let lower = name.to_ascii_lowercase();
        if lower == "desktop.ini" || lower.starts_with("jarvis") {
            continue;
        }
        let ext = p
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        // Keep shortcuts on Desktop!
        if matches!(ext.as_str(), "lnk" | "url" | "pif" | "scf") {
            continue;
        }
        let cat = match ext.as_str() {
            "jpg" | "jpeg" | "png" | "gif" | "webp" | "bmp" | "svg" | "ico" => "صور",
            "pdf" | "doc" | "docx" | "txt" | "md" | "rtf" | "xls" | "xlsx" | "csv" | "ppt" | "pptx" => "مستندات",
            "mp4" | "mkv" | "avi" | "mov" | "webm" | "wmv" => "فيديو",
            "mp3" | "wav" | "m4a" | "flac" | "ogg" | "aac" => "صوتيات",
            "zip" | "rar" | "7z" | "tar" | "gz" => "ملفات مضغوطة",
            "exe" | "msi" | "bat" | "cmd" => "برامج",
            "rs" | "py" | "js" | "ts" | "html" | "css" | "json" | "toml" | "yaml" | "yml" => "كود",
            _ => "أخرى",
        };
        plan.push((p, cat));
    }

    if plan.is_empty() {
        return Ok("سطح المكتب مرتّب بالفعل! لا توجد ملفات مبعثرة (الاختصارات والمجلدات لم تُمس).".into());
    }

    let preview = format!(
        "سيتم ترتيب {} ملف من سطح المكتب داخل المجلد:\n{}\n(الاختصارات والمجلدات وJarvis ستبقى مكانها، ويمكنك التراجع لاحقاً).\n\nهل تريد المتابعة؟",
        plan.len(),
        desktop_dir.join("منظم").display()
    );
    if !confirm_warning("JARVIS · ترتيب سطح المكتب", &preview) {
        return Ok("أُلغي ترتيب سطح المكتب.".into());
    }

    let root = desktop_dir.join("منظم");
    let mut records = Vec::new();
    let mut moved = 0usize;
    for (src, cat) in plan {
        let dir = root.join(cat);
        if std::fs::create_dir_all(&dir).is_err() {
            continue;
        }
        let name = src.file_name().unwrap_or_default().to_string_lossy().to_string();
        let dst = unique_dest(&dir, &name);
        if std::fs::rename(&src, &dst).is_ok() {
            records.push(MoveRecord {
                from: src.to_string_lossy().to_string(),
                to: dst.to_string_lossy().to_string(),
            });
            moved += 1;
        }
    }

    if !records.is_empty() {
        if let Ok(bytes) = serde_json::to_vec_pretty(&records) {
            let _ = config::write_atomic(&config::data_dir().join(SORT_UNDO_FILE), &bytes);
        }
    }
    Ok(format!(
        "تم ترتيب {moved} ملف داخل مجلد «منظم» على سطح المكتب! قل «تراجع عن ترتيب الديسك توب» إذا أردت إرجاعها."
    ))
}

pub fn undo_organize_desktop() -> Result<String, String> {
    let manifest_path = config::data_dir().join(SORT_UNDO_FILE);
    let raw = std::fs::read_to_string(&manifest_path)
        .map_err(|_| "لا يوجد ترتيب سابق للتراجع عنه.".to_string())?;
    let records: Vec<MoveRecord> =
        serde_json::from_str(&raw).map_err(|_| "سجل الترتيب غير صالح.".to_string())?;
    let mut restored = 0usize;
    for rec in records.into_iter().rev() {
        let src = PathBuf::from(&rec.to);
        let dst = PathBuf::from(&rec.from);
        if src.exists() && !dst.exists() && std::fs::rename(&src, &dst).is_ok() {
            restored += 1;
        }
    }
    let _ = std::fs::remove_file(&manifest_path);
    Ok(format!("تمت إعادة {restored} ملف إلى مكانها الأصلي على سطح المكتب."))
}

/// Explicitly confirmed PowerShell command for arbitrary PC control requests.
/// Always prompts with Windows MessageBoxW showing the EXACT command (default button = NO).
pub fn run_confirmed_command(cmd_text: &str) -> Result<String, String> {
    let cmd = cmd_text.trim();
    if cmd.is_empty() || cmd.len() > 500 {
        return Err("أمر النظام غير صالح.".into());
    }
    let prompt = format!(
        "يطلب JARVIS تنفيذ أمر PowerShell التالي على جهازك:\n\n{cmd}\n\nراجع الأمر بدقة قبل الموافقة!"
    );
    if !confirm_warning("JARVIS · تأكيد أمر النظام", &prompt) {
        return Ok("أُلغي تنفيذ أمر النظام.".into());
    }

    let mut proc = Command::new("powershell.exe");
    proc.args(["-NoProfile", "-NonInteractive", "-Command", cmd])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    proc.creation_flags(CREATE_NO_WINDOW);

    let mut child = proc
        .spawn()
        .map_err(|e| format!("تعذّر تشغيل PowerShell: {e}"))?;
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let out = child
                    .wait_with_output()
                    .map_err(|_| "تعذّرت قراءة نتيجة الأمر.".to_string())?;
                let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
                let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
                let text = if !stdout.is_empty() {
                    stdout.chars().take(600).collect::<String>()
                } else if !stderr.is_empty() {
                    stderr.chars().take(400).collect::<String>()
                } else if status.success() {
                    "تم تنفيذ الأمر بنجاح.".into()
                } else {
                    format!("انتهى الأمر برمز {:?}.", status.code())
                };
                return Ok(text);
            }
            Ok(None) => {
                if start.elapsed() >= Duration::from_secs(30) {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("انتهت مهلة أمر النظام (٣٠ ثانية).".into());
                }
                std::thread::sleep(Duration::from_millis(120));
            }
            Err(_) => {
                let _ = child.kill();
                return Err("خطأ أثناء انتظار أمر النظام.".into());
            }
        }
    }
}

/// Instant low-overhead Windows RAM + C: disk + CPU summary.
#[cfg(windows)]
pub fn system_info() -> String {
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

    let (ram_free_mb, ram_total_mb) = unsafe {
        let mut ms: MEMORYSTATUSEX = std::mem::zeroed();
        ms.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
        if GlobalMemoryStatusEx(&mut ms) != 0 {
            (
                ms.ullAvailPhys / (1024 * 1024),
                ms.ullTotalPhys / (1024 * 1024),
            )
        } else {
            (0, 0)
        }
    };
    let (disk_free_gb, disk_total_gb) = unsafe {
        let root: Vec<u16> = "C:\\\0".encode_utf16().collect();
        let (mut avail, mut total, mut free) = (0u64, 0u64, 0u64);
        if GetDiskFreeSpaceExW(root.as_ptr(), &mut avail, &mut total, &mut free) != 0 {
            (avail / (1024 * 1024 * 1024), total / (1024 * 1024 * 1024))
        } else {
            (0, 0)
        }
    };
    let cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(0);
    format!(
        "الرام المتاح: {ram_free_mb} MB من {ram_total_mb} MB | القرص C: {disk_free_gb} GB فارغ من {disk_total_gb} GB | الأنوية: {cores}"
    )
}

#[cfg(not(windows))]
pub fn system_info() -> String {
    "معلومات النظام متاحة على ويندوز فقط.".into()
}

fn sanitize_filename(name: &str) -> String {
    name.trim()
        .chars()
        .filter(|c| !matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|'))
        .take(120)
        .collect::<String>()
        .trim()
        .trim_end_matches('.')
        .to_string()
}

fn unique_dest(dir: &Path, name: &str) -> PathBuf {
    let candidate = dir.join(name);
    if !candidate.exists() {
        return candidate;
    }
    let p = Path::new(name);
    let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or(name);
    let ext = p.extension().and_then(|e| e.to_str());
    for i in 1..1000 {
        let next = match ext {
            Some(e) => format!("{stem} ({i}).{e}"),
            None => format!("{stem} ({i})"),
        };
        let c = dir.join(next);
        if !c.exists() {
            return c;
        }
    }
    candidate
}

#[cfg(windows)]
fn send_to_recycle_bin(path: &Path) -> Result<(), String> {
    use windows_sys::Win32::UI::Shell::{
        SHFileOperationW, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FO_DELETE,
        SHFILEOPSTRUCTW,
    };
    let mut wide: Vec<u16> = path.to_string_lossy().encode_utf16().collect();
    wide.push(0);
    wide.push(0); // double null-terminated required by SHFileOperationW
    let mut op = SHFILEOPSTRUCTW {
        hwnd: std::ptr::null_mut(),
        wFunc: FO_DELETE,
        pFrom: wide.as_ptr(),
        pTo: std::ptr::null(),
        fFlags: (FOF_ALLOWUNDO as u16)
            | (FOF_NOCONFIRMATION as u16)
            | (FOF_SILENT as u16)
            | (FOF_NOERRORUI as u16),
        fAnyOperationsAborted: 0,
        hNameMappings: std::ptr::null_mut(),
        lpszProgressTitle: std::ptr::null(),
    };
    let rc = unsafe { SHFileOperationW(&mut op) };
    if rc == 0 && op.fAnyOperationsAborted == 0 {
        Ok(())
    } else {
        Err(format!("تعذّر نقل العنصر إلى سلة المحذوفات (رمز {rc})."))
    }
}

#[cfg(not(windows))]
fn send_to_recycle_bin(_path: &Path) -> Result<(), String> {
    Err("متاح على ويندوز فقط.".into())
}

#[cfg(windows)]
fn confirm_warning(title: &str, body: &str) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        MessageBoxW, IDYES, MB_DEFBUTTON2, MB_ICONWARNING, MB_TOPMOST, MB_YESNO,
    };
    let w_title: Vec<u16> = format!("{title}\0").encode_utf16().collect();
    let w_body: Vec<u16> = format!("{body}\0").encode_utf16().collect();
    let rc = unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            w_body.as_ptr(),
            w_title.as_ptr(),
            MB_YESNO | MB_ICONWARNING | MB_TOPMOST | MB_DEFBUTTON2,
        )
    };
    rc == IDYES
}

#[cfg(not(windows))]
fn confirm_warning(_title: &str, _body: &str) -> bool {
    false
}
