const VENTUS_MANIFEST: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <assemblyIdentity type="win32" name="NeuraSpheres.Ventus" version="1.0.0.0" processorArchitecture="*"/>
  <dependency>
    <dependentAssembly>
      <assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls" version="6.0.0.0" processorArchitecture="*" publicKeyToken="6595b64144ccf1df" language="*"/>
    </dependentAssembly>
  </dependency>
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="asInvoker" uiAccess="false"/>
      </requestedPrivileges>
    </security>
  </trustInfo>
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true</dpiAware>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness>
    </windowsSettings>
  </application>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
    <application>
      <supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"/>
      <supportedOS Id="{1f676c76-80e1-4239-95bb-83d0f6d0da78}"/>
    </application>
  </compatibility>
</assembly>
"#;

fn main() {
    let version = std::env::var("VENTUS_VERSION")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(app_version);
    println!("cargo:rerun-if-changed=config.yaml");
    println!("cargo:rerun-if-env-changed=VENTUS_VERSION");
    println!("cargo:rustc-env=NEURA_APP_VERSION={version}");

    emit_cloud_env();
    emit_precomputed_assets();
    #[cfg(windows)]
    build_legacy_host();

    let png_path = std::path::Path::new("public/ventus.png");
    if !png_path.exists() {
        return;
    }
    let png_bytes = match std::fs::read(png_path) {
        Ok(b) => b,
        Err(_) => return,
    };

    let assets_dir = std::path::Path::new("assets");
    std::fs::create_dir_all(assets_dir).ok();
    let ico_path = assets_dir.join("logo.ico");
    let resized = resize_png_256(&png_bytes);
    std::fs::write(&ico_path, build_png_ico(&resized)).ok();

    #[cfg(windows)]
    {
        let mut res = winres::WindowsResource::new();
        res.set_manifest(VENTUS_MANIFEST);
        res.set_icon(ico_path.to_string_lossy().as_ref());
        res.set("ProductName", "Ventus");
        res.set("FileDescription", "Ventus");
        res.set("ProductVersion", &version);
        res.set("FileVersion", &version);
        if let Some(v) = version_info(&version) {
            res.set_version_info(winres::VersionInfo::FILEVERSION, v);
            res.set_version_info(winres::VersionInfo::PRODUCTVERSION, v);
        }
        if let Err(e) = res.compile() {
            println!("cargo:warning=winres compile failed: {e}");
        }
    }

    println!("cargo:rerun-if-changed=public/ventus.png");
}

// Embed the optional renderer so portable builds and self-updates carry exactly
// the same helper as the installer. The compiler is part of Windows .NET 4.x.
#[cfg(windows)]
fn build_legacy_host() {
    println!("cargo:rerun-if-changed=src/runtime/LegacyHost.cs");
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    let manifest = out.join("legacy.manifest");
    std::fs::write(
        &manifest,
        VENTUS_MANIFEST.replace("NeuraSpheres.Ventus", "NeuraSpheres.VentusLegacy"),
    )
    .unwrap();
    let compiler = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap())
        .join(r"Microsoft.NET\Framework\v4.0.30319\csc.exe");
    let status = std::process::Command::new(&compiler)
        .args([
            "/nologo",
            "/target:winexe",
            "/platform:x86",
            "/optimize+",
            "/warnaserror",
        ])
        .arg(format!("/win32manifest:{}", manifest.display()))
        .arg(format!("/out:{}", out.join("VentusLegacy.exe").display()))
        .arg(r"src\runtime\LegacyHost.cs")
        .status()
        .unwrap_or_else(|e| {
            panic!(
                "Windows .NET Framework 4 compiler ({}) unavailable: {e}",
                compiler.display()
            )
        });
    assert!(status.success(), "Legacy host compilation failed");
    // installer/ventus.iss ships this copy next to ventus.exe, which the app
    // prefers over extracting one. A running dev helper may hold the old file:
    // the app then sees a mismatch and extracts the embedded copy instead.
    let profile_dir = out
        .ancestors()
        .find(|p| p.file_name() == Some(std::ffi::OsStr::new("build")))
        .and_then(|p| p.parent())
        .or_else(|| out.ancestors().nth(3))
        .unwrap();
    let staged = profile_dir.join("VentusLegacy.exe");
    if let Err(err) = std::fs::copy(out.join("VentusLegacy.exe"), &staged) {
        println!("cargo:warning=Could not stage {}: {err}", staged.display());
    }
}

fn emit_cloud_env() {
    println!("cargo:rerun-if-changed=cloud.env");
    let Ok(contents) = std::fs::read_to_string("cloud.env") else {
        return;
    };
    for line in contents.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let value = value.trim();
        if key.is_empty() {
            continue;
        }
        println!("cargo:rustc-env=VENTUS_{key}={value}");
    }
}

fn app_version() -> String {
    let cfg = std::fs::read_to_string("config.yaml").expect("read config.yaml");
    for line in cfg.lines() {
        let line = line.trim();
        let Some(rest) = line.strip_prefix("version:") else {
            continue;
        };
        let version = rest.trim().trim_matches('"').trim_matches('\'');
        if !version.is_empty() {
            return version.to_string();
        }
    }
    panic!("config.yaml must contain version: x.y.z");
}

fn version_info(version: &str) -> Option<u64> {
    let core = version.split('-').next().unwrap_or(version);
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next()?.parse::<u64>().ok()?;
    let patch = parts.next()?.parse::<u64>().ok()?;
    Some((major << 48) | (minor << 32) | (patch << 16))
}

fn resize_png_256(png: &[u8]) -> Vec<u8> {
    use image::imageops::FilterType;
    let img = match image::load_from_memory(png) {
        Ok(i) => i,
        Err(_) => return png.to_vec(),
    };
    let resized = img.resize_exact(256, 256, FilterType::Lanczos3);
    let mut buf = Vec::new();
    resized
        .write_to(&mut std::io::Cursor::new(&mut buf), image::ImageFormat::Png)
        .ok();
    buf
}

fn build_png_ico(png: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(22 + png.len());
    out.extend_from_slice(&[0u8, 0, 1, 0, 1, 0]);
    out.push(0);
    out.push(0);
    out.push(0);
    out.push(0);
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(&(png.len() as u32).to_le_bytes());
    out.extend_from_slice(&22u32.to_le_bytes());
    out.extend_from_slice(png);
    out
}

fn emit_precomputed_assets() {
    use image::imageops::FilterType;
    let out_dir = std::path::PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));

    println!("cargo:rerun-if-changed=public/ventus.png");
    println!("cargo:rerun-if-changed=public/textlogoWhite.png");
    println!("cargo:rerun-if-changed=public/textlogoBlack.png");
    println!("cargo:rerun-if-changed=assets/fonts/GoogleSans-Latin.woff2");

    // 1. 64x64 logo data URL + 32x32 RGBA window icon
    let logo_bytes = std::fs::read("public/ventus.png").unwrap_or_default();
    let logo_img = image::load_from_memory(&logo_bytes)
        .unwrap_or_else(|_| image::DynamicImage::new_rgba8(64, 64));

    let logo_64 = logo_img.resize(64, 64, FilterType::Lanczos3);
    let mut buf64 = Vec::new();
    let _ = logo_64.write_to(
        &mut std::io::Cursor::new(&mut buf64),
        image::ImageFormat::Png,
    );
    let logo_data_url = format!("data:image/png;base64,{}", encode_base64(&buf64));
    std::fs::write(out_dir.join("logo_64_data_url.txt"), logo_data_url).expect("write logo_64");

    let icon_32 = logo_img
        .resize_exact(32, 32, FilterType::Lanczos3)
        .to_rgba8();
    std::fs::write(out_dir.join("window_icon_32.rgba"), icon_32.into_raw())
        .expect("write window_icon_32");

    // 2. Trimmed & resized wordmarks
    for (src, dst) in [
        ("public/textlogoWhite.png", "logo_text_white_data_url.txt"),
        ("public/textlogoBlack.png", "logo_text_black_data_url.txt"),
    ] {
        let bytes = std::fs::read(src).unwrap_or_default();
        let data_url = build_wordmark_data_url(&bytes);
        std::fs::write(out_dir.join(dst), data_url).expect("write wordmark");
    }

    // 3. Google Sans font data URL
    let font_bytes = std::fs::read("assets/fonts/GoogleSans-Latin.woff2").unwrap_or_default();
    let font_data_url = format!("data:font/woff2;base64,{}", encode_base64(&font_bytes));
    std::fs::write(out_dir.join("google_sans_data_url.txt"), font_data_url)
        .expect("write google_sans");
}

fn build_wordmark_data_url(bytes: &[u8]) -> String {
    use image::imageops::FilterType;
    let Ok(img) = image::load_from_memory(bytes) else {
        return String::new();
    };
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (w, h, 0u32, 0u32);
    for (x, y, px) in rgba.enumerate_pixels() {
        if px[3] <= 16 {
            continue;
        }
        min_x = min_x.min(x);
        min_y = min_y.min(y);
        max_x = max_x.max(x);
        max_y = max_y.max(y);
    }
    if max_x < min_x || max_y < min_y {
        return String::new();
    }
    let pad = 6u32;
    let cx = min_x.saturating_sub(pad);
    let cy = min_y.saturating_sub(pad);
    let cw = (max_x - min_x + 1 + pad * 2).min(w - cx);
    let ch = (max_y - min_y + 1 + pad * 2).min(h - cy);
    let trimmed = image::DynamicImage::ImageRgba8(rgba).crop_imm(cx, cy, cw, ch);
    let resized = trimmed.resize(640, 96, FilterType::Lanczos3);
    let mut buf = Vec::new();
    let _ = resized.write_to(&mut std::io::Cursor::new(&mut buf), image::ImageFormat::Png);
    format!("data:image/png;base64,{}", encode_base64(&buf))
}

fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    let mut chunks = input.chunks_exact(3);
    for chunk in &mut chunks {
        let n = ((chunk[0] as u32) << 16) | ((chunk[1] as u32) << 8) | (chunk[2] as u32);
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(TABLE[((n >> 6) & 63) as usize] as char);
        out.push(TABLE[(n & 63) as usize] as char);
    }
    match chunks.remainder() {
        [a] => {
            let n = (*a as u32) << 16;
            out.push(TABLE[((n >> 18) & 63) as usize] as char);
            out.push(TABLE[((n >> 12) & 63) as usize] as char);
            out.push('=');
            out.push('=');
        }
        [a, b] => {
            let n = ((*a as u32) << 16) | ((*b as u32) << 8);
            out.push(TABLE[((n >> 18) & 63) as usize] as char);
            out.push(TABLE[((n >> 12) & 63) as usize] as char);
            out.push(TABLE[((n >> 6) & 63) as usize] as char);
            out.push('=');
        }
        _ => {}
    }
    out
}
