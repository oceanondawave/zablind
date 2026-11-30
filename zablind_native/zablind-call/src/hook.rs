use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::Duration;
use windows::Win32::Foundation::{HINSTANCE, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetMessageW, PostThreadMessageW, SetWindowsHookExW,
    TranslateMessage, UnhookWindowsHookEx, HHOOK, KBDLLHOOKSTRUCT, MSG, WH_KEYBOARD_LL, WM_KEYDOWN,
    WM_KEYUP, WM_QUIT, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_USER,
};

use crate::call_handler::CallHandler;

const WM_HOOK_REFRESH: u32 = WM_USER + 101;

static HANDLER_REF: OnceLock<Arc<CallHandler>> = OnceLock::new();
static HOOK_HANDLE: AtomicIsize = AtomicIsize::new(0);
static HOOK_THREAD_ID: AtomicU32 = AtomicU32::new(0);
static SUPPRESSED_VKS: Mutex<[bool; 256]> = Mutex::new([false; 256]);

unsafe extern "system" fn low_level_keyboard_proc(
    n_code: i32,
    w_param: WPARAM,
    l_param: LPARAM,
) -> LRESULT {
    if n_code >= 0 && l_param.0 != 0 {
        let kb = &*(l_param.0 as *const KBDLLHOOKSTRUCT);
        let vk = kb.vkCode as usize;
        let msg = w_param.0 as u32;

        if vk < 256 {
            if msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN {
                // Fast check: only intercept our 5 keys (A=0x41, C=0x43, D=0x44, E=0x45, M=0x4D)
                if matches!(vk, 0x41 | 0x43 | 0x44 | 0x45 | 0x4D) {
                    let ctrl = (GetAsyncKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0;
                    let shift = (GetAsyncKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0;
                    let alt = (GetAsyncKeyState(VK_MENU.0 as i32) as u16 & 0x8000) != 0;
                    let win_ = ((GetAsyncKeyState(VK_LWIN.0 as i32) as u16 & 0x8000) != 0)
                        || ((GetAsyncKeyState(VK_RWIN.0 as i32) as u16 & 0x8000) != 0);

                    if let Some(handler) = HANDLER_REF.get() {
                        if handler.native_hook_dispatch(vk as u32, ctrl, shift, alt, win_) {
                            if let Ok(mut sup) = SUPPRESSED_VKS.lock() {
                                sup[vk] = true;
                            }
                            return LRESULT(1);
                        }
                    }
                }
            } else if msg == WM_KEYUP || msg == WM_SYSKEYUP {
                if let Ok(mut sup) = SUPPRESSED_VKS.lock() {
                    if sup[vk] {
                        sup[vk] = false;
                        return LRESULT(1);
                    }
                }
            }
        }
    }

    let hh = HOOK_HANDLE.load(Ordering::Relaxed);
    CallNextHookEx(HHOOK(hh as *mut _), n_code, w_param, l_param)
}

pub fn install_keyboard_hook(handler: Arc<CallHandler>) -> bool {
    let _ = HANDLER_REF.set(handler);
    if HOOK_THREAD_ID.load(Ordering::Acquire) != 0 {
        return true;
    }

    let (tx, rx) = std::sync::mpsc::sync_channel::<bool>(1);
    thread::Builder::new()
        .name("NativeKeyHook".to_string())
        .spawn(move || unsafe {
            let mut hk = SetWindowsHookExW(
                WH_KEYBOARD_LL,
                Some(low_level_keyboard_proc),
                HINSTANCE::default(),
                0,
            );
            if hk.is_err() {
                if let Ok(hmod) = GetModuleHandleW(None) {
                    hk = SetWindowsHookExW(
                        WH_KEYBOARD_LL,
                        Some(low_level_keyboard_proc),
                        HINSTANCE(hmod.0),
                        0,
                    );
                }
            }

            let Ok(hook_handle) = hk else {
                eprintln!("[WARNING] SetWindowsHookExW failed");
                let _ = tx.send(false);
                return;
            };

            HOOK_HANDLE.store(hook_handle.0 as isize, Ordering::Release);
            let tid = GetCurrentThreadId();
            HOOK_THREAD_ID.store(tid, Ordering::Release);
            let _ = tx.send(true);
            println!("[OK] Native 64-bit WH_KEYBOARD_LL hook installed (Rust).");

            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                if msg.message == WM_HOOK_REFRESH {
                    let old = HOOK_HANDLE.swap(0, Ordering::AcqRel);
                    if old != 0 {
                        let _ = UnhookWindowsHookEx(HHOOK(old as *mut _));
                    }
                    let new_hk = SetWindowsHookExW(
                        WH_KEYBOARD_LL,
                        Some(low_level_keyboard_proc),
                        HINSTANCE::default(),
                        0,
                    )
                    .or_else(|_| {
                        let hmod = GetModuleHandleW(None).unwrap_or_default();
                        SetWindowsHookExW(
                            WH_KEYBOARD_LL,
                            Some(low_level_keyboard_proc),
                            HINSTANCE(hmod.0),
                            0,
                        )
                    });
                    if let Ok(h) = new_hk {
                        HOOK_HANDLE.store(h.0 as isize, Ordering::Release);
                    }
                } else {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }

            let old = HOOK_HANDLE.swap(0, Ordering::AcqRel);
            if old != 0 {
                let _ = UnhookWindowsHookEx(HHOOK(old as *mut _));
            }
            HOOK_THREAD_ID.store(0, Ordering::Release);
        })
        .ok();

    rx.recv_timeout(Duration::from_secs(3)).unwrap_or(false)
}

pub fn refresh_keyboard_hook() {
    let tid = HOOK_THREAD_ID.load(Ordering::Acquire);
    if tid != 0 {
        unsafe {
            let _ = PostThreadMessageW(tid, WM_HOOK_REFRESH, WPARAM(0), LPARAM(0));
        }
    }
}

pub fn stop_keyboard_hook() {
    let tid = HOOK_THREAD_ID.load(Ordering::Acquire);
    if tid != 0 {
        unsafe {
            let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0));
        }
    }
}
