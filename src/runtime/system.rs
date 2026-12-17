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
    if let Some(origin) = crate::storage::passwords::page_origin(referer) {
        // Browser default (strict-origin-when-cross-origin): another site sees only the origin.
        let referer = if crate::utils::url::same_origin(url, referer) {
            referer.split('#').next().unwrap_or_default().to_string()
        } else {
            format!("{origin}/")
        };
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

/// Dialog id of the window-close "Leave site?" prompt; it has no WebView2 deferral behind it.
const CLOSE_UNLOAD_DIALOG_ID: &str = "close-beforeunload";
/// Dialog id prefix of a tab-close "Leave site?" prompt; the tab id follows it.
const TAB_CLOSE_DIALOG_PREFIX: &str = "close-tab-beforeunload:";
/// A page that doesn't answer in time doesn't hold the window open.
const CLOSE_UNLOAD_TIMEOUT: Duration = Duration::from_secs(2);

/// Runs the page's `beforeunload` handlers without unloading it and returns whether it wants
/// "Leave site?", as Chromium decides: only after user activation, and only on
/// `preventDefault()`, a `returnValue` assignment or a non-null `onbeforeunload` result.
/// shortcut: top frame only, iframes' handlers aren't asked; add them if a site needs it.
const BEFOREUNLOAD_PROBE_JS: &str = r#"(() => {
  try {
    if (navigator.userActivation && !navigator.userActivation.hasBeenActive) return false;
    const ev = new Event('beforeunload', {cancelable: true});
    let assigned = false;
    let rv = '';
    Object.defineProperty(ev, 'returnValue', {
      configurable: true,
      get() { return rv; },
      set(v) { rv = v; assigned = true; }
    });
    const attr = window.onbeforeunload;
    let returned = null;
    if (typeof attr === 'function') window.onbeforeunload = null;
    try { window.dispatchEvent(ev); } catch (_) {}
    if (typeof attr === 'function') {
      if (window.onbeforeunload === null) window.onbeforeunload = attr;
      try { returned = attr.call(window, ev); } catch (_) {}
    }
    return ev.defaultPrevented || assigned || (returned !== undefined && returned !== null);
  } catch (_) {
    return false;
  }
})()"#;

fn tab_close_dialog_id(tab_id: &str) -> String {
    format!("{TAB_CLOSE_DIALOG_PREFIX}{tab_id}")
}

#[derive(Default)]
struct WindowCloseState {
    gen: u64,
    /// Tabs still being asked.
    waiting: HashSet<String>,
    /// Tabs that want "Leave site?" and haven't been asked yet.
    prompts: HashSet<String>,
    /// Tab whose "Leave site?" is on screen.
    prompting: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
enum GateEffect {
    PromptWindow { tab_id: String },
    CompleteWindowClose,
    PromptTab { tab_id: String },
    CompleteTabClose { tab_id: String },
    ForgetDialogs(Vec<String>),
}

/// Coordinates window-close and tab-close `beforeunload` probes and sequential prompts.
#[derive(Default)]
struct CloseGate {
    gen: u64,
    window: Option<WindowCloseState>,
    window_cleared: bool,
    /// Tab -> generation of the close probe still out.
    tab_asking: HashMap<String, u64>,
    /// Tabs queued sequentially when closing multiple tabs at once.
    tab_prompts: std::collections::VecDeque<String>,
    /// Tab whose "Leave site?" is currently on screen.
    tab_prompting: Option<String>,
    /// Tabs whose page allowed the close: their next `CloseTab` goes through.
    tab_cleared: HashSet<String>,
}

impl CloseGate {
    fn has_active_prompt_for(&self, tab_id: &str) -> bool {
        self.tab_prompting.as_deref() == Some(tab_id)
            || self
                .window
                .as_ref()
                .and_then(|w| w.prompting.as_deref())
                == Some(tab_id)
    }

    fn cancel_window_effects(&mut self) -> Vec<GateEffect> {
        self.window_cleared = false;
        let Some(w) = self.window.take() else {
            return vec![];
        };
        if w.prompting.is_some() {
            vec![GateEffect::ForgetDialogs(vec![CLOSE_UNLOAD_DIALOG_ID.to_string()])]
        } else {
            vec![]
        }
    }

    fn clear_tab_closes_effects(&mut self) -> Vec<GateEffect> {
        self.tab_asking.clear();
        self.tab_prompts.clear();
        if let Some(tab_id) = self.tab_prompting.take() {
            vec![GateEffect::ForgetDialogs(vec![tab_close_dialog_id(&tab_id)])]
        } else {
            vec![]
        }
    }

    fn advance_window_effects(&mut self, state: &AppState) -> Vec<GateEffect> {
        let Some(w) = self.window.as_mut() else {
            return vec![];
        };
        if w.prompting.is_some() || !w.waiting.is_empty() {
            return vec![];
        }
        if let Some(id) = state
            .tab_manager
            .tabs
            .iter()
            .find_map(|t| w.prompts.take(&t.id))
        {
            w.prompting = Some(id.clone());
            return vec![GateEffect::PromptWindow { tab_id: id }];
        }
        self.window = None;
        self.window_cleared = true;
        vec![GateEffect::CompleteWindowClose]
    }

    fn advance_tab_effects(&mut self, state: &AppState) -> Vec<GateEffect> {
        if self.tab_prompting.is_some() {
            return vec![];
        }
        while let Some(id) = self.tab_prompts.pop_front() {
            if state.tab_manager.get_tab(&id).is_some() {
                self.tab_prompting = Some(id.clone());
                return vec![GateEffect::PromptTab { tab_id: id }];
            }
        }
        vec![]
    }

    fn record_probe(
        &mut self,
        is_window: bool,
        gen: u64,
        tab_id: Option<String>,
        prompt: bool,
        state: &AppState,
    ) -> Vec<GateEffect> {
        if is_window {
            let Some(w) = self.window.as_mut().filter(|w| w.gen == gen) else {
                return vec![];
            };
            match tab_id {
                Some(id) => {
                    if w.waiting.remove(&id) && prompt && w.prompting.as_deref() != Some(id.as_str())
                    {
                        w.prompts.insert(id);
                    }
                }
                None => w.waiting.clear(),
            }
            return self.advance_window_effects(state);
        }
        let Some(id) = tab_id else {
            return vec![];
        };
        if self.tab_asking.get(&id) != Some(&gen) {
            return vec![];
        }
        self.tab_asking.remove(&id);
        if state.tab_manager.get_tab(&id).is_none() {
            return vec![];
        }
        if prompt {
            if self.tab_prompting.as_deref() != Some(id.as_str())
                && !self.tab_prompts.iter().any(|queued| queued == &id)
            {
                self.tab_prompts.push_back(id);
            }
            self.advance_tab_effects(state)
        } else {
            self.tab_cleared.insert(id.clone());
            vec![GateEffect::CompleteTabClose { tab_id: id }]
        }
    }

    fn record_dialog_decision(
        &mut self,
        dialog_id: &str,
        accept: bool,
        state: &AppState,
    ) -> Option<Vec<GateEffect>> {
        if dialog_id == CLOSE_UNLOAD_DIALOG_ID {
            if let Some(w) = self.window.as_mut() {
                w.prompting = None;
                if accept {
                    return Some(self.advance_window_effects(state));
                }
                tracing::info!(
                    target: "ventus::window",
                    action = "close_cancelled",
                    "window close cancelled by a page"
                );
                self.window = None;
                self.window_cleared = false;
            }
            return Some(vec![]);
        }
        let tab_id = dialog_id.strip_prefix(TAB_CLOSE_DIALOG_PREFIX)?;
        let was_prompting = self.tab_prompting.as_deref() == Some(tab_id);
        if was_prompting {
            self.tab_prompting = None;
        }
        let mut effects = Vec::new();
        if was_prompting && accept && state.tab_manager.get_tab(tab_id).is_some() {
            self.tab_cleared.insert(tab_id.to_string());
            effects.push(GateEffect::CompleteTabClose {
                tab_id: tab_id.to_string(),
            });
        }
        effects.extend(self.advance_tab_effects(state));
        Some(effects)
    }

    fn record_tab_removed(&mut self, tab_id: &str, state: &AppState) -> Vec<GateEffect> {
        self.tab_asking.remove(tab_id);
        self.tab_cleared.remove(tab_id);
        self.tab_prompts.retain(|id| id != tab_id);
        let mut forget = Vec::new();
        let mut effects = Vec::new();
        if self.tab_prompting.as_deref() == Some(tab_id) {
            self.tab_prompting = None;
            forget.push(tab_close_dialog_id(tab_id));
            effects.extend(self.advance_tab_effects(state));
        }
        if let Some(w) = self.window.as_mut() {
            w.waiting.remove(tab_id);
            w.prompts.remove(tab_id);
            if w.prompting.as_deref() == Some(tab_id) {
                w.prompting = None;
                forget.push(CLOSE_UNLOAD_DIALOG_ID.to_string());
            }
            effects.extend(self.advance_window_effects(state));
        }
        if !forget.is_empty() {
            effects.insert(0, GateEffect::ForgetDialogs(forget));
        }
        effects
    }

    fn record_tab_navigated(&mut self, tab_id: &str, state: &AppState) -> Vec<GateEffect> {
        self.tab_asking.remove(tab_id);
        self.tab_cleared.remove(tab_id);
        self.tab_prompts.retain(|id| id != tab_id);
        let mut forget = Vec::new();
        let mut effects = Vec::new();
        if self.tab_prompting.as_deref() == Some(tab_id) {
            self.tab_prompting = None;
            forget.push(tab_close_dialog_id(tab_id));
            effects.extend(self.advance_tab_effects(state));
        }
        if self
            .window
            .as_ref()
            .is_some_and(|w| w.prompting.as_deref() == Some(tab_id))
        {
            self.window = None;
            self.window_cleared = false;
            forget.push(CLOSE_UNLOAD_DIALOG_ID.to_string());
        }
        if !forget.is_empty() {
            effects.insert(0, GateEffect::ForgetDialogs(forget));
        }
        effects
    }

    #[allow(clippy::too_many_arguments)]
    fn window_close_must_wait(
        &mut self,
        state: &AppState,
        content_views: &HashMap<String, WebView>,
        suspended_tabs: &HashSet<String>,
        window: &tao::window::Window,
        chrome: &WebView,
        rt: &tokio::runtime::Runtime,
        proxy: &tao::event_loop::EventLoopProxy<AppEvent>,
    ) -> bool {
        if self.window_cleared {
            return false;
        }
        let clear_tabs = self.clear_tab_closes_effects();
        apply_gate_effects(clear_tabs, state, window, chrome, proxy);
        match self.window.as_mut() {
            None => {
                self.gen += 1;
                let gen = self.gen;
                let mut waiting = HashSet::new();
                for tab in &state.tab_manager.tabs {
                    if tab.is_neura_page() || suspended_tabs.contains(&tab.id) {
                        continue;
                    }
                    let Some(wv) = content_views.get(&tab.id) else {
                        continue;
                    };
                    if probe_beforeunload(wv, proxy, true, gen, Some(tab.id.clone())) {
                        waiting.insert(tab.id.clone());
                    }
                }
                if waiting.is_empty() {
                    return false;
                }
                spawn_beforeunload_timeout(rt, proxy, true, gen, None);
                self.window = Some(WindowCloseState {
                    gen,
                    waiting,
                    ..Default::default()
                });
                true
            }
            Some(w) => {
                if let Some(id) = w.prompting.clone() {
                    if state.tab_manager.get_tab(&id).is_some() {
                        show_close_prompt(&id, CLOSE_UNLOAD_DIALOG_ID, state, window, chrome, proxy);
                    } else {
                        w.prompting = None;
                        let effects = self.advance_window_effects(state);
                        apply_gate_effects(effects, state, window, chrome, proxy);
                    }
                }
                self.window.is_some()
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn tab_close_must_wait(
        &mut self,
        id: &str,
        state: &AppState,
        content_views: &HashMap<String, WebView>,
        suspended_tabs: &HashSet<String>,
        window: &tao::window::Window,
        chrome: &WebView,
        rt: &tokio::runtime::Runtime,
        proxy: &tao::event_loop::EventLoopProxy<AppEvent>,
    ) -> bool {
        if self.tab_cleared.remove(id) {
            return false;
        }
        let cancel_win = self.cancel_window_effects();
        apply_gate_effects(cancel_win, state, window, chrome, proxy);
        if self.tab_prompting.as_deref() == Some(id) {
            show_close_prompt(id, &tab_close_dialog_id(id), state, window, chrome, proxy);
            return true;
        }
        if self.tab_asking.contains_key(id) || self.tab_prompts.iter().any(|t| t == id) {
            return true;
        }
        let Some(tab) = state.tab_manager.get_tab(id) else {
            return false;
        };
        if tab.is_neura_page() || suspended_tabs.contains(id) {
            return false;
        }
        let Some(wv) = content_views.get(id) else {
            return false;
        };
        self.gen += 1;
        let gen = self.gen;
        if !probe_beforeunload(wv, proxy, false, gen, Some(id.to_string())) {
            return false;
        }
        self.tab_asking.insert(id.to_string(), gen);
        spawn_beforeunload_timeout(rt, proxy, false, gen, Some(id.to_string()));
        true
    }

    fn on_probed(
        &mut self,
        is_window: bool,
        gen: u64,
        tab_id: Option<String>,
        prompt: bool,
        state: &AppState,
        window: &tao::window::Window,
        chrome: &WebView,
        proxy: &tao::event_loop::EventLoopProxy<AppEvent>,
    ) {
        let effects = self.record_probe(is_window, gen, tab_id, prompt, state);
        apply_gate_effects(effects, state, window, chrome, proxy);
    }

    fn resolve_dialog(
        &mut self,
        dialog_id: &str,
        accept: bool,
        state: &AppState,
        window: &tao::window::Window,
        chrome: &WebView,
        proxy: &tao::event_loop::EventLoopProxy<AppEvent>,
    ) -> bool {
        let Some(effects) = self.record_dialog_decision(dialog_id, accept, state) else {
            return false;
        };
        apply_gate_effects(effects, state, window, chrome, proxy);
        true
    }

    fn on_tab_removed(
        &mut self,
        tab_id: &str,
        state: &AppState,
        window: &tao::window::Window,
        chrome: &WebView,
        proxy: &tao::event_loop::EventLoopProxy<AppEvent>,
    ) {
        let effects = self.record_tab_removed(tab_id, state);
        apply_gate_effects(effects, state, window, chrome, proxy);
    }

    fn on_tab_navigated(
        &mut self,
        tab_id: &str,
        state: &AppState,
        window: &tao::window::Window,
        chrome: &WebView,
        proxy: &tao::event_loop::EventLoopProxy<AppEvent>,
    ) {
        let effects = self.record_tab_navigated(tab_id, state);
        apply_gate_effects(effects, state, window, chrome, proxy);
    }
}

fn probe_beforeunload(
    wv: &WebView,
    proxy: &tao::event_loop::EventLoopProxy<AppEvent>,
    is_window: bool,
    gen: u64,
    tab_id: Option<String>,
) -> bool {
    let proxy = proxy.clone();
    run_in_page(wv, BEFOREUNLOAD_PROBE_JS, false, move |value| {
        let _ = proxy.send_event(AppEvent::BeforeUnloadProbed {
            window: is_window,
            gen,
            tab_id: tab_id.clone(),
            prompt: value == "true",
        });
    })
    .is_ok()
}

fn spawn_beforeunload_timeout(
    rt: &tokio::runtime::Runtime,
    proxy: &tao::event_loop::EventLoopProxy<AppEvent>,
    is_window: bool,
    gen: u64,
    tab_id: Option<String>,
) {
    let proxy = proxy.clone();
    rt.spawn(async move {
        tokio::time::sleep(CLOSE_UNLOAD_TIMEOUT).await;
        let _ = proxy.send_event(AppEvent::BeforeUnloadProbed {
            window: is_window,
            gen,
            tab_id,
            prompt: false,
        });
    });
}

/// Brings `tab_id` (and its workspace) to the front with a "Leave site?" dialog.
fn show_close_prompt(
    tab_id: &str,
    dialog_id: &str,
    state: &AppState,
    window: &tao::window::Window,
    chrome: &WebView,
    proxy: &tao::event_loop::EventLoopProxy<AppEvent>,
) {
    window.set_minimized(false);
    window.set_focus();
    if let Some(tab) = state.tab_manager.get_tab(tab_id) {
        if tab.workspace_id != state.tab_manager.active_workspace_id {
            let _ = proxy.send_event(AppEvent::Chrome(ChromeCommand::SwitchWorkspace {
                id: tab.workspace_id.clone(),
            }));
        }
    }
    let _ = proxy.send_event(AppEvent::Chrome(ChromeCommand::SwitchTab {
        id: tab_id.to_string(),
    }));
    let payload = serde_json::json!({
        "kind": "script_dialog",
        "id": dialog_id,
        "tabId": tab_id,
        "dialogKind": "beforeunload",
        "message": "",
        "defaultText": "",
        "canSuppress": false,
    });
    let _ = chrome.evaluate_script(&format!(
        "window.__neura&&window.__neura.showNativeDialog({payload})"
    ));
    let _ = chrome.focus();
}

fn apply_gate_effects(
    effects: Vec<GateEffect>,
    state: &AppState,
    window: &tao::window::Window,
    chrome: &WebView,
    proxy: &tao::event_loop::EventLoopProxy<AppEvent>,
) {
    for effect in effects {
        match effect {
            GateEffect::PromptWindow { tab_id } => {
                show_close_prompt(&tab_id, CLOSE_UNLOAD_DIALOG_ID, state, window, chrome, proxy);
            }
            GateEffect::CompleteWindowClose => {
                let _ = proxy.send_event(AppEvent::Chrome(ChromeCommand::WindowClose));
            }
            GateEffect::PromptTab { tab_id } => {
                show_close_prompt(
                    &tab_id,
                    &tab_close_dialog_id(&tab_id),
                    state,
                    window,
                    chrome,
                    proxy,
                );
            }
            GateEffect::CompleteTabClose { tab_id } => {
                let _ = proxy.send_event(AppEvent::Chrome(ChromeCommand::CloseTab { id: tab_id }));
            }
            GateEffect::ForgetDialogs(ids) => {
                let _ = chrome.evaluate_script(&format!(
                    "window.__neura?.forgetNativeDialogs({})",
                    serde_json::json!(ids)
                ));
            }
        }
    }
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

#[cfg(test)]
mod close_gate_tests {
    use super::*;

    fn test_state_with_tabs(count: usize) -> (AppState, Vec<String>) {
        let conn = rusqlite::Connection::open_in_memory().expect("in-memory sqlite");
        let _ = crate::storage::migrations::run(&conn);
        let dir = std::env::temp_dir().join(format!("ventus-gate-test-{}", uuid::Uuid::new_v4()));
        let mut state = AppState::new(
            conn,
            config::AppSettings::default(),
            &dir,
            "dev".into(),
            "sess".into(),
        );
        let _ = std::fs::remove_dir_all(&dir);
        let mut ids: Vec<String> = state.tab_manager.tabs.iter().map(|t| t.id.clone()).collect();
        while ids.len() < count {
            ids.push(state.tab_manager.new_tab(Some("https://example.com")).id.clone());
        }
        (state, ids)
    }

    #[test]
    fn window_close_ignores_post_timeout_prompts_and_orders_leftmost_tab() {
        let (mut state, ids) = test_state_with_tabs(3);
        let mut gate = CloseGate {
            gen: 1,
            window: Some(WindowCloseState {
                gen: 1,
                waiting: ids.iter().cloned().collect(),
                prompts: HashSet::new(),
                prompting: None,
            }),
            ..Default::default()
        };

        // Tab 2 objects, tab 0 times out, tab 1 objects, then tab 0 answers late post-timeout.
        assert_eq!(gate.record_probe(true, 1, Some(ids[2].clone()), true, &state), vec![]);
        assert_eq!(gate.record_probe(true, 1, Some(ids[1].clone()), true, &state), vec![]);
        // Timeout clears waiting and prompts leftmost objecting tab (ids[1]).
        assert_eq!(
            gate.record_probe(true, 1, None, false, &state),
            vec![GateEffect::PromptWindow { tab_id: ids[1].clone() }]
        );
        // Late response for ids[0] after timeout must NOT enqueue another prompt.
        assert_eq!(gate.record_probe(true, 1, Some(ids[0].clone()), true, &state), vec![]);

        // Closing ids[2] before accepting ids[1] drops ids[2], so accepting ids[1] completes close.
        state.tab_manager.close_tab(&ids[2]);
        assert_eq!(gate.record_tab_removed(&ids[2], &state), vec![]);
        assert_eq!(
            gate.record_dialog_decision(CLOSE_UNLOAD_DIALOG_ID, true, &state),
            Some(vec![GateEffect::CompleteWindowClose])
        );
        assert!(gate.window_cleared);
    }

    #[test]
    fn bulk_tab_close_prompts_sequentially_and_ignores_missing_tabs() {
        let (mut state, ids) = test_state_with_tabs(3);
        let mut gate = CloseGate::default();
        gate.tab_asking.insert(ids[0].clone(), 1);
        gate.tab_asking.insert(ids[1].clone(), 2);
        gate.tab_asking.insert(ids[2].clone(), 3);

        // First prompt displays immediately; second queues behind it.
        assert_eq!(
            gate.record_probe(false, 1, Some(ids[0].clone()), true, &state),
            vec![GateEffect::PromptTab { tab_id: ids[0].clone() }]
        );
        assert_eq!(gate.record_probe(false, 2, Some(ids[1].clone()), true, &state), vec![]);

        // If ids[2] was already removed before its probe returned, it does not prompt or close.
        state.tab_manager.close_tab(&ids[2]);
        assert_eq!(gate.record_probe(false, 3, Some(ids[2].clone()), true, &state), vec![]);

        // Accepting ids[0] clears it for close and advances to ids[1].
        assert_eq!(
            gate.record_dialog_decision(&tab_close_dialog_id(&ids[0]), true, &state),
            Some(vec![
                GateEffect::CompleteTabClose { tab_id: ids[0].clone() },
                GateEffect::PromptTab { tab_id: ids[1].clone() },
            ])
        );
        assert!(gate.has_active_prompt_for(&ids[1]));

        // Navigating ids[1] dismisses its pending close dialog cleanly.
        assert_eq!(
            gate.record_tab_navigated(&ids[1], &state),
            vec![GateEffect::ForgetDialogs(vec![tab_close_dialog_id(&ids[1])])]
        );
        assert!(!gate.has_active_prompt_for(&ids[1]));
    }

    #[test]
    fn tab_close_cancels_window_close_and_window_close_clears_tab_prompts() {
        let (state, ids) = test_state_with_tabs(2);
        let mut gate = CloseGate {
            window: Some(WindowCloseState {
                gen: 1,
                prompting: Some(ids[0].clone()),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(
            gate.cancel_window_effects(),
            vec![GateEffect::ForgetDialogs(vec![CLOSE_UNLOAD_DIALOG_ID.to_string()])]
        );
        assert!(gate.window.is_none());

        gate.tab_prompting = Some(ids[1].clone());
        gate.tab_prompts.push_back(ids[0].clone());
        assert_eq!(
            gate.clear_tab_closes_effects(),
            vec![GateEffect::ForgetDialogs(vec![tab_close_dialog_id(&ids[1])])]
        );
        assert!(gate.tab_prompting.is_none());
        assert!(gate.tab_prompts.is_empty());
        let _ = state;
    }
}
