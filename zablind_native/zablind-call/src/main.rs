#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod call_handler;
mod hook;
mod patcher;
mod uia;

use std::fs;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS};
use windows::Win32::System::Console::{AttachConsole, AllocConsole, ATTACH_PARENT_PROCESS};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::HiDpi::{SetProcessDpiAwareness, PROCESS_PER_MONITOR_DPI_AWARE};
use windows::Win32::UI::WindowsAndMessaging::SetProcessDPIAware;

use zablind_core::paths::{extract_show_console, get_zablind_dir, to_wide};
use zablind_core::process::{is_pid_running, is_process_running, kill_zalo_processes};

fn now_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn should_show_console() -> bool {
    if let Some(assets) = patcher::find_zablind_assets() {
        let cfg = assets.join("zablind").join("config.js");
        if let Ok(text) = fs::read_to_string(cfg) {
            return extract_show_console(&text);
        }
    }
    false
}

fn setup_dpi_awareness() {
    unsafe {
        if SetProcessDpiAwareness(PROCESS_PER_MONITOR_DPI_AWARE).is_err() {
            let _ = SetProcessDPIAware();
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let is_patch_once = args.iter().any(|a| a == "patch-once");

    unsafe {
        if is_patch_once || args.iter().any(|a| a == "--version" || a == "-v") {
            let _ = AttachConsole(ATTACH_PARENT_PROCESS);
        } else if should_show_console() {
            let _ = AllocConsole();
        }
    }

    setup_dpi_awareness();

    if args.iter().any(|a| a == "--version" || a == "-v") {
        println!("ZablindCallHandler Native Rust v{}", env!("CARGO_PKG_VERSION"));
        std::process::exit(0);
    }

    if is_patch_once {
        println!("[PATCH-ONCE] Running Zalo patch once synchronously...");
        let ok = patcher::run_zalo_patch(None, true);
        if ok {
            println!("[PATCH-ONCE] Patch applied successfully.");
            std::process::exit(0);
        } else if patcher::LAST_PATCH_BLOCKED_BY_INTEGRITY.load(Ordering::Acquire) {
            println!("[PATCH-ONCE] Patch skipped: Zalo version has ELECTRONASAR integrity lock.");
            std::process::exit(2);
        } else {
            println!("[PATCH-ONCE] Patching failed or not needed.");
            std::process::exit(1);
        }
    }

    // Acquire single-instance mutex (retry up to 5 seconds like Python)
    let mutex_name = to_wide("Local\\ZablindCallHandlerMutex");
    let mut mutex_handle = None;
    for _ in 0..25 {
        unsafe {
            match CreateMutexW(None, true, PCWSTR(mutex_name.as_ptr())) {
                Ok(h) => {
                    if GetLastError() == ERROR_ALREADY_EXISTS {
                        let _ = CloseHandle(h);
                    } else {
                        mutex_handle = Some(h);
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        thread::sleep(Duration::from_millis(200));
    }

    if mutex_handle.is_none() {
        println!("Another instance of Zablind Call Handler is already running. Exiting.");
        std::process::exit(0);
    }

    let parent_pid: Option<u32> = args.get(1).and_then(|s| s.parse::<u32>().ok());

    let handler = call_handler::CallHandler::new();
    patcher::cleanup_old_executable();
    patcher::register_startup();
    patcher::start_watchdog_thread(Arc::clone(&handler));
    patcher::start_ram_optimizer_thread(Arc::clone(&handler));
    patcher::start_updater_thread(Arc::clone(&handler));
    patcher::start_update_request_checker(Arc::clone(&handler));
    patcher::start_zalo_patcher_thread(Arc::clone(&handler));

    if !handler.initialize_automation() {
        eprintln!("ERROR: Failed to initialize UI Automation.");
        std::process::exit(1);
    }

    hook::install_keyboard_hook(Arc::clone(&handler));

    let h_mon = Arc::clone(&handler);
    thread::Builder::new()
        .name("CallMonitor".to_string())
        .spawn(move || h_mon.monitor_calls())
        .ok();

    let mut no_zalo_cycles: u32 = 0;
    let mut updater_was_active = false;
    let mut zalo_ever_seen = false;
    let mut zalo_was_alive_prev = true;
    let quit_file = get_zablind_dir().join("zablind_quit.json");

    loop {
        thread::sleep(Duration::from_secs(2));

        // 1. Check zablind_quit.json IPC
        if quit_file.is_file() {
            let mut is_valid = false;
            if let Ok(raw) = fs::read_to_string(&quit_file) {
                if let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) {
                    let ts = val.get("timestamp").and_then(|v| v.as_f64()).unwrap_or(0.0) / 1000.0;
                    if (now_secs() - ts).abs() < 10.0 {
                        is_valid = true;
                    }
                }
            }
            let _ = fs::write(&quit_file, "{}");
            let _ = fs::remove_file(&quit_file);
            if is_valid {
                println!("[ROOT] Quit request valid. Terminating Zalo...");
                kill_zalo_processes();
                handler.stop();
                break;
            }
        }

        // 2. Check if Zalo process or parent PID is running
        let mut zalo_exists = parent_pid.is_some_and(is_pid_running);
        if !zalo_exists {
            zalo_exists = is_process_running(&["zalo.exe", "zaloexecutable.exe"]);
        }

        // 3. Re-patch after updater or Zalo relaunch
        let updater_active = patcher::is_updater_running(None, None);
        if updater_was_active && !updater_active {
            updater_was_active = false;
            let h2 = Arc::clone(&handler);
            thread::spawn(move || {
                thread::sleep(Duration::from_secs(2));
                patcher::run_zalo_patch(Some(&h2), false);
            });
        } else if updater_active {
            updater_was_active = true;
        }

        if zalo_exists {
            if zalo_ever_seen
                && !zalo_was_alive_prev
                && !updater_active
                && !patcher::PATCHING_IN_PROGRESS.load(Ordering::Acquire)
            {
                let h2 = Arc::clone(&handler);
                thread::spawn(move || {
                    thread::sleep(Duration::from_millis(1500));
                    patcher::run_zalo_patch(Some(&h2), false);
                });
            }
            zalo_ever_seen = true;
            zalo_was_alive_prev = true;
        } else {
            zalo_was_alive_prev = false;
        }

        if zalo_exists
            || patcher::PATCHING_IN_PROGRESS.load(Ordering::Acquire)
            || updater_active
        {
            no_zalo_cycles = 0;
        } else {
            no_zalo_cycles += 1;
            if no_zalo_cycles >= 8 {
                println!("No Zalo process running (16s grace elapsed). Stopping Call Handler.");
                handler.stop();
                break;
            }
        }
    }

    if let Some(h) = mutex_handle {
        unsafe {
            let _ = CloseHandle(h);
        }
    }
}
