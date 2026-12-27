'use strict';

const $ = id => document.getElementById(id);
const providerLabels = { local: 'محلي', codex: 'ChatGPT', gemini: 'Gemini' };

let state = {
  provider: 'local',
  enabled: true,
  listening: false,
  armed: false,
  token: '',
  liveActive: false,
  liveReady: false,
  hasGeminiKey: false,
  pendingFn: null,
  retryCmd: '',
  hasArabicBrowserVoice: false,
};

// Build reactive waveform bars (matching Jarvis studio identity)
for (let i = 0; i < 61; i++) {
  const b = document.createElement('i');
  const d = i - 30;
  b.style.height = (6 + Math.exp(-d * d / 360) * (16 + 70 * Math.cos(d * 0.3) ** 2) * (1 + 0.18 * Math.sin(d * 2))) + 'px';
  b.style.animationDelay = (-i * 0.13) + 's';
  $('wave').append(b);
}

function log(text, label = 'جارفس') {
  const box = $('log');
  const item = document.createElement('div');
  item.className = 'entry';
  const cap = document.createElement('small');
  cap.textContent = label + ' · ' + new Date().toLocaleTimeString('ar-JO', { hour: '2-digit', minute: '2-digit' });
  item.append(cap, document.createTextNode(text));
  box.prepend(item);
  while (box.children.length > 40) box.lastChild.remove();
}

async function api(path, fields, ms = 15000) {
  const ctrl = new AbortController();
  const timer = setTimeout(() => ctrl.abort(), ms);
  try {
    const opts = fields !== undefined
      ? { method: 'POST', body: new URLSearchParams(fields), signal: ctrl.signal }
      : { signal: ctrl.signal };
    const r = await fetch('/api/' + path, opts);
    if (!r.ok) throw new Error('HTTP ' + r.status);
    return await r.json();
  } catch {
    return { ok: false, message: 'تعذّر الاتصال بخدمة JARVIS المحلية.' };
  } finally {
    clearTimeout(timer);
  }
}

// --- Browser SpeechSynthesis fallback (waits for voiceschanged!) ---
function detectArabicVoice() {
  if (!window.speechSynthesis) {
    state.hasArabicBrowserVoice = false;
    updateVoiceWarn();
    return null;
  }
  const voices = speechSynthesis.getVoices() || [];
  const ar = voices.find(v => (v.lang || '').toLowerCase().startsWith('ar')) || null;
  state.hasArabicBrowserVoice = Boolean(ar);
  updateVoiceWarn();
  return ar;
}

if (window.speechSynthesis) {
  detectArabicVoice();
  speechSynthesis.addEventListener('voiceschanged', detectArabicVoice);
}

function updateVoiceWarn() {
  const ttsMode = $('ttsMode').value;
  const needWarn = ttsMode !== 'off'
    && !state.hasArabicBrowserVoice
    && !(state.hasGeminiKey && (ttsMode === 'auto' || ttsMode === 'gemini'));
  $('voiceWarn').hidden = !needWarn;
}

function speakBrowser(text) {
  if (!window.speechSynthesis || $('ttsMode').value === 'off') return;
  const arVoice = detectArabicVoice();
  if (!arVoice) {
    updateVoiceWarn();
    return;
  }
  const u = new SpeechSynthesisUtterance(String(text || '').slice(0, 420));
  u.lang = arVoice.lang || 'ar-SA';
  u.voice = arVoice;
  speechSynthesis.cancel();
  speechSynthesis.speak(u);
}

// --- Tabs ---
document.querySelectorAll('.tabs button').forEach(btn => {
  btn.onclick = () => {
    document.querySelectorAll('.tabs button').forEach(b => b.classList.remove('active'));
    btn.classList.add('active');
    const target = btn.dataset.tab;
    for (const id of ['logTab', 'tasksTab', 'notesTab', 'screenTab']) {
      $(id).hidden = id !== target;
    }
  };
});

// --- UI state rendering ---
function syncProviderFields() {
  const p = $('provider').value;
  $('codexBox').hidden = p !== 'codex';
  $('geminiBox').hidden = p !== 'gemini';
  updateVoiceWarn();
}

function renderStatus(s, initForm = false) {
  if (!s || !s.provider) return;
  state.provider = s.provider;
  state.enabled = Boolean(s.enabled);
  state.listening = Boolean(s.listening);
  state.hasGeminiKey = Boolean(s.hasGeminiKey);

  $('studio').classList.toggle('live', state.listening);
  if (!state.listening) $('wave').style.transform = '';
  $('mic').setAttribute('aria-pressed', String(state.listening));
  $('micText').textContent = state.listening ? 'إيقاف الاستماع' : 'Start · ابدأ الاستماع';
  $('stateLabel').textContent = !state.enabled
    ? 'متوقف'
    : state.listening
      ? 'الميكروفون نشط'
      : 'الميكروفون مغلق';
  $('heroTitle').textContent = !state.enabled
    ? 'الأوامر متوقفة'
    : state.pendingFn
      ? 'بانتظار موافقتك'
      : state.listening
        ? 'تفضّل، سامعك'
        : 'شو بدك نعمل اليوم؟';
  $('sourceBadge').textContent = providerLabels[s.provider] || 'محلي';
  $('xpBadge').textContent = `المستوى ${s.level} · ${s.xp} XP · سلسلة ${s.streak}`;
  $('tasksCount').textContent = s.tasksCount ?? 0;
  $('notesCount').textContent = s.notesCount ?? 0;
  $('diskInfo').textContent = `كتابة القرص: ${s.diskWrites} (مجمّع: ${s.coalesced})`;
  $('engineInfo').textContent = s.whisperEngine
    ? `Whisper: ${s.whisperEngine} · ${s.whisperModel || 'نموذج مفقود'}`
    : 'Whisper غير موجود بمجلد voice';

  if (s.codex) {
    const cs = $('codexStatus');
    cs.textContent = s.codex.message || 'غير معروف';
    cs.className = 'status-pill ' + (s.codex.logged_in ? 'ok' : s.codex.checking ? '' : 'warn');
  }

  if (initForm) {
    $('provider').value = s.provider;
    $('model').value = s.model || 'gemini-3.8-flash';
    $('liveModel').value = s.liveModel || 'gemini-live-1';
    $('ttsModel').value = s.ttsModel || 'gemini-3.8-flash-lite-tts';
    $('ttsVoice').value = s.ttsVoice || 'Puck';
    $('effort').value = s.effort || 'low';
    $('sttMode').value = s.sttMode || 'auto';
    $('ttsMode').value = s.ttsMode || 'auto';
    $('controlMode').value = s.mode === 'timed_allow' ? 'timed_allow' : 'ask_first';
    $('confirmDialog').checked = Boolean(s.confirmDialog);
    $('reviewSpeech').checked = Boolean(s.reviewSpeech);
    $('echoGuard').checked = s.echoGuard !== false;
    $('autoFallback').checked = s.autoFallback !== false;
    $('liveSendScreen').checked = Boolean(s.liveSendScreen);
    $('rememberDpapi').checked = Boolean(s.rememberKeyDpapi);
    $('allowBilling').checked = Boolean(s.allowNoBilling);
    if (s.micDevice) $('devices').value = s.micDevice;
    if (s.hasGeminiKey) $('apiKey').placeholder = 'مفتاح محفوظ بالجلسة / DPAPI (اتركه فارغاً للإبقاء)';
    syncProviderFields();
  }

  renderTasks(s.tasks || []);
  renderNotes(s.notes || []);
  updateVoiceWarn();
}

function renderTasks(tasks) {
  const host = $('tasksList');
  host.replaceChildren();
  if (!tasks.length) {
    const p = document.createElement('p');
    p.style.color = 'var(--muted)';
    p.textContent = 'لا توجد مهام بعد. قل «ضيف مهمة …» أو أضفها بالأعلى.';
    host.append(p);
    return;
  }
  for (const t of tasks) {
    const row = document.createElement('div');
    row.className = 'list-item' + (t.done ? ' done' : '');
    const chk = document.createElement('input');
    chk.type = 'checkbox';
    chk.checked = Boolean(t.done);
    chk.onchange = async () => {
      const r = await api('task', { op: 'toggle', id: t.id });
      if (r.message) log(r.message, 'المهام');
    };
    const span = document.createElement('span');
    span.className = 'txt';
    span.textContent = `${t.title} (+${t.xp} XP)`;
    const del = document.createElement('button');
    del.className = 'mini ghost danger';
    del.textContent = 'حذف';
    del.onclick = async () => {
      const r = await api('task', { op: 'delete', id: t.id });
      if (r.message) log(r.message, 'المهام');
    };
    row.append(chk, span, del);
    host.append(row);
  }
}

function renderNotes(notes) {
  const host = $('notesList');
  host.replaceChildren();
  if (!notes.length) {
    const p = document.createElement('p');
    p.style.color = 'var(--muted)';
    p.textContent = 'لا توجد أفكار بعد. قل «احفظ فكرة …».';
    host.append(p);
    return;
  }
  for (const n of notes) {
    const row = document.createElement('div');
    row.className = 'list-item';
    const span = document.createElement('span');
    span.className = 'txt';
    span.textContent = n.title;
    const del = document.createElement('button');
    del.className = 'mini ghost danger';
    del.textContent = 'حذف';
    del.onclick = async () => {
      const r = await api('note', { op: 'delete', id: n.id });
      if (r.message) log(r.message, 'الأفكار');
    };
    row.append(span, del);
    host.append(row);
  }
}

function askQuestion(text, yesLabel, fn) {
  state.pendingFn = fn;
  $('askText').textContent = text;
  $('yesBtn').textContent = yesLabel || 'كمّل';
  $('question').hidden = false;
  $('heroTitle').textContent = 'بانتظار موافقتك';
}

function clearQuestion() {
  state.pendingFn = null;
  $('question').hidden = true;
}

$('yesBtn').onclick = () => {
  const fn = state.pendingFn;
  clearQuestion();
  if (fn) fn();
};
$('noBtn').onclick = () => {
  clearQuestion();
  log('أُلغي الإجراء.');
};

// --- Event bindings ---
$('provider').onchange = syncProviderFields;
$('ttsMode').onchange = updateVoiceWarn;

$('mic').onclick = async () => {
  if (state.listening) {
    await api('mic', { op: 'stop' });
  } else {
    await api('mic', { op: 'start', device: $('devices').value });
  }
};

$('testMic').onclick = async () => {
  const r = await api('mic', { op: 'test', device: $('devices').value });
  if (r.message) $('heard').textContent = r.message;
};

$('stopTts').onclick = async () => {
  if (window.speechSynthesis) speechSynthesis.cancel();
  await api('tts-stop', {});
};

$('openSpeechSettings').onclick = async () => {
  const r = await api('speech-settings', {});
  log(r.message, 'النظام');
};

$('editSpeech').onclick = () => {
  $('cmd').value = $('speechText').textContent || '';
  $('cmd').focus();
};

$('command').onsubmit = async e => {
  e.preventDefault();
  const text = $('cmd').value.trim();
  if (!text) return;
  $('cmd').value = '';
  const r = await api('command', { command: text });
  if (!r.ok) log(r.message);
};

$('saveBtn').onclick = async () => {
  $('saveBtn').disabled = true;
  const r = await api('save-settings', {
    provider: $('provider').value,
    api_key: $('apiKey').value,
    remember_key_dpapi: $('rememberDpapi').checked ? 'yes' : 'no',
    model: $('model').value,
    live_model: $('liveModel').value,
    tts_model: $('ttsModel').value,
    tts_voice: $('ttsVoice').value,
    effort: $('effort').value,
    stt_mode: $('sttMode').value,
    tts_mode: $('ttsMode').value,
    control_mode: $('controlMode').value,
    confirm_dialog: $('confirmDialog').checked ? 'yes' : 'no',
    review_speech: $('reviewSpeech').checked ? 'yes' : 'no',
    echo_guard: $('echoGuard').checked ? 'yes' : 'no',
    auto_fallback: $('autoFallback').checked ? 'yes' : 'no',
    live_send_screen: $('liveSendScreen').checked ? 'yes' : 'no',
    allow: $('allowBilling').checked ? 'yes' : 'no',
    mic_device: $('devices').value,
  }, 10000);
  $('saveBtn').disabled = false;
  log(r.message, 'الإعدادات');
  if (r.ok) {
    $('apiKey').value = '';
    if (state.retryCmd) {
      const cmd = state.retryCmd;
      state.retryCmd = '';
      askQuestion('إعادة إرسال الطلب السابق للمزوّد الجديد؟', 'أعد الإرسال', () => {
        api('command', { command: cmd });
      });
    }
  }
};

$('loginBtn').onclick = async () => {
  const r = await api('login', {}, 10000);
  log(r.message, 'Codex');
};

$('checkCodexBtn').onclick = async () => {
  const r = await api('codex-check', {}, 10000);
  log(r.message, 'Codex');
};

$('armBtn').onclick = async () => {
  $('armBtn').disabled = true;
  if (state.armed) {
    const r = await api('disarm', {});
    state.armed = false;
    state.token = '';
    $('armBtn').textContent = 'تفعيل التحكم لعشر دقائق';
    log(r.message, 'التحكم');
  } else {
    const tok = crypto.randomUUID ? crypto.randomUUID() : String(Date.now());
    const r = await api('arm', { token: tok });
    if (r.ok) {
      state.armed = true;
      state.token = r.token || tok;
      $('armBtn').textContent = 'إلغاء التحكم بالماوس والكيبورد';
    }
    log(r.message, 'التحكم');
  }
  $('armBtn').disabled = false;
};

$('halt').onclick = async () => {
  clearQuestion();
  if (window.speechSynthesis) speechSynthesis.cancel();
  state.armed = false;
  state.token = '';
  $('armBtn').textContent = 'تفعيل التحكم لعشر دقائق';
  await api('halt', {});
};

$('addTaskBtn').onclick = async () => {
  const title = $('newTask').value.trim();
  if (!title) return;
  $('newTask').value = '';
  const r = await api('task', { op: 'add', title });
  if (r.message) log(r.message, 'المهام');
};

$('addNoteBtn').onclick = async () => {
  const title = $('newNote').value.trim();
  if (!title) return;
  $('newNote').value = '';
  const r = await api('note', { op: 'add', title });
  if (r.message) log(r.message, 'الأفكار');
};

$('refreshPreview').onclick = () => {
  const img = $('previewImg');
  img.hidden = false;
  img.src = '/api/screen-preview?t=' + Date.now();
};

$('liveBtn').onclick = async () => {
  if (state.liveActive) {
    await api('live', { op: 'stop' });
  } else {
    const shareScreen = $('liveSendScreen').checked;
    const msg = shareScreen
      ? 'سيبدأ بث Gemini Live بالصوت + إطارات الشاشة المتغيّرة إلى Google (مجاني بحدود يومية). متابعة؟'
      : 'سيبدأ بث Gemini Live بالصوت المباشر فقط إلى Google (لتوفير الحصة؛ بدون إرسال الشاشة إلا عند الطلب). متابعة؟';
    if (!confirm(msg)) return;
    const r = await api('live', { op: 'start' });
    log(r.message, 'Gemini Live');
  }
};
$('liveQuickBtn').onclick = () => $('liveBtn').click();

$('listLabelsBtn').onclick = async () => {
  const r = await api('browser', { op: 'list' }, 32000);
  const host = $('labels');
  host.replaceChildren();
  if (!r.ok) return log(r.message, 'المتصفح');
  try {
    const parsed = JSON.parse(r.message);
    if (parsed.error) return log(parsed.error, 'المتصفح');
    for (const [ref, name] of parsed.items || []) {
      const p = document.createElement('p');
      p.textContent = `${ref} — ${name}`;
      host.append(p);
    }
    if (!parsed.items?.length) log('لا توجد عناصر ظاهرة مرقّمة.', 'المتصفح');
  } catch {
    log('تعذّر قراءة رد إضافة المتصفح.', 'المتصفح');
  }
};

$('flushBtn').onclick = async () => log((await api('flush', {})).message, 'الحفظ');
$('cleanTempBtn').onclick = async () => log((await api('clean-temp', {})).message, 'النظام');
$('sortDesktopBtn').onclick = async () => log((await api('organize-desktop', {})).message, 'سطح المكتب');
$('sysInfoBtn').onclick = async () => log((await api('system-info', {})).message, 'النظام');

// --- Load devices & connect SSE stream (zero polling!) ---
async function loadDevices() {
  const r = await api('devices');
  if (r.ok && Array.isArray(r.devices)) {
    const sel = $('devices');
    for (const [id, name] of r.devices) {
      sel.add(new Option(name, id));
    }
  }
}

let initialized = false;
function connectEvents() {
  const es = new EventSource('/api/events');
  es.onopen = () => {
    $('connBadge').textContent = 'متصل';
    $('connBadge').className = 'status-pill ok';
  };
  es.onerror = () => {
    $('connBadge').textContent = 'جارٍ إعادة الاتصال…';
    $('connBadge').className = 'status-pill warn';
  };
  es.addEventListener('status', e => {
    const data = JSON.parse(e.data);
    renderStatus(data, !initialized);
    initialized = true;
  });
  es.addEventListener('log', e => {
    const d = JSON.parse(e.data);
    log(d.text, d.label || 'جارفس');
  });
  es.addEventListener('progress', e => {
    const d = JSON.parse(e.data);
    $('heard').textContent = d.text;
  });
  es.addEventListener('speech', e => {
    const d = JSON.parse(e.data);
    if (d.kind === 'level') {
      const lvl = Math.min(1, 0.16 + Math.sqrt(Number(d.value || 0) / 5200));
      $('wave').style.transform = `scaleY(${lvl.toFixed(2)})`;
      return;
    }
    if (d.kind === 'ready') {
      state.listening = true;
      $('studio').classList.add('live');
      $('micText').textContent = 'إيقاف الاستماع';
      $('stateLabel').textContent = 'الميكروفون نشط';
    }
    if (d.kind === 'stopped' || d.kind === 'fault') {
      state.listening = false;
      $('studio').classList.remove('live');
      $('wave').style.transform = '';
      $('micText').textContent = 'Start · ابدأ الاستماع';
      $('stateLabel').textContent = 'الميكروفون مغلق';
      if (d.kind === 'fault') log(d.value, 'الصوت');
    }
    if (d.kind === 'sample') {
      state.listening = false;
      $('studio').classList.remove('live');
      $('wave').style.transform = '';
      $('micText').textContent = 'Start · ابدأ الاستماع';
      $('stateLabel').textContent = 'الميكروفون مغلق';
      $('reviewBox').hidden = false;
      $('speechText').textContent = d.value;
      $('heard').textContent = 'اكتمل اختبار المايك.';
      log(d.value, 'نتيجة اختبار المايك');
      return;
    }
    if (d.kind === 'text') {
      $('reviewBox').hidden = false;
      $('speechText').textContent = d.value;
    }
    $('heard').textContent = d.value;
  });
  es.addEventListener('review', e => {
    const d = JSON.parse(e.data);
    $('reviewBox').hidden = false;
    $('speechText').textContent = d.text;
    $('cmd').value = d.text;
    $('cmd').focus();
    $('heard').textContent = 'راجع النص ثم اضغط إرسال.';
  });
  es.addEventListener('speak_browser', e => {
    const d = JSON.parse(e.data);
    speakBrowser(d.text);
  });
  es.addEventListener('armed', e => {
    const d = JSON.parse(e.data);
    state.armed = Boolean(d.armed);
    if (!state.armed) state.token = '';
    $('armBtn').textContent = state.armed ? 'إلغاء التحكم بالماوس والكيبورد' : 'تفعيل التحكم لعشر دقائق';
  });
  es.addEventListener('live', e => {
    const d = JSON.parse(e.data);
    state.liveActive = Boolean(d.active);
    state.liveReady = Boolean(d.ready);
    $('liveBtn').textContent = state.liveActive ? 'إيقاف بث Gemini Live' : 'بدء بث Gemini Live';
    $('liveQuickBtn').textContent = state.liveActive ? 'إيقاف Live' : 'محادثة حية (Live)';
    const ls = $('liveState');
    ls.textContent = state.liveReady ? 'نشط بالصوت والصورة' : state.liveActive ? 'جارٍ الاتصال…' : 'غير متصل';
    ls.className = 'status-pill ' + (state.liveReady ? 'ok' : state.liveActive ? 'warn' : '');
  });
  es.addEventListener('point_proposal', e => {
    const d = JSON.parse(e.data);
    askQuestion(`هل أحرّك المؤشر إلى النقطة المقترحة (${d.x}, ${d.y}) على الشاشة الرئيسية؟`, 'حرّك', async () => {
      const r = await api('point-confirm', { ok: 'yes', token: state.token });
      log(r.message, 'الشاشة');
    });
  });
  es.addEventListener('moved_prompt', e => {
    const d = JSON.parse(e.data);
    askQuestion(d.message || 'لاحظت حركة الماوس بيدك. هل تريد المتابعة؟', 'كمّل', async () => {
      const r = await api('input', { token: state.token, action: JSON.stringify(d.action) });
      log(r.message, 'التحكم');
    });
  });
  es.addEventListener('confirm_voice', e => {
    const d = JSON.parse(e.data);
    if (!state.pendingFn) return;
    if (d.yes) $('yesBtn').click();
    else $('noBtn').click();
  });
  es.addEventListener('quota', e => {
    const d = JSON.parse(e.data);
    const alt = d.from === 'codex' ? 'gemini' : 'codex';
    state.retryCmd = d.cmd || '';
    askQuestion(`بلغت حدّ الاستخدام. هل تريد التبديل إلى ${providerLabels[alt]}؟`, 'تبديل', () => {
      $('provider').value = alt;
      syncProviderFields();
      $('provider').focus();
    });
  });
}

loadDevices().then(connectEvents);
