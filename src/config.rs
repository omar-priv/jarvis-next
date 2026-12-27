use std::path::{Path, PathBuf};

pub const SERVER_ADDR: &str = "127.0.0.1:8787";
pub const SERVER_ORIGIN: &str = "http://127.0.0.1:8787";
/// Matches the manifest.json public key in Browser/manifest.json — DO NOT CHANGE.
pub const EXTENSION_ID: &str = "cgkpmdempcfleabpbafafgefnhocpacc";
pub const EXTENSION_ORIGIN: &str = "chrome-extension://cgkpmdempcfleabpbafafgefnhocpacc";

pub const DEFAULT_GEMINI_MODEL: &str = "gemini-3.8-flash";
pub const DEFAULT_GEMINI_LIVE_MODEL: &str = "gemini-live-1";
pub const DEFAULT_GEMINI_TTS_MODEL: &str = "gemini-3.8-flash-lite-tts";
pub const DEFAULT_TTS_VOICE: &str = "Puck";

/// Free-tier Gemini Flash models supported in order of preference (with auto-fallback on 429/quota).
pub const FREE_GEMINI_MODELS: &[&str] = &[
    "gemini-3.8-flash",
    "gemini-3.7-flash",
    "gemini-3.6-flash",
    "gemini-3.5-flash",
    "gemini-3.5-flash-lite",
];

pub const DATA_DIR_NAME: &str = "jarvis_data";
pub const ITEMS_FILE_NAME: &str = "items.json";
pub const PROVIDER_FILE_NAME: &str = "provider.txt";
pub const SETTINGS_FILE_NAME: &str = "settings.json";
pub const DPAPI_KEY_FILE_NAME: &str = "gemini_key.dpapi";

pub const MAX_COMMAND_CHARS: usize = 4000;
pub const MAX_ITEMS_COUNT: usize = 1000;
pub const MAX_TITLE_CHARS: usize = 256;
pub const ARM_DURATION_SECS: u64 = 600;

/// Base directory of the application (directory containing the executable).
pub fn app_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."))
}

pub fn data_dir() -> PathBuf {
    app_dir().join(DATA_DIR_NAME)
}

pub fn items_path() -> PathBuf {
    data_dir().join(ITEMS_FILE_NAME)
}

pub fn provider_path() -> PathBuf {
    data_dir().join(PROVIDER_FILE_NAME)
}

pub fn settings_path() -> PathBuf {
    data_dir().join(SETTINGS_FILE_NAME)
}

pub fn dpapi_key_path() -> PathBuf {
    data_dir().join(DPAPI_KEY_FILE_NAME)
}

pub fn voice_dir() -> PathBuf {
    app_dir().join("voice")
}

pub fn codex_exe_path() -> Option<PathBuf> {
    let base = app_dir();
    let local = base.join("codex").join("bin").join("codex.exe");
    if local.is_file() {
        return Some(local);
    }
    let alt = base.join("codex.exe");
    if alt.is_file() {
        return Some(alt);
    }
    None
}

pub fn codex_npm_script() -> Option<PathBuf> {
    let appdata = std::env::var_os("APPDATA")?;
    let p = PathBuf::from(appdata)
        .join("npm")
        .join("node_modules")
        .join("@openai")
        .join("codex")
        .join("bin")
        .join("codex.js");
    if p.is_file() {
        Some(p)
    } else {
        None
    }
}

pub fn whisper_engine_path() -> Option<PathBuf> {
    let dir = voice_dir();
    // Prefer speech7.exe (static build, zero VC++ DLL coupling), then whisper-cli.exe
    for name in ["speech7.exe", "whisper-cli.exe"] {
        let p = dir.join(name);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

pub fn whisper_model_path() -> Option<PathBuf> {
    let dir = voice_dir();
    for name in [
        "ggml-small-q5_1.bin",
        "ggml-base-q5_1.bin",
        "ggml-tiny-q5_1.bin",
    ] {
        let p = dir.join(name);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

pub fn valid_model_name(name: &str) -> bool {
    let s = name.trim();
    !s.is_empty()
        && s.len() <= 80
        && s.starts_with("gemini-")
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.' || b == b'_')
}

pub fn valid_tts_voice(name: &str) -> bool {
    matches!(
        name,
        "Puck" | "Charon" | "Kore" | "Fenrir" | "Aoede" | "Leda" | "Orus" | "Zephyr"
    )
}

/// Atomic write with minimal disk churn: write to sibling .tmp then rename.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, bytes)?;
    if let Err(err) = std::fs::rename(&tmp, path) {
        // On Windows, rename fails if target exists in some older filesystems — replace explicitly.
        let _ = std::fs::remove_file(path);
        if let Err(e2) = std::fs::rename(&tmp, path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(if err.raw_os_error().is_some() { e2 } else { err });
        }
    }
    Ok(())
}

/// Optional Windows DPAPI encryption tied to the current Windows user account.
#[cfg(windows)]
pub fn dpapi_save_secret(path: &Path, plaintext: &str) -> Result<(), String> {
    use std::ptr;
    use windows_sys::Win32::Security::Cryptography::{
        CryptProtectData, CRYPT_INTEGER_BLOB,
    };
    use windows_sys::Win32::System::Memory::LocalFree;

    let bytes = plaintext.as_bytes();
    if bytes.is_empty() {
        let _ = std::fs::remove_file(path);
        return Ok(());
    }
    let in_blob = CRYPT_INTEGER_BLOB {
        cbData: bytes.len() as u32,
        pbData: bytes.as_ptr() as *mut u8,
    };
    let mut out_blob = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: ptr::null_mut(),
    };
    let desc: Vec<u16> = "JARVIS Gemini Key\0".encode_utf16().collect();
    let ok = unsafe {
        CryptProtectData(
            &in_blob,
            desc.as_ptr(),
            ptr::null(),
            ptr::null_mut(),
            ptr::null(),
            0,
            &mut out_blob,
        )
    };
    if ok == 0 || out_blob.pbData.is_null() {
        return Err("تعذّر تشفير المفتاح عبر Windows DPAPI.".into());
    }
    let encrypted = unsafe {
        std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize).to_vec()
    };
    unsafe {
        LocalFree(out_blob.pbData as _);
    }
    write_atomic(path, &encrypted).map_err(|e| format!("تعذّر حفظ المفتاح المشفّر: {e}"))
}

#[cfg(windows)]
pub fn dpapi_load_secret(path: &Path) -> Option<String> {
    use std::ptr;
    use windows_sys::Win32::Security::Cryptography::{
        CryptUnprotectData, CRYPT_INTEGER_BLOB,
    };
    use windows_sys::Win32::System::Memory::LocalFree;

    let data = std::fs::read(path).ok()?;
    if data.is_empty() || data.len() > 16384 {
        return None;
    }
    let in_blob = CRYPT_INTEGER_BLOB {
        cbData: data.len() as u32,
        pbData: data.as_ptr() as *mut u8,
    };
    let mut out_blob = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: ptr::null_mut(),
    };
    let ok = unsafe {
        CryptUnprotectData(
            &in_blob,
            ptr::null_mut(),
            ptr::null(),
            ptr::null_mut(),
            ptr::null(),
            0,
            &mut out_blob,
        )
    };
    if ok == 0 || out_blob.pbData.is_null() {
        return None;
    }
    let plain = unsafe {
        std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize).to_vec()
    };
    unsafe {
        LocalFree(out_blob.pbData as _);
    }
    String::from_utf8(plain).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

#[cfg(not(windows))]
pub fn dpapi_save_secret(_path: &Path, _plaintext: &str) -> Result<(), String> {
    Err("DPAPI متاح على ويندوز فقط.".into())
}

#[cfg(not(windows))]
pub fn dpapi_load_secret(_path: &Path) -> Option<String> {
    None
}

/// Remove a secret file if present.
pub fn delete_secret(path: &Path) {
    if path.exists() {
        let _ = std::fs::remove_file(path);
    }
}

/// RAII guard for temporary files/directories so nothing ever leaks in %TEMP%.
pub struct TempGuard {
    pub path: PathBuf,
    pub is_dir: bool,
}

impl TempGuard {
    pub fn file(path: PathBuf) -> Self {
        Self { path, is_dir: false }
    }
    pub fn dir(path: PathBuf) -> Self {
        Self { path, is_dir: true }
    }
}

impl Drop for TempGuard {
    fn drop(&mut self) {
        if self.is_dir {
            let _ = std::fs::remove_dir_all(&self.path);
        } else {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Remove empty stale jarvis_text_* directories left behind by older builds if explicitly requested.
pub fn clean_stale_temp_dirs() -> usize {
    let mut removed = 0;
    let temp = std::env::temp_dir();
    if let Ok(entries) = std::fs::read_dir(&temp) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let s = name.to_string_lossy();
            if s.starts_with("jarvis_text_") || s.starts_with("jarvis_next_") {
                let path = entry.path();
                if path.is_dir() {
                    let is_empty = std::fs::read_dir(&path)
                        .map(|mut d| d.next().is_none())
                        .unwrap_or(false);
                    if is_empty && std::fs::remove_dir(&path).is_ok() {
                        removed += 1;
                    }
                }
            }
        }
    }
    removed
}

pub fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}
