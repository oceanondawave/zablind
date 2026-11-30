use serde::{Deserialize, Serialize};
use std::collections::{HashSet, VecDeque};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, POINT, RECT};
use windows::Win32::System::Threading::AttachThreadInput;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    mouse_event, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, EnumWindows, GetCursorPos, GetForegroundWindow, GetWindowRect,
    GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible,
    SetCursorPos, SetForegroundWindow, ShowWindow, SW_RESTORE, SW_SHOW,
};

use zablind_core::paths::{from_wide, get_local_appdata, get_zablind_dir};
use zablind_core::process::{
    find_pids_by_name, get_child_pids_recursive, get_process_image_path, is_pid_running, kill_pid,
};
use zablind_core::tts::{silence_nvda, SpeechWorker};

use crate::hook::refresh_keyboard_hook;
use crate::uia::{
    get_window_rect_uia, init_uia_on_thread, query_all_ui_elements, query_interactive_elements,
    query_true_all_elements, toggle_or_invoke_at_rect, UiaElem, CTRL_BUTTON, CTRL_CHECKBOX,
    CTRL_TEXT,
};

const CLICK_CACHE_VERSION: u32 = 6;

fn now_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct ClickCacheIncoming {
    deny: Option<[i32; 2]>,
    deny_rel: Option<[f64; 2]>,
    accept: Option<[i32; 2]>,
    accept_rel: Option<[f64; 2]>,
    no_cam: Option<[i32; 2]>,
    no_cam_rel: Option<[f64; 2]>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct ClickCacheActive {
    camera: Option<[i32; 2]>,
    camera_rel: Option<[f64; 2]>,
    end_call: Option<[i32; 2]>,
    end_call_rel: Option<[f64; 2]>,
    microphone: Option<[i32; 2]>,
    microphone_rel: Option<[f64; 2]>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct ClickCacheIncomingRoot {
    #[serde(default)]
    audio: ClickCacheIncoming,
    #[serde(default)]
    video: ClickCacheIncoming,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct ClickCacheActiveRoot {
    #[serde(default)]
    audio: ClickCacheActive,
    #[serde(default)]
    video: ClickCacheActive,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct ClickCacheFile {
    version: u32,
    #[serde(default)]
    incoming: ClickCacheIncomingRoot,
    #[serde(default)]
    active: ClickCacheActiveRoot,
}

impl Default for ClickCacheFile {
    fn default() -> Self {
        Self {
            version: CLICK_CACHE_VERSION,
            incoming: ClickCacheIncomingRoot::default(),
            active: ClickCacheActiveRoot::default(),
        }
    }
}

#[derive(Default)]
struct CallState {
    zalocall_pid: Option<u32>,
    zalocall_hwnd: Option<isize>,
    incoming_call_detected: bool,
    call_active: bool,
    call_type: Option<String>, // "audio" | "video"
    caller_name: Option<String>,
    action_in_progress: bool,
    last_action_type: Option<String>,
    last_action_time: f64,
    last_camera_toggle_at: f64,
    last_microphone_toggle_at: f64,
    incoming_buttons_ready_announced: bool,
    deny_suppress_active_until: f64,
    pending_incoming_caller_name: Option<String>,
    pending_incoming_call_type: Option<String>,
    pending_incoming_until: f64,
    pending_video_incoming_announced: bool,
    camera_on: bool,
    microphone_on: bool,
    incoming_check_cycles: u32,
    active_query_counter: u32,
    last_zalocall_scan: f64,

    // Element snapshots
    current_checkboxes: Vec<UiaElem>,
    active_call_checkboxes: Vec<UiaElem>,
    active_call_checkboxes_cached_at: f64,
    current_incoming_deny: Option<UiaElem>,
    current_incoming_accept: Option<UiaElem>,
    current_incoming_no_cam: Option<UiaElem>,

    // Current session incoming points
    current_incoming_deny_point: Option<(i32, i32)>,
    current_incoming_accept_point: Option<(i32, i32)>,
    current_incoming_no_cam_point: Option<(i32, i32)>,
    current_incoming_deny_rel: Option<(f64, f64)>,
    current_incoming_accept_rel: Option<(f64, f64)>,
    current_incoming_no_cam_rel: Option<(f64, f64)>,

    // Current session active points
    active_camera_point: Option<(i32, i32)>,
    active_end_call_point: Option<(i32, i32)>,
    active_microphone_point: Option<(i32, i32)>,
    active_camera_rel: Option<(f64, f64)>,
    active_end_call_rel: Option<(f64, f64)>,
    active_microphone_rel: Option<(f64, f64)>,

    // Persistent click cache
    cache: ClickCacheFile,

    // Cached focus check
    last_focus_check_time: f64,
    last_focus_check_fg_hwnd: isize,
    last_focus_check_result: bool,
}

pub struct CallHandler {
    state: Mutex<CallState>,
    click_lock: Mutex<()>,
    speech: SpeechWorker,
    action_queue: Arc<(Mutex<VecDeque<String>>, Condvar)>,
    monitoring: AtomicBool,
    pub call_active_flag: AtomicBool,
    pub incoming_flag: AtomicBool,
    click_cache_path: PathBuf,
    outgoing_call_type_path: PathBuf,
}

impl CallHandler {
    pub fn new() -> Arc<Self> {
        let speech = SpeechWorker::start();
        let action_queue = Arc::new((Mutex::new(VecDeque::<String>::new()), Condvar::new()));

        let click_cache_path = get_local_appdata()
            .join("Zablind")
            .join("call_click_cache.json");
        let outgoing_call_type_path = get_zablind_dir().join("zablind_outgoing_call_type.json");

        let mut st = CallState {
            camera_on: true,
            microphone_on: true,
            cache: Self::load_click_cache(&click_cache_path),
            ..Default::default()
        };
        st.cache.version = CLICK_CACHE_VERSION;

        let handler = Arc::new(Self {
            state: Mutex::new(st),
            click_lock: Mutex::new(()),
            speech,
            action_queue,
            monitoring: AtomicBool::new(false),
            call_active_flag: AtomicBool::new(false),
            incoming_flag: AtomicBool::new(false),
            click_cache_path,
            outgoing_call_type_path,
        });

        let h_clone = Arc::clone(&handler);
        thread::Builder::new()
            .name("ActionWorker".to_string())
            .spawn(move || h_clone.action_worker_loop())
            .ok();

        handler
    }

    pub fn initialize_automation(&self) -> bool {
        init_uia_on_thread()
    }

    pub fn speak(&self, text: &str, lang: Option<&str>, clear_pending: bool) {
        self.speech.speak(text, lang, clear_pending);
    }

    pub fn stop(&self) {
        self.monitoring.store(false, Ordering::Release);
        crate::hook::stop_keyboard_hook();
    }

    fn load_click_cache(path: &PathBuf) -> ClickCacheFile {
        if let Ok(raw) = fs::read_to_string(path) {
            if let Ok(parsed) = serde_json::from_str::<ClickCacheFile>(&raw) {
                if parsed.version == CLICK_CACHE_VERSION {
                    return parsed;
                }
            }
        }
        ClickCacheFile::default()
    }

    fn save_click_cache(&self, cache: &ClickCacheFile) {
        if let Some(parent) = self.click_cache_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let tmp = self.click_cache_path.with_extension("tmp");
        if let Ok(json) = serde_json::to_string_pretty(cache) {
            if fs::write(&tmp, json).is_ok() {
                let _ = fs::rename(&tmp, &self.click_cache_path);
            }
        }
    }

    fn action_worker_loop(self: &Arc<Self>) {
        init_uia_on_thread();
        let (lock, cvar) = &*self.action_queue;
        loop {
            let action = {
                let mut q = lock.lock().unwrap();
                while q.is_empty() {
                    q = cvar.wait(q).unwrap();
                }
                q.pop_front()
            };
            if let Some(act) = action {
                self.process_action(&act);
            }
        }
    }

    fn clear_action_queue(&self) {
        let (lock, _) = &*self.action_queue;
        if let Ok(mut q) = lock.lock() {
            q.clear();
        }
    }

    fn enqueue_action(&self, action: &str) {
        let (lock, cvar) = &*self.action_queue;
        if let Ok(mut q) = lock.lock() {
            if q.back().map(|s| s.as_str()) == Some(action) {
                return;
            }
            if q.len() >= 8 {
                let _ = q.pop_front();
            }
            q.push_back(action.to_string());
            cvar.notify_one();
        }
    }

    fn process_action(self: &Arc<Self>, action: &str) {
        match action {
            "accept" => self.accept_call(),
            "accept_without_camera" => self.accept_call_without_camera(),
            "deny" => self.deny_call(),
            "camera" => self.toggle_camera(),
            "end_call" => self.end_call(),
            "microphone" => self.toggle_microphone(),
            _ => {}
        }
    }

    /// Hot-path check called directly inside `WH_KEYBOARD_LL` callback thread.
    pub fn native_hook_dispatch(
        &self,
        vk: u32,
        ctrl: bool,
        _shift: bool,
        alt: bool,
        win_: bool,
    ) -> bool {
        if alt || win_ {
            return false;
        }
        let action = if ctrl {
            if vk != 0x41 {
                return false;
            }
            "accept_without_camera"
        } else {
            match vk {
                0x41 => "accept",     // A
                0x44 => "deny",       // D
                0x43 => "camera",     // C
                0x45 => "end_call",   // E
                0x4D => "microphone", // M
                _ => return false,
            }
        };

        if !self.is_zalocall_focused() {
            return false;
        }

        silence_nvda();
        self.enqueue_action(action);
        true
    }

    pub fn is_zalocall_focused(&self) -> bool {
        unsafe {
            let fg = GetForegroundWindow();
            if fg.0.is_null() {
                return false;
            }
            let fg_int = fg.0 as isize;
            let now = now_secs();

            let cached_zalocall_pid = {
                let st = self.state.lock().unwrap();
                if fg_int == st.last_focus_check_fg_hwnd
                    && (now - st.last_focus_check_time) < 1.5
                {
                    return st.last_focus_check_result;
                }
                if st.zalocall_hwnd == Some(fg_int) {
                    return true;
                }
                st.zalocall_pid
            };

            let mut fg_pid = 0u32;
            GetWindowThreadProcessId(fg, Some(&mut fg_pid));

            let mut buf = [0u16; 256];
            let len = GetWindowTextW(fg, &mut buf);
            let title = if len > 0 {
                from_wide(&buf[..len as usize]).to_lowercase()
            } else {
                String::new()
            };

            let mut res = false;
            if let Some(zpid) = cached_zalocall_pid {
                if fg_pid == zpid {
                    res = true;
                } else if Self::get_related_pids(zpid).contains(&fg_pid) {
                    res = true;
                }
            }
            if !res && (title.contains("zalo call") || title.contains("zalocall")) {
                res = true;
            }
            if !res && fg_pid != 0 {
                if let Some(img) = get_process_image_path(fg_pid) {
                    if img.to_lowercase().ends_with("zalocall.exe") {
                        res = true;
                    }
                }
            }

            if let Ok(mut st) = self.state.lock() {
                st.last_focus_check_time = now;
                st.last_focus_check_fg_hwnd = fg_int;
                st.last_focus_check_result = res;
            }
            res
        }
    }

    fn get_related_pids(main_pid: u32) -> HashSet<u32> {
        let mut related = get_child_pids_recursive(&[main_pid]);
        for p in find_pids_by_name("zalocall.exe") {
            related.insert(p);
        }
        related
    }

    pub fn find_zalocall_process(&self) -> Option<u32> {
        let pids = find_pids_by_name("zalocall.exe");
        let pid = pids.into_iter().next();
        if let Some(p) = pid {
            if let Ok(mut st) = self.state.lock() {
                st.zalocall_pid = Some(p);
            }
        }
        pid
    }

    fn is_zalocall_running(&self) -> bool {
        let pid = { self.state.lock().unwrap().zalocall_pid };
        if let Some(p) = pid {
            if is_pid_running(p) {
                return true;
            }
        }
        !find_pids_by_name("zalocall.exe").is_empty()
    }

    fn ensure_zalocall_live(&self) -> bool {
        if self.is_zalocall_running() {
            return true;
        }
        self.reset_call_state(true, true, "ZaloCall.exe not running");
        false
    }

    fn reset_call_state(&self, reset_process: bool, clear_actions: bool, reason: &str) {
        if !reason.is_empty() {
            println!("[STATE] Resetting state ({reason})");
        }
        if clear_actions {
            self.clear_action_queue();
        }
        self.call_active_flag.store(false, Ordering::Release);
        self.incoming_flag.store(false, Ordering::Release);

        let mut st = self.state.lock().unwrap();
        st.incoming_call_detected = false;
        st.call_active = false;
        st.call_type = None;
        st.caller_name = None;
        st.current_checkboxes.clear();
        st.active_call_checkboxes.clear();
        st.active_call_checkboxes_cached_at = 0.0;
        st.current_incoming_deny = None;
        st.current_incoming_accept = None;
        st.current_incoming_no_cam = None;
        st.current_incoming_deny_point = None;
        st.current_incoming_accept_point = None;
        st.current_incoming_no_cam_point = None;
        st.current_incoming_deny_rel = None;
        st.current_incoming_accept_rel = None;
        st.current_incoming_no_cam_rel = None;
        st.active_camera_point = None;
        st.active_end_call_point = None;
        st.active_microphone_point = None;
        st.active_camera_rel = None;
        st.active_end_call_rel = None;
        st.active_microphone_rel = None;
        st.incoming_buttons_ready_announced = false;
        st.pending_video_incoming_announced = false;
        st.camera_on = true;
        st.microphone_on = true;
        st.incoming_check_cycles = 0;
        st.action_in_progress = false;
        if reset_process {
            st.zalocall_pid = None;
            st.zalocall_hwnd = None;
        }
    }

    fn find_zalocall_window_handle(&self) -> Option<HWND> {
        let existing = { self.state.lock().unwrap().zalocall_hwnd };
        if let Some(h) = existing {
            let hwnd = HWND(h as *mut _);
            unsafe {
                if IsWindow(hwnd).as_bool() && IsWindowVisible(hwnd).as_bool() {
                    return Some(hwnd);
                }
            }
        }

        let main_pid = {
            let p = self.state.lock().unwrap().zalocall_pid;
            p.or_else(|| self.find_zalocall_process())
        }?;
        let related_pids = Self::get_related_pids(main_pid);

        struct EnumCtx {
            related_pids: HashSet<u32>,
            candidates: Vec<(i32, isize)>,
        }

        unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
            let ctx = &mut *(lparam.0 as *mut EnumCtx);
            if !IsWindowVisible(hwnd).as_bool() {
                return BOOL(1);
            }
            let mut wpid = 0u32;
            GetWindowThreadProcessId(hwnd, Some(&mut wpid));
            if !ctx.related_pids.contains(&wpid) {
                return BOOL(1);
            }
            let mut r = RECT::default();
            let area = if GetWindowRect(hwnd, &mut r).is_ok() {
                (r.right - r.left).max(0) * (r.bottom - r.top).max(0)
            } else {
                0
            };
            if area < 500 {
                return BOOL(1);
            }
            let mut buf = [0u16; 256];
            let len = GetWindowTextW(hwnd, &mut buf);
            let title = if len > 0 {
                from_wide(&buf[..len as usize]).to_lowercase()
            } else {
                String::new()
            };
            let score = if title.contains("zalo call") || title.contains("cuộc gọi") {
                area + 10_000_000
            } else {
                area
            };
            ctx.candidates.push((score, hwnd.0 as isize));
            BOOL(1)
        }

        let mut ctx = EnumCtx {
            related_pids,
            candidates: Vec::new(),
        };
        unsafe {
            let _ = EnumWindows(Some(enum_proc), LPARAM(&mut ctx as *mut _ as isize));
        }
        ctx.candidates.sort_by(|a, b| b.0.cmp(&a.0));
        let best = ctx.candidates.first().map(|(_, h)| *h)?;
        if let Ok(mut st) = self.state.lock() {
            st.zalocall_hwnd = Some(best);
            st.last_focus_check_fg_hwnd = 0;
        }
        Some(HWND(best as *mut _))
    }

    fn current_window_rect(&self) -> Option<RECT> {
        let hwnd = self.find_zalocall_window_handle()?;
        let mut r = RECT::default();
        unsafe {
            if GetWindowRect(hwnd, &mut r).is_ok() && r.right > r.left && r.bottom > r.top {
                return Some(r);
            }
        }
        get_window_rect_uia(hwnd)
    }

    fn point_to_relative(&self, pt: (i32, i32)) -> Option<(f64, f64)> {
        let r = self.current_window_rect()?;
        let w = (r.right - r.left) as f64;
        let h = (r.bottom - r.top) as f64;
        if w <= 0.0 || h <= 0.0 {
            return None;
        }
        let rx = (pt.0 - r.left) as f64 / w;
        let ry = (pt.1 - r.top) as f64 / h;
        if (0.0..=1.0).contains(&rx) && (0.0..=1.0).contains(&ry) {
            Some((rx, ry))
        } else {
            None
        }
    }

    fn relative_to_point(&self, rel: (f64, f64)) -> Option<(i32, i32)> {
        let r = self.current_window_rect()?;
        let w = (r.right - r.left) as f64;
        let h = (r.bottom - r.top) as f64;
        if w <= 0.0 || h <= 0.0 {
            return None;
        }
        Some((
            r.left + (rel.0 * w).round() as i32,
            r.top + (rel.1 * h).round() as i32,
        ))
    }

    fn resolve_cached_point(
        &self,
        abs: Option<[i32; 2]>,
        rel: Option<[f64; 2]>,
    ) -> Option<(i32, i32)> {
        if let Some(rp) = rel {
            if let Some(p) = self.relative_to_point((rp[0], rp[1])) {
                return Some(p);
            }
        }
        abs.map(|a| (a[0], a[1]))
    }

    fn resolve_incoming_cached_point(&self, action: &str) -> Option<(i32, i32)> {
        let st = self.state.lock().unwrap();
        let (abs, rel) = match action {
            "deny" => (st.current_incoming_deny_point, st.current_incoming_deny_rel),
            "accept" => (
                st.current_incoming_accept_point,
                st.current_incoming_accept_rel,
            ),
            "no_cam" => (
                st.current_incoming_no_cam_point,
                st.current_incoming_no_cam_rel,
            ),
            _ => (None, None),
        };
        drop(st);
        if let Some(r) = rel {
            if let Some(p) = self.relative_to_point(r) {
                return Some(p);
            }
        }
        if abs.is_some() {
            return abs;
        }

        let st = self.state.lock().unwrap();
        let is_video =
            st.current_incoming_no_cam.is_some() || st.call_type.as_deref() == Some("video");
        let bucket = if is_video {
            &st.cache.incoming.video
        } else {
            &st.cache.incoming.audio
        };
        let (p_abs, p_rel) = match action {
            "deny" => (bucket.deny, bucket.deny_rel),
            "accept" => (bucket.accept, bucket.accept_rel),
            "no_cam" => (
                st.cache.incoming.video.no_cam,
                st.cache.incoming.video.no_cam_rel,
            ),
            _ => (None, None),
        };
        drop(st);
        self.resolve_cached_point(p_abs, p_rel)
    }

    pub fn focus_zalocall_window(&self) -> bool {
        let Some(hwnd) = self.find_zalocall_window_handle() else {
            return false;
        };
        unsafe {
            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            } else {
                let _ = ShowWindow(hwnd, SW_SHOW);
            }
            let fg = GetForegroundWindow();
            if fg == hwnd {
                return true;
            }
            let fg_tid = GetWindowThreadProcessId(fg, None);
            let target_tid = GetWindowThreadProcessId(hwnd, None);
            let attached = if fg_tid != 0 && target_tid != 0 && fg_tid != target_tid {
                AttachThreadInput(fg_tid, target_tid, true).as_bool()
            } else {
                false
            };
            let _ = BringWindowToTop(hwnd);
            let ok = SetForegroundWindow(hwnd).as_bool();
            if attached {
                let _ = AttachThreadInput(fg_tid, target_tid, false);
            }
            if ok || GetForegroundWindow() == hwnd {
                if let Ok(mut st) = self.state.lock() {
                    st.last_focus_check_fg_hwnd = 0;
                }
                return true;
            }
            false
        }
    }

    pub fn click_point(&self, point: Option<(i32, i32)>, label: &str) -> bool {
        let Some((x, y)) = point else {
            return false;
        };
        let _guard = self.click_lock.lock().unwrap();
        unsafe {
            let mut old_pos = POINT::default();
            let has_old = GetCursorPos(&mut old_pos).is_ok();
            let _ = SetCursorPos(x, y);
            thread::sleep(Duration::from_millis(12));
            mouse_event(MOUSEEVENTF_LEFTDOWN, 0, 0, 0, 0);
            thread::sleep(Duration::from_millis(20));
            mouse_event(MOUSEEVENTF_LEFTUP, 0, 0, 0, 0);
            if has_old {
                let _ = SetCursorPos(old_pos.x, old_pos.y);
            }
        }
        println!("[CLICK] Clicked {label} at ({x}, {y})");
        true
    }

    fn click_elem(&self, elem: &UiaElem, label: &str) -> bool {
        if let Some(pt) = elem.center_point() {
            if self.click_point(Some(pt), label) {
                return true;
            }
        }
        if let Some(hwnd) = self.find_zalocall_window_handle() {
            return toggle_or_invoke_at_rect(hwnd, &elem.rect);
        }
        false
    }

    fn set_incoming_controls(
        &self,
        deny: Option<UiaElem>,
        accept: Option<UiaElem>,
        no_cam: Option<UiaElem>,
    ) {
        let deny_pt = deny.as_ref().and_then(|e| e.center_point());
        let accept_pt = accept.as_ref().and_then(|e| e.center_point());
        let no_cam_pt = no_cam.as_ref().and_then(|e| e.center_point());
        let deny_rel = deny_pt.and_then(|p| self.point_to_relative(p));
        let accept_rel = accept_pt.and_then(|p| self.point_to_relative(p));
        let no_cam_rel = no_cam_pt.and_then(|p| self.point_to_relative(p));

        let mut st = self.state.lock().unwrap();
        if deny.is_some() {
            st.current_incoming_deny = deny;
        }
        if accept.is_some() {
            st.current_incoming_accept = accept;
        }
        if no_cam.is_some() {
            st.current_incoming_no_cam = no_cam;
        }
        if deny_pt.is_some() {
            st.current_incoming_deny_point = deny_pt;
        }
        if accept_pt.is_some() {
            st.current_incoming_accept_point = accept_pt;
        }
        if no_cam_pt.is_some() {
            st.current_incoming_no_cam_point = no_cam_pt;
        }
        if deny_rel.is_some() {
            st.current_incoming_deny_rel = deny_rel;
        }
        if accept_rel.is_some() {
            st.current_incoming_accept_rel = accept_rel;
        }
        if no_cam_rel.is_some() {
            st.current_incoming_no_cam_rel = no_cam_rel;
        }

        let is_video =
            st.current_incoming_no_cam.is_some() || st.call_type.as_deref() == Some("video");
        let dp = st.current_incoming_deny_point;
        let dr = st.current_incoming_deny_rel;
        let ap = st.current_incoming_accept_point;
        let ar = st.current_incoming_accept_rel;
        let np = st.current_incoming_no_cam_point;
        let nr = st.current_incoming_no_cam_rel;
        let mut dirty = false;
        {
            let target = if is_video {
                &mut st.cache.incoming.video
            } else {
                &mut st.cache.incoming.audio
            };
            if let Some(p) = dp {
                let arr = Some([p.0, p.1]);
                if target.deny != arr {
                    target.deny = arr;
                    dirty = true;
                }
            }
            if let Some(r) = dr {
                let arr = Some([r.0, r.1]);
                if target.deny_rel != arr {
                    target.deny_rel = arr;
                    dirty = true;
                }
            }
            if let Some(p) = ap {
                let arr = Some([p.0, p.1]);
                if target.accept != arr {
                    target.accept = arr;
                    dirty = true;
                }
            }
            if let Some(r) = ar {
                let arr = Some([r.0, r.1]);
                if target.accept_rel != arr {
                    target.accept_rel = arr;
                    dirty = true;
                }
            }
            if is_video {
                if let Some(p) = np {
                    let arr = Some([p.0, p.1]);
                    if target.no_cam != arr {
                        target.no_cam = arr;
                        dirty = true;
                    }
                }
                if let Some(r) = nr {
                    let arr = Some([r.0, r.1]);
                    if target.no_cam_rel != arr {
                        target.no_cam_rel = arr;
                        dirty = true;
                    }
                }
            }
        }
        if dirty {
            let cache_copy = st.cache.clone();
            drop(st);
            self.save_click_cache(&cache_copy);
        }
    }

    fn remember_incoming_details(&self, caller_name: Option<String>, call_type: Option<String>) {
        let mut st = self.state.lock().unwrap();
        if caller_name.is_some() {
            st.pending_incoming_caller_name = caller_name;
        }
        if call_type.is_some() {
            st.pending_incoming_call_type = call_type;
        }
        st.pending_incoming_until = now_secs() + 15.0;
    }

    fn get_pending_incoming_details(&self) -> (Option<String>, Option<String>) {
        let mut st = self.state.lock().unwrap();
        if now_secs() <= st.pending_incoming_until {
            return (
                st.pending_incoming_caller_name.clone(),
                st.pending_incoming_call_type.clone(),
            );
        }
        st.pending_incoming_caller_name = None;
        st.pending_incoming_call_type = None;
        (None, None)
    }

    fn filter_incoming_buttons(
        root_rect: &RECT,
        elems: Vec<UiaElem>,
    ) -> (Option<UiaElem>, Option<UiaElem>, Option<UiaElem>) {
        let root_h = (root_rect.bottom - root_rect.top) as f64;
        let mut checkboxes: Vec<UiaElem> = Vec::new();
        let mut buttons: Vec<UiaElem> = Vec::new();

        for el in elems {
            let w = el.rect.right - el.rect.left;
            let h = el.rect.bottom - el.rect.top;
            if w <= 20 || h <= 20 || w > 420 || h > 220 {
                continue;
            }
            if root_h > 0.0 {
                let cy = (el.rect.top + el.rect.bottom) as f64 / 2.0;
                let rel_y = (cy - root_rect.top as f64) / root_h;
                if rel_y < 0.12 {
                    continue;
                }
            }
            if el.control_type == CTRL_CHECKBOX {
                checkboxes.push(el);
            } else if el.control_type == CTRL_BUTTON {
                buttons.push(el);
            }
        }

        // Zalo incoming popup index contract:
        // CheckBox[0] = Deny, CheckBox[1] = Accept, Button[1] = Accept without camera
        let deny = checkboxes.first().cloned();
        let accept = checkboxes.get(1).cloned();
        let no_cam = buttons.get(1).cloned();
        (deny, accept, no_cam)
    }

    fn find_incoming_call_buttons(&self) -> (Option<UiaElem>, Option<UiaElem>, Option<UiaElem>) {
        let Some(hwnd) = self.find_zalocall_window_handle() else {
            return (None, None, None);
        };
        let Some((root_rect, elems)) = query_interactive_elements(hwnd) else {
            return (None, None, None);
        };
        let (deny, accept, no_cam) = Self::filter_incoming_buttons(&root_rect, elems);
        if deny.is_some() || accept.is_some() || no_cam.is_some() {
            self.set_incoming_controls(deny.clone(), accept.clone(), no_cam.clone());
        }
        (deny, accept, no_cam)
    }

    fn find_incoming_no_cam_raw_control_by_index(&self) -> Option<UiaElem> {
        let hwnd = self.find_zalocall_window_handle()?;
        let (root_rect, elems) = query_true_all_elements(hwnd)?;
        let root_area = ((root_rect.right - root_rect.left) * (root_rect.bottom - root_rect.top)).max(1) as f64;

        let mut controls = Vec::new();
        for el in elems {
            if el.control_type == CTRL_CHECKBOX {
                continue;
            }
            let w = el.rect.right - el.rect.left;
            let h = el.rect.bottom - el.rect.top;
            if w <= 20 || h <= 20 || w > 520 || h > 260 {
                continue;
            }
            let area = (w * h) as f64;
            if area >= root_area * 0.85 {
                continue;
            }
            controls.push(el);
        }

        let no_cam = controls.get(1).cloned();
        if let Some(ref nc) = no_cam {
            self.set_incoming_controls(None, None, Some(nc.clone()));
        }
        no_cam
    }

    fn find_call_checkboxes(&self) -> Vec<UiaElem> {
        let Some(hwnd) = self.find_zalocall_window_handle() else {
            return Vec::new();
        };
        let Some((root_rect, elems)) = query_interactive_elements(hwnd) else {
            return Vec::new();
        };
        let exclude_kw = ["minimize", "maximize", "close", "restore", "thu nhỏ", "phóng to", "đóng"];
        let mut out = Vec::new();
        for el in elems {
            if el.control_type != CTRL_CHECKBOX && el.control_type != CTRL_BUTTON {
                continue;
            }
            let combined = format!("{} {}", el.name.to_lowercase(), el.auto_id.to_lowercase());
            if exclude_kw.iter().any(|k| combined.contains(k)) {
                continue;
            }
            let w = el.rect.right - el.rect.left;
            let h = el.rect.bottom - el.rect.top;
            if w <= 0 || h <= 0 || w > 260 || h > 180 {
                continue;
            }
            if root_rect.bottom > root_rect.top && (el.rect.top - root_rect.top) < 80 {
                continue;
            }
            out.push(el);
        }
        out.sort_by_key(|e| e.rect.left);
        out
    }

    fn find_active_call_checkboxes(&self) -> Vec<UiaElem> {
        let Some(hwnd) = self.find_zalocall_window_handle() else {
            return Vec::new();
        };
        let Some((root_rect, elems)) = query_interactive_elements(hwnd) else {
            return Vec::new();
        };
        let exclude_kw = ["minimize", "maximize", "close", "restore", "thu nhỏ", "phóng to", "đóng"];
        let mut out = Vec::new();
        for el in elems {
            if el.control_type != CTRL_CHECKBOX && el.control_type != CTRL_BUTTON {
                continue;
            }
            let combined = format!("{} {}", el.name.to_lowercase(), el.auto_id.to_lowercase());
            if exclude_kw.iter().any(|k| combined.contains(k)) {
                continue;
            }
            let w = el.rect.right - el.rect.left;
            let h = el.rect.bottom - el.rect.top;
            if w <= 0 || h <= 0 {
                continue;
            }
            if root_rect.bottom > root_rect.top && (el.rect.top - root_rect.top) < 80 {
                continue;
            }
            let aspect = w as f64 / h as f64;
            if w < 35 || h < 32 || aspect < 0.8 || w > 260 || h > 180 {
                continue;
            }
            out.push(el);
        }
        out.sort_by_key(|e| e.rect.left);
        out
    }

    fn check_if_call_is_active(&self, checkboxes: &[UiaElem]) -> bool {
        let incoming_kws = [
            "accept", "deny", "reject", "chấp nhận", "từ chối", "trả lời",
            "không mở camera", "without camera", "incoming",
        ];
        let active_kws = [
            "kết thúc", "end call", "hang up", "cúp máy", "microphone", "micro",
            "tắt mic", "bật mic", "tắt camera", "bật camera", "mute", "unmute",
        ];

        for el in checkboxes {
            let combined = format!("{} {}", el.name.to_lowercase(), el.auto_id.to_lowercase());
            if incoming_kws.iter().any(|k| combined.contains(k)) {
                return false;
            }
            if active_kws.iter().any(|k| combined.contains(k)) {
                return true;
            }
        }

        // Geometric heuristic when Electron hides accessible names
        if checkboxes.len() >= 3 {
            let st = self.state.lock().unwrap();
            let incoming_flag = st.incoming_call_detected;
            let active_flag = st.call_active;
            drop(st);
            if active_flag && !incoming_flag {
                return true;
            }
            if checkboxes.len() >= 5 {
                return true;
            }
        }
        false
    }

    pub fn classify_active_call_buttons_pure(
        checkboxes: &[UiaElem],
        win_rect: Option<RECT>,
        call_type_hint: Option<&str>,
    ) -> (Option<UiaElem>, Option<UiaElem>, Option<UiaElem>) {
        if checkboxes.is_empty() {
            return (None, None, None);
        }

        let mut sorted_all = checkboxes.to_vec();
        sorted_all.sort_by_key(|e| e.rect.left);

        let sorted_cbs: Vec<UiaElem> = if let Some(wr) = win_rect {
            let win_w = (wr.right - wr.left) as f64;
            if win_w > 0.0 {
                let centered: Vec<UiaElem> = sorted_all
                    .iter()
                    .filter(|cb| {
                        let cx = (cb.rect.left + cb.rect.right) as f64 / 2.0;
                        let rel_x = (cx - wr.left as f64) / win_w;
                        (0.25..=0.75).contains(&rel_x)
                    })
                    .cloned()
                    .collect();

                if !centered.is_empty() {
                    let mut by_top = centered.clone();
                    by_top.sort_by_key(|e| e.rect.top);
                    struct Row {
                        top: f64,
                        items: Vec<UiaElem>,
                    }
                    let mut rows: Vec<Row> = Vec::new();
                    for cb in by_top {
                        let t = cb.rect.top as f64;
                        let mut placed = false;
                        for row in &mut rows {
                            if (t - row.top).abs() <= 80.0 {
                                row.items.push(cb.clone());
                                let sum: f64 = row.items.iter().map(|i| i.rect.top as f64).sum();
                                row.top = sum / row.items.len() as f64;
                                placed = true;
                                break;
                            }
                        }
                        if !placed {
                            rows.push(Row {
                                top: t,
                                items: vec![cb],
                            });
                        }
                    }

                    if let Some(mut best_row) = rows
                        .into_iter()
                        .max_by_key(|r| (r.items.len(), r.top.round() as i32))
                    {
                        best_row.items.sort_by_key(|e| e.rect.left);
                        best_row.items
                    } else {
                        centered
                    }
                } else {
                    sorted_all
                }
            } else {
                sorted_all
            }
        } else {
            sorted_all
        };

        let n = sorted_cbs.len();
        let is_video = call_type_hint == Some("video") || n >= 6;
        let mut camera_btn = None;
        let mut end_btn = None;
        let mut mic_btn = None;

        if is_video {
            if n >= 4 {
                camera_btn = sorted_cbs.first().cloned();
                end_btn = sorted_cbs.get(2).cloned();
                mic_btn = sorted_cbs.get(3).cloned();
            } else if n == 3 {
                camera_btn = sorted_cbs.first().cloned();
                end_btn = sorted_cbs.get(1).cloned();
                mic_btn = sorted_cbs.get(2).cloned();
            }
        } else if n >= 4 {
            end_btn = sorted_cbs.get(2).cloned();
            mic_btn = sorted_cbs.get(3).cloned();
        } else if n == 3 {
            end_btn = sorted_cbs.get(1).cloned();
            mic_btn = sorted_cbs.get(2).cloned();
        } else if n == 2 {
            end_btn = sorted_cbs.first().cloned();
            mic_btn = sorted_cbs.get(1).cloned();
        }

        (camera_btn, end_btn, mic_btn)
    }

    fn classify_active_call_buttons(
        &self,
        checkboxes: &[UiaElem],
    ) -> (Option<UiaElem>, Option<UiaElem>, Option<UiaElem>) {
        let win_rect = self.current_window_rect();
        let call_type_hint = { self.state.lock().unwrap().call_type.clone() };
        Self::classify_active_call_buttons_pure(checkboxes, win_rect, call_type_hint.as_deref())
    }

    fn refresh_active_click_points(&self, checkboxes: &[UiaElem]) {
        if checkboxes.is_empty() {
            return;
        }
        let (cam, end, mic) = self.classify_active_call_buttons(checkboxes);
        let cam_pt = cam.as_ref().and_then(|e| e.center_point());
        let end_pt = end.as_ref().and_then(|e| e.center_point());
        let mic_pt = mic.as_ref().and_then(|e| e.center_point());

        let cam_rel = cam_pt.and_then(|p| self.point_to_relative(p));
        let end_rel = end_pt.and_then(|p| self.point_to_relative(p));
        let mic_rel = mic_pt.and_then(|p| self.point_to_relative(p));

        let mut st = self.state.lock().unwrap();
        if cam_pt.is_some() {
            st.active_camera_point = cam_pt;
        }
        if end_pt.is_some() {
            st.active_end_call_point = end_pt;
        }
        if mic_pt.is_some() {
            st.active_microphone_point = mic_pt;
        }
        if cam_rel.is_some() {
            st.active_camera_rel = cam_rel;
        }
        if end_rel.is_some() {
            st.active_end_call_rel = end_rel;
        }
        if mic_rel.is_some() {
            st.active_microphone_rel = mic_rel;
        }

        let is_video = st.call_type.as_deref() == Some("video") || checkboxes.len() >= 5;
        let cp = st.active_camera_point;
        let cr = st.active_camera_rel;
        let ep = st.active_end_call_point;
        let er = st.active_end_call_rel;
        let mp = st.active_microphone_point;
        let mr = st.active_microphone_rel;
        let mut dirty = false;
        {
            let target = if is_video {
                &mut st.cache.active.video
            } else {
                &mut st.cache.active.audio
            };
            if is_video {
                if let Some(p) = cp {
                    let arr = Some([p.0, p.1]);
                    if target.camera != arr {
                        target.camera = arr;
                        dirty = true;
                    }
                }
                if let Some(r) = cr {
                    let arr = Some([r.0, r.1]);
                    if target.camera_rel != arr {
                        target.camera_rel = arr;
                        dirty = true;
                    }
                }
            }
            if let Some(p) = ep {
                let arr = Some([p.0, p.1]);
                if target.end_call != arr {
                    target.end_call = arr;
                    dirty = true;
                }
            }
            if let Some(r) = er {
                let arr = Some([r.0, r.1]);
                if target.end_call_rel != arr {
                    target.end_call_rel = arr;
                    dirty = true;
                }
            }
            if let Some(p) = mp {
                let arr = Some([p.0, p.1]);
                if target.microphone != arr {
                    target.microphone = arr;
                    dirty = true;
                }
            }
            if let Some(r) = mr {
                let arr = Some([r.0, r.1]);
                if target.microphone_rel != arr {
                    target.microphone_rel = arr;
                    dirty = true;
                }
            }
        }
        if dirty {
            let cache_copy = st.cache.clone();
            drop(st);
            self.save_click_cache(&cache_copy);
        }
    }

    fn set_active_call_checkboxes(&self, checkboxes: Vec<UiaElem>) {
        {
            let mut st = self.state.lock().unwrap();
            st.active_call_checkboxes = checkboxes.clone();
            st.active_call_checkboxes_cached_at = if checkboxes.is_empty() { 0.0 } else { now_secs() };
        }
        if !checkboxes.is_empty() {
            self.refresh_active_click_points(&checkboxes);
        }
    }

    pub fn extract_caller_name_from_title(title: &str) -> Option<String> {
        let lower = title.to_lowercase();
        if let Some(idx) = lower.find("cuộc gọi đến từ") {
            let tail = title[idx + "cuộc gọi đến từ".len()..].trim();
            if !tail.is_empty() {
                return Some(tail.to_string());
            }
        }
        if let Some(idx) = lower.find("cuộc gọi video đến từ") {
            let tail = title[idx + "cuộc gọi video đến từ".len()..].trim();
            if !tail.is_empty() {
                return Some(tail.to_string());
            }
        }
        for sep in [" - ", " | "] {
            if let Some(idx) = title.find(sep) {
                let head = title[..idx].trim();
                let hl = head.to_lowercase();
                if !head.is_empty() && !hl.contains("zalo") && !hl.contains("call") {
                    return Some(head.to_string());
                }
            }
        }
        None
    }

    fn extract_caller_name_from_current_window(&self) -> Option<String> {
        let hwnd = self.find_zalocall_window_handle()?;
        unsafe {
            let mut buf = [0u16; 256];
            let len = GetWindowTextW(hwnd, &mut buf);
            if len > 0 {
                let title = from_wide(&buf[..len as usize]);
                if let Some(n) = Self::extract_caller_name_from_title(&title) {
                    return Some(n);
                }
            }
        }

        let (_, elements) = query_all_ui_elements(hwnd)?;
        let exclude_kw = [
            "zalo", "cuộc gọi", "cuoc goi", "gọi đến", "goi den", "video", "thoại",
            "thoai", "incoming", "call", "accept", "deny", "trả lời", "từ chối",
            "không mở camera", "without camera", "open cam", "camera",
        ];
        for el in &elements {
            if el.control_type == CTRL_TEXT {
                let t = el.name.trim();
                if !t.is_empty() && t.len() < 100 {
                    let tl = t.to_lowercase();
                    if !exclude_kw.iter().any(|k| tl.contains(k)) {
                        return Some(t.to_string());
                    }
                }
            }
        }
        None
    }

    fn announce_incoming_call(&self, caller_name: Option<&str>, call_type: &str) {
        let vn_type = if call_type == "video" { "video" } else { "thoại" };
        let msg = if let Some(name) = caller_name {
            format!("Cuộc gọi {vn_type} đến từ {name}")
        } else {
            format!("Có cuộc gọi {vn_type} đến")
        };
        self.speak(&msg, Some("vi"), false);
    }

    fn resolve_caller_name_async(self: &Arc<Self>, call_type: String) {
        let h = Arc::clone(self);
        thread::spawn(move || {
            init_uia_on_thread();
            let mut found = None;
            for _ in 0..3 {
                if let Some(n) = h.extract_caller_name_from_current_window() {
                    found = Some(n);
                    break;
                }
                thread::sleep(Duration::from_millis(60));
            }
            if let Some(ref name) = found {
                h.remember_incoming_details(Some(name.clone()), Some(call_type.clone()));
                if let Ok(mut st) = h.state.lock() {
                    if st.caller_name.is_none() {
                        st.caller_name = Some(name.clone());
                    }
                }
            }
            h.announce_incoming_call(found.as_deref(), &call_type);
        });
    }

    fn precache_no_cam_async(self: &Arc<Self>) {
        let h = Arc::clone(self);
        thread::spawn(move || {
            init_uia_on_thread();
            for _ in 0..8 {
                let already = {
                    let st = h.state.lock().unwrap();
                    !st.incoming_call_detected || st.current_incoming_no_cam.is_some()
                };
                if already {
                    return;
                }
                let (_, _, no_cam) = h.find_incoming_call_buttons();
                if no_cam.is_some() {
                    return;
                }
                if h.find_incoming_no_cam_raw_control_by_index().is_some() {
                    return;
                }
                thread::sleep(Duration::from_millis(45));
            }
        });
    }

    fn sync_active_states_async(self: &Arc<Self>) {
        let h = Arc::clone(self);
        thread::spawn(move || {
            init_uia_on_thread();
            let cbs = { h.state.lock().unwrap().active_call_checkboxes.clone() };
            if cbs.is_empty() {
                return;
            }
            let (cam, _, mic) = h.classify_active_call_buttons(&cbs);
            let mut st = h.state.lock().unwrap();
            if let Some(c) = cam.and_then(|e| e.checkbox_is_on()) {
                st.camera_on = c;
            }
            if let Some(m) = mic.and_then(|e| e.checkbox_is_on()) {
                st.microphone_on = m;
            }
        });
    }

    fn announce_media_state_async(self: &Arc<Self>, media: &'static str) {
        let h = Arc::clone(self);
        thread::spawn(move || {
            init_uia_on_thread();
            let toggle_started_at = {
                let st = h.state.lock().unwrap();
                if media == "camera" {
                    st.last_camera_toggle_at
                } else {
                    st.last_microphone_toggle_at
                }
            };
            thread::sleep(Duration::from_millis(85));
            let cbs = h.find_active_call_checkboxes();
            let (cam_btn, _, mic_btn) = h.classify_active_call_buttons(&cbs);
            let target = if media == "camera" { cam_btn } else { mic_btn };

            let mut actual_state = target.as_ref().and_then(|e| e.checkbox_is_on());
            if actual_state.is_none() {
                thread::sleep(Duration::from_millis(75));
                let cbs2 = h.find_active_call_checkboxes();
                let (cam2, _, mic2) = h.classify_active_call_buttons(&cbs2);
                let target2 = if media == "camera" { cam2 } else { mic2 };
                actual_state = target2.as_ref().and_then(|e| e.checkbox_is_on());
            }

            let mut st = h.state.lock().unwrap();
            if !st.call_active {
                return;
            }
            let cur_ts = if media == "camera" {
                st.last_camera_toggle_at
            } else {
                st.last_microphone_toggle_at
            };
            if (cur_ts - toggle_started_at).abs() > 0.001 {
                return;
            }
            let final_on = if let Some(real) = actual_state {
                if media == "camera" {
                    st.camera_on = real;
                } else {
                    st.microphone_on = real;
                }
                real
            } else if media == "camera" {
                st.camera_on = !st.camera_on;
                st.camera_on
            } else {
                st.microphone_on = !st.microphone_on;
                st.microphone_on
            };
            drop(st);

            let text = if media == "camera" {
                if final_on { "Đã bật camera" } else { "Đã tắt camera" }
            } else if final_on {
                "Đã bật micro"
            } else {
                "Đã tắt micro"
            };
            h.speak(text, Some("vi"), true);
        });
    }

    fn resolve_active_cached_point(&self, which: &str) -> Option<(i32, i32)> {
        let st = self.state.lock().unwrap();
        let (abs_s, rel_s) = match which {
            "camera" => (st.active_camera_point, st.active_camera_rel),
            "end_call" => (st.active_end_call_point, st.active_end_call_rel),
            "microphone" => (st.active_microphone_point, st.active_microphone_rel),
            _ => (None, None),
        };
        drop(st);
        if let Some(r) = rel_s {
            if let Some(p) = self.relative_to_point(r) {
                return Some(p);
            }
        }
        if abs_s.is_some() {
            return abs_s;
        }

        let st = self.state.lock().unwrap();
        let is_video = st.call_type.as_deref() == Some("video");
        let bucket = if is_video {
            &st.cache.active.video
        } else {
            &st.cache.active.audio
        };
        let (p_abs, p_rel) = match which {
            "camera" => (bucket.camera, bucket.camera_rel),
            "end_call" => (bucket.end_call, bucket.end_call_rel),
            "microphone" => (bucket.microphone, bucket.microphone_rel),
            _ => (None, None),
        };
        drop(st);
        self.resolve_cached_point(p_abs, p_rel)
    }

    // -------------------------------------------------------------------------
    // Call Actions
    // -------------------------------------------------------------------------

    pub fn accept_call(&self) {
        if !self.is_zalocall_focused() {
            return;
        }
        {
            let mut st = self.state.lock().unwrap();
            if st.call_active && !st.incoming_call_detected {
                return;
            }
            let now = now_secs();
            if st.last_action_type.as_deref() == Some("accept") && now - st.last_action_time < 0.35 {
                return;
            }
            if st.action_in_progress && now - st.last_action_time <= 2.0 {
                return;
            }
            st.action_in_progress = true;
            st.last_action_type = Some("accept".to_string());
            st.last_action_time = now;
            st.active_call_checkboxes.clear();
        }

        if self.ensure_zalocall_live() {
            let (mut deny_btn, mut accept_btn, mut no_cam_btn, mut accept_pt) = {
                let st = self.state.lock().unwrap();
                (
                    st.current_incoming_deny.clone(),
                    st.current_incoming_accept.clone(),
                    st.current_incoming_no_cam.clone(),
                    None,
                )
            };
            if accept_btn.is_some() {
                accept_pt = accept_btn.as_ref().and_then(|e| e.center_point());
            }
            if !(deny_btn.is_some() && accept_btn.is_some()) {
                let (d, a, nc) = self.find_incoming_call_buttons();
                deny_btn = deny_btn.or(d);
                accept_btn = accept_btn.or(a);
                no_cam_btn = no_cam_btn.or(nc);
                if accept_pt.is_none() {
                    accept_pt = accept_btn.as_ref().and_then(|e| e.center_point());
                }
            }
            if accept_pt.is_none() {
                accept_pt = self.resolve_incoming_cached_point("accept");
            }
            if accept_btn.is_none() && accept_pt.is_none() {
                for _ in 0..10 {
                    thread::sleep(Duration::from_millis(30));
                    let (d, a, nc) = self.find_incoming_call_buttons();
                    deny_btn = deny_btn.or(d);
                    accept_btn = a;
                    no_cam_btn = no_cam_btn.or(nc);
                    accept_pt = accept_btn
                        .as_ref()
                        .and_then(|e| e.center_point())
                        .or_else(|| self.resolve_incoming_cached_point("accept"));
                    if (deny_btn.is_some() && accept_btn.is_some()) || accept_pt.is_some() {
                        break;
                    }
                }
            }

            if accept_btn.is_some() || accept_pt.is_some() {
                self.focus_zalocall_window();
                thread::sleep(Duration::from_millis(30));
                let clicked = self.click_point(accept_pt, "accept")
                    || accept_btn.as_ref().is_some_and(|b| self.click_elem(b, "accept"));
                if clicked {
                    let is_video = no_cam_btn.is_some()
                        || self.state.lock().unwrap().call_type.as_deref() == Some("video");
                    {
                        let mut st = self.state.lock().unwrap();
                        st.call_type = Some(if is_video { "video" } else { "audio" }.to_string());
                        st.camera_on = is_video;
                        st.microphone_on = true;
                        st.call_active = true;
                        st.incoming_call_detected = false;
                    }
                    self.call_active_flag.store(true, Ordering::Release);
                    self.incoming_flag.store(false, Ordering::Release);
                    let vn_type = if is_video { "video" } else { "thoại" };
                    self.speak(&format!("Đã nhận cuộc gọi {vn_type}"), Some("vi"), true);
                }
            }
        }

        if let Ok(mut st) = self.state.lock() {
            st.action_in_progress = false;
        }
    }

    pub fn accept_call_without_camera(&self) {
        if !self.is_zalocall_focused() {
            return;
        }
        {
            let mut st = self.state.lock().unwrap();
            if st.call_active && !st.incoming_call_detected {
                return;
            }
            let now = now_secs();
            if st.last_action_type.as_deref() == Some("accept_without_camera")
                && now - st.last_action_time < 0.35
            {
                return;
            }
            if st.action_in_progress && now - st.last_action_time <= 2.0 {
                return;
            }
            st.action_in_progress = true;
            st.last_action_type = Some("accept_without_camera".to_string());
            st.last_action_time = now;
            st.active_call_checkboxes.clear();
        }

        if self.ensure_zalocall_live() {
            let mut no_cam_btn = { self.state.lock().unwrap().current_incoming_no_cam.clone() };
            let mut no_cam_pt = no_cam_btn.as_ref().and_then(|e| e.center_point());
            if no_cam_btn.is_none() {
                let (_, _, nc) = self.find_incoming_call_buttons();
                no_cam_btn = nc.or_else(|| self.find_incoming_no_cam_raw_control_by_index());
                no_cam_pt = no_cam_btn.as_ref().and_then(|e| e.center_point());
            }
            if no_cam_pt.is_none() {
                no_cam_pt = self.resolve_incoming_cached_point("no_cam");
            }
            if no_cam_btn.is_none() && no_cam_pt.is_none() {
                for _ in 0..10 {
                    thread::sleep(Duration::from_millis(30));
                    let (_, _, nc) = self.find_incoming_call_buttons();
                    no_cam_btn = nc.or_else(|| self.find_incoming_no_cam_raw_control_by_index());
                    no_cam_pt = no_cam_btn
                        .as_ref()
                        .and_then(|e| e.center_point())
                        .or_else(|| self.resolve_incoming_cached_point("no_cam"));
                    if no_cam_btn.is_some() || no_cam_pt.is_some() {
                        break;
                    }
                }
            }

            if no_cam_btn.is_some() || no_cam_pt.is_some() {
                self.focus_zalocall_window();
                thread::sleep(Duration::from_millis(30));
                let clicked = self.click_point(no_cam_pt, "accept_without_camera")
                    || no_cam_btn
                        .as_ref()
                        .is_some_and(|b| self.click_elem(b, "accept_without_camera"));
                if clicked {
                    {
                        let mut st = self.state.lock().unwrap();
                        st.call_type = Some("video".to_string());
                        st.camera_on = false;
                        st.microphone_on = true;
                        st.call_active = true;
                        st.incoming_call_detected = false;
                    }
                    self.call_active_flag.store(true, Ordering::Release);
                    self.incoming_flag.store(false, Ordering::Release);
                    self.speak("Đã nhận cuộc gọi video không bật camera", Some("vi"), true);
                }
            } else {
                self.speak("Cuộc gọi thoại không hỗ trợ nhận không camera", Some("vi"), true);
            }
        }

        if let Ok(mut st) = self.state.lock() {
            st.action_in_progress = false;
        }
    }

    pub fn deny_call(self: &Arc<Self>) {
        if !self.is_zalocall_focused() {
            return;
        }
        {
            let mut st = self.state.lock().unwrap();
            let now = now_secs();
            if st.last_action_type.as_deref() == Some("deny") && now - st.last_action_time < 0.35 {
                return;
            }
            if st.action_in_progress && now - st.last_action_time <= 2.0 {
                return;
            }
            st.action_in_progress = true;
            st.last_action_type = Some("deny".to_string());
            st.last_action_time = now;
            st.deny_suppress_active_until = now + 2.5;
        }

        if self.ensure_zalocall_live() {
            let mut deny_btn = { self.state.lock().unwrap().current_incoming_deny.clone() };
            let mut deny_pt = deny_btn.as_ref().and_then(|e| e.center_point());
            if deny_btn.is_none() {
                let (d, _, _) = self.find_incoming_call_buttons();
                deny_btn = d;
                deny_pt = deny_btn.as_ref().and_then(|e| e.center_point());
            }
            if deny_pt.is_none() {
                deny_pt = self.resolve_incoming_cached_point("deny");
            }
            if deny_btn.is_some() || deny_pt.is_some() {
                let old_pid = { self.state.lock().unwrap().zalocall_pid };
                self.focus_zalocall_window();
                thread::sleep(Duration::from_millis(20));
                let clicked = self.click_point(deny_pt, "deny")
                    || deny_btn.as_ref().is_some_and(|b| self.click_elem(b, "deny"));
                if clicked {
                    self.speak("Đã từ chối cuộc gọi", Some("vi"), true);
                    self.reset_call_state(true, true, "deny call clicked");
                    self.start_ghost_window_reaper(old_pid);
                }
            }
        }

        if let Ok(mut st) = self.state.lock() {
            st.action_in_progress = false;
        }
    }

    pub fn toggle_camera(self: &Arc<Self>) {
        if !self.is_zalocall_focused() {
            return;
        }
        let now = now_secs();
        {
            let mut st = self.state.lock().unwrap();
            if st.last_action_type.as_deref() == Some("camera") && now - st.last_action_time < 0.35
            {
                return;
            }
            if st.action_in_progress && now - st.last_action_time <= 2.0 {
                return;
            }
            st.action_in_progress = true;
            st.last_action_type = Some("camera".to_string());
            st.last_action_time = now;
        }

        if self.ensure_zalocall_live() {
            let cached_pt = self.resolve_active_cached_point("camera");
            let mut clicked = false;
            if cached_pt.is_some() {
                clicked = self.click_point(cached_pt, "camera");
            } else {
                let cbs = {
                    let s = self.state.lock().unwrap().active_call_checkboxes.clone();
                    if s.is_empty() {
                        self.find_active_call_checkboxes()
                    } else {
                        s
                    }
                };
                if !cbs.is_empty() {
                    self.set_active_call_checkboxes(cbs.clone());
                    let (cam_btn, _, _) = self.classify_active_call_buttons(&cbs);
                    if let Some(btn) = cam_btn {
                        clicked = self.click_elem(&btn, "camera");
                    }
                }
            }
            if clicked {
                if let Ok(mut st) = self.state.lock() {
                    st.last_camera_toggle_at = now_secs();
                }
                self.announce_media_state_async("camera");
            }
        }

        if let Ok(mut st) = self.state.lock() {
            st.action_in_progress = false;
        }
    }

    pub fn toggle_microphone(self: &Arc<Self>) {
        if !self.is_zalocall_focused() {
            return;
        }
        let now = now_secs();
        {
            let mut st = self.state.lock().unwrap();
            if st.last_action_type.as_deref() == Some("microphone")
                && now - st.last_action_time < 0.35
            {
                return;
            }
            if st.action_in_progress && now - st.last_action_time <= 2.0 {
                return;
            }
            st.action_in_progress = true;
            st.last_action_type = Some("microphone".to_string());
            st.last_action_time = now;
        }

        if self.ensure_zalocall_live() {
            let cached_pt = self.resolve_active_cached_point("microphone");
            let mut clicked = false;
            if cached_pt.is_some() {
                clicked = self.click_point(cached_pt, "microphone");
            } else {
                let cbs = {
                    let s = self.state.lock().unwrap().active_call_checkboxes.clone();
                    if s.is_empty() {
                        self.find_active_call_checkboxes()
                    } else {
                        s
                    }
                };
                if !cbs.is_empty() {
                    self.set_active_call_checkboxes(cbs.clone());
                    let (_, _, mic_btn) = self.classify_active_call_buttons(&cbs);
                    if let Some(btn) = mic_btn {
                        clicked = self.click_elem(&btn, "microphone");
                    }
                }
            }
            if clicked {
                if let Ok(mut st) = self.state.lock() {
                    st.last_microphone_toggle_at = now_secs();
                }
                self.announce_media_state_async("microphone");
            }
        }

        if let Ok(mut st) = self.state.lock() {
            st.action_in_progress = false;
        }
    }

    fn start_ghost_window_reaper(self: &Arc<Self>, pid: Option<u32>) {
        let Some(target_pid) = pid else {
            return;
        };
        let h = Arc::clone(self);
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(1500));
            if is_pid_running(target_pid) {
                println!("[REAPER] ZaloCall.exe PID {target_pid} still alive after 1.5s. Killing...");
                kill_pid(target_pid);
                h.reset_call_state(true, true, "ghost process terminated");
            } else {
                h.clear_action_queue();
            }
        });
    }

    pub fn end_call(self: &Arc<Self>) {
        if !self.is_zalocall_focused() {
            return;
        }
        let now = now_secs();
        {
            let mut st = self.state.lock().unwrap();
            if st.last_action_type.as_deref() == Some("end_call")
                && now - st.last_action_time < 0.35
            {
                return;
            }
            if st.action_in_progress && now - st.last_action_time <= 2.0 {
                return;
            }
            st.action_in_progress = true;
            st.last_action_type = Some("end_call".to_string());
            st.last_action_time = now;
        }

        if self.ensure_zalocall_live() {
            let old_pid = { self.state.lock().unwrap().zalocall_pid };
            let end_pt = self.resolve_active_cached_point("end_call");
            let mut clicked = false;
            if end_pt.is_some() {
                clicked = self.click_point(end_pt, "end_call");
            } else {
                let mut cbs = { self.state.lock().unwrap().active_call_checkboxes.clone() };
                if cbs.is_empty() {
                    cbs = self.find_active_call_checkboxes();
                    if cbs.is_empty() {
                        cbs = self.find_call_checkboxes();
                    }
                }
                if cbs.is_empty() {
                    for _ in 0..10 {
                        thread::sleep(Duration::from_millis(30));
                        cbs = self.find_active_call_checkboxes();
                        if !cbs.is_empty() {
                            break;
                        }
                    }
                }
                if !cbs.is_empty() {
                    self.set_active_call_checkboxes(cbs.clone());
                    let (_, end_btn, _) = self.classify_active_call_buttons(&cbs);
                    if let Some(btn) = end_btn {
                        clicked = self.click_elem(&btn, "end_call");
                    }
                }
            }
            if clicked {
                self.speak("Đã gác máy", Some("vi"), true);
                self.reset_call_state(true, true, "end call clicked");
                self.start_ghost_window_reaper(old_pid);
            }
        }

        if let Ok(mut st) = self.state.lock() {
            st.action_in_progress = false;
        }
    }

    fn read_outgoing_call_type(&self) -> Option<String> {
        if !self.outgoing_call_type_path.exists() {
            return None;
        }
        let Ok(raw) = fs::read_to_string(&self.outgoing_call_type_path) else {
            return None;
        };
        let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) else {
            return None;
        };
        let call_type = val.get("callType").and_then(|v| v.as_str()).map(|s| s.to_string());
        let ts_ms = val.get("timestamp").and_then(|v| v.as_f64()).unwrap_or(0.0);
        if call_type.is_some() && (now_secs() * 1000.0 - ts_ms) < 10_000.0 {
            let _ = fs::remove_file(&self.outgoing_call_type_path);
            return call_type;
        }
        None
    }

    pub fn monitor_calls(self: &Arc<Self>) {
        init_uia_on_thread();
        self.monitoring.store(true, Ordering::Release);
        let mut last_checkbox_count: usize = 0;
        let mut zero_button_count: u32 = 0;
        const ZERO_BUTTON_THRESHOLD: u32 = 3;

        while self.monitoring.load(Ordering::Acquire) {
            let was_running = { self.state.lock().unwrap().zalocall_pid.is_some() };
            if was_running && !self.is_zalocall_running() {
                self.reset_call_state(true, true, "monitored process terminated");
            }

            let cur_pid = { self.state.lock().unwrap().zalocall_pid };
            if cur_pid.is_none() {
                let now = now_secs();
                let should_scan = {
                    let mut st = self.state.lock().unwrap();
                    if now - st.last_zalocall_scan >= 0.9 {
                        st.last_zalocall_scan = now;
                        true
                    } else {
                        false
                    }
                };
                if should_scan {
                    self.find_zalocall_process();
                }
                if self.state.lock().unwrap().zalocall_pid.is_none() {
                    thread::sleep(Duration::from_millis(450));
                    continue;
                }
            }

            let window_exists = if let Some(h) = self.state.lock().unwrap().zalocall_hwnd {
                let hwnd = HWND(h as *mut _);
                unsafe { IsWindow(hwnd).as_bool() && IsWindowVisible(hwnd).as_bool() }
            } else {
                false
            };

            let call_type_from_file = self.read_outgoing_call_type();

            let (is_active_now, has_hwnd_now, is_transitioning, in_5s_transition, active_cached_cnt) = {
                let st = self.state.lock().unwrap();
                let now = now_secs();
                let is_acc = matches!(
                    st.last_action_type.as_deref(),
                    Some("accept") | Some("accept_without_camera")
                );
                let dt = now - st.last_action_time;
                (
                    st.call_active,
                    st.zalocall_hwnd.is_some(),
                    st.call_active && is_acc && dt < 0.2,
                    is_acc && dt < 5.0,
                    st.active_call_checkboxes.len(),
                )
            };

            let checkboxes: Vec<UiaElem> = if (has_hwnd_now && !window_exists) || is_transitioning {
                Vec::new()
            } else {
                let mut query_uia = true;
                if is_active_now && active_cached_cnt > 0 && window_exists {
                    let mut st = self.state.lock().unwrap();
                    if st.active_query_counter % 15 != 0 && !in_5s_transition {
                        query_uia = false;
                    }
                    st.active_query_counter = st.active_query_counter.wrapping_add(1);
                }

                if query_uia {
                    if is_active_now {
                        let cbs = self.find_active_call_checkboxes();
                        if !cbs.is_empty() && !self.check_if_call_is_active(&cbs) {
                            Vec::new()
                        } else {
                            cbs
                        }
                    } else {
                        let mut cbs = self.find_call_checkboxes();
                        if cbs.len() >= 3 && self.check_if_call_is_active(&cbs) {
                            let filtered = self.find_active_call_checkboxes();
                            if filtered.len() >= 2 {
                                cbs = filtered;
                            }
                        }
                        cbs
                    }
                } else {
                    self.state.lock().unwrap().active_call_checkboxes.clone()
                }
            };

            let current_count = checkboxes.len();
            if current_count == 0 {
                zero_button_count += 1;
            } else {
                zero_button_count = 0;
            }

            let mut is_new_incoming_call = false;
            let mut detected_call_type = "audio".to_string();

            if current_count > 0 && last_checkbox_count == 0 && !self.state.lock().unwrap().call_active
            {
                let (deny_btn, accept_btn, no_cam_btn) = self.find_incoming_call_buttons();
                if deny_btn.is_some() && accept_btn.is_some() {
                    self.state.lock().unwrap().incoming_check_cycles = 0;
                    is_new_incoming_call = true;
                    detected_call_type = if no_cam_btn.is_some() {
                        "video".to_string()
                    } else {
                        "audio".to_string()
                    };
                } else {
                    self.state.lock().unwrap().incoming_check_cycles = 2;
                }
            }

            let (cycles, incoming_det, active_det) = {
                let st = self.state.lock().unwrap();
                (st.incoming_check_cycles, st.incoming_call_detected, st.call_active)
            };
            if cycles > 0 && !incoming_det && !active_det {
                let (deny_btn, accept_btn, no_cam_btn) = self.find_incoming_call_buttons();
                if deny_btn.is_some() && accept_btn.is_some() {
                    is_new_incoming_call = true;
                    self.state.lock().unwrap().incoming_check_cycles = 0;
                    detected_call_type = if no_cam_btn.is_some() {
                        "video".to_string()
                    } else {
                        "audio".to_string()
                    };
                } else if cycles == 1 {
                    let has_active_sigs = current_count >= 4
                        && checkboxes.iter().any(|cb| {
                            let comb = format!("{} {}", cb.name.to_lowercase(), cb.auto_id.to_lowercase());
                            ["camera", "video", "cam", "mic", "micro", "kết thúc", "end", "hang"]
                                .iter()
                                .any(|k| comb.contains(k))
                        });
                    if has_active_sigs {
                        self.state.lock().unwrap().incoming_check_cycles = 0;
                    } else {
                        is_new_incoming_call = true;
                        detected_call_type = self
                            .state
                            .lock()
                            .unwrap()
                            .call_type
                            .clone()
                            .unwrap_or_else(|| "audio".to_string());
                        self.state.lock().unwrap().incoming_check_cycles = 0;
                    }
                }
            }
            {
                let mut st = self.state.lock().unwrap();
                if st.incoming_check_cycles > 0 {
                    st.incoming_check_cycles -= 1;
                }
            }

            if self.check_if_call_is_active(&checkboxes) {
                is_new_incoming_call = false;
            }

            let suppress_active_after_deny = {
                let st = self.state.lock().unwrap();
                st.last_action_type.as_deref() == Some("deny")
                    && now_secs() < st.deny_suppress_active_until
            };

            if is_new_incoming_call {
                refresh_keyboard_hook();
                let caller_name = { self.state.lock().unwrap().caller_name.clone() };
                {
                    let mut st = self.state.lock().unwrap();
                    st.incoming_call_detected = true;
                    st.call_active = false;
                    st.call_type = Some(detected_call_type.clone());
                    st.current_checkboxes = checkboxes.clone();
                    st.active_call_checkboxes.clear();
                }
                self.incoming_flag.store(true, Ordering::Release);
                self.call_active_flag.store(false, Ordering::Release);
                self.remember_incoming_details(caller_name.clone(), Some(detected_call_type.clone()));

                let need_ready = {
                    let mut st = self.state.lock().unwrap();
                    if !st.incoming_buttons_ready_announced {
                        st.incoming_buttons_ready_announced = true;
                        true
                    } else {
                        false
                    }
                };
                if need_ready {
                    let msg = if detected_call_type == "video" {
                        "Đã sẵn sàng nhận phím tắt cuộc gọi video đến"
                    } else {
                        "Đã sẵn sàng nhận phím tắt cuộc gọi thoại đến"
                    };
                    self.speak(msg, Some("vi"), false);
                }

                if let Some(ref cn) = caller_name {
                    self.announce_incoming_call(Some(cn), &detected_call_type);
                } else {
                    self.resolve_caller_name_async(detected_call_type.clone());
                }
                if detected_call_type == "video" {
                    self.precache_no_cam_async();
                }
                self.focus_zalocall_window();
            } else {
                let (was_active, inc_det, inc_cyc) = {
                    let st = self.state.lock().unwrap();
                    (st.call_active, st.incoming_call_detected, st.incoming_check_cycles)
                };
                if current_count >= 2
                    && !suppress_active_after_deny
                    && (was_active
                        || self.check_if_call_is_active(&checkboxes)
                        || (!inc_det && inc_cyc == 0))
                {
                    refresh_keyboard_hook();
                    let (pending_name, pending_type) = self.get_pending_incoming_details();
                    let mut speak_connected: Option<String> = None;
                    let mut speak_video_name: Option<String> = None;
                    let mut need_refresh_active = false;

                    {
                        let mut st = self.state.lock().unwrap();
                        if !st.call_active {
                            st.call_active = true;
                            st.incoming_call_detected = false;
                            if st.caller_name.is_none() {
                                st.caller_name = pending_name.clone();
                            }
                            let is_video = call_type_from_file.as_deref() == Some("video")
                                || pending_type.as_deref() == Some("video")
                                || current_count >= 4
                                || st.call_type.as_deref() == Some("video");
                            if is_video {
                                st.call_type = Some("video".to_string());
                                st.camera_on = st.last_action_type.as_deref()
                                    != Some("accept_without_camera");
                            } else {
                                st.call_type = Some("audio".to_string());
                                st.camera_on = false;
                            }
                            st.microphone_on = true;
                            let vn_type = if st.call_type.as_deref() == Some("video") {
                                "video"
                            } else {
                                "thoại"
                            };
                            speak_connected = Some(if let Some(ref cn) = st.caller_name {
                                format!("Đã kết nối cuộc gọi {vn_type} với {cn}")
                            } else {
                                format!("Đã kết nối cuộc gọi {vn_type}")
                            });
                            if is_video && st.caller_name.is_some() && !st.pending_video_incoming_announced {
                                st.pending_video_incoming_announced = true;
                                speak_video_name = st.caller_name.clone();
                            }
                        }

                        let old_type = st.call_type.clone();
                        if let Some(ref ft) = call_type_from_file {
                            st.call_type = Some(ft.clone());
                        } else if current_count >= 5 && st.call_type.as_deref() != Some("video") {
                            st.call_type = Some("video".to_string());
                        } else if st.call_type.is_none() {
                            st.call_type = Some(
                                if current_count >= 5 { "video" } else { "audio" }.to_string(),
                            );
                        }
                        if old_type.as_deref() != Some("video")
                            && st.call_type.as_deref() == Some("video")
                        {
                            if st.caller_name.is_none() {
                                st.caller_name = pending_name;
                            }
                            if st.last_action_type.as_deref() != Some("accept_without_camera") {
                                st.camera_on = true;
                            }
                        }
                        if st.active_call_checkboxes.len() != current_count {
                            need_refresh_active = true;
                        }
                    }

                    self.call_active_flag.store(true, Ordering::Release);
                    self.incoming_flag.store(false, Ordering::Release);
                    if let Some(msg) = speak_connected {
                        self.speak(&msg, Some("vi"), false);
                    }
                    if let Some(name) = speak_video_name {
                        self.announce_incoming_call(Some(&name), "video");
                    }
                    if need_refresh_active {
                        self.set_active_call_checkboxes(checkboxes.clone());
                        self.sync_active_states_async();
                    }
                } else if current_count == 0 && zero_button_count >= ZERO_BUTTON_THRESHOLD {
                    let (was_any, in_grace) = {
                        let st = self.state.lock().unwrap();
                        let any_state = last_checkbox_count > 0
                            || st.call_active
                            || st.incoming_call_detected;
                        let grace = matches!(
                            st.last_action_type.as_deref(),
                            Some("accept") | Some("accept_without_camera")
                        ) && (now_secs() - st.last_action_time) < 5.0;
                        (any_state, grace)
                    };
                    if was_any && !in_grace {
                        self.reset_call_state(true, true, "call ended");
                        zero_button_count = 0;
                    }
                } else if current_count > 0 && zero_button_count > 0 {
                    zero_button_count = 0;
                }
            }

            last_checkbox_count = current_count;
            let (inc_f, act_f) = (
                self.incoming_flag.load(Ordering::Relaxed),
                self.call_active_flag.load(Ordering::Relaxed),
            );
            if inc_f || act_f || current_count > 0 {
                thread::sleep(Duration::from_millis(30));
            } else {
                thread::sleep(Duration::from_millis(350));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_elem(left: i32, top: i32, ctrl: i32) -> UiaElem {
        UiaElem {
            rect: RECT {
                left,
                top,
                right: left + 44,
                bottom: top + 44,
            },
            control_type: ctrl,
            name: String::new(),
            auto_id: String::new(),
            toggle_state: None,
            legacy_state: None,
        }
    }

    #[test]
    fn test_caller_name_from_title() {
        assert_eq!(
            CallHandler::extract_caller_name_from_title("Cuộc gọi đến từ Minh Trí"),
            Some("Minh Trí".to_string())
        );
        assert_eq!(
            CallHandler::extract_caller_name_from_title("Nguyễn An - Zalo Call"),
            Some("Nguyễn An".to_string())
        );
        assert_eq!(CallHandler::extract_caller_name_from_title("Zalo Call"), None);
    }

    #[test]
    fn test_classify_active_audio_and_video() {
        let win = RECT {
            left: 100,
            top: 100,
            right: 900,
            bottom: 700,
        };
        // Centered bottom row of 4 controls (x inside 300..700): 0,1,2,3
        let audio_cbs = vec![
            mk_elem(320, 620, CTRL_CHECKBOX),
            mk_elem(400, 620, CTRL_CHECKBOX),
            mk_elem(480, 620, CTRL_CHECKBOX),
            mk_elem(560, 620, CTRL_CHECKBOX),
        ];
        let (cam, end, mic) =
            CallHandler::classify_active_call_buttons_pure(&audio_cbs, Some(win), Some("audio"));
        assert!(cam.is_none());
        assert_eq!(end.unwrap().rect.left, 480);
        assert_eq!(mic.unwrap().rect.left, 560);

        let (vcam, vend, vmic) =
            CallHandler::classify_active_call_buttons_pure(&audio_cbs, Some(win), Some("video"));
        assert_eq!(vcam.unwrap().rect.left, 320);
        assert_eq!(vend.unwrap().rect.left, 480);
        assert_eq!(vmic.unwrap().rect.left, 560);
    }

    #[test]
    fn test_filter_incoming_buttons() {
        let root = RECT {
            left: 0,
            top: 0,
            right: 400,
            bottom: 500,
        };
        let elems = vec![
            mk_elem(100, 380, CTRL_CHECKBOX), // CheckBox[0] Deny
            mk_elem(240, 380, CTRL_CHECKBOX), // CheckBox[1] Accept
            mk_elem(100, 440, CTRL_BUTTON),   // Button[0]
            mk_elem(240, 440, CTRL_BUTTON),   // Button[1] NoCam
        ];
        let (d, a, nc) = CallHandler::filter_incoming_buttons(&root, elems);
        assert_eq!(d.unwrap().rect.left, 100);
        assert_eq!(a.unwrap().rect.left, 240);
        assert_eq!(nc.unwrap().rect.top, 440);
    }
}

