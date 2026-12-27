use crate::desktop;
use serde_json::json;
use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

struct PendingJob {
    id: String,
    op: String,
    r: String,
}

struct VerifyTicket {
    query: String,
    expires_at: Instant,
}

struct BridgeInner {
    queued: Option<PendingJob>,
    waiting_reply_id: Option<String>,
    reply_text: Option<String>,
    verifies: HashMap<String, VerifyTicket>,
    preferred_browser: Option<String>,
}

/// Wire-compatible with Browser/worker.js, Browser/youtube.js, and Browser/labels.js
/// (extension ID: cgkpmdempcfleabpbafafgefnhocpacc).
pub struct BrowserBridge {
    inner: Mutex<BridgeInner>,
    cv: Condvar,
}

impl BrowserBridge {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(BridgeInner {
                queued: None,
                waiting_reply_id: None,
                reply_text: None,
                verifies: HashMap::new(),
                preferred_browser: None,
            }),
            cv: Condvar::new(),
        })
    }

    pub fn set_preferred_browser(&self, browser: Option<&str>) {
        if let Ok(mut g) = self.inner.lock() {
            g.preferred_browser = browser.map(|b| b.to_ascii_lowercase());
        }
    }

    pub fn preferred_browser(&self) -> Option<String> {
        self.inner.lock().ok().and_then(|g| g.preferred_browser.clone())
    }

    pub fn search_web(&self, query: &str, browser_override: Option<&str>) -> Result<String, String> {
        let q = query.trim();
        if q.is_empty() || q.len() > 250 {
            return Err("طلب بحث غير صالح.".into());
        }
        let encoded = url::form_urlencoded::byte_serialize(q.as_bytes()).collect::<String>();
        let url = format!("https://www.google.com/search?q={encoded}");
        let target = browser_override.map(|s| s.to_string()).or_else(|| self.preferred_browser());
        desktop::open_url_in_browser(&url, target.as_deref())?;
        Ok(format!("بحثت عن «{q}» في المتصفح."))
    }

    pub fn open_youtube(&self, id: &str, query: &str, play: bool) -> Result<String, String> {
        self.open_youtube_in(id, query, play, None)
    }

    pub fn open_youtube_in(
        &self,
        id: &str,
        query: &str,
        play: bool,
        browser_override: Option<&str>,
    ) -> Result<String, String> {
        let q = query.trim();
        if q.len() > 200 {
            return Err("طلب بحث غير صالح.".into());
        }
        if let Some(b) = browser_override {
            if !b.is_empty() {
                self.set_preferred_browser(Some(b));
            }
        }
        let target = browser_override
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .or_else(|| self.preferred_browser());
        if q.is_empty() {
            desktop::open_url_in_browser("https://www.youtube.com/", target.as_deref())?;
            return Ok("فتحت يوتيوب.".into());
        }
        let encoded = url::form_urlencoded::byte_serialize(q.as_bytes()).collect::<String>();
        let url = if play {
            let uuid = if id.len() == 36 {
                id.to_string()
            } else {
                uuid::Uuid::new_v4().to_string()
            };
            if let Ok(mut g) = self.inner.lock() {
                g.verifies.retain(|_, v| Instant::now() < v.expires_at);
                g.verifies.insert(
                    uuid.clone(),
                    VerifyTicket {
                        query: q.to_string(),
                        expires_at: Instant::now() + Duration::from_secs(90),
                    },
                );
            }
            format!("https://www.youtube.com/results?search_query={encoded}#jarvis={uuid}")
        } else {
            format!("https://www.youtube.com/results?search_query={encoded}")
        };
        desktop::open_url_in_browser(&url, target.as_deref())?;
        if play {
            Ok("فتحت البحث في يوتيوب. ستختار الإضافة الفيديو المطابق تلقائياً.".into())
        } else {
            Ok("فتحت نتائج البحث في يوتيوب.".into())
        }
    }

    /// Called by Browser extension `/extension/verify`.
    pub fn verify(&self, id: &str, query: &str) -> bool {
        let Ok(mut g) = self.inner.lock() else {
            return false;
        };
        g.verifies.retain(|_, v| Instant::now() < v.expires_at);
        if let Some(ticket) = g.verifies.get(id) {
            if ticket.query == query {
                g.verifies.remove(id);
                return true;
            }
        }
        false
    }

    /// Called by Browser extension `/extension/poll`.
    pub fn poll(&self) -> String {
        let Ok(mut g) = self.inner.lock() else {
            return String::new();
        };
        if let Some(job) = g.queued.take() {
            let payload = json!({
                "id": job.id,
                "op": job.op,
                "ref": job.r,
            });
            return payload.to_string();
        }
        String::new()
    }

    /// Called by Browser extension `/extension/reply`.
    pub fn reply(&self, id: &str, result: &str) -> bool {
        let Ok(mut g) = self.inner.lock() else {
            return false;
        };
        if g.waiting_reply_id.as_deref() == Some(id) {
            g.reply_text = Some(result.to_string());
            self.cv.notify_all();
            return true;
        }
        false
    }

    /// Dispatch a `list` or `click` request to the Browser extension and wait up to 28s.
    pub fn request(&self, op: &str, r: &str) -> Result<String, String> {
        if !matches!(op, "list" | "click") {
            return Err("طلب متصفح غير مدعوم.".into());
        }
        let id = uuid::Uuid::new_v4().to_string();
        let mut g = self
            .inner
            .lock()
            .map_err(|_| "خطأ داخلي في جسر المتصفح.".to_string())?;
        if g.waiting_reply_id.is_some() {
            return Err("هناك طلب متصفح سابق قيد التنفيذ.".into());
        }
        g.queued = Some(PendingJob {
            id: id.clone(),
            op: op.to_string(),
            r: r.to_string(),
        });
        g.waiting_reply_id = Some(id.clone());
        g.reply_text = None;

        let deadline = Instant::now() + Duration::from_secs(28);
        while g.reply_text.is_none() {
            let now = Instant::now();
            if now >= deadline {
                g.queued = None;
                g.waiting_reply_id = None;
                return Err("فعّل إضافة JARVIS في التبويب المطلوب وأبقِه في المقدمة.".into());
            }
            let (ng, _) = self
                .cv
                .wait_timeout(g, deadline - now)
                .map_err(|_| "انتهى انتظار المتصفح.".to_string())?;
            g = ng;
        }
        let reply = g.reply_text.take().unwrap_or_default();
        g.waiting_reply_id = None;
        Ok(reply)
    }

    pub fn cancel_pending(&self) {
        if let Ok(mut g) = self.inner.lock() {
            g.queued = None;
            g.waiting_reply_id = None;
            g.reply_text = Some(r#"{"error":"تم الإيقاف."}"#.into());
            self.cv.notify_all();
        }
    }
}
