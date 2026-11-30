use crate::http::get_bytes;
use crate::paths::{get_zablind_dir, to_wide};
use std::collections::VecDeque;
use std::fs;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use windows::core::{BSTR, GUID, PCSTR, PCWSTR, VARIANT};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Media::Multimedia::mciSendStringW;
use windows::Win32::System::Com::{
    CLSIDFromProgID, CoCreateInstance, CoInitializeEx, CoUninitialize, IDispatch, CLSCTX_ALL,
    COINIT_APARTMENTTHREADED, DISPATCH_METHOD, DISPPARAMS,
};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Variant::VariantClear;

const NVDA_DLL_BYTES: &[u8] = include_bytes!("../../assets/nvdaControllerClient64.dll");

struct NvdaApi {
    _hmod: usize,
    test_if_running: unsafe extern "system" fn() -> u32,
    speak_text: unsafe extern "system" fn(PCWSTR) -> u32,
    cancel_speech: unsafe extern "system" fn() -> u32,
}

static NVDA_API: OnceLock<Option<NvdaApi>> = OnceLock::new();

fn get_nvda_api() -> Option<&'static NvdaApi> {
    NVDA_API
        .get_or_init(|| unsafe {
            let dll_path = get_zablind_dir().join("nvdaControllerClient64.dll");
            let need_write = match fs::metadata(&dll_path) {
                Ok(m) => m.len() != NVDA_DLL_BYTES.len() as u64,
                Err(_) => true,
            };
            if need_write {
                let _ = fs::write(&dll_path, NVDA_DLL_BYTES);
            }
            let wide = to_wide(&dll_path.to_string_lossy());
            let Ok(hmod): Result<HMODULE, _> = LoadLibraryW(PCWSTR(wide.as_ptr())) else {
                return None;
            };
            let p_test = GetProcAddress(hmod, PCSTR(b"nvdaController_testIfRunning\0".as_ptr()))?;
            let p_speak = GetProcAddress(hmod, PCSTR(b"nvdaController_speakText\0".as_ptr()))?;
            let p_cancel = GetProcAddress(hmod, PCSTR(b"nvdaController_cancelSpeech\0".as_ptr()))?;
            Some(NvdaApi {
                _hmod: hmod.0 as usize,
                test_if_running: std::mem::transmute(p_test),
                speak_text: std::mem::transmute(p_speak),
                cancel_speech: std::mem::transmute(p_cancel),
            })
        })
        .as_ref()
}

pub fn silence_nvda() {
    if let Some(api) = get_nvda_api() {
        unsafe {
            if (api.test_if_running)() == 0 {
                let _ = (api.cancel_speech)();
            }
        }
    }
}

pub fn is_nvda_running() -> bool {
    if let Some(api) = get_nvda_api() {
        unsafe { return (api.test_if_running)() == 0 };
    }
    false
}

fn speak_nvda(text: &str, interrupt: bool) -> bool {
    let Some(api) = get_nvda_api() else {
        return false;
    };
    unsafe {
        if (api.test_if_running)() != 0 {
            return false;
        }
        if interrupt {
            let _ = (api.cancel_speech)();
        }
        let w = to_wide(text);
        (api.speak_text)(PCWSTR(w.as_ptr())) == 0
    }
}

unsafe fn create_dispatch(prog_id: &str) -> Option<IDispatch> {
    let w = to_wide(prog_id);
    let clsid = CLSIDFromProgID(PCWSTR(w.as_ptr())).ok()?;
    CoCreateInstance(&clsid, None, CLSCTX_ALL).ok()
}

unsafe fn invoke_dispatch(disp: &IDispatch, method: &str, args_rev: &mut [VARIANT]) -> bool {
    let w = to_wide(method);
    let mut name_ptr = PCWSTR(w.as_ptr());
    let mut dispid: i32 = 0;
    if disp
        .GetIDsOfNames(&GUID::zeroed(), &mut name_ptr, 1, 0x0400, &mut dispid)
        .is_err()
    {
        return false;
    }
    let mut params = DISPPARAMS {
        rgvarg: if args_rev.is_empty() {
            std::ptr::null_mut()
        } else {
            args_rev.as_mut_ptr()
        },
        rgdispidNamedArgs: std::ptr::null_mut(),
        cArgs: args_rev.len() as u32,
        cNamedArgs: 0,
    };
    disp.Invoke(
        dispid,
        &GUID::zeroed(),
        0x0400,
        DISPATCH_METHOD,
        &mut params,
        None,
        None,
        None,
    )
    .is_ok()
}

fn make_bstr_variant(s: &str) -> VARIANT {
    VARIANT::from(BSTR::from(s))
}

fn make_bool_variant(b: bool) -> VARIANT {
    VARIANT::from(b)
}

fn make_i32_variant(v: i32) -> VARIANT {
    VARIANT::from(v)
}

fn speak_jaws(text: &str, interrupt: bool) -> bool {
    unsafe {
        let disp = match create_dispatch("FreedomSci.JawsApi")
            .or_else(|| create_dispatch("JFWApi"))
        {
            Some(d) => d,
            None => return false,
        };
        // SayString(stringToSpeak, bInterrupt) -> COM reverse arg order: [bInterrupt, text]
        let mut args = [make_bool_variant(interrupt), make_bstr_variant(text)];
        let ok = invoke_dispatch(&disp, "SayString", &mut args);
        for a in &mut args {
            let _ = VariantClear(a);
        }
        ok
    }
}

fn speak_sapi5(text: &str, interrupt: bool) -> bool {
    unsafe {
        let Some(disp) = create_dispatch("SAPI.SpVoice") else {
            return false;
        };
        // Speak(Text, Flags): SVSFlagsAsync(1) | SVSFPurgeBeforeSpeak(2) = 3
        let flags = if interrupt { 1 | 2 } else { 1 };
        let mut args = [make_i32_variant(flags), make_bstr_variant(text)];
        let ok = invoke_dispatch(&disp, "Speak", &mut args);
        for a in &mut args {
            let _ = VariantClear(a);
        }
        ok
    }
}

pub fn is_vietnamese_text(text: &str) -> bool {
    if text.is_empty() {
        return false;
    }
    for ch in text.chars() {
        let cp = ch as u32;
        if (0x00C0..=0x1EF9).contains(&cp) {
            return true;
        }
    }
    let lower = text.to_ascii_lowercase();
    let words = [
        "cuoc goi", "goi den", "goi video", "goi thoai", "nguyen", "tran", "pham", "hoang",
        "huynh", "dang", "bui", "duong", "phuong", "minh", "anh", "tuan", "dung", "hung",
    ];
    words.iter().any(|w| lower.contains(w))
}

fn url_encode_utf8(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for b in s.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*b as char);
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

pub fn speak_gtts_vi(text: &str) -> bool {
    let encoded = url_encode_utf8(text);
    let url = format!(
        "https://translate.google.com/translate_tts?ie=UTF-8&client=tw-ob&tl=vi&q={encoded}"
    );
    let Ok(mp3) = get_bytes(
        &url,
        "Mozilla/5.0 (Windows NT 10.0; Win64; x64)",
        Some("https://translate.google.com/"),
        8,
    ) else {
        return false;
    };
    if mp3.len() < 128 {
        return false;
    }
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let tmp_mp3 = std::env::temp_dir().join(format!("zablind_tts_{ts}.mp3"));
    if fs::write(&tmp_mp3, &mp3).is_err() {
        return false;
    }
    let alias = format!("zablind_tts_{ts}");
    let open_cmd = to_wide(&format!(
        "open \"{}\" type mpegvideo alias {}",
        tmp_mp3.display(),
        alias
    ));
    let play_cmd = to_wide(&format!("play {} wait", alias));
    let close_cmd = to_wide(&format!("close {}", alias));

    unsafe {
        let _ = mciSendStringW(PCWSTR(open_cmd.as_ptr()), None, None);
        let rc = mciSendStringW(PCWSTR(play_cmd.as_ptr()), None, None);
        let _ = mciSendStringW(PCWSTR(close_cmd.as_ptr()), None, None);
        let _ = fs::remove_file(&tmp_mp3);
        rc == 0
    }
}

pub fn is_pure_ui_button_text(text: &str) -> bool {
    let lower = text.trim().to_ascii_lowercase();
    let lower_uni = text.trim().to_lowercase();
    let patterns = [
        "trả lời không mở camera",
        "không mở camera",
        "không bật camera",
        "chấp nhận",
        "từ chối",
        "bật camera",
        "tắt camera",
        "bật mic",
        "tắt mic",
        "kết thúc",
    ];
    for p in patterns {
        if lower_uni == p {
            return true;
        }
        if lower_uni.contains(p)
            && lower_uni.chars().count() < 30
            && !lower.contains("incoming")
            && !lower.contains("call")
            && !lower_uni.contains("cuộc gọi")
            && !lower.contains("cuoc goi")
        {
            return true;
        }
    }
    false
}

/// Synchronous screen-reader speak (used by Installer & blocking contexts).
/// Caller thread should have COM initialized or this initializes COM on demand.
pub fn speak_accessible_sync(text: &str, interrupt: bool) -> bool {
    if text.is_empty() {
        return false;
    }
    if speak_nvda(text, interrupt) {
        return true;
    }
    unsafe {
        let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let ok = speak_jaws(text, interrupt);
        if hr.is_ok() {
            CoUninitialize();
        }
        ok
    }
}

#[derive(Clone)]
struct SpeechReq {
    text: String,
    language: Option<String>,
}

pub struct SpeechWorker {
    queue: Arc<(Mutex<VecDeque<SpeechReq>>, Condvar)>,
}

impl SpeechWorker {
    pub fn start() -> Self {
        let queue = Arc::new((Mutex::new(VecDeque::<SpeechReq>::new()), Condvar::new()));
        let q_clone = Arc::clone(&queue);
        thread::Builder::new()
            .name("SpeechWorker".to_string())
            .spawn(move || unsafe {
                let _hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
                let (lock, cvar) = &*q_clone;
                loop {
                    let item = {
                        let mut guard = lock.lock().unwrap();
                        while guard.is_empty() {
                            guard = cvar.wait(guard).unwrap();
                        }
                        guard.pop_front()
                    };
                    let Some(req) = item else {
                        continue;
                    };
                    if is_pure_ui_button_text(&req.text) {
                        continue;
                    }
                    if speak_nvda(&req.text, true) {
                        continue;
                    }
                    if speak_jaws(&req.text, true) {
                        continue;
                    }
                    let is_vi = req.language.as_deref() == Some("vi") || is_vietnamese_text(&req.text);
                    if is_vi && speak_gtts_vi(&req.text) {
                        continue;
                    }
                    let _ = speak_sapi5(&req.text, true);
                    thread::sleep(Duration::from_millis(10));
                }
            })
            .expect("spawn SpeechWorker");
        Self { queue }
    }

    pub fn clear(&self) {
        let (lock, _) = &*self.queue;
        if let Ok(mut g) = lock.lock() {
            g.clear();
        }
    }

    pub fn speak(&self, text: &str, language: Option<&str>, clear_pending: bool) {
        if text.is_empty() {
            return;
        }
        let (lock, cvar) = &*self.queue;
        if let Ok(mut g) = lock.lock() {
            if clear_pending {
                g.clear();
            }
            g.push_back(SpeechReq {
                text: text.to_string(),
                language: language.map(|s| s.to_string()),
            });
            cvar.notify_one();
        }
    }
}
