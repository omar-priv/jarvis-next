use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Intent {
    StopAll,
    ConfirmYes,
    ConfirmNo,
    Continue,
    Status,
    ListTasks,
    AddTask { text: String },
    AddNote { text: String },
    Youtube { query: String, play: bool, browser: Option<String> },
    SearchWeb { query: String, browser: Option<String> },
    OpenApp { app: String },
    BrowserClickRef { r: String },
    BrowserClickName { name: String },
    TypeText { text: String },
    MoveMouse { x: i32, y: i32 },
    ClickHere,
    DoubleClickHere,
    RightClickHere,
    Scroll { delta: i32 },
    Key { key: String },
    ScreenAsk { text: String, point: bool },
    OpenFile { target: String },
    ListFolder { target: String },
    CreateFolder { name: String },
    DeleteFile { target: String },
    OrganizeDesktop,
    UndoOrganizeDesktop,
    SystemInfo,
    Screenshot,
    ListWindows,
    FocusWindow { target: String },
    CloseWindow { target: String },
    WindowOp { #[serde(rename = "action")] op: String }, // maximize | minimize | restore | close
    PowerAction { action: String }, // lock | sleep | restart | shutdown
    EmptyRecycleBin,
    CleanTemp,
}

/// Normalize Arabic text for matching (keeps spaces, drops diacritics & tatweel, unifies alef/taa/yaa).
pub fn normalize_ar(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for c in raw.trim().chars() {
        if matches!(c, '\u{064B}'..='\u{0652}' | '\u{0670}' | '\u{0640}') {
            continue;
        }
        let mapped = match c {
            'أ' | 'إ' | 'آ' | 'ٱ' => 'ا',
            'ة' => 'ه',
            'ى' => 'ي',
            'ڤ' => 'ف',
            '٠' => '0',
            '١' => '1',
            '٢' => '2',
            '٣' => '3',
            '٤' => '4',
            '٥' => '5',
            '٦' => '6',
            '٧' => '7',
            '٨' => '8',
            '٩' => '9',
            '.' | '،' | ',' | '؟' | '?' | '!' | '؛' | ':' => ' ',
            _ => c,
        };
        for lc in mapped.to_lowercase() {
            out.push(lc);
        }
    }
    let collapsed = out.split_whitespace().collect::<Vec<_>>().join(" ");
    strip_wake_prefix(&collapsed)
}

/// Strip wake words ("يا جارفس", "جارفيس", etc.) cleanly.
fn strip_wake_prefix(s: &str) -> String {
    let prefixes = [
        "يا جارفيس ",
        "يا جارفس ",
        "يا جارفز ",
        "جارفيس ",
        "جارفس ",
        "جارفز ",
        "hey jarvis ",
        "jarvis ",
    ];
    let mut cur = s.trim();
    for p in prefixes {
        if let Some(rest) = cur.strip_prefix(p) {
            cur = rest.trim();
            break;
        }
    }
    cur.to_string()
}

/// Strip wake prefix directly from raw (preserving original punctuation/casing for "اكتب ...").
fn strip_wake_raw(raw: &str) -> String {
    let trimmed = raw.trim();
    let lower_chars: Vec<char> = trimmed.chars().collect();
    let norm = normalize_ar(trimmed);
    let _ = lower_chars;
    // Fast path: match known raw prefixes
    for p in [
        "يا جارفيس",
        "يا جارفس",
        "يا جارفز",
        "جارفيس",
        "جارفس",
        "جارفز",
        "hey jarvis",
        "jarvis",
    ] {
        if let Some(rest) = strip_prefix_case_insensitive(trimmed, p) {
            let cleaned = rest.trim_start_matches(|c: char| c.is_whitespace() || matches!(c, '،' | ',' | ':' | '.'));
            if !cleaned.is_empty() {
                return cleaned.to_string();
            }
        }
    }
    let _ = norm;
    trimmed.to_string()
}

fn strip_prefix_case_insensitive<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let s_chars: Vec<(usize, char)> = s.char_indices().collect();
    let p_chars: Vec<char> = prefix.chars().collect();
    if s_chars.len() < p_chars.len() {
        return None;
    }
    for (idx, pc) in p_chars.iter().enumerate() {
        let sc = s_chars[idx].1;
        let sl: String = sc.to_lowercase().collect();
        let pl: String = pc.to_lowercase().collect();
        if sl != pl {
            return None;
        }
    }
    let end_idx = if s_chars.len() == p_chars.len() {
        s.len()
    } else {
        s_chars[p_chars.len()].0
    };
    Some(&s[end_idx..])
}

/// Parse user text (voice transcript or typed input) into a local Intent.
/// Fixes the Jarvis 6/7 bug where "يا جارفس اكتب مرحبا" typed "جارفس اكتب مرحبا"!
pub fn parse_intent(raw: &str, youtube_context_active: bool) -> Option<Intent> {
    let cleaned_raw = strip_wake_raw(raw);
    let n = normalize_ar(raw);
    if n.is_empty() {
        return None;
    }

    // Emergency stop
    if matches!(
        n.as_str(),
        "توقف" | "وقف" | "ستوب" | "stop" | "kill" | "وقف كل شي" | "وقف كل شيء" | "ايقاف الكل" | "اسكت"
    ) {
        return Some(Intent::StopAll);
    }

    // Confirmation / continue
    if matches!(n.as_str(), "كمل" | "كمل لحالك" | "تابع" | "استمر" | "نعم" | "موافق" | "بدل" | "اعد الارسال") {
        return Some(Intent::ConfirmYes);
    }
    if matches!(n.as_str(), "لا" | "الغاء" | "الغي" | "كنسل" | "cancel") {
        return Some(Intent::ConfirmNo);
    }

    // Status & tasks list
    if matches!(
        n.as_str(),
        "وضعي" | "مستواي" | "حالتي" | "كم مستواي" | "نقاطي" | "status"
    ) {
        return Some(Intent::Status);
    }
    if matches!(
        n.as_str(),
        "مهامي" | "شو مهامي" | "ايش مهامي" | "اعرض المهام" | "قائمه المهام" | "افكاري" | "شو افكاري"
    ) {
        return Some(Intent::ListTasks);
    }

    // Clean stale %TEMP% folders & System info
    if matches!(n.as_str(), "نظف المؤقت" | "نظف الملفات المؤقته" | "clean temp") {
        return Some(Intent::CleanTemp);
    }
    if matches!(
        n.as_str(),
        "معلومات الجهاز" | "مواصفات الجهاز" | "الرام" | "المساحه" | "حاله الجهاز" | "كم الرام"
    ) {
        return Some(Intent::SystemInfo);
    }

    // Screenshot
    if matches!(
        n.as_str(),
        "خد سكرين شوت" | "خذ سكرين شوت" | "سكرين شوت" | "صور الشاشه" | "لقطه شاشه" | "screenshot"
    ) {
        return Some(Intent::Screenshot);
    }

    // Recycle Bin & Power controls (lock instant; destructive/power confirm via MessageBoxW!)
    if n.contains("فرغ سله المحذوفات") || n.contains("افراغ سله المحذوفات") || n.contains("نظف السله") {
        return Some(Intent::EmptyRecycleBin);
    }
    if matches!(n.as_str(), "اقفل الشاشه" | "قفل الشاشه" | "اقفل الجهاز" | "lock") {
        return Some(Intent::PowerAction { action: "lock".into() });
    }
    if matches!(n.as_str(), "وضع السكون" | "نيم الجهاز" | "سليب" | "sleep") {
        return Some(Intent::PowerAction { action: "sleep".into() });
    }
    if matches!(n.as_str(), "اعد تشغيل الجهاز" | "اعاده تشغيل" | "ريستارت" | "restart") {
        return Some(Intent::PowerAction { action: "restart".into() });
    }
    if matches!(n.as_str(), "اطفي الجهاز" | "اطفئ الجهاز" | "اغلق الجهاز" | "ايقاف تشغيل الجهاز" | "shutdown") {
        return Some(Intent::PowerAction { action: "shutdown".into() });
    }

    // Window management ("بدل على بريف" / "سكر المفكرة" / "كبر النافذة" / "شو النوافذ المفتوحة")
    if matches!(n.as_str(), "النوافذ المفتوحه" | "شو النوافذ المفتوحه" | "شو فاتح") {
        return Some(Intent::ListWindows);
    }
    if matches!(n.as_str(), "كبر النافذه" | "كبر الشاشه" | "ماكسيمايز") {
        return Some(Intent::WindowOp { op: "maximize".into() });
    }
    if matches!(n.as_str(), "صغر النافذه" | "اخفي النافذه" | "مينيمايز") {
        return Some(Intent::WindowOp { op: "minimize".into() });
    }
    if matches!(n.as_str(), "رجع حجم النافذه" | "استعاده النافذه") {
        return Some(Intent::WindowOp { op: "restore".into() });
    }
    for p in ["بدل علي ", "روح علي ", "انتقل الي ", "انتقل علي ", "ركز علي نافذه "] {
        if n.starts_with(p) {
            let target = strip_after_words(&cleaned_raw, p.split_whitespace().count());
            if !target.is_empty() && !target.contains("يوتيوب") {
                return Some(Intent::FocusWindow { target });
            }
        }
    }
    for p in ["سكر نافذه ", "اغلق نافذه ", "سكر برنامج ", "اغلق برنامج ", "اقفل برنامج ", "سكر ", "اغلق ", "اقفل "] {
        if n.starts_with(p) {
            let target = strip_after_words(&cleaned_raw, p.split_whitespace().count());
            if !target.is_empty()
                && !matches!(target.as_str(), "الشاشه" | "الشاشة" | "الجهاز" | "النافذه" | "النافذة")
            {
                return Some(Intent::CloseWindow { target });
            }
        }
    }

    // Organize / tidy Desktop (and undo)
    if n.contains("تراجع عن ترتيب") || n.contains("رجع الديسك توب") || n.contains("رجع سطح المكتب") {
        return Some(Intent::UndoOrganizeDesktop);
    }
    if (n.contains("رتب") || n.contains("اضبط") || n.contains("نظم") || n.contains("ظبط"))
        && (n.contains("الديسك توب") || n.contains("ديسك توب") || n.contains("سطح المكتب") || n.contains("desktop"))
    {
        return Some(Intent::OrganizeDesktop);
    }

    // Delete file/folder safely to Recycle Bin (always asks confirmation!)
    for p in ["احذف ملف ", "امسح ملف ", "احذف مجلد ", "امسح مجلد ", "احذف ", "امسح ", "شيل "] {
        if n.starts_with(p) {
            let target = strip_after_words(&cleaned_raw, p.split_whitespace().count());
            if !target.is_empty() && !matches!(target.as_str(), "حرف" | "آخر حرف" | "النص") {
                return Some(Intent::DeleteFile { target });
            }
        }
    }

    // Create folder on Desktop
    for p in ["اعمل مجلد ", "سوي مجلد ", "انشئ مجلد ", "مجلد جديد "] {
        if n.starts_with(p) {
            let name = strip_after_words(&cleaned_raw, p.split_whitespace().count());
            if !name.is_empty() {
                return Some(Intent::CreateFolder { name });
            }
        }
    }

    // List folder contents
    for p in ["شو في في ", "شو في داخل ", "اعرض ملفات ", "محتويات "] {
        if n.starts_with(p) {
            let target = strip_after_words(&cleaned_raw, p.split_whitespace().count());
            if !target.is_empty() {
                return Some(Intent::ListFolder { target });
            }
        }
    }

    // Screen vision / point (more flexible Arabic phrasing than Jarvis 6/7!)
    let is_point = n.starts_with("دلني علي ")
        || n.starts_with("اشر علي ")
        || n.starts_with("وين ") && (n.contains("زر") || n.contains("ايقونه") || n.contains("مربع") || n.contains("القائمه"));
    if is_point {
        return Some(Intent::ScreenAsk {
            text: cleaned_raw,
            point: true,
        });
    }
    let is_screen = n.starts_with("شوف الشاشه")
        || n.starts_with("شو شايف")
        || n.starts_with("ايش شايف")
        || n.starts_with("اقرا الشاشه")
        || n.starts_with("اشرح الشاشه")
        || n.starts_with("شو علي الشاشه")
        || n.starts_with("ايش علي الشاشه")
        || n.starts_with("ماذا علي الشاشه")
        || n.starts_with("انظر الي الشاشه")
        || n.starts_with("look at screen");
    if is_screen {
        return Some(Intent::ScreenAsk {
            text: cleaned_raw,
            point: false,
        });
    }

    // Tasks
    for p in [
        "اضف مهمه ",
        "اضيف مهمه ",
        "ضيف مهمه ",
        "ضيفلي مهمه ",
        "ضيف لي مهمه ",
        "اضف لي مهمه ",
        "اضفلي مهمه ",
        "سجل مهمه ",
        "مهمه جديده ",
    ] {
        if let Some(rest) = n.strip_prefix(p) {
            let text = strip_after_words(&cleaned_raw, p.split_whitespace().count());
            let final_text = if text.is_empty() { rest.to_string() } else { text };
            return Some(Intent::AddTask { text: final_text });
        }
    }

    // Notes
    for p in [
        "احفظ فكره ",
        "احفظلي فكره ",
        "احفظ لي فكره ",
        "سجل فكره ",
        "سجلي فكره ",
        "فكره جديده ",
        "اكتب فكره ",
        "تذكر ",
        "ذكرني ",
    ] {
        if let Some(rest) = n.strip_prefix(p) {
            let text = strip_after_words(&cleaned_raw, p.split_whitespace().count());
            let final_text = if text.is_empty() { rest.to_string() } else { text };
            return Some(Intent::AddNote { text: final_text });
        }
    }

    // Type text — FIXED! Strips wake word from cleaned_raw AND drops the first word ("اكتب").
    if n.starts_with("اكتب ") || n.starts_with("اكتبلي ") || n.starts_with("اكتب لي ") {
        let drop_words = if n.starts_with("اكتب لي ") { 2 } else { 1 };
        let text = strip_after_words(&cleaned_raw, drop_words);
        if !text.is_empty() {
            return Some(Intent::TypeText { text });
        }
    }

    // YouTube intent (handles "افتح متصفح بريف على يوتيوب على حلقة رقم 5 من مسلسل كذا"!)
    if let Some(yt) = parse_youtube(&n, youtube_context_active) {
        return Some(yt);
    }

    // General web search ("ابحث في جوجل عن ..." / "دور على جوجل ...")
    if let Some(sw) = parse_web_search(&n) {
        return Some(sw);
    }

    // Built-in safe app & browser launcher
    if let Some(app) = parse_app(&n) {
        return Some(Intent::OpenApp { app: app.into() });
    }

    // Open any file or folder by name/alias ("افتح ملف ..." / "افتح مجلد ..." / "افتح التنزيلات" / "افتح سطح المكتب")
    for p in [
        "افتح ملف ",
        "افتح مجلد ",
        "افتحلي ملف ",
        "افتح لي ملف ",
        "افتحلي مجلد ",
        "افتح لي مجلد ",
        "شغل ملف ",
        "افتح صوره ",
    ] {
        if n.starts_with(p) {
            let target = strip_after_words(&cleaned_raw, p.split_whitespace().count());
            if !target.is_empty() {
                return Some(Intent::OpenFile { target });
            }
        }
    }
    if matches!(
        n.as_str(),
        "افتح سطح المكتب"
            | "افتح الديسك توب"
            | "افتح التنزيلات"
            | "افتح تنزيلات"
            | "افتح المستندات"
            | "افتح الصور"
            | "افتح الفيديو"
            | "افتح الموسيقي"
    ) {
        let target = strip_after_words(&cleaned_raw, 1);
        if !target.is_empty() {
            return Some(Intent::OpenFile { target });
        }
    }

    // Browser label click: "اضغط A8" / "اضغط رقم ثمانية" / "اكبس على رقم 3"
    if let Some(r) = parse_ref_click(&n) {
        return Some(Intent::BrowserClickRef { r });
    }
    for p in ["اضغط علي زر ", "اضغط زر ", "اكبس علي زر ", "اكبس زر "] {
        if let Some(name) = n.strip_prefix(p) {
            let name = name.trim();
            if !name.is_empty() {
                return Some(Intent::BrowserClickName { name: name.into() });
            }
        }
    }

    // Mouse clicks
    if matches!(n.as_str(), "اضغط هنا" | "انقر هنا" | "اكبس هون" | "اضغط هون" | "كليك") {
        return Some(Intent::ClickHere);
    }
    if matches!(n.as_str(), "دبل كليك" | "اضغط مرتين" | "انقر مرتين" | "اكبس مرتين") {
        return Some(Intent::DoubleClickHere);
    }
    if matches!(n.as_str(), "كليك يمين" | "اضغط يمين" | "زر يمين" | "انقر يمين") {
        return Some(Intent::RightClickHere);
    }

    // Mouse move (5 directions + corners!)
    if n.starts_with("حرك الماوس")
        || n.starts_with("حرك المؤشر")
        || n.starts_with("حرك الفاره")
        || n.starts_with("ودي الماوس")
        || n.starts_with("انقل الماوس")
    {
        let x = if n.contains("يمين") {
            820
        } else if n.contains("يسار") || n.contains("شمال") {
            180
        } else {
            500
        };
        let y = if n.contains("فوق") || n.contains("اعلي") {
            180
        } else if n.contains("تحت") || n.contains("اسفل") {
            820
        } else {
            500
        };
        if x != 500 || y != 500 || n.contains("نص") || n.contains("وسط") || n.contains("منتصف") {
            return Some(Intent::MoveMouse { x, y });
        }
    }

    // Scroll
    if matches!(n.as_str(), "انزل" | "انزل لتحت" | "مرر للاسفل" | "اسكرول تحت") {
        return Some(Intent::Scroll { delta: -480 });
    }
    if matches!(n.as_str(), "اطلع" | "اطلع فوق" | "اطلع لفوق" | "مرر للاعلي" | "اسكرول فوق") {
        return Some(Intent::Scroll { delta: 480 });
    }

    // Media, navigation & system shortcuts
    let key = match n.as_str() {
        "ارفع الصوت" | "علي الصوت" | "زيد الصوت" | "الصوت اعلي" => Some("volume_up"),
        "اخفض الصوت" | "وطي الصوت" | "نقص الصوت" | "الصوت اقل" => Some("volume_down"),
        "اكتم الصوت" | "كتم الصوت" | "شغل الصوت" | "فك الكتم" | "ميوت" => Some("mute"),
        "ايقاف مؤقت" | "وقف الفيديو" | "شغل الفيديو" | "بوز" | "كمل الفيديو" => Some("play_pause"),
        "التالي" | "الفيديو التالي" | "الاغنيه التاليه" | "سكيب" => Some("next_track"),
        "السابق" | "الفيديو السابق" | "الاغنيه السابقه" => Some("prev_track"),
        "اضغط انتر" | "انتر" | "ادخال" => Some("enter"),
        "اضغط تاب" | "تاب" => Some("tab"),
        "اضغط مسافه" | "مسافه" | "سبيس" => Some("space"),
        "اضغط باك سبيس" | "امسح حرف" | "رجوع" => Some("backspace"),
        "اضغط اسكيب" | "اسكيب" | "خروج من القائمه" => Some("esc"),
        "افتح ابدا" | "قائمه ابدا" | "ويندوز" => Some("win"),
        "نسخ" | "انسخ" => Some("copy"),
        "لصق" | "الصق" => Some("paste"),
        "تراجع" => Some("undo"),
        "بدل النافذه" | "الت تاب" => Some("alt_tab"),
        "سكر النافذه" | "اغلق النافذه" | "اقفل النافذه" => Some("close_window"),
        "صغر الكل" | "اظهر سطح المكتب" | "سطح المكتب" => Some("minimize_all"),
        "يمين" => Some("right"),
        "يسار" | "شمال" => Some("left"),
        "فوق" => Some("up"),
        "تحت" => Some("down"),
        _ => None,
    };
    if let Some(k) = key {
        return Some(Intent::Key { key: k.into() });
    }

    None
}

fn strip_after_words(raw: &str, count: usize) -> String {
    let mut parts = raw.split_whitespace();
    for _ in 0..count {
        parts.next();
    }
    parts.collect::<Vec<_>>().join(" ")
}

fn parse_app(n: &str) -> Option<&'static str> {
    let has_verb = n.starts_with("افتح ")
        || n.starts_with("افتحلي ")
        || n.starts_with("افتح لي ")
        || n.starts_with("شغل ")
        || n.starts_with("شغلي ");
    if !has_verb {
        return None;
    }
    if n.contains("بريف") || n.contains("brave") {
        Some("brave")
    } else if n.contains("كروم") || n.contains("chrome") {
        Some("chrome")
    } else if n.contains("حاسب") || n.contains("كالكوليتر") || n.contains("calculator") {
        Some("calculator")
    } else if n.contains("مفكر") || n.contains("نوتباد") || n.contains("notepad") {
        Some("notepad")
    } else if n.contains("رسام") || n.contains("paint") {
        Some("paint")
    } else if n.contains("مستكشف") || n.contains("الملفات") || n.contains("explorer") {
        Some("explorer")
    } else if n.contains("اعدادات ويندوز") || n.contains("الاعدادات") || n.contains("settings") {
        Some("settings")
    } else if n.contains("مدير المهام") || n.contains("taskmgr") {
        Some("taskmgr")
    } else if n.contains("الاصوات") || n.contains("اعدادات الصوت") || n.contains("اعدادات الكلام") {
        Some("speech_settings")
    } else if n.contains("الطرفيه") || n.contains("cmd") || n.contains("موجه الاوامر") {
        Some("cmd")
    } else {
        None
    }
}

fn detect_browser(n: &str) -> Option<String> {
    if n.contains("بريف") || n.contains("brave") {
        Some("brave".into())
    } else if n.contains("كروم") || n.contains("chrome") {
        Some("chrome".into())
    } else {
        None
    }
}

fn parse_web_search(n: &str) -> Option<Intent> {
    let browser = detect_browser(n);
    if !(n.contains("جوجل") || n.contains("google")) {
        return None;
    }
    let stop: &[&str] = &[
        "افتح", "متصفح", "بريف", "brave", "كروم", "chrome",
        "ابحث", "دور", "في", "علي", "على", "عن", "جوجل", "google", "لي", "بدي", "ممكن",
    ];
    let q = n
        .split_whitespace()
        .skip_while(|w| stop.contains(w))
        .filter(|w| !matches!(*w, "جوجل" | "google" | "بريف" | "brave" | "كروم" | "chrome"))
        .collect::<Vec<_>>()
        .join(" ");
    if q.is_empty() {
        None
    } else {
        Some(Intent::SearchWeb { query: q, browser })
    }
}

fn parse_youtube(n: &str, ctx: bool) -> Option<Intent> {
    // Normalize stuck verbs: "افتحيوتيوب" / "شغليوتيوب"
    let fixed = n
        .replace("افتحيوتيوب", "افتح يوتيوب")
        .replace("شغليوتيوب", "شغل يوتيوب")
        .replace("افتحلي", "افتح لي")
        .replace("شغلي", "شغل لي");
    let browser = detect_browser(&fixed);
    let has_yt = fixed.contains("يوتيوب") || fixed.contains("يو تيوب") || fixed.contains("youtube");
    let has_media_word = fixed.contains("اغنيه")
        || fixed.contains("فيديو")
        || fixed.contains("مقطع")
        || fixed.contains("سوره")
        || fixed.contains("قران")
        || fixed.contains("حلقه")
        || fixed.contains("مسلسل");
    let starts_action = [
        "افتح", "روح", "شغل", "ابحث", "دور", "حط", "اعرض", "جيب", "خش", "ادخل", "ودي", "اسمع", "ممكن", "بدي", "لو سمحت", "علي", "على",
    ]
    .iter()
    .any(|v| fixed.starts_with(v));
    if !starts_action && !(ctx && (fixed.starts_with("حلقه") || fixed.starts_with("مسلسل"))) {
        return None;
    }
    if !has_yt && !has_media_word && !(ctx && (fixed.starts_with("شغل ") || fixed.starts_with("ابحث ") || fixed.starts_with("دور "))) {
        return None;
    }
    if fixed.starts_with("شغل الصوت") || fixed.starts_with("شغل الفيديو") {
        return None;
    }
    let play_verb = fixed.contains("شغل")
        || fixed.contains("حط")
        || fixed.contains("اسمع")
        || (has_media_word && !fixed.starts_with("ابحث") && !fixed.starts_with("دور"));
    let stop_tokens: &[&str] = &[
        "افتح", "متصفح", "بريف", "brave", "كروم", "chrome",
        "وادخل", "ادخل", "وشغل", "شغل", "وابحث", "ابحث", "ودور", "دور",
        "وحط", "حط", "وجيب", "جيب", "اعرض", "اسمعني", "اسمع", "روح", "خش", "ودي",
        "اليوتيوب", "يوتيوب", "يو", "تيوب", "youtube",
        "علي", "على", "في", "من", "عن", "لي", "لنا", "بدي", "ممكن", "لو", "سمحت",
        "كمل", "بعدين", "وبعدين", "ثم", "و", "الاغنيه", "اغنيه", "فيديو", "مقطع",
        "اسمها", "اسمه",
    ];
    let query_words: Vec<&str> = fixed
        .split_whitespace()
        .skip_while(|w| stop_tokens.contains(w))
        .filter(|w| !matches!(*w, "يوتيوب" | "اليوتيوب" | "youtube" | "بريف" | "brave" | "كروم" | "chrome" | "متصفح"))
        .collect();
    let mut cleaned: Vec<&str> = query_words;
    while let Some(last) = cleaned.last().copied() {
        if matches!(last, "يوتيوب" | "اليوتيوب" | "youtube" | "علي" | "في" | "من") {
            cleaned.pop();
        } else {
            break;
        }
    }
    let query = cleaned.join(" ");
    Some(Intent::Youtube {
        play: play_verb && !query.is_empty(),
        query,
        browser,
    })
}

fn parse_ref_click(n: &str) -> Option<String> {
    let rest = ["اضغط علي ", "اضغط ", "اكبس علي ", "اكبس ", "انقر علي ", "انقر "]
        .iter()
        .find_map(|p| n.strip_prefix(p))?;
    let rest = rest.trim();
    let token = if let Some(r) = rest.strip_prefix("رقم ") {
        r.trim()
    } else if let Some(r) = rest.strip_prefix("ايه ") {
        r.trim()
    } else if let Some(r) = rest.strip_prefix("اي ") {
        r.trim()
    } else if let Some(r) = rest.strip_prefix('a') {
        r.trim()
    } else {
        return None;
    };
    let num: usize = token.parse().ok().or_else(|| match token {
        "واحد" | "اول" => Some(1),
        "اثنين" | "اتنين" | "تنين" | "ثاني" => Some(2),
        "ثلاثه" | "تلاته" | "ثالث" => Some(3),
        "اربعه" | "رابع" => Some(4),
        "خمسه" | "خامس" => Some(5),
        "سته" | "سادس" => Some(6),
        "سبعه" | "سابع" => Some(7),
        "ثمانيه" | "تمانيه" | "ثامن" => Some(8),
        "تسعه" | "تاسع" => Some(9),
        "عشره" | "عاشر" => Some(10),
        _ => None,
    })?;
    if num > 0 && num <= 200 {
        Some(format!("A{num}"))
    } else {
        None
    }
}

/// Extract structured JSON action if an LLM returns `{"op":"...","text":"..."}` (either raw or fenced).
pub fn parse_llm_action(reply: &str) -> Option<(String, String)> {
    let trimmed = reply.trim();
    let candidate = if let Some(start) = trimmed.find('{') {
        let end = trimmed.rfind('}')?;
        if end > start { &trimmed[start..=end] } else { return None; }
    } else {
        return None;
    };
    let val: serde_json::Value = serde_json::from_str(candidate).ok()?;
    let op = val.get("op")?.as_str()?.trim().to_ascii_lowercase();
    let text = val
        .get("text")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let allowed = [
        "youtube",
        "play",
        "search",
        "task",
        "note",
        "app",
        "key",
        "open_file",
        "list_folder",
        "create_folder",
        "delete_file",
        "organize_desktop",
        "undo_organize_desktop",
        "system_info",
        "screenshot",
        "list_windows",
        "focus_window",
        "close_window",
        "window_op",
        "power",
        "empty_recycle_bin",
        "run_cmd",
    ];
    if allowed.contains(&op.as_str()) {
        Some((op, text))
    } else {
        None
    }
}

pub const LLM_SYSTEM_PROMPT: &str = "أنت جارفس، مساعد شخصي سريع باللغة العربية. تفهم العامية الأردنية والفلسطينية وتصحّح أخطاء التفريغ الصوتي البسيطة. أجب باختصار طبيعي وعملي دون مقدمات طويلة ولا تدّع تنفيذ أي إجراء بنفسك. إذا طلب المستخدم إجراءً صريحاً مما يلي، أعد كائن JSON فقط بصيغة {\"op\":\"اسم\",\"text\":\"قيمة\"} بدون أي نص إضافي: youtube (فتح يوتيوب)، search (بحث يوتيوب)، play (تشغيل فيديو أو أغنية)، task (إضافة مهمة)، note (حفظ فكرة)، app (brave أو chrome أو calculator أو notepad أو paint أو explorer أو settings أو taskmgr أو cmd)، key (volume_up أو volume_down أو mute أو play_pause أو next_track أو prev_track أو enter أو copy أو paste أو undo)، open_file (فتح ملف أو مجلد)، list_folder (عرض محتويات مجلد)، create_folder (إنشاء مجلد)، delete_file (نقل إلى سلة المحذوفات بتأكيد)، organize_desktop (ترتيب سطح المكتب)، undo_organize_desktop (التراجع عن الترتيب)، system_info (معلومات الرام والقرص)، screenshot (لقطة شاشة)، list_windows (النوافذ المفتوحة)، focus_window (التركيز على نافذة)، close_window (إغلاق نافذة بالاسم)، window_op (maximize أو minimize أو restore أو close)، power (lock أو sleep أو restart أو shutdown)، empty_recycle_bin (إفراغ السلة بتأكيد)، run_cmd (أمر PowerShell يُعرض للموافقة الصريحة قبل التنفيذ). إن كان الطلب غامضاً اسأل للتوضيح.";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixes_wake_word_type_bug() {
        assert_eq!(
            parse_intent("يا جارفس اكتب مرحبا شباب", false),
            Some(Intent::TypeText { text: "مرحبا شباب".into() })
        );
        assert_eq!(
            parse_intent("اكتب hello world", false),
            Some(Intent::TypeText { text: "hello world".into() })
        );
    }

    #[test]
    fn parses_arabic_youtube_and_apps() {
        assert_eq!(
            parse_intent("افتح يوتيوب وشغّل فيديو عن الكواكب", false),
            Some(Intent::Youtube { query: "الكواكب".into(), play: true, browser: None })
        );
        assert_eq!(
            parse_intent("افتح متصفح بريف على يوتيوب على حلقة رقم 5 من مسلسل الهيبة", false),
            Some(Intent::Youtube {
                query: "حلقه رقم 5 من مسلسل الهيبه".into(),
                play: true,
                browser: Some("brave".into()),
            })
        );
        assert_eq!(
            parse_intent("افتح الحاسبة", false),
            Some(Intent::OpenApp { app: "calculator".into() })
        );
        assert_eq!(
            parse_intent("افتح متصفح بريف", false),
            Some(Intent::OpenApp { app: "brave".into() })
        );
        assert_eq!(
            parse_intent("وطي الصوت", false),
            Some(Intent::Key { key: "volume_down".into() })
        );
    }

    #[test]
    fn parses_ref_and_tasks() {
        assert_eq!(
            parse_intent("اضغط رقم ثمانية", false),
            Some(Intent::BrowserClickRef { r: "A8".into() })
        );
        assert_eq!(
            parse_intent("ضيفلي مهمة دراسة رياضيات", false),
            Some(Intent::AddTask { text: "دراسة رياضيات".into() })
        );
    }

    #[test]
    fn parses_llm_json() {
        assert_eq!(
            parse_llm_action("```json\n{\"op\":\"play\",\"text\":\"فيروز\"}\n```"),
            Some(("play".into(), "فيروز".into()))
        );
        assert_eq!(
            parse_llm_action("{\"op\":\"organize_desktop\",\"text\":\"\"}"),
            Some(("organize_desktop".into(), "".into()))
        );
    }

    #[test]
    fn parses_full_pc_file_commands() {
        assert_eq!(
            parse_intent("رتب الديسك توب", false),
            Some(Intent::OrganizeDesktop)
        );
        assert_eq!(
            parse_intent("افتح ملف تقرير العمل", false),
            Some(Intent::OpenFile { target: "تقرير العمل".into() })
        );
        assert_eq!(
            parse_intent("احذف ملف ملاحظات قديمة", false),
            Some(Intent::DeleteFile { target: "ملاحظات قديمة".into() })
        );
        assert_eq!(
            parse_intent("تراجع عن ترتيب الديسك توب", false),
            Some(Intent::UndoOrganizeDesktop)
        );
        assert_eq!(
            parse_intent("بدل على بريف", false),
            Some(Intent::FocusWindow { target: "بريف".into() })
        );
        assert_eq!(
            parse_intent("سكر المفكرة", false),
            Some(Intent::CloseWindow { target: "المفكرة".into() })
        );
        assert_eq!(
            parse_intent("خد سكرين شوت", false),
            Some(Intent::Screenshot)
        );
        assert_eq!(
            parse_intent("اقفل الشاشة", false),
            Some(Intent::PowerAction { action: "lock".into() })
        );
    }
}
