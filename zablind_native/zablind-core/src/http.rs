use crate::paths::to_wide;
use std::ffi::c_void;
use std::fs::File;
use std::io::Write;
use std::path::Path;
use windows::core::PCWSTR;
use windows::Win32::Networking::WinHttp::{
    WinHttpAddRequestHeaders, WinHttpCloseHandle, WinHttpConnect, WinHttpCrackUrl,
    WinHttpOpen, WinHttpOpenRequest, WinHttpQueryDataAvailable, WinHttpQueryHeaders,
    WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetOption,
    WinHttpSetTimeouts, URL_COMPONENTS, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
    WINHTTP_ADDREQ_FLAG_ADD, WINHTTP_ADDREQ_FLAG_REPLACE, WINHTTP_FLAG_SECURE,
    WINHTTP_INTERNET_SCHEME, WINHTTP_OPEN_REQUEST_FLAGS, WINHTTP_OPTION_REDIRECT_POLICY,
    WINHTTP_OPTION_REDIRECT_POLICY_ALWAYS, WINHTTP_QUERY_CONTENT_LENGTH,
    WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
};

struct WinHttpHandle(*mut c_void);
impl Drop for WinHttpHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

struct ParsedUrl {
    host: String,
    port: u16,
    path: String,
    is_https: bool,
}

fn crack_url(url: &str) -> Result<ParsedUrl, String> {
    let wide = to_wide(url);
    let mut host_buf = vec![0u16; 512];
    let mut path_buf = vec![0u16; 4096];
    let mut extra_buf = vec![0u16; 4096];
    let mut comps: URL_COMPONENTS = unsafe { std::mem::zeroed() };
    comps.dwStructSize = std::mem::size_of::<URL_COMPONENTS>() as u32;
    comps.lpszHostName = windows::core::PWSTR(host_buf.as_mut_ptr());
    comps.dwHostNameLength = host_buf.len() as u32;
    comps.lpszUrlPath = windows::core::PWSTR(path_buf.as_mut_ptr());
    comps.dwUrlPathLength = path_buf.len() as u32;
    comps.lpszExtraInfo = windows::core::PWSTR(extra_buf.as_mut_ptr());
    comps.dwExtraInfoLength = extra_buf.len() as u32;

    unsafe {
        WinHttpCrackUrl(&wide[..wide.len() - 1], 0, &mut comps)
            .map_err(|e| format!("WinHttpCrackUrl({url}): {e}"))?;
    }

    let host = String::from_utf16_lossy(&host_buf[..comps.dwHostNameLength as usize]);
    let mut path = String::from_utf16_lossy(&path_buf[..comps.dwUrlPathLength as usize]);
    let extra = String::from_utf16_lossy(&extra_buf[..comps.dwExtraInfoLength as usize]);
    path.push_str(&extra);
    if path.is_empty() {
        path = "/".to_string();
    }

    Ok(ParsedUrl {
        host,
        port: comps.nPort,
        path,
        is_https: comps.nScheme == WINHTTP_INTERNET_SCHEME(2), // INTERNET_SCHEME_HTTPS
    })
}

fn open_request(
    url: &str,
    user_agent: &str,
    referer: Option<&str>,
    timeout_ms: i32,
) -> Result<(WinHttpHandle, WinHttpHandle, WinHttpHandle, u32, u64), String> {
    let parsed = crack_url(url)?;
    let ua_w = to_wide(user_agent);
    let session = unsafe {
        WinHttpOpen(
            PCWSTR(ua_w.as_ptr()),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        )
    };
    if session.is_null() {
        return Err("WinHttpOpen failed".to_string());
    }
    let session = WinHttpHandle(session);

    unsafe {
        let _ = WinHttpSetTimeouts(session.0, timeout_ms, timeout_ms, timeout_ms, timeout_ms);
    }

    let host_w = to_wide(&parsed.host);
    let conn = unsafe { WinHttpConnect(session.0, PCWSTR(host_w.as_ptr()), parsed.port, 0) };
    if conn.is_null() {
        return Err("WinHttpConnect failed".to_string());
    }
    let conn = WinHttpHandle(conn);

    let verb_w = to_wide("GET");
    let path_w = to_wide(&parsed.path);
    let flags = if parsed.is_https {
        WINHTTP_FLAG_SECURE
    } else {
        WINHTTP_OPEN_REQUEST_FLAGS(0)
    };
    let req = unsafe {
        WinHttpOpenRequest(
            conn.0,
            PCWSTR(verb_w.as_ptr()),
            PCWSTR(path_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            flags,
        )
    };
    if req.is_null() {
        return Err("WinHttpOpenRequest failed".to_string());
    }
    let req = WinHttpHandle(req);

    unsafe {
        let policy: u32 = WINHTTP_OPTION_REDIRECT_POLICY_ALWAYS;
        let _ = WinHttpSetOption(
            Some(req.0),
            WINHTTP_OPTION_REDIRECT_POLICY,
            Some(&policy.to_ne_bytes()),
        );
    }

    if let Some(r) = referer {
        if !r.is_empty() {
            let hdr_w = to_wide(&format!("Referer: {r}\r\n"));
            unsafe {
                let _ = WinHttpAddRequestHeaders(
                    req.0,
                    &hdr_w[..hdr_w.len() - 1],
                    WINHTTP_ADDREQ_FLAG_ADD | WINHTTP_ADDREQ_FLAG_REPLACE,
                );
            }
        }
    }

    unsafe {
        WinHttpSendRequest(req.0, None, None, 0, 0, 0)
            .map_err(|e| format!("WinHttpSendRequest: {e}"))?;
        WinHttpReceiveResponse(req.0, std::ptr::null_mut())
            .map_err(|e| format!("WinHttpReceiveResponse: {e}"))?;
    }

    let mut status: u32 = 0;
    let mut status_len = std::mem::size_of::<u32>() as u32;
    unsafe {
        let _ = WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status as *mut u32 as *mut c_void),
            &mut status_len,
            std::ptr::null_mut(),
        );
    }

    let mut content_len: u32 = 0;
    let mut cl_len = std::mem::size_of::<u32>() as u32;
    unsafe {
        let _ = WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_CONTENT_LENGTH | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut content_len as *mut u32 as *mut c_void),
            &mut cl_len,
            std::ptr::null_mut(),
        );
    }

    Ok((session, conn, req, status, content_len as u64))
}

pub fn get_bytes(
    url: &str,
    user_agent: &str,
    referer: Option<&str>,
    timeout_secs: u32,
) -> Result<Vec<u8>, String> {
    let (_s, _c, req, status, total) =
        open_request(url, user_agent, referer, (timeout_secs * 1000) as i32)?;
    if status < 200 || status >= 400 {
        return Err(format!("HTTP {status} from {url}"));
    }
    let mut out = Vec::with_capacity(if total > 0 && total < 64 * 1024 * 1024 {
        total as usize
    } else {
        4096
    });
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let mut avail: u32 = 0;
        unsafe {
            WinHttpQueryDataAvailable(req.0, &mut avail)
                .map_err(|e| format!("WinHttpQueryDataAvailable: {e}"))?;
        }
        if avail == 0 {
            break;
        }
        let to_read = (avail as usize).min(buf.len()) as u32;
        let mut read: u32 = 0;
        unsafe {
            WinHttpReadData(req.0, buf.as_mut_ptr() as *mut c_void, to_read, &mut read)
                .map_err(|e| format!("WinHttpReadData: {e}"))?;
        }
        if read == 0 {
            break;
        }
        out.extend_from_slice(&buf[..read as usize]);
    }
    Ok(out)
}

pub fn get_text(
    url: &str,
    user_agent: &str,
    referer: Option<&str>,
    timeout_secs: u32,
) -> Result<String, String> {
    let bytes = get_bytes(url, user_agent, referer, timeout_secs)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

pub fn download_file_with_progress<F>(
    url: &str,
    user_agent: &str,
    referer: Option<&str>,
    dest: &Path,
    timeout_secs: u32,
    mut on_progress: F,
) -> Result<u64, String>
where
    F: FnMut(u64, u64),
{
    let (_s, _c, req, status, total) =
        open_request(url, user_agent, referer, (timeout_secs * 1000) as i32)?;
    if status < 200 || status >= 400 {
        return Err(format!("HTTP {status} downloading {url}"));
    }
    if let Some(parent) = dest.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut f = File::create(dest).map_err(|e| format!("create {}: {e}", dest.display()))?;
    let mut downloaded: u64 = 0;
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let mut avail: u32 = 0;
        unsafe {
            WinHttpQueryDataAvailable(req.0, &mut avail)
                .map_err(|e| format!("WinHttpQueryDataAvailable: {e}"))?;
        }
        if avail == 0 {
            break;
        }
        let to_read = (avail as usize).min(buf.len()) as u32;
        let mut read: u32 = 0;
        unsafe {
            WinHttpReadData(req.0, buf.as_mut_ptr() as *mut c_void, to_read, &mut read)
                .map_err(|e| format!("WinHttpReadData: {e}"))?;
        }
        if read == 0 {
            break;
        }
        f.write_all(&buf[..read as usize])
            .map_err(|e| format!("write download: {e}"))?;
        downloaded += read as u64;
        on_progress(downloaded, total);
    }
    f.flush().map_err(|e| e.to_string())?;
    Ok(downloaded)
}
