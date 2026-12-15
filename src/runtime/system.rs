#[cfg(windows)]
fn available_memory_mb() -> u64 {
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut ms = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    unsafe {
        if GlobalMemoryStatusEx(&mut ms).is_ok() {
            return ms.ullAvailPhys / 1024 / 1024;
        }
    }
    u64::MAX
}

#[cfg(not(windows))]
fn available_memory_mb() -> u64 {
    u64::MAX
}

#[cfg(windows)]
fn available_commit_mb() -> u64 {
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut ms = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    unsafe {
        if GlobalMemoryStatusEx(&mut ms).is_ok() {
            return ms.ullAvailPageFile / 1024 / 1024;
        }
    }
    u64::MAX
}

#[cfg(not(windows))]
fn available_commit_mb() -> u64 {
    u64::MAX
}

#[cfg(windows)]
fn trim_working_set() {
    use windows::Win32::System::Threading::{GetCurrentProcess, SetProcessWorkingSetSize};
    unsafe {
        let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
    }
}

#[cfg(not(windows))]
fn trim_working_set() {}

/// Asks Windows Hello (PIN, fingerprint or face) to confirm the user. Blocks, so call it off
/// the UI thread. Err holds the message to show when the user is not verified.
#[cfg(windows)]
fn verify_user(hwnd: isize, message: &str) -> Result<(), String> {
    use windows::{
        core::{factory, HSTRING},
        Foundation::IAsyncOperation,
        Security::Credentials::UI::{
            UserConsentVerificationResult, UserConsentVerifier, UserConsentVerifierAvailability,
        },
        Win32::{Foundation::HWND, System::WinRT::IUserConsentVerifierInterop},
    };
    static BUSY: AtomicBool = AtomicBool::new(false);

    if BUSY.swap(true, Ordering::SeqCst) {
        return Err("Windows Hello is already asking. Finish that first.".into());
    }
    let result = (|| -> windows::core::Result<Result<(), String>> {
        let availability = UserConsentVerifier::CheckAvailabilityAsync()?.get()?;
        if availability != UserConsentVerifierAvailability::Available {
            // No PIN or biometrics on this PC: ask for the Windows account password, like Chrome.
            return Ok(verify_windows_password(hwnd, message));
        }
        let interop = factory::<UserConsentVerifier, IUserConsentVerifierInterop>()?;
        let op: IAsyncOperation<UserConsentVerificationResult> = unsafe {
            interop.RequestVerificationForWindowAsync(HWND(hwnd), &HSTRING::from(message))?
        };
        Ok(match op.get()? {
            UserConsentVerificationResult::Verified => Ok(()),
            UserConsentVerificationResult::Canceled => Err("Password stays hidden.".into()),
            _ => Err("Windows Hello couldn't verify you, so the password stays hidden.".into()),
        })
    })();
    BUSY.store(false, Ordering::SeqCst);
    result.unwrap_or_else(|error| {
        tracing::warn!(target: "ventus::passwords", %error, "Windows Hello check failed");
        Err("Windows Hello isn't working right now, so the password stays hidden.".into())
    })
}

/// Shows Windows' own sign-in dialog for the current user and checks the password with
/// Windows (LogonUser). The typed password never leaves this function and is wiped after use.
#[cfg(windows)]
fn verify_windows_password(hwnd: isize, message: &str) -> Result<(), String> {
    use windows::{
        core::{PCWSTR, PWSTR},
        Win32::{
            Foundation::{CloseHandle, ERROR_CANCELLED, ERROR_LOGON_FAILURE, HANDLE, HWND},
            Security::{
                Credentials::{
                    CredUIParseUserNameW, CredUIPromptForWindowsCredentialsW,
                    CredUnPackAuthenticationBufferW, CREDUIWIN_ENUMERATE_CURRENT_USER,
                    CREDUI_INFOW, CREDUI_MAX_USERNAME_LENGTH, CRED_PACK_PROTECTED_CREDENTIALS,
                },
                LogonUserW, LOGON32_LOGON_INTERACTIVE, LOGON32_PROVIDER_DEFAULT,
            },
            System::Com::CoTaskMemFree,
        },
    };

    fn wipe(buf: &mut [u16]) {
        for c in buf.iter_mut() {
            unsafe { std::ptr::write_volatile(c, 0) };
        }
    }
    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let caption = wide("Ventus");
    let text = wide(message);
    let info = CREDUI_INFOW {
        cbSize: std::mem::size_of::<CREDUI_INFOW>() as u32,
        hwndParent: HWND(hwnd),
        pszMessageText: PCWSTR(text.as_ptr()),
        pszCaptionText: PCWSTR(caption.as_ptr()),
        ..Default::default()
    };

    let mut last_error = 0u32;
    for _ in 0..3 {
        let mut package = 0u32;
        let mut out: *mut core::ffi::c_void = std::ptr::null_mut();
        let mut out_size = 0u32;
        let rc = unsafe {
            CredUIPromptForWindowsCredentialsW(
                Some(&info),
                last_error,
                &mut package,
                None,
                0,
                &mut out,
                &mut out_size,
                None,
                CREDUIWIN_ENUMERATE_CURRENT_USER,
            )
        };
        if rc == ERROR_CANCELLED.0 {
            return Err("Password stays hidden.".into());
        }
        if rc != 0 || out.is_null() {
            return Err("Windows couldn't ask for your password, so it stays hidden.".into());
        }

        let mut username = vec![0u16; CREDUI_MAX_USERNAME_LENGTH as usize + 1];
        let mut domain = vec![0u16; CREDUI_MAX_USERNAME_LENGTH as usize + 1];
        let mut password = vec![0u16; 257];
        let (mut user_len, mut domain_len, mut password_len) =
            (username.len() as u32, domain.len() as u32, password.len() as u32);
        let unpacked = unsafe {
            CredUnPackAuthenticationBufferW(
                CRED_PACK_PROTECTED_CREDENTIALS,
                out,
                out_size,
                PWSTR(username.as_mut_ptr()),
                &mut user_len,
                PWSTR(domain.as_mut_ptr()),
                Some(&mut domain_len),
                PWSTR(password.as_mut_ptr()),
                &mut password_len,
            )
        };
        unsafe {
            wipe(std::slice::from_raw_parts_mut(out as *mut u16, out_size as usize / 2));
            CoTaskMemFree(Some(out));
        }

        let verified = unpacked.is_ok() && {
            // "DOMAIN\user", "user@domain" or "MicrosoftAccount\name" → user + domain.
            let mut user = vec![0u16; CREDUI_MAX_USERNAME_LENGTH as usize + 1];
            let mut dom = vec![0u16; CREDUI_MAX_USERNAME_LENGTH as usize + 1];
            let (user_ptr, dom_ptr) = if unsafe {
                CredUIParseUserNameW(PCWSTR(username.as_ptr()), &mut user, &mut dom)
            } == 0
            {
                (PCWSTR(user.as_ptr()), PCWSTR(dom.as_ptr()))
            } else {
                (PCWSTR(username.as_ptr()), PCWSTR(domain.as_ptr()))
            };
            let mut token = HANDLE::default();
            let ok = unsafe {
                LogonUserW(
                    user_ptr,
                    dom_ptr,
                    PCWSTR(password.as_ptr()),
                    LOGON32_LOGON_INTERACTIVE,
                    LOGON32_PROVIDER_DEFAULT,
                    &mut token,
                )
            }
            .is_ok();
            if ok {
                let _ = unsafe { CloseHandle(token) };
            }
            ok
        };
        wipe(&mut password);
        if verified {
            return Ok(());
        }
        last_error = ERROR_LOGON_FAILURE.0;
    }
    Err("Wrong password, so the saved password stays hidden.".into())
}

#[cfg(not(windows))]
fn verify_user(_hwnd: isize, _message: &str) -> Result<(), String> {
    Err("Viewing saved passwords needs Windows Hello.".into())
}

fn sleep_threshold_ms(mode: config::MemorySaverMode, free_mb: u64) -> u64 {
    match mode {
        config::MemorySaverMode::Moderate => match free_mb {
            m if m > 4096 => 45 * 60 * 1000,
            m if m > 2048 => 30 * 60 * 1000,
            m if m > 1024 => 15 * 60 * 1000,
            m if m > 512 => 10 * 60 * 1000,
            _ => 5 * 60 * 1000,
        },
        config::MemorySaverMode::Balanced => match free_mb {
            m if m > 4096 => 30 * 60 * 1000,
            m if m > 2048 => 15 * 60 * 1000,
            m if m > 1024 => 8 * 60 * 1000,
            m if m > 512 => 5 * 60 * 1000,
            _ => 3 * 60 * 1000,
        },
        config::MemorySaverMode::Maximum => match free_mb {
            m if m > 4096 => 10 * 60 * 1000,
            m if m > 2048 => 5 * 60 * 1000,
            m if m > 1024 => 3 * 60 * 1000,
            m if m > 512 => 90 * 1000,
            _ => 45 * 1000,
        },
    }
}

fn max_live_webviews(mode: config::MemorySaverMode, free_mb: u64) -> usize {
    match mode {
        config::MemorySaverMode::Moderate => match free_mb {
            m if m > 4096 => 16,
            m if m > 2048 => 12,
            m if m > 1024 => 8,
            _ => 6,
        },
        config::MemorySaverMode::Balanced => match free_mb {
            m if m > 4096 => 12,
            m if m > 2048 => 10,
            m if m > 1024 => 6,
            _ => 4,
        },
        config::MemorySaverMode::Maximum => match free_mb {
            m if m > 4096 => 10,
            m if m > 2048 => 8,
            m if m > 1024 => 5,
            _ => 3,
        },
    }
}

fn suspend_idle_ms(mode: config::MemorySaverMode, free_mb: u64) -> i64 {
    match mode {
        config::MemorySaverMode::Moderate => match free_mb {
            m if m > 4096 => 30 * 60 * 1000,
            m if m > 2048 => 20 * 60 * 1000,
            m if m > 1024 => 10 * 60 * 1000,
            _ => 5 * 60 * 1000,
        },
        config::MemorySaverMode::Balanced => match free_mb {
            m if m > 4096 => 15 * 60 * 1000,
            m if m > 2048 => 10 * 60 * 1000,
            m if m > 1024 => 5 * 60 * 1000,
            _ => 2 * 60 * 1000,
        },
        config::MemorySaverMode::Maximum => match free_mb {
            m if m > 4096 => 5 * 60 * 1000,
            m if m > 2048 => 3 * 60 * 1000,
            m if m > 1024 => 90 * 1000,
            _ => 30 * 1000,
        },
    }
}

fn is_comm_app(url: &str) -> bool {
    let Ok(parsed) = url::Url::parse(url) else {
        return false;
    };
    let host = parsed.host_str().unwrap_or("").to_lowercase();
    if host.is_empty() {
        return false;
    }
    const COMM_HOSTS: &[&str] = &[
        "web.whatsapp.com",
        "discord.com",
        "discordapp.com",
        "web.telegram.org",
        "messenger.com",
        "teams.microsoft.com",
        "teams.live.com",
        "web.skype.com",
        "chat.google.com",
        "slack.com",
    ];
    COMM_HOSTS
        .iter()
        .any(|h| host == *h || host.ends_with(&format!(".{}", h)))
}

fn tab_notifications_allowed(url: &str, settings: &config::AppSettings) -> bool {
    #[cfg(windows)]
    {
        let Some(origin) = normalize_webview_origin(url) else {
            return false;
        };
        permission_action(
            settings.privacy.strict_permissions,
            &settings.privacy.site_permissions,
            &settings.privacy.default_permissions,
            &origin,
            "notifications",
        ) == "allow"
    }
    #[cfg(not(windows))]
    {
        let _ = (url, settings);
        false
    }
}

fn image_filename_from_url(url: &str) -> String {
    if url.starts_with("data:") {
        let mime = url
            .get(5..)
            .and_then(|s| s.split(';').next())
            .unwrap_or("image/png");
        let ext = match mime {
            "image/jpeg" | "image/jpg" => "jpg",
            "image/gif" => "gif",
            "image/webp" => "webp",
            "image/svg+xml" => "svg",
            "image/bmp" => "bmp",
            "image/ico" | "image/x-icon" => "ico",
            _ => "png",
        };
        return format!("image.{}", ext);
    }
    if let Ok(parsed) = url::Url::parse(url) {
        if let Some(last) = parsed.path_segments().and_then(|s| s.last()) {
            let name = last.split('?').next().unwrap_or(last);
            let lower = name.to_lowercase();
            let known_ext = [
                "png", "jpg", "jpeg", "gif", "webp", "svg", "bmp", "ico", "avif",
            ]
            .iter()
            .any(|e| lower.ends_with(&format!(".{}", e)));
            if known_ext && !name.is_empty() {
                return name.to_string();
            }
        }
    }
    "image.png".to_string()
}

/// A confirmed "Save image as" destination awaiting the image bytes from the content WebView.
struct PendingImageSave {
    dest: std::path::PathBuf,
    url: String,
    /// Page URL used as the Referer for the reqwest fallback (hotlink-protected hosts).
    referer: String,
}

/// Decode the bytes encoded in a `data:` URL. Handles both base64 (`;base64,`) and
/// percent-encoded payloads (e.g. inline SVG). The `data:` part may be absent — anything
/// after the first comma is treated as the payload.
fn decode_data_url(data: &str) -> anyhow::Result<Vec<u8>> {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    let comma = data
        .find(',')
        .ok_or_else(|| anyhow::anyhow!("malformed data URL"))?;
    let header = &data[..comma];
    let payload = &data[comma + 1..];
    if header.contains(";base64") {
        // Whitespace can appear in long base64 data URLs — strip it before decoding.
        let cleaned: String = payload.chars().filter(|c| !c.is_whitespace()).collect();
        Ok(STANDARD.decode(cleaned)?)
    } else {
        // Percent-decoded text payload.
        Ok(percent_decode(payload))
    }
}

fn percent_decode(s: &str) -> Vec<u8> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                let hi = (bytes[i + 1] as char).to_digit(16);
                let lo = (bytes[i + 2] as char).to_digit(16);
                if let (Some(hi), Some(lo)) = (hi, lo) {
                    out.push((hi * 16 + lo) as u8);
                    i += 3;
                } else {
                    out.push(bytes[i]);
                    i += 1;
                }
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    out
}

/// Download an image over HTTP(S) using a browser-like User-Agent and a Referer header.
/// The Referer lets hotlink-protected hosts serve the asset, and a real UA avoids the
/// blanket 403s some CDNs return for unknown clients. Errors on any non-success status so
/// the caller can mark the download Failed instead of writing an HTML error page to disk.
async fn fetch_image_bytes(url: &str, referer: &str) -> anyhow::Result<Vec<u8>> {
    let client = shared_http_client().ok_or_else(|| anyhow::anyhow!("http client unavailable"))?;
    let mut req = client.get(url).timeout(std::time::Duration::from_secs(30));
    if !referer.trim().is_empty() && referer.starts_with("http") {
        req = req.header(reqwest::header::REFERER, referer);
    }
    let resp = req.send().await?;
    if !resp.status().is_success() {
        return Err(anyhow::anyhow!("http {}", resp.status().as_u16()));
    }
    Ok(resp.bytes().await?.to_vec())
}

/// Decode image bytes (any supported format) into a CF_DIB bitmap and write it to
/// the Windows clipboard so the user can paste it into any application.
/// Uses a 24-bit BGR bottom-up DIB which is universally accepted by Win32 apps.
#[cfg(windows)]
fn write_image_to_clipboard(bytes: &[u8], owner: isize) -> anyhow::Result<()> {
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, RegisterClipboardFormatW,
    };

    let img = image::load_from_memory(bytes)?.to_rgba8();
    let width = img.width() as usize;
    let height = img.height() as usize;
    let pixels = img.as_raw();

    let mut png: Vec<u8> = Vec::new();
    {
        use image::ImageEncoder;
        image::codecs::png::PngEncoder::new(&mut png).write_image(
            pixels,
            img.width(),
            img.height(),
            image::ExtendedColorType::Rgba8,
        )?;
    }

    let stride = (width * 3 + 3) & !3;
    const HDR: usize = 40;
    let total = HDR + stride * height;
    let mut dib = vec![0u8; total];

    dib[0..4].copy_from_slice(&40u32.to_le_bytes());
    dib[4..8].copy_from_slice(&(width as i32).to_le_bytes());
    dib[8..12].copy_from_slice(&(height as i32).to_le_bytes());
    dib[12..14].copy_from_slice(&1u16.to_le_bytes());
    dib[14..16].copy_from_slice(&24u16.to_le_bytes());

    for dib_row in 0..height {
        let img_row = height - 1 - dib_row;
        let dst = HDR + dib_row * stride;
        let src = img_row * width * 4;
        for col in 0..width {
            dib[dst + col * 3] = pixels[src + col * 4 + 2];
            dib[dst + col * 3 + 1] = pixels[src + col * 4 + 1];
            dib[dst + col * 3 + 2] = pixels[src + col * 4];
        }
    }

    open_clipboard_retry(owner)?;
    let result = (|| -> anyhow::Result<()> {
        unsafe { EmptyClipboard()? };
        set_clipboard_mem(8u32, &dib)?;
        let png_fmt = unsafe { RegisterClipboardFormatW(windows::core::w!("PNG")) };
        if png_fmt != 0 {
            let _ = set_clipboard_mem(png_fmt, &png);
        }
        Ok(())
    })();
    unsafe {
        let _ = CloseClipboard();
    }
    result
}

#[cfg(windows)]
fn open_clipboard_retry(owner: isize) -> anyhow::Result<()> {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::DataExchange::OpenClipboard;
    anyhow::ensure!(owner != 0, "clipboard owner is unavailable");
    for _ in 0..12 {
        if unsafe { OpenClipboard(HWND(owner)) }.is_ok() {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(15));
    }
    Err(anyhow::anyhow!("OpenClipboard busy"))
}

#[cfg(windows)]
fn set_clipboard_mem(fmt: u32, data: &[u8]) -> anyhow::Result<()> {
    use windows::Win32::Foundation::{GlobalFree, HANDLE};
    use windows::Win32::System::DataExchange::SetClipboardData;
    use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};

    unsafe {
        let hmem = GlobalAlloc(GMEM_MOVEABLE, data.len())?;
        let ptr = GlobalLock(hmem) as *mut u8;
        if ptr.is_null() {
            let _ = GlobalFree(hmem);
            return Err(anyhow::anyhow!("GlobalLock failed"));
        }
        std::ptr::copy_nonoverlapping(data.as_ptr(), ptr, data.len());
        let _ = GlobalUnlock(hmem);
        if let Err(e) = SetClipboardData(fmt, HANDLE(hmem.0 as isize)) {
            let _ = GlobalFree(hmem);
            return Err(anyhow::anyhow!("SetClipboardData: {e}"));
        }
        Ok(())
    }
}

#[cfg(not(windows))]
fn write_image_to_clipboard(_bytes: &[u8], _owner: isize) -> anyhow::Result<()> {
    Err(anyhow::anyhow!(
        "clipboard write not supported on this platform"
    ))
}

#[cfg(windows)]
fn read_clipboard_text() -> Option<String> {
    use windows::Win32::Foundation::{HGLOBAL, HWND};
    use windows::Win32::System::DataExchange::{CloseClipboard, GetClipboardData, OpenClipboard};
    use windows::Win32::System::Memory::{GlobalLock, GlobalUnlock};

    const CF_UNICODETEXT: u32 = 13;
    unsafe {
        if OpenClipboard(HWND(0)).is_err() {
            return None;
        }
        let text = (|| {
            let handle = GetClipboardData(CF_UNICODETEXT).ok()?;
            if handle.0 == 0 {
                return None;
            }
            let hglobal = HGLOBAL(handle.0 as *mut core::ffi::c_void);
            let ptr = GlobalLock(hglobal) as *const u16;
            if ptr.is_null() {
                return None;
            }
            let mut len = 0usize;
            while *ptr.add(len) != 0 {
                len += 1;
            }
            let s = String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len));
            let _ = GlobalUnlock(hglobal);
            Some(s)
        })();
        let _ = CloseClipboard();
        text
    }
}

#[cfg(not(windows))]
fn read_clipboard_text() -> Option<String> {
    None
}

#[cfg(windows)]
fn clipboard_sequence_number() -> u32 {
    use windows::Win32::System::DataExchange::GetClipboardSequenceNumber;
    unsafe { GetClipboardSequenceNumber() }
}

#[cfg(not(windows))]
fn clipboard_sequence_number() -> u32 {
    0
}

#[cfg(windows)]
fn write_clipboard_text(text: &str, owner: isize) -> anyhow::Result<()> {
    use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard};
    let bytes: Vec<u8> = text
        .encode_utf16()
        .chain(Some(0))
        .flat_map(u16::to_le_bytes)
        .collect();
    open_clipboard_retry(owner)?;
    let result = (|| -> anyhow::Result<()> {
        unsafe {
            EmptyClipboard()?;
        }
        set_clipboard_mem(13, &bytes)
    })();
    unsafe {
        let _ = CloseClipboard();
    }
    result
}

#[cfg(not(windows))]
fn write_clipboard_text(_text: &str, _owner: isize) -> anyhow::Result<()> {
    Ok(())
}

/// JS injected into the active content WebView to fetch an image the way the page itself
/// would — with its cookies/session and full access to `blob:` URLs that don't exist
/// outside the page. The bytes come back as a base64 data URL via IPC; Rust writes them to
/// the user-chosen path. Cross-origin images the page can't read (no CORS) reject here and
/// fall back to a server-side reqwest fetch in Rust.
fn save_image_fetch_script(save_id: &str, url: &str) -> String {
    let id_js = serde_json::to_string(save_id).unwrap_or_else(|_| "\"\"".into());
    let url_js = serde_json::to_string(url).unwrap_or_else(|_| "\"\"".into());
    format!(
        r#"(function(){{
  var __id={id}, __u={url};
  function __post(ok,data){{
    try{{ window.ipc.postMessage(JSON.stringify({{cmd:'save_image_data',save_id:__id,ok:ok,data:data||''}})); }}catch(e){{}}
  }}
  function __fetch(credentials){{
    return fetch(__u,{{credentials:credentials}})
      .then(function(r){{ if(!r.ok) throw new Error('status'); return r.blob(); }});
  }}
  try{{
    var __crossOrigin = !__u.startsWith('blob:') && new URL(__u, location.href).origin !== location.origin;
    var __image = __fetch(__crossOrigin ? 'omit' : 'include');
    if(__crossOrigin) __image = __image.catch(function(){{ return __fetch('include'); }});
    __image
      .then(function(b){{
        var fr=new FileReader();
        fr.onload=function(){{ __post(true,fr.result); }};
        fr.onerror=function(){{ __post(false,''); }};
        fr.readAsDataURL(b);
      }})
      .catch(function(){{ __post(false,''); }});
  }}catch(e){{ __post(false,''); }}
}})()"#,
        id = id_js,
        url = url_js
    )
}

fn copy_image_fetch_script(url: &str) -> String {
    let url_js = serde_json::to_string(url).unwrap_or_else(|_| "\"\"".into());
    format!(
        r#"(function(){{
  var __u={url};
  function __post(ok,data){{
    try{{ window.ipc.postMessage(JSON.stringify({{cmd:'copy_image_data',ok:ok,data:data||'',src:__u}})); }}catch(e){{}}
  }}
  function __fetch(credentials){{
    return fetch(__u,{{credentials:credentials}})
      .then(function(r){{ if(!r.ok) throw new Error('status'); return r.blob(); }});
  }}
  try{{
    var __crossOrigin = new URL(__u, location.href).origin !== location.origin;
    // Public image CDNs (including Twitter) allow anonymous CORS, not credentialed CORS.
    var __image = __fetch(__crossOrigin ? 'omit' : 'include');
    if(__crossOrigin) __image = __image.catch(function(){{ return __fetch('include'); }});
    __image
      .then(function(b){{
        if(!/^image\//.test(b.type||'')) throw new Error('type');
        var fr=new FileReader();
        fr.onload=function(){{ __post(true,fr.result); }};
        fr.onerror=function(){{ __post(false,''); }};
        fr.readAsDataURL(b);
      }})
      .catch(function(){{ __post(false,''); }});
  }}catch(e){{ __post(false,''); }}
}})()"#,
        url = url_js
    )
}

/// Windows shell icons for `ChromeCommand::GetFileIcons` keys, as PNG data URLs. A key
/// Windows has no icon for gets an empty URL, so the UI stops asking for it.
#[cfg(windows)]
fn load_file_icons(keys: &[String]) -> Vec<(String, String)> {
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
    // Icon handlers are COM objects, so this thread needs COM before asking the shell.
    let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
    let icons = keys
        .iter()
        .map(|key| (key.clone(), file_icon_data_url(key).unwrap_or_default()))
        .collect();
    if com {
        unsafe { CoUninitialize() };
    }
    icons
}

#[cfg(not(windows))]
fn load_file_icons(keys: &[String]) -> Vec<(String, String)> {
    keys.iter().map(|key| (key.clone(), String::new())).collect()
}

/// What to ask the shell for, and whether it is a real file. A file that still exists gives
/// its own icon (an app's icon for an .exe); otherwise the type (".pdf") gives the icon of the
/// app that opens it, which needs no file on disk. `None` for keys that are neither.
fn file_icon_query(key: &str) -> Option<(String, bool)> {
    let type_ok = |ext: &str| {
        !ext.is_empty()
            && ext.len() <= 16
            && ext.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    };
    if let Some(ext) = key.strip_prefix('.') {
        return type_ok(ext).then(|| (key.to_string(), false));
    }
    let path = std::path::Path::new(key);
    if !path.is_absolute() {
        return None;
    }
    if path.is_file() {
        return Some((key.to_string(), true));
    }
    let ext = path.extension()?.to_str()?;
    type_ok(ext).then(|| (format!(".{ext}"), false))
}

#[cfg(windows)]
fn file_icon_data_url(key: &str) -> Option<String> {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    use image::ImageEncoder;
    use windows::core::HSTRING;
    use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL;
    use windows::Win32::UI::Controls::{IImageList, ILD_TRANSPARENT};
    use windows::Win32::UI::Shell::{
        SHGetFileInfoW, SHGetImageList, SHFILEINFOW, SHGFI_SYSICONINDEX,
        SHGFI_USEFILEATTRIBUTES, SHIL_EXTRALARGE,
    };
    use windows::Win32::UI::WindowsAndMessaging::DestroyIcon;

    let (target, real_file) = file_icon_query(key)?;
    let flags = if real_file {
        SHGFI_SYSICONINDEX
    } else {
        SHGFI_SYSICONINDEX | SHGFI_USEFILEATTRIBUTES
    };
    let mut info = SHFILEINFOW::default();
    let found = unsafe {
        SHGetFileInfoW(
            &HSTRING::from(target.as_str()),
            FILE_ATTRIBUTE_NORMAL,
            Some(&mut info),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            flags,
        )
    };
    if found == 0 {
        return None;
    }
    // The 48px list, so the icon stays sharp when the UI is scaled up.
    let list: IImageList = unsafe { SHGetImageList(SHIL_EXTRALARGE as i32) }.ok()?;
    let icon = unsafe { list.GetIcon(info.iIcon, ILD_TRANSPARENT.0) }.ok()?;
    let pixels = icon_rgba(icon);
    let _ = unsafe { DestroyIcon(icon) };
    let (width, height, rgba) = pixels?;
    let mut png = Vec::new();
    image::codecs::png::PngEncoder::new(&mut png)
        .write_image(&rgba, width, height, image::ExtendedColorType::Rgba8)
        .ok()?;
    Some(format!("data:image/png;base64,{}", STANDARD.encode(png)))
}

/// An icon's pixels as top-down RGBA. Old icons without an alpha channel take it from
/// their mask. `None` for monochrome icons, which have no color bitmap.
#[cfg(windows)]
fn icon_rgba(
    icon: windows::Win32::UI::WindowsAndMessaging::HICON,
) -> Option<(u32, u32, Vec<u8>)> {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Gdi::{
        DeleteObject, GetDC, GetDIBits, GetObjectW, ReleaseDC, BITMAP, BITMAPINFO,
        BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP, HDC,
    };
    use windows::Win32::UI::WindowsAndMessaging::{GetIconInfo, ICONINFO};

    let mut info = ICONINFO::default();
    unsafe { GetIconInfo(icon, &mut info) }.ok()?;
    let read = |hdc: HDC, bitmap: HBITMAP, width: i32, height: i32| -> Option<Vec<u8>> {
        let mut bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut buf = vec![0u8; (width * height * 4) as usize];
        let lines = unsafe {
            GetDIBits(
                hdc,
                bitmap,
                0,
                height as u32,
                Some(buf.as_mut_ptr().cast()),
                &mut bmi,
                DIB_RGB_COLORS,
            )
        };
        (lines == height).then_some(buf)
    };

    let mut result = None;
    let mut bitmap = BITMAP::default();
    let sized = !info.hbmColor.is_invalid()
        && unsafe {
            GetObjectW(
                info.hbmColor,
                std::mem::size_of::<BITMAP>() as i32,
                Some((&mut bitmap as *mut BITMAP).cast()),
            )
        } != 0;
    if sized && bitmap.bmWidth > 0 && bitmap.bmHeight > 0 {
        let (width, height) = (bitmap.bmWidth, bitmap.bmHeight);
        let hdc = unsafe { GetDC(HWND::default()) };
        if let Some(mut px) = read(hdc, info.hbmColor, width, height) {
            if px.chunks_exact(4).all(|p| p[3] == 0) {
                // A set mask bit means transparent.
                match read(hdc, info.hbmMask, width, height) {
                    Some(mask) => {
                        for (p, m) in px.chunks_exact_mut(4).zip(mask.chunks_exact(4)) {
                            p[3] = if m[0] == 0 { 255 } else { 0 };
                        }
                    }
                    None => px.chunks_exact_mut(4).for_each(|p| p[3] = 255),
                }
            }
            px.chunks_exact_mut(4).for_each(|p| p.swap(0, 2));
            result = Some((width as u32, height as u32, px));
        }
        unsafe { ReleaseDC(HWND::default(), hdc) };
    }
    unsafe {
        if !info.hbmColor.is_invalid() {
            let _ = DeleteObject(info.hbmColor);
        }
        if !info.hbmMask.is_invalid() {
            let _ = DeleteObject(info.hbmMask);
        }
    }
    result
}

#[cfg(test)]
mod file_icon_tests {
    use super::*;

    #[test]
    fn file_icon_query_uses_the_file_only_when_it_exists() {
        assert_eq!(file_icon_query(".pdf"), Some((".pdf".into(), false)));
        assert_eq!(file_icon_query("pdf"), None);
        assert_eq!(file_icon_query(".p df"), None);
        assert_eq!(file_icon_query("."), None);
        assert_eq!(file_icon_query("setup.exe"), None);
        let gone = std::env::temp_dir().join("ventus-no-such-file-7f3a.exe");
        assert_eq!(
            file_icon_query(gone.to_str().unwrap()),
            Some((".exe".into(), false))
        );
        let exe = std::env::current_exe().unwrap();
        let exe = exe.to_str().unwrap();
        assert_eq!(file_icon_query(exe), Some((exe.to_string(), true)));
    }

    #[cfg(windows)]
    #[test]
    fn shell_gives_png_icons_for_types_and_files() {
        let exe = std::env::current_exe().unwrap().to_string_lossy().to_string();
        let icons = load_file_icons(&[".txt".into(), exe, ".p df".into()]);
        assert!(icons[0].1.starts_with("data:image/png;base64,"));
        assert!(icons[1].1.starts_with("data:image/png;base64,"));
        assert_eq!(icons[2].1, "");
    }
}

#[cfg(all(test, windows))]
mod clipboard_tests {
    use super::*;

    #[test]
    fn clipboard_write_rejects_a_missing_owner() {
        assert!(open_clipboard_retry(0).is_err());
    }

    #[test]
    #[ignore = "temporarily writes the desktop clipboard; run with clipboard backup/restore"]
    fn native_image_and_text_clipboard_round_trip() -> anyhow::Result<()> {
        use image::ImageEncoder;
        use windows::Win32::{
            Foundation::{HGLOBAL, HINSTANCE, HWND},
            System::{
                DataExchange::{
                    CloseClipboard, GetClipboardData, GetClipboardOwner, RegisterClipboardFormatW,
                },
                Memory::{GlobalLock, GlobalSize, GlobalUnlock},
            },
            UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, HMENU, WS_OVERLAPPED},
        };
        let owner = unsafe {
            CreateWindowExW(
                Default::default(),
                windows::core::w!("STATIC"),
                windows::core::w!("Ventus clipboard verification"),
                WS_OVERLAPPED,
                0,
                0,
                1,
                1,
                HWND(0),
                HMENU(0),
                HINSTANCE(0),
                None,
            )
        };
        anyhow::ensure!(owner.0 != 0, "clipboard test window could not be created");
        let result = (|| -> anyhow::Result<()> {
            let mut png = Vec::new();
            image::codecs::png::PngEncoder::new(&mut png).write_image(
                &[255, 0, 0, 255, 0, 255, 0, 255],
                2,
                1,
                image::ExtendedColorType::Rgba8,
            )?;
            let hwnd = owner.0;
            std::thread::spawn(move || write_image_to_clipboard(&png, hwnd))
                .join()
                .unwrap()?;
            open_clipboard_retry(owner.0)?;
            let read_result = (|| -> anyhow::Result<()> {
                assert_eq!(unsafe { GetClipboardOwner() }, owner);
                for format in [8, unsafe {
                    RegisterClipboardFormatW(windows::core::w!("PNG"))
                }] {
                    let handle = unsafe { GetClipboardData(format)? };
                    let global = HGLOBAL(handle.0 as *mut core::ffi::c_void);
                    let ptr = unsafe { GlobalLock(global) } as *const u8;
                    anyhow::ensure!(!ptr.is_null(), "clipboard data could not be read");
                    let bytes =
                        unsafe { std::slice::from_raw_parts(ptr, GlobalSize(global)).to_vec() };
                    unsafe {
                        let _ = GlobalUnlock(global);
                    }
                    if format == 8 {
                        assert_eq!(i32::from_le_bytes(bytes[4..8].try_into().unwrap()), 2);
                        assert_eq!(i32::from_le_bytes(bytes[8..12].try_into().unwrap()), 1);
                        assert_eq!(&bytes[40..46], &[0, 0, 255, 0, 255, 0]);
                    } else {
                        let image = image::load_from_memory(&bytes)?.to_rgba8();
                        assert_eq!(image.dimensions(), (2, 1));
                        assert_eq!(image.get_pixel(0, 0).0, [255, 0, 0, 255]);
                    }
                }
                Ok(())
            })();
            unsafe {
                let _ = CloseClipboard();
            }
            read_result?;
            if let Some(path) = std::env::var_os("VENTUS_CLIPBOARD_IMAGE_FIXTURE") {
                let bytes = std::fs::read(path)?;
                write_image_to_clipboard(&bytes, owner.0)?;
            }
            write_clipboard_text("Ventus clipboard verification", owner.0)?;
            assert_eq!(
                read_clipboard_text().as_deref(),
                Some("Ventus clipboard verification")
            );
            Ok(())
        })();
        unsafe {
            let _ = DestroyWindow(owner);
        }
        result
    }
}

/// Ask before closing a window that is still playing audio. `true` = go ahead and close.
fn confirm_close_with_playing_media(window: &tao::window::Window, state: &AppState) -> bool {
    let titles = state.audible_tab_titles();
    if titles.is_empty() {
        return true;
    }
    let mut list = titles
        .iter()
        .take(3)
        .map(|t| format!("• {t}"))
        .collect::<Vec<_>>()
        .join("\n");
    if titles.len() > 3 {
        list.push_str(&format!("\n• and {} more", titles.len() - 3));
    }
    let description = format!(
        "Media is still playing:\n\n{list}\n\nClosing Ventus will stop playback. Close anyway?"
    );
    rfd::MessageDialog::new()
        .set_title("Close Ventus?")
        .set_description(description)
        .set_level(rfd::MessageLevel::Warning)
        .set_buttons(rfd::MessageButtons::OkCancel)
        .set_parent(window)
        .show()
        == rfd::MessageDialogResult::Ok
}

#[cfg(test)]
mod memory_saver_policy_tests {
    use super::*;

    #[test]
    fn memory_saver_modes_order_thresholds_monotonically() {
        for free_mb in [256, 768, 1500, 3000, 8192] {
            let mod_suspend = suspend_idle_ms(config::MemorySaverMode::Moderate, free_mb);
            let bal_suspend = suspend_idle_ms(config::MemorySaverMode::Balanced, free_mb);
            let max_suspend = suspend_idle_ms(config::MemorySaverMode::Maximum, free_mb);
            assert!(mod_suspend > bal_suspend);
            assert!(bal_suspend > max_suspend);

            let mod_discard = sleep_threshold_ms(config::MemorySaverMode::Moderate, free_mb);
            let bal_discard = sleep_threshold_ms(config::MemorySaverMode::Balanced, free_mb);
            let max_discard = sleep_threshold_ms(config::MemorySaverMode::Maximum, free_mb);
            assert!(mod_discard > bal_discard);
            assert!(bal_discard > max_discard);

            let mod_live = max_live_webviews(config::MemorySaverMode::Moderate, free_mb);
            let bal_live = max_live_webviews(config::MemorySaverMode::Balanced, free_mb);
            let max_live = max_live_webviews(config::MemorySaverMode::Maximum, free_mb);
            assert!(mod_live >= bal_live);
            assert!(bal_live >= max_live);
        }
    }
}
