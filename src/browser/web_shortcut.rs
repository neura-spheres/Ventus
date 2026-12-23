//! Desktop shortcuts that open a website in Ventus: a `.lnk` that runs `ventus.exe --url <page>`.

use crate::ui::events::WebShortcutAction;
use anyhow::{Context, Result};
use image::{imageops, DynamicImage, RgbaImage};
use std::path::{Path, PathBuf};
use std::time::Duration;
use url::Url;

/// The page's own icon links, largest declared size first.
pub const ICON_LINKS_JS: &str = r#"Array.from(document.querySelectorAll('link[rel][href]'))
  .filter(l => /(^|\s)(icon|apple-touch-icon|apple-touch-icon-precomposed|fluid-icon)(\s|$)/i.test(l.rel))
  .map(l => [l.href, parseInt(l.getAttribute('sizes')) || 0])
  .sort((a, b) => b[1] - a[1])
  .map(l => l[0])"#;

const ICON_SIZES: [u32; 7] = [16, 24, 32, 48, 64, 128, 256];
const MAX_NAME_CHARS: usize = 80;

/// The sharpest icon the site has. A tab's own icon is often 16 px, too small for a desktop.
pub async fn fetch_icon(
    page_url: &str,
    links: Vec<String>,
    favicon: Option<String>,
) -> Option<DynamicImage> {
    let page = Url::parse(page_url).ok()?;
    let at_root = |path| page.join(path).ok().map(String::from);
    let mut urls: Vec<String> = Vec::new();
    for url in (links.into_iter().take(6))
        .chain(at_root("/apple-touch-icon.png"))
        .chain(favicon)
        .chain(at_root("/favicon.ico"))
    {
        if !urls.contains(&url) {
            urls.push(url);
        }
    }

    let mut requests = tokio::task::JoinSet::new();
    for (order, url) in urls.into_iter().enumerate() {
        let page_url = page_url.to_string();
        requests.spawn(async move {
            let data = super::omnibox::fetch_favicon_data_uri(&url, &page_url).await;
            Some((order, decode_icon(&data.ok()?)?))
        });
    }
    let mut found = Vec::new();
    // One slow server must not hold the shortcut back.
    let _ = tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(icon) = requests.join_next().await {
            found.extend(icon.ok().flatten());
        }
    })
    .await;
    found
        .into_iter()
        .max_by_key(|(order, icon)| {
            let size = icon.width().min(icon.height()).min(256);
            (size, std::cmp::Reverse(*order))
        })
        .map(|(_, icon)| icon)
}

/// None for SVG, which the `image` crate cannot draw, and for tracking pixels.
fn decode_icon(data_uri: &str) -> Option<DynamicImage> {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    let bytes = STANDARD.decode(data_uri.split_once(',')?.1).ok()?;
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(4096);
    reader.limits(limits);
    let icon = reader.decode().ok()?;
    (icon.width().min(icon.height()) >= 16).then_some(icon)
}

/// Every size Windows shows, so the icon is sharp in each desktop view.
fn encode_ico(icon: &DynamicImage) -> Result<Vec<u8>> {
    use image::codecs::ico::{IcoEncoder, IcoFrame};
    let icon = icon.to_rgba8();
    let side = icon.width().max(icon.height());
    let mut square = RgbaImage::new(side, side);
    let (x, y) = ((side - icon.width()) / 2, (side - icon.height()) / 2);
    imageops::replace(&mut square, &icon, x.into(), y.into());
    // Resized with premultiplied alpha, or the invisible pixels darken the edges.
    for pixel in square.pixels_mut() {
        let alpha = u32::from(pixel[3]);
        for channel in &mut pixel.0[..3] {
            *channel = (u32::from(*channel) * alpha / 255) as u8;
        }
    }
    let mut frames = Vec::new();
    for size in ICON_SIZES {
        let mut frame = imageops::resize(&square, size, size, imageops::FilterType::Lanczos3);
        for pixel in frame.pixels_mut() {
            let alpha = u32::from(pixel[3]).max(1);
            for channel in &mut pixel.0[..3] {
                *channel = (u32::from(*channel) * 255 / alpha).min(255) as u8;
            }
        }
        let color = image::ExtendedColorType::Rgba8;
        frames.push(IcoFrame::as_png(frame.as_raw(), size, size, color)?);
    }
    let mut ico = Vec::new();
    IcoEncoder::new(&mut ico).encode_images(&frames)?;
    Ok(ico)
}

/// The page title as a file name: no unread count, and nothing Windows refuses.
fn shortcut_name(title: &str, url: &Url) -> String {
    let host = url.host_str().unwrap_or("Website");
    let host = host.strip_prefix("www.").unwrap_or(host);
    let mut title = title.trim();
    // "(3) WhatsApp"
    if let Some((count, rest)) = title.strip_prefix('(').and_then(|t| t.split_once(')')) {
        if count.starts_with(|c: char| c.is_ascii_digit()) && count.len() <= 6 {
            title = rest.trim();
        }
    }
    if title.contains("://") {
        title = "";
    }
    let clean = |text: &str| -> String {
        let text: String = text
            .chars()
            // Direction marks can make a name read as something else.
            .filter(|c| !matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
            .map(|c| if c.is_control() || r#"<>:"/\|?*"#.contains(c) { ' ' } else { c })
            .collect();
        let words = text.split_whitespace().collect::<Vec<_>>().join(" ");
        let short: String = words.chars().take(MAX_NAME_CHARS).collect();
        short.trim_matches(['.', ' ']).to_string()
    };
    let mut name = clean(title);
    if name.is_empty() {
        name = clean(host);
    }
    let stem = name
        .split('.')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_uppercase();
    let port = stem.strip_prefix("COM").or(stem.strip_prefix("LPT"));
    if matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || port.is_some_and(|n| n.chars().count() == 1)
    {
        name.insert_str(0, "Open ");
    }
    name
}

/// None if Windows would change the address when the shortcut runs.
fn shortcut_args(url: &Url) -> Option<String> {
    let mut url = url.clone();
    // Anyone can read a shortcut, so a sign-in in the address stays out of it.
    let _ = url.set_username("");
    let _ = url.set_password(None);
    // Either character could end the quoted argument early.
    let args = format!(
        r#"--url "{}""#,
        url.as_str().replace('"', "%22").replace('\\', "%5C")
    );
    // Windows fills in %NAME% inside a shortcut, which would tell the site what it holds.
    let lower = args.to_lowercase();
    let expands = std::env::vars_os()
        .any(|(name, _)| lower.contains(&format!("%{}%", name.to_string_lossy().to_lowercase())));
    (!expands).then_some(args)
}

/// Creates or removes the page's shortcut and returns what to tell the user, and whether the
/// page has a shortcut now. Blocking: call it off the UI thread.
#[cfg(windows)]
pub fn run(
    action: WebShortcutAction,
    url: &str,
    title: &str,
    icon: Option<&DynamicImage>,
    data_dir: &Path,
) -> (Option<Result<String>>, bool) {
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
    let dirs = directories::UserDirs::new();
    let Some(desktop) = dirs.as_ref().and_then(|dirs| dirs.desktop_dir()) else {
        return (Some(Err(anyhow::anyhow!("no desktop folder"))), false);
    };
    let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
    let start_menu = start_menu_dir();
    let places: Vec<PathBuf> = std::iter::once(desktop.to_path_buf())
        .chain(start_menu.as_ref().ok().cloned())
        .collect();
    let done = match action {
        WebShortcutAction::Check => None,
        WebShortcutAction::Create => {
            Some(create_in(desktop, start_menu, url, title, icon, data_dir))
        }
        WebShortcutAction::Remove => Some(remove_in(&places, url)),
    };
    let exists = !find_all(&places, url).is_empty();
    if com {
        unsafe { CoUninitialize() };
    }
    (done, exists)
}

#[cfg(not(windows))]
pub fn run(
    _: WebShortcutAction,
    _: &str,
    _: &str,
    _: Option<&DynamicImage>,
    _: &Path,
) -> (Option<Result<String>>, bool) {
    let error = anyhow::anyhow!("desktop shortcuts need Windows");
    (Some(Err(error)), false)
}

#[cfg(windows)]
fn start_menu_dir() -> Result<PathBuf> {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{FOLDERID_Programs, SHGetKnownFolderPath, KF_FLAG_DEFAULT};
    let programs = unsafe {
        let raw = SHGetKnownFolderPath(&FOLDERID_Programs, KF_FLAG_DEFAULT, None)?;
        let path = raw.to_string();
        CoTaskMemFree(Some(raw.0 as *const _));
        path?
    };
    Ok(Path::new(&programs).join("Ventus Websites"))
}

/// Puts the shortcut on the desktop and in the Start menu, where Windows search finds it.
#[cfg(windows)]
fn create_in(
    desktop: &Path,
    start_menu: Result<PathBuf>,
    url: &str,
    title: &str,
    icon: Option<&DynamicImage>,
    data_dir: &Path,
) -> Result<String> {
    let url = Url::parse(url)?;
    let args = shortcut_args(&url).context("Windows would change this address")?;
    let exe = std::env::current_exe()?;
    // A site without a usable icon gets the Ventus one.
    let icon = icon.and_then(|icon| save_icon(icon, data_dir).ok());
    let put = |dir: &Path, name: &str| -> Result<String> {
        let path = shortcut_path(dir, name, &args);
        write_link(&path, &exe, &args, icon.as_deref())?;
        let name = path.file_stem().unwrap_or_default().to_string_lossy();
        Ok(name.into_owned())
    };
    let name = put(desktop, &shortcut_name(title, &url))?;
    let searchable = start_menu.and_then(|dir| {
        std::fs::create_dir_all(&dir)?;
        put(&dir, &name)
    });
    if let Err(error) = &searchable {
        tracing::warn!(target: "ventus::shortcut", %error, "could not add a shortcut to the Start menu");
    }
    let place = if searchable.is_ok() {
        "your desktop and Windows search"
    } else {
        "your desktop"
    };
    Ok(format!("Added \u{201c}{name}\u{201d} to {place}"))
}

/// Removes the page's shortcuts. The icon stays: a shortcut pinned to the taskbar may use it.
#[cfg(windows)]
fn remove_in(places: &[PathBuf], url: &str) -> Result<String> {
    let found = find_all(places, url);
    let first = found.first().context("this page has no shortcut")?;
    let name = first.file_stem().unwrap_or_default().to_string_lossy();
    for path in &found {
        std::fs::remove_file(path)?;
    }
    if let Some(start_menu) = places.get(1) {
        // Fails, as it should, while other websites are still in there.
        let _ = std::fs::remove_dir(start_menu);
    }
    Ok(format!(
        "Removed \u{201c}{name}\u{201d} from your desktop and Windows search"
    ))
}

#[cfg(windows)]
fn find_all(places: &[PathBuf], url: &str) -> Vec<PathBuf> {
    let Some(args) = Url::parse(url).ok().and_then(|url| shortcut_args(&url)) else {
        return Vec::new();
    };
    places.iter().flat_map(|dir| find(dir, &args)).collect()
}

/// The page's shortcuts in `dir`, whatever their name. Any copy of Ventus counts, so one that
/// opens an old or moved copy is updated or removed too.
#[cfg(windows)]
fn find(dir: &Path, args: &str) -> Vec<PathBuf> {
    let is_ventus = |target: &Path| {
        let name = target.file_name().unwrap_or_default().to_string_lossy();
        name.to_ascii_lowercase().starts_with("ventus")
    };
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "lnk"))
        .filter(|path| {
            read_link(path).is_ok_and(|(target, saved)| saved == args && is_ventus(&target))
        })
        .collect()
}

/// The shortcut `dir` already has for this page, or else a free name. Another file is never
/// replaced.
#[cfg(windows)]
fn shortcut_path(dir: &Path, name: &str, args: &str) -> PathBuf {
    if let Some(path) = find(dir, args).into_iter().next() {
        return path;
    }
    let mut path = dir.join(format!("{name}.lnk"));
    let mut n = 2;
    while path.symlink_metadata().is_ok() {
        path = dir.join(format!("{name} ({n}).lnk"));
        n += 1;
    }
    path
}

/// Named by content: Windows keeps showing the old picture when a file changes in place.
fn save_icon(icon: &DynamicImage, data_dir: &Path) -> Result<PathBuf> {
    use sha2::{Digest, Sha256};
    let ico = encode_ico(icon)?;
    let hash: String = Sha256::digest(&ico)[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let dir = data_dir.join("shortcut_icons");
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(format!("{hash}.ico"));
    std::fs::write(&path, ico)?;
    Ok(path)
}

#[cfg(windows)]
fn write_link(path: &Path, exe: &Path, args: &str, icon: Option<&Path>) -> Result<()> {
    use windows::core::{Interface, HSTRING};
    use windows::Win32::System::Com::{CoCreateInstance, IPersistFile, CLSCTX_INPROC_SERVER};
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.SetPath(&HSTRING::from(exe))?;
        link.SetArguments(&HSTRING::from(args))?;
        if let Some(dir) = exe.parent() {
            link.SetWorkingDirectory(&HSTRING::from(dir))?;
        }
        link.SetIconLocation(&HSTRING::from(icon.unwrap_or(exe)), 0)?;
        link.cast::<IPersistFile>()?
            .Save(&HSTRING::from(path), true)?;
    }
    Ok(())
}

/// The program and arguments of a shortcut.
#[cfg(windows)]
fn read_link(path: &Path) -> Result<(PathBuf, String)> {
    use windows::core::{Interface, HSTRING};
    use windows::Win32::System::Com::{
        CoCreateInstance, IPersistFile, CLSCTX_INPROC_SERVER, STGM_READ,
    };
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
    let mut target = [0u16; 1024];
    let mut args = vec![0u16; 32768];
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.cast::<IPersistFile>()?
            .Load(&HSTRING::from(path), STGM_READ)?;
        link.GetPath(&mut target, std::ptr::null_mut(), 0)?;
        link.GetArguments(&mut args)?;
    }
    let text = |buffer: &[u16]| {
        let end = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
        String::from_utf16_lossy(&buffer[..end])
    };
    Ok((text(&target).into(), text(&args)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(title: &str) -> String {
        shortcut_name(title, &Url::parse("https://www.site.test/a").unwrap())
    }

    #[test]
    fn names_are_valid_windows_file_names() {
        assert_eq!(name("(3) WhatsApp"), "WhatsApp");
        assert_eq!(name("(99+) Inbox"), "Inbox");
        assert_eq!(name("(Official) Shop"), "(Official) Shop");
        assert_eq!(name("a/b: \"c\" | d?\n"), "a b c d");
        assert_eq!(name("Wait..."), "Wait");
        assert_eq!(name("Umlaut äöü 日本"), "Umlaut äöü 日本");
        assert_eq!(name("x\u{202e}gpj.exe"), "xgpj.exe");
        for empty in ["", " ", "...", "(2)", "???", "https://www.site.test/a"] {
            assert_eq!(name(empty), "site.test", "{empty:?}");
        }
        assert_eq!(name("con"), "Open con");
        assert_eq!(name("COM1.txt"), "Open COM1.txt");
        assert_eq!(name("Company"), "Company");
        assert_eq!(name(&"é".repeat(300)).chars().count(), MAX_NAME_CHARS);
    }

    #[test]
    fn address_stays_one_argument_and_leaks_nothing() {
        let args = |url: &str| shortcut_args(&Url::parse(url).unwrap());
        assert_eq!(
            args("https://me:secret@site.test/a b?q=\"x\\#y\\").unwrap(),
            r#"--url "https://site.test/a%20b?q=%22x%5C#y%5C""#
        );
        assert!(args("https://site.test/?a=%20b%20&c=100%").is_some());
        assert!(args("https://site.test/?u=%PATH%").is_none());
        assert!(args("https://site.test/?u=%path%41").is_none());
    }

    #[test]
    fn icon_holds_every_size_and_keeps_clean_edges() {
        // Wide, white, with invisible black around it.
        let mut wide = RgbaImage::new(200, 100);
        for (x, _, pixel) in wide.enumerate_pixels_mut() {
            if x >= 100 {
                *pixel = image::Rgba([255, 255, 255, 255]);
            }
        }
        let ico = encode_ico(&wide.into()).unwrap();
        assert_eq!(ico[4], ICON_SIZES.len() as u8);
        let largest = image::load_from_memory(&ico).unwrap().to_rgba8();
        assert_eq!(largest.dimensions(), (256, 256));
        assert_eq!(largest.get_pixel(0, 0)[3], 0);
        assert!(largest.pixels().all(|p| p[3] < 40 || p[0] > 240));
    }

    #[test]
    fn unusable_icons_are_skipped() {
        use base64::{engine::general_purpose::STANDARD, Engine as _};
        let png = |size| {
            let mut png = std::io::Cursor::new(Vec::new());
            RgbaImage::new(size, size)
                .write_to(&mut png, image::ImageFormat::Png)
                .unwrap();
            format!(
                "data:image/png;base64,{}",
                STANDARD.encode(png.into_inner())
            )
        };
        assert!(decode_icon(&png(32)).is_some());
        assert!(decode_icon(&png(1)).is_none());
        assert!(decode_icon("data:image/svg+xml;base64,PHN2Zy8+").is_none());
        assert!(decode_icon("junk").is_none());
    }

    #[cfg(windows)]
    #[test]
    fn shortcuts_are_reused_but_never_replace_other_files() {
        use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let dir = std::env::temp_dir().join(format!("ventus-lnk-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = std::env::current_exe().unwrap();
        let icon = DynamicImage::new_rgba8(64, 64);
        let start = dir.join("Start");
        let make = |url: &str, title: &str| {
            let message = create_in(&dir, Ok(start.clone()), url, title, Some(&icon), &dir);
            let message = message.unwrap();
            let (name, place) = message.split_once('\u{201d}').unwrap();
            assert_eq!(place, " to your desktop and Windows search");
            name.strip_prefix("Added \u{201c}").unwrap().to_string()
        };

        std::fs::write(dir.join("Chat.lnk"), "another app").unwrap();
        assert_eq!(make("https://a.test/", "Chat"), "Chat (2)");
        assert_eq!(make("https://b.test/", "Chat"), "Chat (3)");
        // The same page again, under a new title or a name the user gave it.
        assert_eq!(make("https://a.test/", "New title"), "Chat (2)");
        std::fs::rename(dir.join("Chat (2).lnk"), dir.join("Mine.lnk")).unwrap();
        assert_eq!(make("https://a.test/", "Chat"), "Mine");
        let other = std::fs::read_to_string(dir.join("Chat.lnk")).unwrap();
        assert_eq!(other, "another app");
        assert_eq!(std::fs::read_dir(&start).unwrap().count(), 2);

        // Long addresses must survive whole, in both places.
        for length in [900, 2000, 7000] {
            let url = format!("https://a.test/?q={}", "a".repeat(length));
            let name = make(&url, &format!("Long 日本 {length}"));
            for place in [&dir, &start] {
                let (target, args) = read_link(&place.join(format!("{name}.lnk"))).unwrap();
                assert_eq!(target, exe);
                assert_eq!(args, format!("--url \"{url}\""), "{length}");
            }
        }

        // Removing takes the page's own shortcuts, even ones that open another copy of Ventus.
        let places = [dir.clone(), start.clone()];
        let old_copy = dir.join("Old.lnk");
        let args = shortcut_args(&Url::parse("https://a.test/").unwrap()).unwrap();
        write_link(&old_copy, Path::new(r"C:\gone\Ventus-1.0.exe"), &args, None).unwrap();
        let other_app = dir.join("Other.lnk");
        write_link(&other_app, Path::new(r"C:\gone\other.exe"), &args, None).unwrap();
        assert_eq!(find_all(&places, "https://a.test/").len(), 3);
        let message = remove_in(&places, "https://a.test/").unwrap();
        assert!(message.ends_with("from your desktop and Windows search"));
        assert!(find_all(&places, "https://a.test/").is_empty());
        assert!(remove_in(&places, "https://a.test/").is_err());
        assert!(other_app.exists() && dir.join("Chat.lnk").exists());
        assert_eq!(find_all(&places, "https://b.test/").len(), 2);

        // The Start menu folder goes with its last website.
        for path in find_all(&places, "https://b.test/") {
            let (_, args) = read_link(&path).unwrap();
            assert_eq!(args, "--url \"https://b.test/\"");
        }
        for length in [900, 2000, 7000] {
            remove_in(
                &places,
                &format!("https://a.test/?q={}", "a".repeat(length)),
            )
            .unwrap();
        }
        assert!(start.exists());
        remove_in(&places, "https://b.test/").unwrap();
        assert!(!start.exists());

        // No Start menu: the desktop still gets its shortcut, and the message says only that.
        let missing = Err(anyhow::anyhow!("no Start menu"));
        let message = create_in(&dir, missing, "https://c.test/", "C", None, &dir).unwrap();
        assert_eq!(message, "Added \u{201c}C\u{201d} to your desktop");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
