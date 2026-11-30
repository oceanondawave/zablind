#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod installer;

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::thread;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, COLORREF, ERROR_ALREADY_EXISTS, HINSTANCE, HWND, LPARAM, LRESULT,
    WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    CreateFontW, GetStockObject, GetSysColor, GetSysColorBrush, SetBkColor, SetTextColor,
    CLEARTYPE_QUALITY, COLOR_BTNFACE, COLOR_WINDOWTEXT, DEFAULT_GUI_FONT, HBRUSH, HDC, HFONT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, GetFocus, GetKeyState, SetActiveWindow, SetFocus, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallWindowProcW, CreateIconFromResourceEx, CreateWindowExW, DestroyWindow, DispatchMessageW,
    FindWindowW, GetMessageW, GetParent, GetSystemMetrics, LoadCursorW, LoadIconW,
    LookupIconIdFromDirectoryEx, MessageBoxW, PostMessageW, PostQuitMessage, RegisterClassW,
    SendMessageW, SetForegroundWindow, SetWindowLongPtrW, SetWindowTextW, ShowWindow,
    TranslateMessage, BS_DEFPUSHBUTTON, ES_CENTER, ES_MULTILINE, ES_READONLY, GWLP_WNDPROC,
    HICON, IDC_ARROW, IDI_APPLICATION, ICON_BIG, ICON_SMALL, LR_DEFAULTCOLOR, MB_ICONERROR,
    MB_ICONINFORMATION, MB_ICONWARNING, MB_OK, MSG, SM_CXSCREEN, SM_CYSCREEN, SW_RESTORE,
    SW_SHOWNORMAL, WA_INACTIVE, WM_ACTIVATE, WM_COMMAND, WM_CTLCOLOREDIT, WM_CTLCOLORSTATIC,
    WM_DESTROY, WM_KEYDOWN, WM_SETFONT, WM_SETICON, WM_USER, WNDCLASSW, WNDPROC, WS_CAPTION,
    WS_CHILD, WS_MINIMIZEBOX, WS_OVERLAPPED, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE,
};

use zablind_core::paths::to_wide;
use zablind_core::tts::speak_accessible_sync;

use crate::installer::{
    assets::{FAVICON_ICO, ZABLIND_VERSION},
    install_zablind_core, uninstall_zablind_core, InstallResult,
};

const ID_TITLE: i32 = 101;
const ID_DESC: i32 = 102;
const ID_STATUS: i32 = 103;
const ID_COPY: i32 = 104;
const ID_BTN_INSTALL: i32 = 201;
const ID_BTN_UNINSTALL: i32 = 202;
const ID_BTN_EXIT: i32 = 203;

const WM_APP_STATUS: u32 = WM_USER + 10;
const WM_APP_INSTALL_DONE: u32 = WM_USER + 11;
const WM_APP_UNINSTALL_DONE: u32 = WM_USER + 12;

struct UiHandles {
    title: isize,
    btn1: isize,
    btn2: isize,
    btn3: isize,
    status: isize,
    tab_order: Vec<isize>,
    orig_procs: HashMap<isize, isize>,
}

static UI: OnceLock<Mutex<UiHandles>> = OnceLock::new();
static BUSY: AtomicBool = AtomicBool::new(false);

fn current_year_approx() -> u32 {
    // Windows FILETIME -> year, cleanly without external time crate
    use windows::Win32::Foundation::SYSTEMTIME;
    use windows::Win32::System::SystemInformation::GetLocalTime;
    unsafe {
        let st: SYSTEMTIME = GetLocalTime();
        st.wYear as u32
    }
}

fn load_icon_from_ico(ico_bytes: &[u8]) -> Option<HICON> {
    if ico_bytes.len() < 22 {
        return None;
    }
    unsafe {
        let offset = LookupIconIdFromDirectoryEx(ico_bytes.as_ptr(), true, 32, 32, LR_DEFAULTCOLOR);
        if offset <= 0 || (offset as usize) >= ico_bytes.len() {
            return None;
        }
        let icon_slice = &ico_bytes[offset as usize..];
        CreateIconFromResourceEx(
            icon_slice,
            true,
            0x00030000,
            32,
            32,
            LR_DEFAULTCOLOR,
        )
        .ok()
    }
}

fn set_status_on_ui(text: &str) {
    let status_str = format!("Trạng thái: {text}");
    let (h_status, h_title) = {
        let ui = UI.get().unwrap().lock().unwrap();
        (HWND(ui.status as *mut _), HWND(ui.title as *mut _))
    };
    let w = to_wide(&status_str);
    unsafe {
        let _ = SetWindowTextW(h_status, PCWSTR(w.as_ptr()));
        speak_accessible_sync(&status_str, true);
        if !h_title.0.is_null() {
            let _ = SetFocus(h_title);
        }
        let _ = SetFocus(h_status);
    }
}

fn post_status(main_hwnd: isize, text: &str) {
    let boxed = Box::into_raw(Box::new(text.to_string()));
    unsafe {
        let _ = PostMessageW(
            HWND(main_hwnd as *mut _),
            WM_APP_STATUS,
            WPARAM(0),
            LPARAM(boxed as isize),
        );
    }
}

fn set_buttons_enabled(enabled: bool) {
    let (b1, b2, b3) = {
        let ui = UI.get().unwrap().lock().unwrap();
        (HWND(ui.btn1 as *mut _), HWND(ui.btn2 as *mut _), HWND(ui.btn3 as *mut _))
    };
    unsafe {
        let _ = EnableWindow(b1, enabled);
        let _ = EnableWindow(b2, enabled);
        let _ = EnableWindow(b3, enabled);
    }
}

unsafe extern "system" fn ctrl_subclass_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let h_raw = hwnd.0 as isize;
    if msg == WM_KEYDOWN {
        let vk = wparam.0 as u16;
        if vk == 0x09 {
            // VK_TAB
            let shift = (GetKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0;
            let next_hwnd = {
                let ui = UI.get().unwrap().lock().unwrap();
                if let Some(idx) = ui.tab_order.iter().position(|&h| h == h_raw) {
                    let len = ui.tab_order.len();
                    let next_idx = if shift {
                        (idx + len - 1) % len
                    } else {
                        (idx + 1) % len
                    };
                    Some(ui.tab_order[next_idx])
                } else {
                    None
                }
            };
            if let Some(nh) = next_hwnd {
                let _ = SetFocus(HWND(nh as *mut _));
            }
            return LRESULT(0);
        } else if vk == 0x0D {
            // VK_RETURN
            let ctrl_id = {
                let ui = UI.get().unwrap().lock().unwrap();
                if h_raw == ui.btn1 {
                    ID_BTN_INSTALL
                } else if h_raw == ui.btn2 {
                    ID_BTN_UNINSTALL
                } else if h_raw == ui.btn3 {
                    ID_BTN_EXIT
                } else {
                    0
                }
            };
            if ctrl_id > 0 {
                if let Ok(parent) = GetParent(hwnd) {
                    let _ = PostMessageW(parent, WM_COMMAND, WPARAM(ctrl_id as usize), LPARAM(h_raw));
                }
            }
            return LRESULT(0);
        }
    }

    let orig = {
        let ui = UI.get().unwrap().lock().unwrap();
        ui.orig_procs.get(&h_raw).copied().unwrap_or(0)
    };
    if orig != 0 {
        let proc_fn: WNDPROC = Some(std::mem::transmute::<isize, unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT>(orig));
        return CallWindowProcW(proc_fn, hwnd, msg, wparam, lparam);
    }
    LRESULT(0)
}

unsafe extern "system" fn main_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_COMMAND => {
            let cid = (wparam.0 & 0xFFFF) as i32;
            match cid {
                ID_BTN_INSTALL => {
                    if BUSY.swap(true, Ordering::AcqRel) {
                        return LRESULT(0);
                    }
                    set_buttons_enabled(false);
                    let m = hwnd.0 as isize;
                    thread::spawn(move || {
                        let res = install_zablind_core(&|s| post_status(m, s));
                        let code = match res {
                            InstallResult::Success => 0usize,
                            InstallResult::ZaloDownloadFailed => 1usize,
                            InstallResult::IntegrityLocked => 2usize,
                            InstallResult::Failed => 3usize,
                        };
                        let _ = PostMessageW(HWND(m as *mut _), WM_APP_INSTALL_DONE, WPARAM(code), LPARAM(0));
                    });
                }
                ID_BTN_UNINSTALL => {
                    if BUSY.swap(true, Ordering::AcqRel) {
                        return LRESULT(0);
                    }
                    set_buttons_enabled(false);
                    let m = hwnd.0 as isize;
                    thread::spawn(move || {
                        let ok = uninstall_zablind_core(&|s| post_status(m, s));
                        let _ = PostMessageW(
                            HWND(m as *mut _),
                            WM_APP_UNINSTALL_DONE,
                            WPARAM(if ok { 1 } else { 0 }),
                            LPARAM(0),
                        );
                    });
                }
                ID_BTN_EXIT => {
                    let _ = DestroyWindow(hwnd);
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_APP_STATUS => {
            if lparam.0 != 0 {
                let s = Box::from_raw(lparam.0 as *mut String);
                set_status_on_ui(&s);
            }
            LRESULT(0)
        }
        WM_APP_INSTALL_DONE => {
            BUSY.store(false, Ordering::Release);
            set_buttons_enabled(true);
            match wparam.0 {
                1 => {
                    set_status_on_ui("Không thể tải tự động Zalo 26.11.12!");
                    let msg_w = to_wide("Không thể tự động tải hoặc cài đặt Zalo 26.11.12 tương thích.\n\nVui lòng kiểm tra kết nối mạng hoặc tải thủ công Zalo 26.11.12 theo liên kết trên trang chủ Zablind, cài đặt xong rồi mở lại bộ cài Zablind.");
                    let cap_w = to_wide("Lỗi tải Zalo tương thích");
                    MessageBoxW(hwnd, PCWSTR(msg_w.as_ptr()), PCWSTR(cap_w.as_ptr()), MB_OK | MB_ICONERROR);
                }
                2 => {
                    set_status_on_ui("Zalo phiên bản mới chưa hỗ trợ!");
                    let msg_w = to_wide("Phiên bản Zalo này (từ 26.11.20 trở lên) đã khóa tệp hệ thống nên Zablind chưa hỗ trợ trực tiếp.\n\nVui lòng cài bản Zalo cũ hơn (26.11.12 trở xuống) rồi cài lại Zablind.");
                    let cap_w = to_wide("Không tương thích phiên bản Zalo");
                    MessageBoxW(hwnd, PCWSTR(msg_w.as_ptr()), PCWSTR(cap_w.as_ptr()), MB_OK | MB_ICONWARNING);
                }
                0 => {
                    set_status_on_ui("Cài đặt thành công!");
                    let msg_w = to_wide("Cài đặt Zablind thành công!");
                    let cap_w = to_wide("Thông báo");
                    MessageBoxW(hwnd, PCWSTR(msg_w.as_ptr()), PCWSTR(cap_w.as_ptr()), MB_OK | MB_ICONINFORMATION);
                }
                _ => {
                    set_status_on_ui("Cài đặt thất bại!");
                    let msg_w = to_wide("Cài đặt Zablind thất bại!");
                    let cap_w = to_wide("Lỗi");
                    MessageBoxW(hwnd, PCWSTR(msg_w.as_ptr()), PCWSTR(cap_w.as_ptr()), MB_OK | MB_ICONERROR);
                }
            }
            let b3 = { UI.get().unwrap().lock().unwrap().btn3 };
            let _ = SetFocus(HWND(b3 as *mut _));
            LRESULT(0)
        }
        WM_APP_UNINSTALL_DONE => {
            BUSY.store(false, Ordering::Release);
            set_buttons_enabled(true);
            if wparam.0 == 1 {
                set_status_on_ui("Gỡ cài đặt thành công!");
                let msg_w = to_wide("Gỡ cài đặt Zablind thành công!");
                let cap_w = to_wide("Thông báo");
                MessageBoxW(hwnd, PCWSTR(msg_w.as_ptr()), PCWSTR(cap_w.as_ptr()), MB_OK | MB_ICONINFORMATION);
            } else {
                set_status_on_ui("Gỡ cài đặt thất bại!");
                let msg_w = to_wide("Gỡ cài đặt Zablind thất bại!");
                let cap_w = to_wide("Lỗi");
                MessageBoxW(hwnd, PCWSTR(msg_w.as_ptr()), PCWSTR(cap_w.as_ptr()), MB_OK | MB_ICONERROR);
            }
            let b3 = { UI.get().unwrap().lock().unwrap().btn3 };
            let _ = SetFocus(HWND(b3 as *mut _));
            LRESULT(0)
        }
        WM_ACTIVATE => {
            let state = (wparam.0 & 0xFFFF) as u32;
            if state != WA_INACTIVE {
                if let Some(ui_lock) = UI.get() {
                    if let Ok(ui) = ui_lock.lock() {
                        let cur = GetFocus().0 as isize;
                        if !ui.tab_order.is_empty() && !ui.tab_order.contains(&cur) && ui.title != 0 {
                            let _ = SetFocus(HWND(ui.title as *mut _));
                        }
                    }
                }
            }
            LRESULT(0)
        }
        WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT => {
            let hdc = HDC(wparam.0 as *mut _);
            SetTextColor(hdc, COLORREF(GetSysColor(COLOR_WINDOWTEXT)));
            SetBkColor(hdc, COLORREF(GetSysColor(COLOR_BTNFACE)));
            let brush: HBRUSH = GetSysColorBrush(COLOR_BTNFACE);
            LRESULT(brush.0 as isize)
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => windows::Win32::UI::WindowsAndMessaging::DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn create_segoe_font(height: i32, bold: bool) -> HFONT {
    unsafe {
        let face = to_wide("Segoe UI");
        let hfont = CreateFontW(
            height,
            0,
            0,
            0,
            if bold { 700 } else { 400 },
            0,
            0,
            0,
            1,
            0,
            0,
            CLEARTYPE_QUALITY.0 as u32,
            0,
            PCWSTR(face.as_ptr()),
        );
        if hfont.0.is_null() {
            HFONT(GetStockObject(DEFAULT_GUI_FONT).0)
        } else {
            hfont
        }
    }
}

fn main() {
    let class_name = to_wide("ZablindInstallerClass");
    let mutex_name = to_wide("Local\\ZablindInstallerMutex");

    let mutex_handle = unsafe {
        match CreateMutexW(None, true, PCWSTR(mutex_name.as_ptr())) {
            Ok(h) => {
                if GetLastError() == ERROR_ALREADY_EXISTS {
                    let _ = CloseHandle(h);
                    if let Ok(existing) = FindWindowW(PCWSTR(class_name.as_ptr()), PCWSTR::null()) {
                        if !existing.0.is_null() {
                            let _ = ShowWindow(existing, SW_RESTORE);
                            let _ = SetForegroundWindow(existing);
                        }
                    }
                    std::process::exit(0);
                }
                Some(h)
            }
            Err(_) => None,
        }
    };

    unsafe {
        let hinst = HINSTANCE(GetModuleHandleW(None).unwrap_or_default().0);
        let hicon = load_icon_from_ico(FAVICON_ICO)
            .unwrap_or_else(|| LoadIconW(None, IDI_APPLICATION).unwrap_or_default());

        let wc = WNDCLASSW {
            lpfnWndProc: Some(main_wnd_proc),
            hInstance: hinst,
            lpszClassName: PCWSTR(class_name.as_ptr()),
            hbrBackground: HBRUSH((COLOR_BTNFACE.0 as isize + 1) as *mut c_void),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hIcon: hicon,
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);

        let screen_w = GetSystemMetrics(SM_CXSCREEN);
        let screen_h = GetSystemMetrics(SM_CYSCREEN);
        let width = 450;
        let height = 330;
        let x = (screen_w - width) / 2;
        let y = (screen_h - height) / 2;

        let win_title = to_wide(&format!("Bộ cài đặt Zablind v{ZABLIND_VERSION}"));
        let hwnd = CreateWindowExW(
            Default::default(),
            PCWSTR(class_name.as_ptr()),
            PCWSTR(win_title.as_ptr()),
            WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX,
            x,
            y,
            width,
            height,
            None,
            None,
            hinst,
            None,
        )
        .expect("CreateWindowExW failed");

        let _ = SendMessageW(hwnd, WM_SETICON, WPARAM(ICON_BIG as usize), LPARAM(hicon.0 as isize));
        let _ = SendMessageW(hwnd, WM_SETICON, WPARAM(ICON_SMALL as usize), LPARAM(hicon.0 as isize));

        let hfont = create_segoe_font(-13, false);
        let hfont_title = create_segoe_font(-17, true);

        let edit_cls = to_wide("EDIT");
        let btn_cls = to_wide("BUTTON");
        let edit_style = WS_CHILD
            | WS_VISIBLE
            | WS_TABSTOP
            | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(
                (ES_READONLY | ES_CENTER | ES_MULTILINE) as u32,
            );

        let t_txt = to_wide(&format!("BỘ CÀI ĐẶT ZABLIND v{ZABLIND_VERSION}"));
        let h_title = CreateWindowExW(
            Default::default(),
            PCWSTR(edit_cls.as_ptr()),
            PCWSTR(t_txt.as_ptr()),
            edit_style,
            10,
            15,
            410,
            25,
            hwnd,
            windows::Win32::UI::WindowsAndMessaging::HMENU(ID_TITLE as isize as *mut _),
            hinst,
            None,
        )
        .unwrap();
        let _ = SendMessageW(h_title, WM_SETFONT, WPARAM(hfont_title.0 as usize), LPARAM(1));

        let d_txt = to_wide("Vui lòng chọn một tùy chọn bên dưới:");
        let h_desc = CreateWindowExW(
            Default::default(),
            PCWSTR(edit_cls.as_ptr()),
            PCWSTR(d_txt.as_ptr()),
            edit_style,
            10,
            45,
            410,
            20,
            hwnd,
            windows::Win32::UI::WindowsAndMessaging::HMENU(ID_DESC as isize as *mut _),
            hinst,
            None,
        )
        .unwrap();
        let _ = SendMessageW(h_desc, WM_SETFONT, WPARAM(hfont.0 as usize), LPARAM(1));

        let b1_txt = to_wide("1. Cài đặt / Cài đặt lại");
        let hwnd_btn1 = CreateWindowExW(
            Default::default(),
            PCWSTR(btn_cls.as_ptr()),
            PCWSTR(b1_txt.as_ptr()),
            WS_CHILD
                | WS_VISIBLE
                | WS_TABSTOP
                | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(BS_DEFPUSHBUTTON as u32),
            100,
            80,
            230,
            40,
            hwnd,
            windows::Win32::UI::WindowsAndMessaging::HMENU(ID_BTN_INSTALL as isize as *mut _),
            hinst,
            None,
        )
        .unwrap();
        let _ = SendMessageW(hwnd_btn1, WM_SETFONT, WPARAM(hfont.0 as usize), LPARAM(1));

        let b2_txt = to_wide("2. Gỡ cài đặt Zablind");
        let hwnd_btn2 = CreateWindowExW(
            Default::default(),
            PCWSTR(btn_cls.as_ptr()),
            PCWSTR(b2_txt.as_ptr()),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP,
            100,
            130,
            230,
            40,
            hwnd,
            windows::Win32::UI::WindowsAndMessaging::HMENU(ID_BTN_UNINSTALL as isize as *mut _),
            hinst,
            None,
        )
        .unwrap();
        let _ = SendMessageW(hwnd_btn2, WM_SETFONT, WPARAM(hfont.0 as usize), LPARAM(1));

        let b3_txt = to_wide("3. Thoát");
        let hwnd_btn3 = CreateWindowExW(
            Default::default(),
            PCWSTR(btn_cls.as_ptr()),
            PCWSTR(b3_txt.as_ptr()),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP,
            100,
            180,
            230,
            30,
            hwnd,
            windows::Win32::UI::WindowsAndMessaging::HMENU(ID_BTN_EXIT as isize as *mut _),
            hinst,
            None,
        )
        .unwrap();
        let _ = SendMessageW(hwnd_btn3, WM_SETFONT, WPARAM(hfont.0 as usize), LPARAM(1));

        let s_txt = to_wide("Trạng thái: Sẵn sàng");
        let hwnd_status = CreateWindowExW(
            Default::default(),
            PCWSTR(edit_cls.as_ptr()),
            PCWSTR(s_txt.as_ptr()),
            edit_style,
            10,
            230,
            410,
            20,
            hwnd,
            windows::Win32::UI::WindowsAndMessaging::HMENU(ID_STATUS as isize as *mut _),
            hinst,
            None,
        )
        .unwrap();
        let _ = SendMessageW(hwnd_status, WM_SETFONT, WPARAM(hfont.0 as usize), LPARAM(1));

        let c_txt = to_wide(&format!("Minh Tri Nguyen © {}", current_year_approx()));
        let h_copy = CreateWindowExW(
            Default::default(),
            PCWSTR(edit_cls.as_ptr()),
            PCWSTR(c_txt.as_ptr()),
            edit_style,
            10,
            260,
            410,
            20,
            hwnd,
            windows::Win32::UI::WindowsAndMessaging::HMENU(ID_COPY as isize as *mut _),
            hinst,
            None,
        )
        .unwrap();
        let _ = SendMessageW(h_copy, WM_SETFONT, WPARAM(hfont.0 as usize), LPARAM(1));

        let tab_order = vec![
            h_title.0 as isize,
            h_desc.0 as isize,
            hwnd_btn1.0 as isize,
            hwnd_btn2.0 as isize,
            hwnd_btn3.0 as isize,
            hwnd_status.0 as isize,
            h_copy.0 as isize,
        ];

        let mut orig_procs = HashMap::new();
        for &ctrl in &tab_order {
            let orig = SetWindowLongPtrW(
                HWND(ctrl as *mut _),
                GWLP_WNDPROC,
                ctrl_subclass_proc as *const () as isize,
            );
            orig_procs.insert(ctrl, orig);
        }

        let _ = UI.set(Mutex::new(UiHandles {
            title: h_title.0 as isize,
            btn1: hwnd_btn1.0 as isize,
            btn2: hwnd_btn2.0 as isize,
            btn3: hwnd_btn3.0 as isize,
            status: hwnd_status.0 as isize,
            tab_order,
            orig_procs,
        }));

        let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetActiveWindow(hwnd);
        let _ = SetFocus(h_title);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        if let Some(mh) = mutex_handle {
            let _ = CloseHandle(mh);
        }
    }
}
