use crate::state::AppState;
use crossbeam_channel::{bounded, Receiver, Sender};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

pub const CAPTURE_SAMPLE_RATE: u32 = 16_000;
const CHUNK_MS: u32 = 100;
const CHUNK_SAMPLES: usize = (CAPTURE_SAMPLE_RATE * CHUNK_MS / 1000) as usize; // 1600
const CHUNK_BYTES: usize = CHUNK_SAMPLES * 2; // 3200 bytes
const RING_BUFFERS: usize = 4;

/// Enumerate Windows microphone input devices: (device_id_str, display_name).
#[cfg(windows)]
pub fn list_input_devices() -> Vec<(String, String)> {
    use windows_sys::Win32::Media::Audio::{waveInGetDevCapsW, waveInGetNumDevs, WAVEINCAPSW};
    let mut out = Vec::new();
    let count = unsafe { waveInGetNumDevs() };
    for id in 0..count {
        let mut caps: WAVEINCAPSW = unsafe { std::mem::zeroed() };
        let rc = unsafe {
            waveInGetDevCapsW(id as usize, &mut caps, std::mem::size_of::<WAVEINCAPSW>() as u32)
        };
        if rc == 0 {
            let device_name = caps.szPname;
            let len = device_name.iter().position(|&c| c == 0).unwrap_or(device_name.len());
            let name = String::from_utf16_lossy(&device_name[..len]).trim().to_string();
            if !name.is_empty() {
                out.push((id.to_string(), name));
            }
        }
    }
    out
}

#[cfg(not(windows))]
pub fn list_input_devices() -> Vec<(String, String)> {
    Vec::new()
}

/// Encode mono 16-bit PCM samples as a standard RIFF WAV byte buffer in memory.
pub fn encode_wav_pcm16(samples: &[i16], sample_rate: u32) -> Vec<u8> {
    let data_bytes = (samples.len() * 2) as u32;
    let file_size = 36 + data_bytes;
    let byte_rate = sample_rate * 2;
    let mut buf = Vec::with_capacity(44 + data_bytes as usize);
    buf.extend_from_slice(b"RIFF");
    buf.extend_from_slice(&file_size.to_le_bytes());
    buf.extend_from_slice(b"WAVE");
    buf.extend_from_slice(b"fmt ");
    buf.extend_from_slice(&16u32.to_le_bytes()); // PCM chunk size
    buf.extend_from_slice(&1u16.to_le_bytes()); // PCM format
    buf.extend_from_slice(&1u16.to_le_bytes()); // mono
    buf.extend_from_slice(&sample_rate.to_le_bytes());
    buf.extend_from_slice(&byte_rate.to_le_bytes());
    buf.extend_from_slice(&2u16.to_le_bytes()); // block align
    buf.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    buf.extend_from_slice(b"data");
    buf.extend_from_slice(&data_bytes.to_le_bytes());
    for &s in samples {
        buf.extend_from_slice(&s.to_le_bytes());
    }
    buf
}

/// Extract sample rate and raw PCM16 mono bytes from WAV or raw PCM MIME payload.
pub fn parse_audio_payload(mime_type: &str, data: &[u8]) -> (u32, Vec<u8>) {
    let lower = mime_type.to_ascii_lowercase();
    let parsed_rate = lower
        .split(';')
        .find_map(|p| {
            let p = p.trim();
            p.strip_prefix("rate=").and_then(|v| v.parse::<u32>().ok())
        })
        .filter(|&r| (8000..=48000).contains(&r))
        .unwrap_or(24_000);

    // If payload is a RIFF/WAVE container, parse fmt + data chunks cleanly.
    if data.len() > 44 && &data[0..4] == b"RIFF" && &data[8..12] == b"WAVE" {
        let mut pos = 12usize;
        let mut rate = parsed_rate;
        while pos + 8 <= data.len() {
            let id = &data[pos..pos + 4];
            let sz = u32::from_le_bytes([data[pos + 4], data[pos + 5], data[pos + 6], data[pos + 7]])
                as usize;
            pos += 8;
            if id == b"fmt " && sz >= 16 && pos + 16 <= data.len() {
                let r = u32::from_le_bytes([
                    data[pos + 4],
                    data[pos + 5],
                    data[pos + 6],
                    data[pos + 7],
                ]);
                if (8000..=48000).contains(&r) {
                    rate = r;
                }
            } else if id == b"data" {
                let end = (pos + sz).min(data.len());
                return (rate, data[pos..end].to_vec());
            }
            pos = pos.saturating_add(sz);
            if sz % 2 == 1 {
                pos = pos.saturating_add(1);
            }
        }
    }
    (parsed_rate, data.to_vec())
}

fn rms_i16(samples: &[i16]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum: f64 = samples.iter().map(|&s| (s as f64) * (s as f64)).sum();
    (sum / samples.len() as f64).sqrt() as f32
}

/// Trim leading and trailing silence from a captured speech segment, leaving ~150ms padding.
fn trim_silence(samples: &[i16], threshold: f32) -> Vec<i16> {
    let win = 320usize; // 20ms at 16kHz
    let pad = 2400usize; // 150ms
    if samples.len() <= win * 2 {
        return samples.to_vec();
    }
    let mut start = None;
    let mut end = 0usize;
    let mut idx = 0usize;
    while idx + win <= samples.len() {
        if rms_i16(&samples[idx..idx + win]) >= threshold {
            if start.is_none() {
                start = Some(idx);
            }
            end = idx + win;
        }
        idx += win;
    }
    let Some(s) = start else {
        return Vec::new();
    };
    let s2 = s.saturating_sub(pad);
    let e2 = (end + pad).min(samples.len());
    samples[s2..e2].to_vec()
}

/// Global PCM16 waveOut player so Gemini Live & Gemini TTS speak directly with zero Chromium overhead.
enum PlayCmd {
    Chunk { rate: u32, pcm: Vec<u8>, state: Arc<AppState> },
    Stop,
}

struct AudioPlayer {
    tx: Sender<PlayCmd>,
    stop_flag: Arc<AtomicBool>,
}

static PLAYER: OnceLock<AudioPlayer> = OnceLock::new();

fn player() -> &'static AudioPlayer {
    PLAYER.get_or_init(|| {
        let (tx, rx): (Sender<PlayCmd>, Receiver<PlayCmd>) = bounded(96);
        let stop_flag = Arc::new(AtomicBool::new(false));
        let sf = stop_flag.clone();
        thread::spawn(move || playback_worker(rx, sf));
        AudioPlayer { tx, stop_flag }
    })
}

pub fn play_pcm_chunk(rate: u32, pcm: Vec<u8>, state: Arc<AppState>) {
    if pcm.len() < 2 {
        return;
    }
    let p = player();
    p.stop_flag.store(false, Ordering::SeqCst);
    let _ = p.tx.try_send(PlayCmd::Chunk { rate, pcm, state });
}

pub fn stop_playback() {
    let p = player();
    p.stop_flag.store(true, Ordering::SeqCst);
    let _ = p.tx.try_send(PlayCmd::Stop);
}

#[cfg(windows)]
fn playback_worker(rx: Receiver<PlayCmd>, stop_flag: Arc<AtomicBool>) {
    use std::ptr;
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::Media::Audio::{
        waveOutClose, waveOutOpen, waveOutPrepareHeader, waveOutReset, waveOutUnprepareHeader,
        waveOutWrite, CALLBACK_EVENT, HWAVEOUT, WAVEFORMATEX, WAVEHDR, WAVE_FORMAT_PCM,
        WAVE_MAPPER, WHDR_DONE,
    };
    use windows_sys::Win32::System::Threading::{CreateEventW, ResetEvent, WaitForSingleObject};

    let event = unsafe { CreateEventW(ptr::null(), 0, 0, ptr::null()) };
    let mut handle: HWAVEOUT = ptr::null_mut();
    let mut current_rate: u32 = 0;
    let mut active_state: Option<Arc<AppState>> = None;
    let mut inflight: Vec<(Box<Vec<u8>>, Box<WAVEHDR>)> = Vec::new();

    let reap_done = |h: HWAVEOUT, q: &mut Vec<(Box<Vec<u8>>, Box<WAVEHDR>)>| {
        if h.is_null() {
            q.clear();
            return;
        }
        let mut i = 0;
        while i < q.len() {
            if (q[i].1.dwFlags & WHDR_DONE) != 0 {
                let (_, mut hdr) = q.remove(i);
                unsafe {
                    waveOutUnprepareHeader(
                        h,
                        hdr.as_mut(),
                        std::mem::size_of::<WAVEHDR>() as u32,
                    );
                }
            } else {
                i += 1;
            }
        }
    };

    let close_dev = |h: &mut HWAVEOUT, q: &mut Vec<(Box<Vec<u8>>, Box<WAVEHDR>)>| {
        if !h.is_null() {
            unsafe {
                waveOutReset(*h);
            }
            for (_, mut hdr) in q.drain(..) {
                unsafe {
                    waveOutUnprepareHeader(
                        *h,
                        hdr.as_mut(),
                        std::mem::size_of::<WAVEHDR>() as u32,
                    );
                }
            }
            unsafe {
                waveOutClose(*h);
            }
            *h = ptr::null_mut();
        } else {
            q.clear();
        }
    };

    loop {
        reap_done(handle, &mut inflight);
        if inflight.is_empty() {
            if let Some(st) = active_state.take() {
                st.speaking.store(false, Ordering::SeqCst);
                if st.listening.load(Ordering::SeqCst) {
                    st.set_pill(crate::state::PillState::Listening);
                } else {
                    st.set_pill(crate::state::PillState::Hidden);
                }
            }
        }
        let timeout = if inflight.is_empty() {
            Duration::from_secs(30)
        } else {
            Duration::from_millis(60)
        };
        match rx.recv_timeout(timeout) {
            Ok(PlayCmd::Stop) => {
                // Drain queued chunks too
                while let Ok(cmd) = rx.try_recv() {
                    if let PlayCmd::Chunk { state, .. } = cmd {
                        state.speaking.store(false, Ordering::SeqCst);
                    }
                }
                close_dev(&mut handle, &mut inflight);
                current_rate = 0;
                if let Some(st) = active_state.take() {
                    st.speaking.store(false, Ordering::SeqCst);
                }
            }
            Ok(PlayCmd::Chunk { rate, pcm, state }) => {
                if stop_flag.load(Ordering::SeqCst) {
                    continue;
                }
                if handle.is_null() || current_rate != rate {
                    close_dev(&mut handle, &mut inflight);
                    let fmt = WAVEFORMATEX {
                        wFormatTag: WAVE_FORMAT_PCM as u16,
                        nChannels: 1,
                        nSamplesPerSec: rate,
                        nAvgBytesPerSec: rate * 2,
                        nBlockAlign: 2,
                        wBitsPerSample: 16,
                        cbSize: 0,
                    };
                    let mut h: HWAVEOUT = ptr::null_mut();
                    let rc = unsafe {
                        waveOutOpen(
                            &mut h,
                            WAVE_MAPPER,
                            &fmt,
                            event as usize,
                            0,
                            CALLBACK_EVENT,
                        )
                    };
                    if rc != 0 || h.is_null() {
                        state.events.emit_log("الصوت", "تعذّر فتح جهاز إخراج الصوت في ويندوز.");
                        continue;
                    }
                    handle = h;
                    current_rate = rate;
                }
                // Keep queued buffer count bounded so latency stays crisp.
                while inflight.len() >= 18 {
                    unsafe {
                        WaitForSingleObject(event, 40);
                    }
                    reap_done(handle, &mut inflight);
                    if stop_flag.load(Ordering::SeqCst) {
                        break;
                    }
                }
                if stop_flag.load(Ordering::SeqCst) {
                    continue;
                }
                let mut data = Box::new(pcm);
                let mut hdr = Box::new(unsafe { std::mem::zeroed::<WAVEHDR>() });
                hdr.lpData = data.as_mut_ptr();
                hdr.dwBufferLength = (data.len() & !1) as u32;
                let rc = unsafe {
                    waveOutPrepareHeader(
                        handle,
                        hdr.as_mut(),
                        std::mem::size_of::<WAVEHDR>() as u32,
                    )
                };
                if rc == 0 {
                    unsafe {
                        ResetEvent(event);
                    }
                    let rc2 = unsafe {
                        waveOutWrite(
                            handle,
                            hdr.as_mut(),
                            std::mem::size_of::<WAVEHDR>() as u32,
                        )
                    };
                    if rc2 == 0 {
                        state.speaking.store(true, Ordering::SeqCst);
                        state.set_pill(crate::state::PillState::Speaking);
                        active_state = Some(state);
                        inflight.push((data, hdr));
                    } else {
                        unsafe {
                            waveOutUnprepareHeader(
                                handle,
                                hdr.as_mut(),
                                std::mem::size_of::<WAVEHDR>() as u32,
                            );
                        }
                    }
                }
            }
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                if inflight.is_empty() && !handle.is_null() {
                    close_dev(&mut handle, &mut inflight);
                    current_rate = 0;
                }
            }
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
        }
    }
    close_dev(&mut handle, &mut inflight);
    if !event.is_null() {
        unsafe {
            CloseHandle(event);
        }
    }
}

#[cfg(not(windows))]
fn playback_worker(rx: Receiver<PlayCmd>, _stop_flag: Arc<AtomicBool>) {
    while rx.recv().is_ok() {}
}

/// Manages the active microphone capture session (supports offline VAD + real-time Live PCM streaming!).
pub struct MicManager {
    stop_flag: Arc<AtomicBool>,
    running: Mutex<bool>,
    live_tx: Arc<Mutex<Option<Sender<Vec<u8>>>>>,
}

impl MicManager {
    pub fn new() -> Self {
        Self {
            stop_flag: Arc::new(AtomicBool::new(true)),
            running: Mutex::new(false),
            live_tx: Arc::new(Mutex::new(None)),
        }
    }

    pub fn set_live_sink(&self, sink: Option<Sender<Vec<u8>>>) {
        if let Ok(mut g) = self.live_tx.lock() {
            *g = sink;
        }
    }

    pub fn is_running(&self) -> bool {
        self.running.lock().map(|r| *r).unwrap_or(false)
    }

    pub fn stop(&self, state: &Arc<AppState>) {
        self.stop_flag.store(true, Ordering::SeqCst);
        if let Ok(mut r) = self.running.lock() {
            *r = false;
        }
        state.listening.store(false, Ordering::SeqCst);
        state.events.emit_speech("stopped", "الميكروفون مغلق");
        state.set_pill(crate::state::PillState::Hidden);
    }

    pub fn start<F>(
        self: &Arc<Self>,
        state: Arc<AppState>,
        device_id: String,
        test_mode: bool,
        on_utterance: F,
    ) where
        F: Fn(Vec<i16>, bool) + Send + Sync + 'static,
    {
        if !state.enabled.load(Ordering::SeqCst) {
            state.events.emit_speech("fault", "اضغط تطبيق الإعدادات لاستئناف الأوامر.");
            return;
        }
        // Stop any existing loop first cleanly.
        self.stop_flag.store(true, Ordering::SeqCst);
        thread::sleep(Duration::from_millis(60));
        self.stop_flag.store(false, Ordering::SeqCst);
        if let Ok(mut r) = self.running.lock() {
            *r = true;
        }
        let sf = self.stop_flag.clone();
        let mgr = self.clone();
        let cb = Arc::new(on_utterance);
        thread::spawn(move || {
            run_capture_loop(state, mgr, sf, device_id, test_mode, cb);
        });
    }
}

#[cfg(windows)]
fn run_capture_loop(
    state: Arc<AppState>,
    mgr: Arc<MicManager>,
    stop_flag: Arc<AtomicBool>,
    device_id: String,
    test_mode: bool,
    on_utterance: Arc<dyn Fn(Vec<i16>, bool) + Send + Sync>,
) {
    use std::ptr;
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::Media::Audio::{
        waveInAddBuffer, waveInClose, waveInOpen, waveInPrepareHeader, waveInReset, waveInStart,
        waveInStop, waveInUnprepareHeader, CALLBACK_EVENT, HWAVEIN, WAVEFORMATEX, WAVEHDR,
        WAVE_FORMAT_PCM, WAVE_MAPPER, WHDR_DONE,
    };
    use windows_sys::Win32::System::Threading::{CreateEventW, ResetEvent, WaitForSingleObject};

    let dev = device_id.trim().parse::<u32>().unwrap_or(WAVE_MAPPER);
    let event = unsafe { CreateEventW(ptr::null(), 0, 0, ptr::null()) };
    if event.is_null() {
        state.events.emit_speech("fault", "تعذّر تهيئة حدث الصوت في ويندوز.");
        return;
    }

    let fmt = WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_PCM as u16,
        nChannels: 1,
        nSamplesPerSec: CAPTURE_SAMPLE_RATE,
        nAvgBytesPerSec: CAPTURE_SAMPLE_RATE * 2,
        nBlockAlign: 2,
        wBitsPerSample: 16,
        cbSize: 0,
    };

    let mut h_in: HWAVEIN = ptr::null_mut();
    let rc = unsafe { waveInOpen(&mut h_in, dev, &fmt, event as usize, 0, CALLBACK_EVENT) };
    if rc != 0 || h_in.is_null() {
        unsafe { CloseHandle(event) };
        if let Ok(mut r) = mgr.running.lock() {
            *r = false;
        }
        state.listening.store(false, Ordering::SeqCst);
        state.events.emit_speech(
            "fault",
            "تعذّر فتح المايك. فعّل إذن الميكروفون لتطبيقات سطح المكتب وحدّد جهاز الإدخال الصحيح.",
        );
        return;
    }

    let mut buffers: Vec<(Box<Vec<u8>>, Box<WAVEHDR>)> = (0..RING_BUFFERS)
        .map(|_| {
            let mut data = Box::new(vec![0u8; CHUNK_BYTES]);
            let mut hdr = Box::new(unsafe { std::mem::zeroed::<WAVEHDR>() });
            hdr.lpData = data.as_mut_ptr();
            hdr.dwBufferLength = CHUNK_BYTES as u32;
            (data, hdr)
        })
        .collect();

    for (_, hdr) in buffers.iter_mut() {
        unsafe {
            waveInPrepareHeader(h_in, hdr.as_mut(), std::mem::size_of::<WAVEHDR>() as u32);
            waveInAddBuffer(h_in, hdr.as_mut(), std::mem::size_of::<WAVEHDR>() as u32);
        }
    }

    if unsafe { waveInStart(h_in) } != 0 {
        for (_, hdr) in buffers.iter_mut() {
            unsafe {
                waveInUnprepareHeader(h_in, hdr.as_mut(), std::mem::size_of::<WAVEHDR>() as u32);
            }
        }
        unsafe {
            waveInClose(h_in);
            CloseHandle(event);
        }
        if let Ok(mut r) = mgr.running.lock() {
            *r = false;
        }
        state.listening.store(false, Ordering::SeqCst);
        state.events.emit_speech("fault", "تعذّر بدء تسجيل الصوت. تحقّق من الميكروفون.");
        return;
    }

    state.listening.store(true, Ordering::SeqCst);
    state.set_pill(crate::state::PillState::Listening);
    state.events.emit_speech(
        "ready",
        if test_mode {
            "احكِ الآن لمدة ٥ ثوانٍ (اختبار فقط، لن يُنفّذ شيء)."
        } else {
            "المايك شغّال. احكي طلبك."
        },
    );

    let mut noise_floor: f32 = 160.0;
    let mut calibrated_chunks = 0u32;
    let mut utterance: Vec<i16> = Vec::new();
    let mut pre_roll: Vec<i16> = Vec::new();
    let mut speaking_now = false;
    let mut silence_ms = 0u32;
    let mut last_signal = Instant::now();
    let mut warned_no_signal = false;
    let test_start = Instant::now();
    let mut last_level_emit = Instant::now();
    let mut test_samples: Vec<i16> = Vec::new();
    let mut idx = 0usize;

    while !stop_flag.load(Ordering::SeqCst)
        && state.enabled.load(Ordering::SeqCst)
        && !state.shutdown.load(Ordering::SeqCst)
    {
        if test_mode && test_start.elapsed() >= Duration::from_secs(5) {
            break;
        }
        unsafe {
            WaitForSingleObject(event, 120);
            ResetEvent(event);
        }
        if stop_flag.load(Ordering::SeqCst) {
            break;
        }

        // Process buffers in ring order whenever WHDR_DONE is set
        let mut progressed = false;
        for _ in 0..RING_BUFFERS {
            let cur = idx;
            let done = (buffers[cur].1.dwFlags & WHDR_DONE) != 0;
            if !done {
                break;
            }
            progressed = true;
            let recorded = buffers[cur].1.dwBytesRecorded as usize;
            let mut samples = Vec::with_capacity(recorded / 2);
            // Copy the captured bytes before returning the buffer to the audio driver.
            let bytes = buffers[cur].0[..recorded.min(CHUNK_BYTES)].to_vec();
            for pair in bytes.chunks_exact(2) {
                samples.push(i16::from_le_bytes([pair[0], pair[1]]));
            }
            // Re-queue buffer immediately so capture never gaps!
            buffers[cur].1.dwBytesRecorded = 0;
            buffers[cur].1.dwFlags &= !WHDR_DONE;
            unsafe {
                waveInAddBuffer(
                    h_in,
                    buffers[cur].1.as_mut(),
                    std::mem::size_of::<WAVEHDR>() as u32,
                );
            }
            idx = (idx + 1) % RING_BUFFERS;

            if samples.is_empty() {
                continue;
            }

            let level = rms_i16(&samples);
            if last_level_emit.elapsed() >= Duration::from_millis(80) {
                last_level_emit = Instant::now();
                state
                    .events
                    .emit_speech("level", &format!("{:.0}", level.min(20000.0)));
            }

            if level > 120.0 {
                last_signal = Instant::now();
                warned_no_signal = false;
            }

            if test_mode {
                test_samples.extend_from_slice(&samples);
                continue;
            }

            // Echo guard: ignore speaker playback to avoid self-trigger loops.
            let echo_guard = state.settings.lock().map(|s| s.echo_guard).unwrap_or(true);
            if echo_guard && state.speaking.load(Ordering::SeqCst) {
                utterance.clear();
                speaking_now = false;
                silence_ms = 0;
                continue;
            }

            // Real-time Gemini Live duplex mode: stream raw 16kHz PCM directly as user speaks!
            let live_forwarded = if let Ok(g) = mgr.live_tx.lock() {
                if let Some(ref sink) = *g {
                    let _ = sink.try_send(bytes);
                    true
                } else {
                    false
                }
            } else {
                false
            };
            if live_forwarded {
                utterance.clear();
                speaking_now = false;
                silence_ms = 0;
                continue;
            }

            if calibrated_chunks < 4 {
                calibrated_chunks += 1;
                noise_floor = (noise_floor * 0.6 + level * 0.4).clamp(60.0, 900.0);
                continue;
            }

            let start_thresh = (noise_floor * 2.8).max(320.0);
            let keep_thresh = (noise_floor * 2.0).max(220.0);

            if !speaking_now {
                // Keep 300ms pre-roll so the first syllable is never clipped!
                pre_roll.extend_from_slice(&samples);
                if pre_roll.len() > 4800 {
                    let drop_n = pre_roll.len() - 4800;
                    pre_roll.drain(0..drop_n);
                }
                if level >= start_thresh {
                    speaking_now = true;
                    silence_ms = 0;
                    utterance.clear();
                    utterance.extend_from_slice(&pre_roll);
                    pre_roll.clear();
                } else {
                    // Gently adapt ambient noise floor
                    noise_floor = (noise_floor * 0.96 + level * 0.04).clamp(60.0, 900.0);
                }
            } else {
                utterance.extend_from_slice(&samples);
                if level < keep_thresh {
                    silence_ms += CHUNK_MS;
                } else {
                    silence_ms = 0;
                }
                // Snappy 550ms trailing silence for near-real-time clause execution (12s max)
                if silence_ms >= 550 || utterance.len() >= (CAPTURE_SAMPLE_RATE as usize * 12) {
                    let trimmed = trim_silence(&utterance, keep_thresh * 0.75);
                    utterance.clear();
                    speaking_now = false;
                    silence_ms = 0;
                    if trimmed.len() >= (CAPTURE_SAMPLE_RATE as usize / 4) {
                        let cb = on_utterance.clone();
                        thread::spawn(move || cb(trimmed, false));
                    }
                }
            }
        }

        if !progressed
            && !test_mode
            && !warned_no_signal
            && last_signal.elapsed() >= Duration::from_secs(12)
        {
            warned_no_signal = true;
            state.events.emit_speech(
                "hint",
                "لا تصل إشارة صوتية واضحة. افحص زر الكتم ومستوى الميكروفون في ويندوز.",
            );
        }
    }

    unsafe {
        waveInStop(h_in);
        waveInReset(h_in);
    }
    for (_, hdr) in buffers.iter_mut() {
        unsafe {
            waveInUnprepareHeader(h_in, hdr.as_mut(), std::mem::size_of::<WAVEHDR>() as u32);
        }
    }
    unsafe {
        waveInClose(h_in);
        CloseHandle(event);
    }

    if let Ok(mut r) = mgr.running.lock() {
        *r = false;
    }
    state.listening.store(false, Ordering::SeqCst);

    if test_mode && !stop_flag.load(Ordering::SeqCst) {
        let peak = rms_i16(&test_samples);
        if test_samples.is_empty() || peak < 60.0 {
            state.events.emit_speech(
                "sample",
                "لم يصل صوت كافٍ أثناء الاختبار. اختر ميكروفوناً آخر وتأكد من عدم كتمه.",
            );
        } else {
            state
                .events
                .emit_speech("captured", "اكتمل التسجيل. جارٍ التعرّف محلياً…");
            let trimmed = trim_silence(&test_samples, 120.0);
            let final_samples = if trimmed.len() > 2400 {
                trimmed
            } else {
                test_samples
            };
            on_utterance(final_samples, true);
        }
    } else if !state.speaking.load(Ordering::SeqCst) {
        state.set_pill(crate::state::PillState::Hidden);
    }
}

#[cfg(not(windows))]
fn run_capture_loop(
    state: Arc<AppState>,
    mgr: Arc<MicManager>,
    _stop_flag: Arc<AtomicBool>,
    _device_id: String,
    _test_mode: bool,
    _on_utterance: Arc<dyn Fn(Vec<i16>, bool) + Send + Sync>,
) {
    if let Ok(mut r) = mgr.running.lock() {
        *r = false;
    }
    state.events.emit_speech("fault", "التقاط الميكروفون متاح على ويندوز فقط.");
}
