//! Platform helpers for detecting installed folder-capable apps and opening a
//! workspace path in one of them (editors, terminals, the file manager).
//!
//! macOS resolves apps through Launch Services bundle ids; Windows probes the
//! usual install locations and `PATH` and launches the executable directly.
//! Both feed the same [`ExternalApp`] menu the header renders.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui::{Image, SharedString, TitlebarOptions, Window};
// `point`/`px` place the macOS traffic lights; no other platform takes a
// position, so they stay behind the same gate as that titlebar.
#[cfg(target_os = "macos")]
use gpui::{point, px};
use serde::{Deserialize, Serialize};

/// A folder-capable application the header's "open in" control can target,
/// resolved against what is installed on this machine.
#[derive(Clone)]
pub struct ExternalApp {
    /// Stable identifier persisted as the user's preferred target.
    pub id: &'static str,
    pub label: &'static str,
    /// The launch target that resolved here: a Launch Services bundle id on
    /// macOS, the executable's full path on Windows. Handed back to
    /// [`open_path_in_app`] together with the [`ExternalApp`] so the platform
    /// can also recover any app-specific arguments.
    pub target: String,
    pub icon: Arc<Image>,
}

/// Known folder-capable apps in menu order — editors, the file manager,
/// terminals, IDEs. An entry lists every bundle id it ships under; the first
/// installed one wins.
#[cfg(target_os = "macos")]
const TERMY_BUNDLE_ID: &str = "com.lassevestergaard.termy";

/// tmux ships no app bundle, so its menu row borrows Terminal.app's icon and
/// window; [`open_path_in_app`] launches a session there instead of handing the
/// terminal a folder.
#[cfg(target_os = "macos")]
const TMUX_APP_ID: &str = "tmux";

/// The terminals run together after the file manager, and tmux closes them: it
/// is the one entry that is not an app at all.
#[cfg(target_os = "macos")]
const OPEN_IN_CATALOG: &[(&str, &str, &[&str])] = &[
    ("vscode", "VS Code", &["com.microsoft.VSCode"]),
    ("cursor", "Cursor", &["com.todesktop.230313mzl4w4u92"]),
    ("zed", "Zed", &["dev.zed.Zed", "dev.zed.Zed-Preview"]),
    ("finder", "Finder", &["com.apple.finder"]),
    ("terminal", "Terminal", &["com.apple.Terminal"]),
    ("rex", "Rex", &["com.superlogical.rex"]),
    ("termy", "Termy", &[TERMY_BUNDLE_ID]),
    ("iterm2", "iTerm2", &["com.googlecode.iterm2"]),
    ("ghostty", "Ghostty", &["com.mitchellh.ghostty"]),
    ("kitty", "Kitty", &["net.kovidgoyal.kitty"]),
    ("alacritty", "Alacritty", &["org.alacritty"]),
    ("wezterm", "WezTerm", &["com.github.wez.wezterm"]),
    ("tabby", "Tabby", &["org.tabby"]),
    ("hyper", "Hyper", &["co.zeit.hyper"]),
    ("rio", "Rio", &["com.raphamorim.rio"]),
    ("wave", "Wave", &["dev.commandline.waveterm"]),
    ("warp", "Warp", &["dev.warp.Warp-Stable", "dev.warp.Warp"]),
    // Terminal.app is not installed *as tmux*: the bundle id only supplies the
    // icon and the host window. Detection gates this row on the binary.
    (TMUX_APP_ID, "tmux", &["com.apple.Terminal"]),
    ("xcode", "Xcode", &["com.apple.dt.Xcode"]),
    (
        "rider",
        "Rider",
        &["com.jetbrains.rider", "com.jetbrains.rider-EAP"],
    ),
    (
        "android-studio",
        "Android Studio",
        &["com.google.android.studio"],
    ),
];

/// Side of the square app-icon PNG the "open in" menu embeds, in pixels.
///
/// The menu draws app icons in an 18px slot (`open_in::APP_ICON`), so 2× the
/// slot matches what a Retina window blits 1:1. That matters because gpui
/// paints a raster image with a single bilinear pass and no mipmaps, so the
/// source has to arrive already downscaled — see [`app_icon_png`].
#[cfg(target_os = "macos")]
const APP_ICON_PX: usize = 36;

/// Rasterize an app bundle's icon to a `px`×`px` PNG.
///
/// `NSWorkspace`'s image carries one bitmap representation per icon size — up
/// to 2048×2048 — while `-setSize:` only changes the logical size and
/// `-TIFFRepresentation` hands back the *largest* rep (a 1024×1024 bitmap for
/// every app in the catalog). Encoding that unchanged is what the menu used to
/// embed, and a single bilinear tap then had to squeeze it into a 14px slot on
/// the GPU. Redrawing into a bitmap of exactly `px` pixels instead resamples
/// once with AppKit's high-quality filter, off the renderer's hot path — and
/// shrinks each embedded icon from ~1 MB to ~2 KB.
#[cfg(target_os = "macos")]
fn app_icon_png(application_path: &objc2_foundation::NSString, px: usize) -> Option<Vec<u8>> {
    use objc2::AllocAnyThread;
    use objc2_app_kit::{
        NSBitmapImageFileType, NSBitmapImageRep, NSDeviceRGBColorSpace, NSGraphicsContext,
        NSImageInterpolation, NSWorkspace,
    };
    use objc2_foundation::{NSDictionary, NSPoint, NSRect, NSSize};

    let image = NSWorkspace::sharedWorkspace().iconForFile(application_path);

    let side = px as isize;
    // SAFETY: `planes` is null so AppKit allocates the buffer, and the rest
    // describes a standard 8-bit RGBA, non-planar bitmap.
    let bitmap = unsafe {
        NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bytesPerRow_bitsPerPixel(
            NSBitmapImageRep::alloc(),
            std::ptr::null_mut(),
            side,
            side,
            8,
            4,
            true,
            false,
            NSDeviceRGBColorSpace,
            0,
            0,
        )
    }?;
    let context = NSGraphicsContext::graphicsContextWithBitmapImageRep(&bitmap)?;
    // AppKit's own resampler beats the renderer's bilinear tap on icon art.
    context.setImageInterpolation(NSImageInterpolation::High);
    context.setShouldAntialias(true);

    NSGraphicsContext::saveGraphicsState_class();
    NSGraphicsContext::setCurrentContext(Some(&context));
    image.drawInRect(NSRect::new(
        NSPoint::ZERO,
        NSSize::new(px as f64, px as f64),
    ));
    NSGraphicsContext::restoreGraphicsState_class();

    let properties = NSDictionary::new();
    // SAFETY: the properties dictionary is empty and `bitmap` is live.
    let png_data = unsafe {
        bitmap.representationUsingType_properties(NSBitmapImageFileType::PNG, &properties)
    }?;
    // SAFETY: `png_data` is a live `NSData`.
    let bytes = unsafe { png_data.as_bytes_unchecked() };
    (!bytes.is_empty()).then(|| bytes.to_vec())
}

/// Whether the operating system asks for reduced motion.
///
/// macOS publishes it as `NSWorkspace.accessibilityDisplayShouldReduceMotion`;
/// the other platforms expose no equivalent this build can read, so they answer
/// false and the in-app setting is the only input there. The value is read at
/// launch and again whenever a window becomes active — a user who changes the
/// setting comes back to a window, which is exactly when it is re-checked.
#[cfg(target_os = "macos")]
pub fn os_reduce_motion() -> bool {
    use objc2_app_kit::NSWorkspace;
    NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion()
}

/// See the macOS implementation: no equivalent read exists here.
#[cfg(not(target_os = "macos"))]
pub fn os_reduce_motion() -> bool {
    false
}

/// Whether the operating system asks for solid surfaces instead of
/// translucent ones: macOS's Reduce Transparency, or Increase Contrast (which
/// AppKit itself answers by dropping vibrancy). Floating glass then paints
/// its opaque card. Read at the same moments as [`os_reduce_motion`].
#[cfg(target_os = "macos")]
pub fn os_reduce_transparency() -> bool {
    use objc2_app_kit::NSWorkspace;
    let workspace = NSWorkspace::sharedWorkspace();
    workspace.accessibilityDisplayShouldReduceTransparency()
        || workspace.accessibilityDisplayShouldIncreaseContrast()
}

/// No backdrop pass exists off macOS, so there is nothing to reduce.
#[cfg(not(target_os = "macos"))]
pub fn os_reduce_transparency() -> bool {
    false
}

/// Resolve which catalog apps are installed, with their icons.
#[cfg(target_os = "macos")]
pub fn detect_open_in_apps() -> Vec<ExternalApp> {
    use objc2_app_kit::NSWorkspace;
    use objc2_foundation::NSString;

    let workspace = NSWorkspace::sharedWorkspace();
    OPEN_IN_CATALOG
        .iter()
        .filter_map(|&(id, label, bundle_ids)| {
            // A bundle id alone cannot say whether tmux is installed, so the
            // multiplexer row is gated on the binary itself.
            if id == TMUX_APP_ID && tmux_path().is_none() {
                return None;
            }
            bundle_ids.iter().find_map(|&bundle_id| {
                let application_url = workspace
                    .URLForApplicationWithBundleIdentifier(&NSString::from_str(bundle_id))?;
                let application_path = application_url.path()?;
                let bytes = app_icon_png(&application_path, APP_ICON_PX)?;
                Some(ExternalApp {
                    id,
                    label,
                    target: bundle_id.to_string(),
                    icon: Arc::new(Image::from_bytes(gpui::ImageFormat::Png, bytes)),
                })
            })
        })
        .collect()
}

/// Known folder-capable apps on Windows, in menu order. Each app lists the
/// executables it normally installs as, probe paths first and `PATH` names
/// second; `pre_args` are arguments that must precede the folder path (Windows
/// Terminal's `-d`). Editors take the folder path directly.
#[cfg(windows)]
mod windows_open_in {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt as _;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    use gpui::Image;
    use windows_sys::Win32::Graphics::Gdi::{
        CreateCompatibleDC, DeleteDC, DeleteObject, GetDIBits, GetObjectW, BITMAP, BITMAPINFO,
        BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP, HDC,
    };
    use windows_sys::Win32::UI::Shell::{SHGetFileInfoW, SHFILEINFOW, SHGFI_ICON};
    use windows_sys::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetIconInfo, HICON, ICONINFO};

    use super::ExternalApp;

    struct WindowsApp {
        id: &'static str,
        label: &'static str,
        paths: &'static [&'static str],
        commands: &'static [&'static str],
        pre_args: &'static [&'static str],
    }

    /// The shell's icon APIs can race for the same file — a second concurrent
    /// caller may see an icon the first one is about to free — so extraction is
    /// serialized. Detection runs once, off-thread, so the lock is never hot.
    static ICON_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    const CATALOG: &[WindowsApp] = &[
        WindowsApp {
            id: "vscode",
            label: "VS Code",
            paths: &[
                "%LOCALAPPDATA%\\Programs\\Microsoft VS Code\\Code.exe",
                "%ProgramFiles%\\Microsoft VS Code\\Code.exe",
                "%ProgramFiles(x86)%\\Microsoft VS Code\\Code.exe",
            ],
            commands: &["Code.exe"],
            pre_args: &[],
        },
        WindowsApp {
            id: "cursor",
            label: "Cursor",
            paths: &[
                "%LOCALAPPDATA%\\Programs\\cursor\\Cursor.exe",
                "%LOCALAPPDATA%\\Programs\\Cursor\\Cursor.exe",
                "%ProgramFiles%\\Cursor\\Cursor.exe",
            ],
            commands: &["Cursor.exe"],
            pre_args: &[],
        },
        WindowsApp {
            id: "zed",
            label: "Zed",
            paths: &[
                "%LOCALAPPDATA%\\Programs\\Zed\\Zed.exe",
                "%ProgramFiles%\\Zed\\Zed.exe",
            ],
            commands: &["Zed.exe", "zed.exe"],
            pre_args: &[],
        },
        WindowsApp {
            id: "explorer",
            label: "File Explorer",
            paths: &["%WINDIR%\\explorer.exe"],
            commands: &["explorer.exe"],
            pre_args: &[],
        },
        WindowsApp {
            id: "terminal",
            label: "Windows Terminal",
            paths: &["%LOCALAPPDATA%\\Microsoft\\WindowsApps\\wt.exe"],
            commands: &["wt.exe"],
            pre_args: &["-d"],
        },
        WindowsApp {
            id: "rider",
            label: "Rider",
            paths: &[
                "%LOCALAPPDATA%\\Programs\\Rider\\bin\\rider64.exe",
                "%ProgramFiles%\\JetBrains\\JetBrains Rider\\bin\\rider64.exe",
            ],
            commands: &["rider64.exe"],
            pre_args: &[],
        },
        WindowsApp {
            id: "android-studio",
            label: "Android Studio",
            paths: &[
                "%ProgramFiles%\\Android\\Android Studio\\bin\\studio64.exe",
                "%LOCALAPPDATA%\\Programs\\Android Studio\\bin\\studio64.exe",
            ],
            commands: &["studio64.exe"],
            pre_args: &[],
        },
    ];

    /// Resolve the installed apps with their icons. Runs off-thread.
    pub(super) fn detect() -> Vec<ExternalApp> {
        CATALOG
            .iter()
            .filter_map(|app| {
                let exe = resolve(app)?;
                Some(ExternalApp {
                    id: app.id,
                    label: app.label,
                    target: exe.to_string_lossy().into_owned(),
                    icon: icon_image(&exe),
                })
            })
            .collect()
    }

    /// Open `path` in the app, using the catalog entry's leading arguments
    /// (Windows Terminal needs `-d` before the folder).
    pub(super) fn open(path: &Path, app: &ExternalApp) {
        let Some(entry) = CATALOG.iter().find(|entry| entry.id == app.id) else {
            return;
        };
        let mut command = std::process::Command::new(&app.target);
        command.args(entry.pre_args).arg(path);
        orbit_rpc::hide_console(&mut command);
        let _ = command.spawn();
    }

    fn resolve(app: &WindowsApp) -> Option<PathBuf> {
        app.paths
            .iter()
            .filter_map(|raw| expand_env(raw))
            .find(|path| path.is_file())
            .or_else(|| app.commands.iter().find_map(|command| which(command)))
    }

    /// Expand the `%VAR%` segments a catalog path may contain.
    pub(super) fn expand_env(raw: &str) -> Option<PathBuf> {
        let mut out = String::new();
        let mut rest = raw;
        while let Some(start) = rest.find('%') {
            out.push_str(&rest[..start]);
            let after = &rest[start + 1..];
            let end = after.find('%')?;
            out.push_str(&env_var(&after[..end])?);
            rest = &after[end + 1..];
        }
        out.push_str(rest);
        Some(PathBuf::from(out))
    }

    /// Environment lookup that tolerates the casing a user typed. Windows
    /// variable names are case-insensitive; `std::env::var` is not.
    fn env_var(name: &str) -> Option<String> {
        if let Ok(value) = std::env::var(name) {
            return Some(value);
        }
        std::env::vars().find_map(|(key, value)| key.eq_ignore_ascii_case(name).then_some(value))
    }

    /// First executable named `command` on `PATH`, without spawning `where`.
    fn which(command: &str) -> Option<PathBuf> {
        let path = std::env::var_os("PATH")?;
        std::env::split_paths(&path)
            .map(|dir| dir.join(command))
            .find(|candidate| candidate.is_file())
    }

    /// The executable's shell icon as a 32px PNG, or a neutral placeholder for
    /// the rare file whose icon the shell cannot hand back.
    fn icon_image(exe: &Path) -> Arc<Image> {
        let bytes = extract_icon_png(exe)
            .or_else(fallback_png)
            .expect("a fallback icon always encodes");
        Arc::new(Image::from_bytes(gpui::ImageFormat::Png, bytes))
    }

    /// Pull the executable's icon out of the shell and re-encode it as PNG.
    ///
    /// The shell's icon cache can transiently refuse a cold request, so a
    /// failed extraction is retried once. Detection runs off-thread anyway, so
    /// the extra attempt is invisible.
    pub(super) fn extract_icon_png(exe: &Path) -> Option<Vec<u8>> {
        let _guard = ICON_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        (0..2).find_map(|_| extract_icon_png_once(exe))
    }

    fn extract_icon_png_once(exe: &Path) -> Option<Vec<u8>> {
        let wide: Vec<u16> = exe
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        // SAFETY: `wide` is a NUL-terminated UTF-16 path and `info` is a valid
        // `SHFILEINFOW` for the shell to fill. `SHGFI_ICON` hands back an HICON
        // (32px, since large-icon is the default) that we own and destroy.
        unsafe {
            let mut info: SHFILEINFOW = std::mem::zeroed();
            let result = SHGetFileInfoW(
                wide.as_ptr(),
                0,
                &mut info,
                std::mem::size_of::<SHFILEINFOW>() as u32,
                SHGFI_ICON,
            );
            if result == 0 || info.hIcon.is_null() {
                return None;
            }
            let png = icon_to_png(info.hIcon);
            DestroyIcon(info.hIcon);
            png
        }
    }

    /// Convert an `HICON` into PNG bytes via its two GDI bitmaps.
    ///
    /// SAFETY: `hicon` must be a valid icon handle owned by the caller.
    unsafe fn icon_to_png(hicon: HICON) -> Option<Vec<u8>> {
        let mut info: ICONINFO = std::mem::zeroed();
        if unsafe { GetIconInfo(hicon, &mut info) } == 0 {
            return None;
        }
        let png = unsafe { bitmap_to_png(info.hbmColor, info.hbmMask) };
        // `GetIconInfo` hands us ownership of both bitmaps.
        for bitmap in [info.hbmColor, info.hbmMask] {
            if !bitmap.is_null() {
                unsafe { DeleteObject(bitmap) };
            }
        }
        png
    }

    /// SAFETY: `color` (and `mask`, when non-null) must be valid GDI bitmaps.
    unsafe fn bitmap_to_png(color: HBITMAP, mask: HBITMAP) -> Option<Vec<u8>> {
        let mut bitmap: BITMAP = unsafe { std::mem::zeroed() };
        if unsafe {
            GetObjectW(
                color,
                std::mem::size_of::<BITMAP>() as i32,
                &mut bitmap as *mut _ as *mut c_void,
            )
        } == 0
        {
            return None;
        }
        let width = bitmap.bmWidth;
        let height = bitmap.bmHeight;
        if width <= 0 || height <= 0 {
            return None;
        }
        let stride = width as usize * 4;
        let length = stride * height as usize;

        // Ask for 32-bit BGRA; a positive `biHeight` means the rows come back
        // bottom-up, so they are flipped below.
        let mut header: BITMAPINFO = unsafe { std::mem::zeroed() };
        header.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        header.bmiHeader.biWidth = width;
        header.bmiHeader.biHeight = height;
        header.bmiHeader.biPlanes = 1;
        header.bmiHeader.biBitCount = 32;
        header.bmiHeader.biCompression = BI_RGB;

        let dc: HDC = unsafe { CreateCompatibleDC(std::ptr::null_mut()) };
        if dc.is_null() {
            return None;
        }
        let mut pixels = vec![0u8; length];
        let lines = unsafe {
            GetDIBits(
                dc,
                color,
                0,
                height as u32,
                pixels.as_mut_ptr() as *mut c_void,
                &mut header,
                DIB_RGB_COLORS,
            )
        };
        if lines == 0 {
            unsafe { DeleteDC(dc) };
            return None;
        }

        // A 32-bit icon from before the alpha channel was common stores its
        // transparency in the 1-bit mask instead; with no alpha set, apply it.
        let has_alpha = pixels.chunks_exact(4).any(|pixel| pixel[3] != 0);
        if !has_alpha && !mask.is_null() {
            unsafe { apply_mask(dc, mask, width, height, stride, &mut pixels) };
        }
        unsafe { DeleteDC(dc) };

        // BGRA bottom-up -> RGBA top-down.
        let mut rgba = vec![0u8; length];
        for y in 0..height as usize {
            let source = (height as usize - 1 - y) * stride;
            let target = y * stride;
            for x in 0..width as usize {
                let s = source + x * 4;
                let t = target + x * 4;
                rgba[t] = pixels[s + 2];
                rgba[t + 1] = pixels[s + 1];
                rgba[t + 2] = pixels[s];
                rgba[t + 3] = pixels[s + 3];
            }
        }

        let image = image::RgbaImage::from_raw(width as u32, height as u32, rgba)?;
        let mut out = Vec::new();
        image
            .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
            .ok()?;
        Some(out)
    }

    /// OR the icon's 1-bit mask into the alpha channel: a set mask bit means
    /// the pixel is transparent.
    ///
    /// SAFETY: `dc` must be a valid DC and `mask` a valid 1-bit GDI bitmap.
    unsafe fn apply_mask(
        dc: HDC,
        mask: HBITMAP,
        width: i32,
        height: i32,
        stride: usize,
        pixels: &mut [u8],
    ) {
        let mask_stride = (width as usize).div_ceil(32) * 4;
        let mut header: BITMAPINFO = unsafe { std::mem::zeroed() };
        header.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        header.bmiHeader.biWidth = width;
        header.bmiHeader.biHeight = height;
        header.bmiHeader.biPlanes = 1;
        header.bmiHeader.biBitCount = 1;
        header.bmiHeader.biCompression = BI_RGB;
        let mut bits = vec![0u8; mask_stride * height as usize];
        if unsafe {
            GetDIBits(
                dc,
                mask,
                0,
                height as u32,
                bits.as_mut_ptr() as *mut c_void,
                &mut header,
                DIB_RGB_COLORS,
            )
        } == 0
        {
            return;
        }
        for y in 0..height as usize {
            let row = (height as usize - 1 - y) * mask_stride;
            for x in 0..width as usize {
                let transparent = (bits[row + x / 8] >> (7 - (x % 8))) & 1 == 1;
                pixels[y * stride + x * 4 + 3] = if transparent { 0 } else { 255 };
            }
        }
    }

    /// A neutral inset square for an app whose real icon could not be read.
    fn fallback_png() -> Option<Vec<u8>> {
        const SIZE: u32 = 32;
        const INSET: u32 = 5;
        let mut image = image::RgbaImage::new(SIZE, SIZE);
        let ink = image::Rgba([0x8a, 0x8f, 0x98, 0xff]);
        for (x, y, pixel) in image.enumerate_pixels_mut() {
            if x >= INSET && x < SIZE - INSET && y >= INSET && y < SIZE - INSET {
                *pixel = ink;
            }
        }
        let mut out = Vec::new();
        image
            .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
            .ok()?;
        Some(out)
    }
}

#[cfg(windows)]
pub fn detect_open_in_apps() -> Vec<ExternalApp> {
    windows_open_in::detect()
}

#[cfg(not(any(target_os = "macos", windows)))]
pub fn detect_open_in_apps() -> Vec<ExternalApp> {
    Vec::new()
}

/// Rex Beta drops a folder handed to it while the app is starting: it comes up
/// on its About window and the folder is never opened. A cold start therefore
/// takes two steps — launch, then hand the folder over once it has settled.
#[cfg(target_os = "macos")]
const REX_BUNDLE_ID: &str = "com.superlogical.rex";

/// How long Rex needs after it has finished launching before it accepts a
/// folder open. It comes up on its About window before its client has
/// connected to its server, so opening on the launch event alone is dropped.
#[cfg(target_os = "macos")]
const REX_LAUNCH_SETTLE: std::time::Duration = std::time::Duration::from_secs(3);

/// How long to wait for the launch to finish before giving up on the second
/// step. Generous: a first launch behind Gatekeeper can take seconds, and
/// waiting is better than handing the folder over too early.
#[cfg(target_os = "macos")]
const REX_LAUNCH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

/// How often to re-check while waiting for the launch to finish.
#[cfg(target_os = "macos")]
const REX_LAUNCH_POLL: std::time::Duration = std::time::Duration::from_millis(200);

/// Open `path` in the application `app`, activating it. macOS resolves the
/// bundle id through Launch Services, which delivers the open asynchronously;
/// Windows starts the executable directly.
#[cfg(target_os = "macos")]
pub fn open_path_in_app(path: &Path, app: &ExternalApp) {
    use objc2_app_kit::{NSWorkspace, NSWorkspaceOpenConfiguration};
    use objc2_foundation::{NSArray, NSString, NSURL};

    // tmux has no window of its own and no folder-opening verb, so it runs in
    // the system terminal instead of being handed the folder to open.
    if app.id == TMUX_APP_ID {
        open_tmux_session(path);
        return;
    }

    let bundle_id = app.target.as_str();
    let workspace = NSWorkspace::sharedWorkspace();
    let Some(application_url) =
        workspace.URLForApplicationWithBundleIdentifier(&NSString::from_str(bundle_id))
    else {
        return;
    };
    // A folder handed to Rex as it launches is dropped, so a cold start is two
    // opens: the app alone, then the folder once it has settled. Rex's About
    // window still comes up; this only keeps the folder from being lost.
    if bundle_id == REX_BUNDLE_ID && !is_app_running(bundle_id) {
        workspace.openApplicationAtURL_configuration_completionHandler(
            &application_url,
            &NSWorkspaceOpenConfiguration::configuration(),
            None,
        );
        let path = path.to_path_buf();
        std::thread::spawn(move || {
            // Wait for the launch to finish rather than sleeping blind: on a
            // slow first launch a fixed wait can expire before the app is up,
            // and the folder is dropped again — the failure this works around.
            let deadline = std::time::Instant::now() + REX_LAUNCH_TIMEOUT;
            while !is_app_ready(REX_BUNDLE_ID) && std::time::Instant::now() < deadline {
                std::thread::sleep(REX_LAUNCH_POLL);
            }
            // Nothing to hand the folder to if Rex never came up; opening it
            // here would repeat the launch-time drop.
            if !is_app_running(REX_BUNDLE_ID) {
                return;
            }
            std::thread::sleep(REX_LAUNCH_SETTLE);
            open_folder_in_running_app(&path, REX_BUNDLE_ID);
        });
        return;
    }
    let url = if bundle_id == TERMY_BUNDLE_ID {
        let Some(url) = NSURL::URLWithString(&NSString::from_str(&termy_open_url(path))) else {
            return;
        };
        url
    } else {
        NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()))
    };
    workspace.openURLs_withApplicationAtURL_configuration_completionHandler(
        &NSArray::from_retained_slice(&[url]),
        &application_url,
        &NSWorkspaceOpenConfiguration::configuration(),
        None,
    );
}

/// Whether an instance of `bundle_id` is already running.
#[cfg(target_os = "macos")]
fn is_app_running(bundle_id: &str) -> bool {
    running_app(bundle_id, false)
}

/// Whether an instance of `bundle_id` is running and has finished launching.
#[cfg(target_os = "macos")]
fn is_app_ready(bundle_id: &str) -> bool {
    running_app(bundle_id, true)
}

/// Whether an instance of `bundle_id` is running, optionally only once it has
/// finished launching: `isFinishedLaunching` separates a process Launch
/// Services has registered from an app whose run loop is up.
#[cfg(target_os = "macos")]
fn running_app(bundle_id: &str, finished_launching: bool) -> bool {
    objc2_app_kit::NSWorkspace::sharedWorkspace()
        .runningApplications()
        .iter()
        .any(|app| {
            app.bundleIdentifier()
                .is_some_and(|id| id.to_string() == bundle_id)
                && (!finished_launching || app.isFinishedLaunching())
        })
}

/// Hand `path` to the installed app with `bundle_id`, used for the second step
/// of a Rex cold start. Runs off the caller's thread, so it resolves the app
/// again rather than sharing an `NSURL` across the thread boundary.
#[cfg(target_os = "macos")]
fn open_folder_in_running_app(path: &Path, bundle_id: &str) {
    use objc2_app_kit::{NSWorkspace, NSWorkspaceOpenConfiguration};
    use objc2_foundation::{NSArray, NSString, NSURL};

    let workspace = NSWorkspace::sharedWorkspace();
    let Some(application_url) =
        workspace.URLForApplicationWithBundleIdentifier(&NSString::from_str(bundle_id))
    else {
        return;
    };
    let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
    workspace.openURLs_withApplicationAtURL_configuration_completionHandler(
        &NSArray::from_retained_slice(&[url]),
        &application_url,
        &NSWorkspaceOpenConfiguration::configuration(),
        None,
    );
}

#[cfg(target_os = "macos")]
fn termy_open_url(path: &Path) -> String {
    let mut url = url::Url::parse("termy://new").expect("static Termy URL should be valid");
    url.query_pairs_mut()
        .append_pair("dir", &path.to_string_lossy());
    url.into()
}

/// The installed `tmux` binary.
///
/// A GUI-launched app inherits launchd's bare `PATH`, which carries neither
/// Homebrew nor MacPorts, so the probe lists the usual prefixes instead of
/// trusting it. `PATH` is still consulted last, for a shell that exported a
/// custom prefix.
#[cfg(target_os = "macos")]
fn tmux_path() -> Option<PathBuf> {
    const PREFIXES: &[&str] = &[
        "/opt/homebrew/bin",
        "/usr/local/bin",
        "/opt/local/bin",
        "/run/current-system/sw/bin",
    ];
    let known = PREFIXES
        .iter()
        .map(|prefix| Path::new(prefix).join("tmux"))
        .find(|path| path.is_file());
    known.or_else(|| {
        std::env::split_paths(&std::env::var_os("PATH")?)
            .map(|dir| dir.join("tmux"))
            .find(|path| path.is_file())
    })
}

/// Open a fresh tmux session rooted at `path` in the system terminal.
///
/// The session's first pane starts in the client's working directory, so the
/// shell `cd`s there before `exec`ing tmux. The binary is named by absolute
/// path: the terminal's own `PATH` is not guaranteed to have it either.
#[cfg(target_os = "macos")]
fn open_tmux_session(path: &Path) {
    let Some(tmux) = tmux_path() else {
        return;
    };
    let command = format!(
        "cd {} && exec {} new-session",
        shell_quote(path),
        shell_quote(&tmux)
    );
    let _ = open_terminal_command(&command);
}

/// Quote `value` as one POSIX shell word, so a directory with spaces or a
/// quote still reaches `cd` intact.
#[cfg(target_os = "macos")]
fn shell_quote(value: &Path) -> String {
    format!("'{}'", value.to_string_lossy().replace('\'', r"'\''"))
}

#[cfg(windows)]
pub fn open_path_in_app(path: &Path, app: &ExternalApp) {
    windows_open_in::open(path, app);
}

#[cfg(not(any(target_os = "macos", windows)))]
pub fn open_path_in_app(_: &Path, _: &ExternalApp) {}

/// Reveal `path` in the OS file manager, selecting it.
pub fn reveal_in_file_manager(path: &Path) {
    let _ = try_reveal_in_file_manager(path);
}

pub(crate) fn try_reveal_in_file_manager(path: &Path) -> std::io::Result<()> {
    use std::process::Command;

    #[cfg(target_os = "macos")]
    let mut command = {
        let mut command = Command::new("/usr/bin/open");
        command.arg("-R").arg(path);
        command
    };
    #[cfg(windows)]
    let mut command = {
        let mut command = Command::new("explorer.exe");
        let mut selection = std::ffi::OsString::from("/select,");
        selection.push(path);
        command.arg(selection);
        command
    };
    #[cfg(not(any(target_os = "macos", windows)))]
    let mut command = {
        // Most Linux desktops have no select verb. Open the containing folder.
        let mut command = Command::new("xdg-open");
        command.arg(path.parent().unwrap_or(path));
        command
    };
    command.spawn().map(|_| ())
}

/// Whether [`trash_path`] moves a file to the OS trash (recoverable) or
/// deletes it outright. The Explorer's delete confirmation is worded from
/// this, so it never promises a recovery the platform cannot deliver.
pub const TRASH_IS_RECOVERABLE: bool = cfg!(target_os = "macos");

/// Delete `path`, preferring the OS trash so a mistake is recoverable.
///
/// macOS uses `NSFileManager`'s `trashItemAtURL:` — the same move Finder's
/// **Move to Trash** performs, including collision-renaming and restore.
/// Windows/Linux are best-effort and fall through to a permanent delete; the
/// caller checks [`TRASH_IS_RECOVERABLE`] before promising otherwise.
#[cfg(target_os = "macos")]
pub fn trash_path(path: &Path) -> std::io::Result<()> {
    use objc2_foundation::{NSFileManager, NSString, NSURL};

    let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
    NSFileManager::defaultManager()
        .trashItemAtURL_resultingItemURL_error(&url, None)
        .map_err(|error| std::io::Error::other(error.localizedDescription().to_string()))
}

#[cfg(not(target_os = "macos"))]
pub fn trash_path(path: &Path) -> std::io::Result<()> {
    if path.is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    }
}

/// Open `path` in the OS default application.
pub fn open_path_default(path: &Path) {
    let _ = try_open_path_default(path);
}

fn try_open_path_default(path: &Path) -> std::io::Result<()> {
    #[cfg(target_os = "macos")]
    return std::process::Command::new("/usr/bin/open").arg(path).spawn().map(|_| ());
    #[cfg(windows)]
    return shell_open(path.as_os_str());
    #[cfg(not(any(target_os = "macos", windows)))]
    return std::process::Command::new("xdg-open").arg(path).spawn().map(|_| ());
}

fn is_external_editor(id: &str) -> bool {
    matches!(id, "vscode" | "cursor" | "zed" | "rider" | "android-studio" | "xcode")
}

/// The path and optional position are passed directly as argv, including
/// spaces and punctuation. Unsupported editors still open the file itself.
#[cfg(any(target_os = "macos", windows, test))]
fn editor_file_args(
    id: &str,
    path: &Path,
    location: crate::markdown_links::FileLocation,
) -> Vec<std::ffi::OsString> {
    let mut positioned = path.as_os_str().to_os_string();
    match id {
        "vscode" | "cursor" | "zed" => {
            positioned.push(format!(":{}", location.line));
            if let Some(column) = location.column {
                positioned.push(format!(":{column}"));
            }
            if id == "zed" {
                vec![positioned]
            } else {
                vec!["--goto".into(), positioned]
            }
        }
        "rider" | "android-studio" => {
            let mut args = vec!["--line".into(), location.line.to_string().into()];
            if let Some(column) = location.column {
                args.extend([std::ffi::OsString::from("--column"), column.to_string().into()]);
            }
            args.push(positioned);
            args
        }
        _ => vec![positioned],
    }
}

#[cfg(any(windows, test))]
fn windows_markdown_file_link_can_shell_open(path: &Path) -> bool {
    // Unknown extensions may have executable shell handlers. Only use the
    // default handler for commonplace document and image formats.
    let Some(extension) = path.extension().and_then(|extension| extension.to_str()) else {
        return false;
    };
    matches!(
        extension.to_ascii_lowercase().as_str(),
        "txt" | "md" | "markdown" | "pdf" | "png" | "jpg" | "jpeg" | "gif" | "bmp" | "webp"
    )
}

/// Use the same detected apps and preferences as the workspace Open In
/// control. A directory goes to the file manager, including Finder packages.
pub(crate) fn open_resolved_file_link(
    link: &crate::markdown_links::ResolvedFileLink,
    editor: Option<&ExternalApp>,
) -> std::io::Result<()> {
    let path = &link.path;
    if link.directory {
        #[cfg(target_os = "macos")]
        return std::process::Command::new("/usr/bin/open")
            .args(["-b", "com.apple.finder"])
            .arg(path)
            .spawn()
            .map(|_| ());
        #[cfg(windows)]
        return std::process::Command::new("explorer.exe").arg(path).spawn().map(|_| ());
        #[cfg(not(any(target_os = "macos", windows)))]
        return try_open_path_default(path);
    }
    #[cfg(target_os = "macos")]
    if let Some(app) = editor {
        use objc2_app_kit::NSWorkspace;
        use objc2_foundation::NSString;
        use std::process::Command;

        let cli = match app.id {
            "vscode" => Some("Contents/Resources/app/bin/code"),
            "cursor" => Some("Contents/Resources/app/bin/cursor"),
            "zed" => Some("Contents/MacOS/cli"),
            _ => None,
        };
        if let (Some(cli), Some(location)) = (cli, link.location) {
            let bundle = NSWorkspace::sharedWorkspace()
                .URLForApplicationWithBundleIdentifier(&NSString::from_str(&app.target))
                .and_then(|url| url.path());
            if let Some(bundle) = bundle {
                let executable = Path::new(&bundle.to_string()).join(cli);
                if Command::new(executable).args(editor_file_args(app.id, path, location)).spawn().is_ok() {
                    return Ok(());
                }
            }
        }
        return Command::new("/usr/bin/open")
            .arg("-b")
            .arg(&app.target)
            .arg(path)
            .spawn()
            .map(|_| ());
    }
    #[cfg(windows)]
    if let Some(app) = editor {
        let mut command = std::process::Command::new(&app.target);
        if let Some(location) = link.location {
            command.args(editor_file_args(app.id, path, location));
        } else {
            command.arg(path);
        }
        return command.spawn().map(|_| ());
    }
    #[cfg(windows)]
    if !windows_markdown_file_link_can_shell_open(path)
        || !path
            .canonicalize()
            .is_ok_and(|target| windows_markdown_file_link_can_shell_open(&target))
    {
        // Reveal the item if either its link name or its resolved target has
        // an unrecognized type, or Windows cannot resolve the target.
        return try_reveal_in_file_manager(path);
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    let _ = (editor, link.location);
    try_open_path_default(path)
}

/// Orbit's own scratch folder, `<system temp>/orbit-pi`, created on demand.
///
/// Bug-report screenshots, update staging, and login helpers are written here
/// so a producer never falls back to a relative path and the leftovers stay in
/// one place on disk. On Unix the shared temporary namespace makes this a
/// security boundary: the root must be a real directory owned by this user and
/// private before any caller can write through it.
pub fn scratch_dir() -> std::io::Result<PathBuf> {
    let dir = std::env::temp_dir().join("orbit-pi");
    #[cfg(unix)]
    secure_scratch_dir(&dir)?;
    #[cfg(not(unix))]
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

#[cfg(unix)]
fn secure_scratch_dir(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};

    // SAFETY: `geteuid` takes no arguments, has no preconditions, and only
    // reads the process's effective user id.
    let owner = unsafe { libc::geteuid() };
    match std::fs::symlink_metadata(dir) {
        Ok(metadata) => {
            validate_scratch_dir(dir, owner, &metadata)?;
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            // `mode` keeps a newly created directory private even before the
            // explicit permission check below. If another entry won the create
            // race, validation below still has to accept it before use.
            let mut builder = std::fs::DirBuilder::new();
            builder.mode(0o700);
            match builder.create(dir) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
        Err(error) => return Err(error),
    }

    let metadata = std::fs::symlink_metadata(dir)?;
    validate_scratch_dir(dir, owner, &metadata)?;
    if metadata.permissions().mode() & 0o7777 != 0o700 {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }

    // Re-read after chmod: neither a replacement nor a partially applied
    // permission change may turn a failed check into a usable scratch root.
    let metadata = std::fs::symlink_metadata(dir)?;
    validate_scratch_dir(dir, owner, &metadata)?;
    if metadata.permissions().mode() & 0o7777 != 0o700 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "Orbit scratch directory permissions could not be restricted",
        ));
    }
    Ok(())
}

#[cfg(unix)]
fn validate_scratch_dir(
    dir: &Path,
    owner: libc::uid_t,
    metadata: &std::fs::Metadata,
) -> std::io::Result<()> {
    use std::os::unix::fs::MetadataExt as _;

    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!(
                "Orbit scratch root is not a real directory: {}",
                dir.display()
            ),
        ));
    }
    if metadata.uid() != owner {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!(
                "Orbit scratch root is not owned by the current user: {}",
                dir.display()
            ),
        ));
    }
    Ok(())
}

/// The user's home directory — the root of both pi's store (`~/.pi`) and
/// Orbit's own (`~/.orbit-pi`).
///
/// `HOME` is the POSIX answer and the one macOS and Linux always set. Windows
/// sets it only inside a POSIX-ish shell: a process started from Explorer or
/// PowerShell has `USERPROFILE` (and, on domain/legacy setups, `HOMEDRIVE` +
/// `HOMEPATH`) instead. Reading `HOME` alone would resolve the session store to
/// a drive root there, so every platform gets the same fallback chain here.
pub fn home_dir() -> PathBuf {
    home_dir_opt().unwrap_or_else(|| PathBuf::from("."))
}

/// [`home_dir`] when the platform gives one. `None` keeps a caller that would
/// *write* there from writing to a relative path instead.
pub fn home_dir_opt() -> Option<PathBuf> {
    if let Some(home) = std::env::var_os("HOME").filter(|value| !value.is_empty()) {
        return Some(PathBuf::from(home));
    }
    if let Some(profile) = std::env::var_os("USERPROFILE").filter(|value| !value.is_empty()) {
        return Some(PathBuf::from(profile));
    }
    match (std::env::var_os("HOMEDRIVE"), std::env::var_os("HOMEPATH")) {
        // `HOMEPATH` is root-relative (`\Users\name`), so `join` appends it to
        // the drive rather than replacing it.
        (Some(drive), Some(path)) if !drive.is_empty() && !path.is_empty() => {
            Some(PathBuf::from(drive).join(path))
        }
        _ => None,
    }
}

/// Platform-correct labels for the primary shortcut modifier.
///
/// Keybindings bind GPUI's `secondary` token (Cmd on macOS, Ctrl elsewhere),
/// so UI hint chips must render the matching chord rather than a hardcoded
/// `⌘`, which on Windows would advertise the Windows/Super key instead.
/// The app's canonical key chords, in the syntax `KeyBinding` parses:
/// `secondary` resolves to Cmd on macOS and Ctrl elsewhere, so one table
/// drives both platforms. Display strings come from [`label`], never from a
/// hand-typed glyph, so a binding and its chip cannot drift apart.
pub mod shortcuts {
    pub const NEW_SESSION: &str = "secondary-n";
    pub const REFRESH: &str = "secondary-r";
    pub const TERMINAL: &str = "secondary-j";
    /// Terminal tabs, scoped to the `Terminal` key context.
    ///
    /// macOS keeps the editor convention: ⌘T opens a tab, ⌘W closes it (not the
    /// window). Elsewhere `secondary` is Ctrl, and Ctrl+T / Ctrl+W belong to the
    /// shell — readline's `transpose-chars` and `unix-word-rubout` — so the
    /// shifted chords carry the tab actions instead.
    #[cfg(target_os = "macos")]
    pub const NEW_TERMINAL_TAB: &str = "secondary-t";
    #[cfg(not(target_os = "macos"))]
    pub const NEW_TERMINAL_TAB: &str = "secondary-shift-t";
    #[cfg(target_os = "macos")]
    pub const CLOSE_TERMINAL_TAB: &str = "secondary-w";
    #[cfg(not(target_os = "macos"))]
    pub const CLOSE_TERMINAL_TAB: &str = "secondary-shift-w";
    /// Step between tabs with the bracket pair, the way macOS's own Terminal
    /// does (Ctrl+Tab belongs to the shell).
    ///
    /// Both backends report shifted punctuation as the shifted symbol with
    /// `shift` cleared, so the chord that matches a real key press is `}` /
    /// `{`; `shift-]` / `shift-[` would never fire. [`label`] renders these
    /// back as ⇧] / ⇧[.
    pub const NEXT_TERMINAL_TAB: &str = "secondary-}";
    pub const PREV_TERMINAL_TAB: &str = "secondary-{";
    pub const SIDEBAR: &str = "secondary-b";
    pub const FOCUS_SESSIONS: &str = "secondary-shift-b";
    /// The session-number span; `⌘1…⌘9` bound by `commands::BINDINGS`.
    pub const FIRST_SESSION_SLOT: &str = "secondary-1";
    pub const LAST_SESSION_SLOT: &str = "secondary-9";
    pub const PROJECT_PANEL: &str = "secondary-shift-e";
    pub const SETTINGS: &str = "secondary-,";
    pub const PALETTE: &str = "secondary-p";
    pub const PALETTE_ALT: &str = "secondary-k";
    pub const FIND: &str = "secondary-f";
    /// Focus the sidebar's session search. `⌘F` searches the transcript, so the
    /// sidebar gets the same chord shifted.
    pub const SESSION_SEARCH: &str = "secondary-shift-f";
    pub const USAGE: &str = "secondary-u";
    pub const PREV_TURN: &str = "secondary-up";
    pub const NEXT_TURN: &str = "secondary-down";
    pub const COPY_LAST_RESPONSE: &str = "secondary-shift-c";
    pub const CHECK_UPDATES: &str = "secondary-shift-u";
    pub const QUIT: &str = "secondary-q";
    pub const CHOOSE_MODEL: &str = "secondary-shift-m";
    pub const CHOOSE_THINKING: &str = "secondary-shift-t";
    pub const REVIEW_CHANGES: &str = "secondary-shift-r";
    pub const OPEN_GIT: &str = "secondary-shift-g";
    pub const SHORTCUT_HELP: &str = "secondary-/";
    pub const SEND: &str = "enter";
    pub const SEND_ALTERNATE: &str = "alt-enter";
    pub const STEER: &str = "secondary-shift-enter";
    pub const NEWLINE: &str = "shift-enter";
    pub const ACCEPT: &str = "tab";
    pub const STOP: &str = "escape";

    /// Render one canonical chord the way this platform labels it: macOS
    /// glyphs (`⌘⇧B`) or explicit names (`Ctrl+Shift+B`).
    ///
    /// Only the chord vocabulary `KeyBinding` accepts is handled; an unknown
    /// key falls back to its raw spelling so a label is never blank.
    pub fn label(chord: &str) -> String {
        #[cfg(target_os = "macos")]
        {
            let mut out = String::new();
            for part in chord.split('-') {
                match part {
                    "secondary" | "cmd" | "super" | "win" => out.push('⌘'),
                    "shift" => out.push('⇧'),
                    "alt" => out.push('⌥'),
                    "ctrl" | "control" => out.push('⌃'),
                    "fn" => out.push_str("fn"),
                    key => out.push_str(&key_label_mac(key)),
                }
            }
            out
        }
        #[cfg(not(target_os = "macos"))]
        {
            let mut parts: Vec<String> = Vec::new();
            for part in chord.split('-') {
                match part {
                    "secondary" | "cmd" | "super" | "win" | "ctrl" | "control" => {
                        parts.push("Ctrl".to_string())
                    }
                    "shift" => parts.push("Shift".to_string()),
                    "alt" => parts.push("Alt".to_string()),
                    "fn" => parts.push("Fn".to_string()),
                    key => parts.push(key_label_other(key)),
                }
            }
            parts.join("+")
        }
    }

    #[cfg(target_os = "macos")]
    fn key_label_mac(key: &str) -> String {
        match key {
            "enter" => "↵".to_string(),
            "escape" => "Esc".to_string(),
            "tab" => "Tab".to_string(),
            "space" => "Space".to_string(),
            "up" => "↑".to_string(),
            "down" => "↓".to_string(),
            "left" => "←".to_string(),
            "right" => "→".to_string(),
            "pageup" => "⇞".to_string(),
            "pagedown" => "⇟".to_string(),
            "home" => "↖".to_string(),
            "end" => "↘".to_string(),
            "backspace" => "⌫".to_string(),
            "delete" => "⌦".to_string(),
            // The backends deliver shifted punctuation as the shifted symbol
            // with `shift` cleared, so the bracket-pair chord is `}` / `{`;
            // render the chord the keyboard actually asks for.
            "{" => "⇧[".to_string(),
            "}" => "⇧]".to_string(),
            other if other.chars().count() == 1 => other.to_uppercase(),
            other => other.to_string(),
        }
    }

    #[cfg(not(target_os = "macos"))]
    fn key_label_other(key: &str) -> String {
        match key {
            "enter" => "Enter".to_string(),
            "escape" => "Esc".to_string(),
            "tab" => "Tab".to_string(),
            "space" => "Space".to_string(),
            "up" => "↑".to_string(),
            "down" => "↓".to_string(),
            "left" => "←".to_string(),
            "right" => "→".to_string(),
            "pageup" => "PgUp".to_string(),
            "pagedown" => "PgDn".to_string(),
            "backspace" => "Backspace".to_string(),
            "delete" => "Delete".to_string(),
            // See [`key_label_mac`]: shifted punctuation arrives as the shifted
            // symbol, so spell the chord the keyboard actually asks for.
            "{" => "Shift+[".to_string(),
            "}" => "Shift+]".to_string(),
            other if other.chars().count() == 1 => other.to_uppercase(),
            other => other.to_string(),
        }
    }
}

/// The catalog id of the platform's own file manager, preferred when the user
/// has not chosen an app. macOS calls it Finder; Windows, File Explorer.
#[cfg(target_os = "macos")]
const DEFAULT_OPEN_IN_FILE_MANAGER: &str = "finder";
#[cfg(not(target_os = "macos"))]
const DEFAULT_OPEN_IN_FILE_MANAGER: &str = "explorer";

fn open_in_prefs_path() -> PathBuf {
    home_dir().join(".orbit-pi").join("open-in.json")
}

/// Workspace-specific app choices, with the old global choice as a fallback.
/// Keys are workspace paths, not session ids, so sessions in a project share
/// the same choice without writing anything into the project itself.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct OpenInPrefs {
    open_in_app: Option<String>,
    workspaces: BTreeMap<PathBuf, String>,
}

impl OpenInPrefs {
    pub fn load() -> Self {
        match Self::load_from(&open_in_prefs_path()) {
            Ok(prefs) => prefs,
            Err(error) => {
                eprintln!("Could not load open-in preferences: {error}");
                Self::default()
            }
        }
    }

    fn load_from(path: &Path) -> std::io::Result<Self> {
        match std::fs::read(path) {
            Ok(raw) => serde_json::from_slice(&raw).map_err(std::io::Error::other),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error),
        }
    }

    /// Resolve against installed apps without discarding an unavailable saved
    /// choice. Reinstalling that app restores it as the preferred target.
    pub fn preferred_app<'a>(
        &self,
        workspace: Option<&Path>,
        apps: &'a [ExternalApp],
    ) -> Option<&'a ExternalApp> {
        self.saved_apps(workspace, apps)
            .next()
            .or_else(|| {
                apps.iter()
                    .find(|app| app.id == DEFAULT_OPEN_IN_FILE_MANAGER)
            })
            .or_else(|| apps.first())
    }

    /// Use a saved editor choice with the same workspace/global precedence.
    /// Terminal and file manager choices are useful for folders only.
    pub(crate) fn preferred_editor<'a>(
        &self,
        workspace: Option<&Path>,
        apps: &'a [ExternalApp],
    ) -> Option<&'a ExternalApp> {
        self.saved_apps(workspace, apps).find(|app| is_external_editor(app.id))
    }

    fn saved_apps<'a>(
        &self,
        workspace: Option<&Path>,
        apps: &'a [ExternalApp],
    ) -> impl Iterator<Item = &'a ExternalApp> + use<'a> {
        let workspace_app = workspace.and_then(|path| self.workspaces.get(path));
        // The returned iterator only borrows the catalog.
        [workspace_app, self.open_in_app.as_ref()]
            .map(|choice| choice.and_then(|id| apps.iter().find(|app| app.id == id)))
            .into_iter()
            .flatten()
    }

    pub fn remember(&mut self, workspace: &Path, app_id: &str) {
        self.workspaces
            .insert(workspace.to_path_buf(), app_id.to_owned());
    }

    /// Persist off-thread. The caller serializes saves so the latest choice
    /// wins even when the user changes it again before a write completes.
    pub fn persist(&self) -> std::io::Result<()> {
        self.persist_to(&open_in_prefs_path())
    }

    fn persist_to(&self, path: &Path) -> std::io::Result<()> {
        let raw = serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        // Keep an interrupted write from truncating the saved preferences.
        let temporary = path.with_extension(format!("json.{}.tmp", std::process::id()));
        std::fs::write(&temporary, raw)?;
        std::fs::rename(temporary, path)
    }
}

/// Run an interactive shell command in the user's terminal. Used for
/// `pi /login <provider>`, whose OAuth/device flow is a terminal UI Orbit
/// cannot render. Best-effort: failures leave the caller to surface a hint.
#[cfg(target_os = "macos")]
pub fn open_terminal_command(command: &str) -> Result<(), String> {
    // A `.command` file opened with `open` runs in Terminal.app without
    // requiring Automation (AppleScript) permission, and works even when a
    // non-default terminal is installed.
    let path = scratch_dir()
        .map_err(|err| tr!("platform.login_script_failed", error = err))?
        .join(format!("login-{}.command", std::process::id()));
    let script = format!("#!/bin/zsh\n{command}\n");
    std::fs::write(&path, script)
        .map_err(|err| tr!("platform.login_script_failed", error = err))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700));
    }
    std::process::Command::new("/usr/bin/open")
        .arg(&path)
        .spawn()
        .map(|_| ())
        .map_err(|err| tr!("platform.terminal_failed", error = err))
}

#[cfg(not(target_os = "macos"))]
pub fn open_terminal_command(command: &str) -> Result<(), String> {
    // Windows opens a console running the command through the shell; `start`
    // gives it its own window instead of attaching to this process.
    #[cfg(target_os = "windows")]
    {
        let mut launcher = std::process::Command::new("cmd");
        launcher.args(["/C", "start", "cmd", "/K", command]);
        orbit_rpc::hide_console(&mut launcher);
        launcher
            .spawn()
            .map(|_| ())
            .map_err(|err| tr!("platform.terminal_failed", error = err))
    }
    #[cfg(not(target_os = "windows"))]
    {
        for terminal in ["x-terminal-emulator", "gnome-terminal", "konsole", "xterm"] {
            let mut cmd = std::process::Command::new(terminal);
            match terminal {
                "gnome-terminal" => cmd.arg("--").args(["sh", "-c", command]),
                _ => cmd.args(["-e", "sh", "-c", command]),
            };
            if cmd.spawn().is_ok() {
                return Ok(());
            }
        }
        Err(tr!("platform.no_terminal_found"))
    }
}

/// Open an `http(s)` URL in the user's default browser. Used for the OAuth
/// authorization leg of a browser login; the URL comes from pi's `auth.*`
/// events, so the scheme is validated before launching.
#[cfg(target_os = "macos")]
pub fn open_url(url: &str) -> Result<(), String> {
    if !is_safe_browser_url(url) {
        return Err(tr!("platform.unsafe_url"));
    }
    std::process::Command::new("/usr/bin/open")
        .arg(url)
        .spawn()
        .map(|_| ())
        .map_err(|err| tr!("platform.browser_failed", error = err))
}

#[cfg(target_os = "windows")]
pub fn open_url(url: &str) -> Result<(), String> {
    if !is_safe_browser_url(url) {
        return Err(tr!("platform.unsafe_url"));
    }
    // Not `cmd /C start`: cmd reads each `&` in a query string as a command
    // separator, so a prefilled issue URL arrived with only its first
    // parameter (issue #127).
    shell_open(std::ffi::OsStr::new(url)).map_err(|err| tr!("platform.browser_failed", error = err))
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub fn open_url(url: &str) -> Result<(), String> {
    if !is_safe_browser_url(url) {
        return Err(tr!("platform.unsafe_url"));
    }
    let mut command = std::process::Command::new("xdg-open");
    command.arg(url);
    orbit_rpc::hide_console(&mut command);
    command
        .spawn()
        .map(|_| ())
        .map_err(|err| tr!("platform.browser_failed", error = err))
}

/// Open a URL or path with its registered handler through `ShellExecuteW`,
/// which takes the target verbatim instead of reparsing it as a cmd.exe
/// command line.
#[cfg(target_os = "windows")]
fn shell_open(target: &std::ffi::OsStr) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let target: Vec<u16> = target.encode_wide().chain(Some(0)).collect();
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            std::ptr::null(),
            target.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    // ShellExecute reports success as any value above 32.
    if result as isize <= 32 {
        return Err(std::io::Error::other(format!(
            "ShellExecute failed (error {})",
            result as isize
        )));
    }
    Ok(())
}

/// Start a second instance of this build without waiting for it. Used by the
/// Settings → General → Reload app control: the caller tears down its child
/// processes and quits once this returns, leaving the replacement as the one
/// live workbench.
///
/// A bundled macOS app is opened through Launch Services (`open -n`) so the
/// replacement is a proper app instance rather than a raw child. A bare binary
/// (a dev `cargo run`/`bacon run`, a Linux install, or Windows) is spawned
/// directly, preserving its environment and working directory.
pub fn relaunch_current_app() -> std::io::Result<()> {
    #[cfg(target_os = "macos")]
    if let Some(bundle) = macos_app_bundle() {
        let opened = std::process::Command::new("/usr/bin/open")
            .arg("-n")
            .arg(&bundle)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|status| status.success())
            .unwrap_or(false);
        if opened {
            return Ok(());
        }
        // Fall through to a direct spawn: `open` can fail outside a normal
        // desktop session, where the binary is still launchable.
    }

    let executable = std::env::current_exe()?;
    let mut command = std::process::Command::new(executable);
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    command.spawn().map(|_| ())
}

/// The `.app` bundle containing this executable, when it runs from a bundled
/// macOS build rather than a bare `target/debug` binary.
#[cfg(target_os = "macos")]
fn macos_app_bundle() -> Option<PathBuf> {
    let executable = std::env::current_exe().ok()?.canonicalize().ok()?;
    let macos_dir = executable.parent()?;
    let contents = macos_dir.parent()?;
    let bundle = contents.parent()?;
    if macos_dir.file_name()? != "MacOS" || contents.file_name()? != "Contents" {
        return None;
    }
    if bundle
        .extension()
        .is_none_or(|extension| extension != "app")
    {
        return None;
    }
    Some(bundle.to_path_buf())
}

/// Rename the running process so macOS labels the application menu with the
/// product name instead of the executable (`orbit-pi` under `cargo run`).
///
/// AppKit ignores any title set on the first menu item and always paints the
/// resolved application name — `CFBundleName` for a bundle, else the process
/// name — so the title must be changed at the source. The Carbon Process
/// Manager call below is the supported-by-practice way to do that at runtime;
/// it also keeps the app menu bold. (`NSMenu.setTitle` on the app submenu is
/// ignored by current macOS, so it is not used.)
#[cfg(target_os = "macos")]
pub fn set_process_name(name: &str) {
    use std::ffi::{c_char, c_int, c_void, CString};

    #[repr(C)]
    struct ProcessSerialNumber {
        high_long_of_psn: u32,
        low_long_of_psn: u32,
    }
    type GetCurrentProcessFn = unsafe extern "C" fn(*mut ProcessSerialNumber) -> c_int;
    type CpSetProcessNameFn =
        unsafe extern "C" fn(*const ProcessSerialNumber, *const c_char) -> c_int;

    // `RTLD_DEFAULT` (-2): search images AppKit has already loaded.
    const RTLD_DEFAULT: *mut c_void = -2isize as *mut c_void;
    let Ok(name) = CString::new(name) else {
        return;
    };

    // SAFETY: both symbols are resolved by name from ApplicationServices and
    // transmuted to their documented C signatures before use.
    unsafe {
        let get_sym = libc::dlsym(RTLD_DEFAULT, c"GetCurrentProcess".as_ptr());
        let set_sym = libc::dlsym(RTLD_DEFAULT, c"CPSSetProcessName".as_ptr());
        if get_sym.is_null() || set_sym.is_null() {
            return;
        }
        let get: GetCurrentProcessFn = std::mem::transmute(get_sym);
        let set: CpSetProcessNameFn = std::mem::transmute(set_sym);
        let mut psn = ProcessSerialNumber {
            high_long_of_psn: 0,
            low_long_of_psn: 0,
        };
        if get(&mut psn) == 0 {
            let _ = set(&psn, name.as_ptr());
        }
    }
}

/// Menu bars only exist on macOS; GPUI's Windows/Linux platforms store the
/// menu but never paint one, so there is nothing to relabel.
#[cfg(not(target_os = "macos"))]
pub fn set_process_name(_name: &str) {}

/// Only `http`/`https` URLs reach the OS opener, so a compromised or buggy
/// server can never hand the shell a `file:`/`javascript:` target.
fn is_safe_browser_url(url: &str) -> bool {
    let trimmed = url.trim();
    trimmed.starts_with("https://") || trimmed.starts_with("http://")
}

/// Open System Settings → Notifications so the user can unblock Orbit's
/// banners. macOS 13+ (the app's floor) uses the Notifications extension
/// URL; the legacy `com.apple.preference` pane is the older fallback.
#[cfg(target_os = "macos")]
pub fn open_notification_settings() -> Result<(), String> {
    const PANES: [&str; 2] = [
        "x-apple.systempreferences:com.apple.Notifications-Settings.extension",
        "x-apple.systempreferences:com.apple.preference.notifications",
    ];
    for pane in PANES {
        let opened = std::process::Command::new("/usr/bin/open")
            .arg(pane)
            .status()
            .map(|status| status.success())
            .unwrap_or(false);
        if opened {
            return Ok(());
        }
    }
    Err(tr!("platform.open_settings_failed"))
}

#[cfg(not(target_os = "macos"))]
pub fn open_notification_settings() -> Result<(), String> {
    Ok(())
}

// ── host description ────────────────────────────────────────────────────

/// The machine Orbit is running on, as the setup page reports it.
pub struct Host {
    /// Human label: `Windows 11 (build 26100)`, `macOS 15.2`,
    /// `Ubuntu 24.04.1 LTS`.
    pub label: String,
    /// Rust's target architecture, e.g. `x86_64` or `aarch64`.
    pub arch: &'static str,
    /// Set when the host is older than this build supports, naming the floor.
    /// A host whose version can't be read is never reported as unsupported.
    pub unsupported: Option<String>,
}

/// A version read off the host, compared against the floors each bundle
/// declares. Only the fields the host exposes are filled: Windows reports a
/// build number, macOS a major/minor pair.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct OsVersion {
    major: u32,
    minor: u32,
    build: u32,
}

/// Probe the host OS for the setup page.
///
/// A version is only reachable by running something — `sw_vers` on macOS,
/// `ver` on Windows — or by reading `/etc/os-release` on Linux; Orbit takes no
/// dependency for one field of one page. When the probe fails the label falls
/// back to the `std::env::consts::OS` name, which is still right about the
/// family.
pub fn host() -> Host {
    os_probe()
}

/// Run `command args`, returning trimmed stdout when it succeeds.
fn command_output(command: &str, args: &[&str]) -> Option<String> {
    let mut command = std::process::Command::new(command);
    command.args(args);
    orbit_rpc::hide_console(&mut command);
    let output = command.output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    (!text.is_empty()).then_some(text)
}

/// The bare OS family name, used when a version probe fails.
fn os_family() -> String {
    match std::env::consts::OS {
        "macos" => "macOS".into(),
        "windows" => "Windows".into(),
        other => other.to_owned(),
    }
}

/// macOS 13 is the floor in `package.metadata.bundle`'s
/// `osx_minimum_system_version` and in the `LSMinimumSystemVersion` both
/// bundles write, so the setup page states the same number the OS enforces.
#[cfg(target_os = "macos")]
fn os_probe() -> Host {
    let (label, version) = match command_output("sw_vers", &["-productVersion"])
        .as_deref()
        .and_then(parse_macos_version)
    {
        Some((label, version)) => (label, Some(version)),
        None => (os_family(), None),
    };
    Host {
        label,
        arch: std::env::consts::ARCH,
        unsupported: version.and_then(unsupported_reason),
    }
}

/// Windows 10 1809 (build 17763) is the floor: GPUI composes through DXGI
/// flip-model presentation, which earlier builds don't expose.
#[cfg(windows)]
fn os_probe() -> Host {
    // `ver` prints `Microsoft Windows [Version 10.0.26100.9168]`. The 10.0
    // major-minor pair covers both Windows 10 and 11, so the build number is
    // what distinguishes them.
    let (label, version) = match command_output("cmd", &["/C", "ver"])
        .as_deref()
        .and_then(parse_windows_version)
    {
        Some((label, version)) => (label, Some(version)),
        None => (os_family(), None),
    };
    Host {
        label,
        arch: std::env::consts::ARCH,
        unsupported: version.and_then(unsupported_reason),
    }
}

/// Whether a host version is below this target's floor, and what it needs.
///
/// One rule per platform, in one place, so the probe stays a probe and the
/// floors are testable without the machine the test runs on.
fn unsupported_reason(version: OsVersion) -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        const FLOOR_MAJOR: u32 = 13;
        if version.major > 0 && version.major < FLOOR_MAJOR {
            return Some(tr!("platform.needs_macos", major = FLOOR_MAJOR));
        }
    }
    #[cfg(windows)]
    {
        const FLOOR_BUILD: u32 = 17763;
        if version.build > 0 && version.build < FLOOR_BUILD {
            return Some(tr!("platform.needs_windows").to_string());
        }
    }
    // Linux has no floor to compare against (see `os_probe`).
    let _ = version;
    None
}

/// Linux kernels don't carry a distribution, so the label comes from
/// `/etc/os-release`. There is no version floor to compare against: the same
/// build runs on any distro with a Vulkan or GL driver.
#[cfg(all(unix, not(target_os = "macos")))]
fn os_probe() -> Host {
    let label = std::fs::read_to_string("/etc/os-release")
        .ok()
        .and_then(|contents| parse_os_release(&contents))
        .unwrap_or_else(os_family);
    Host {
        label,
        arch: std::env::consts::ARCH,
        unsupported: None,
    }
}

/// `15.2.1` → `("macOS 15.2", 15.2)`.
#[cfg(any(target_os = "macos", test))]
fn parse_macos_version(raw: &str) -> Option<(String, OsVersion)> {
    let mut parts = raw.trim().split('.').map(str::trim);
    let major: u32 = parts.next()?.parse().ok()?;
    let minor: u32 = parts.next().unwrap_or("0").parse().unwrap_or(0);
    Some((
        format!("macOS {major}.{minor}"),
        OsVersion {
            major,
            minor,
            build: 0,
        },
    ))
}

/// `Microsoft Windows [Version 10.0.26100.9168]` →
/// `("Windows 11 (build 26100)", 10.0.26100)`. The marketing name follows the
/// build number: 22000 and up is Windows 11, everything the 10.0 line covers
/// below that is Windows 10.
#[cfg(any(windows, test))]
fn parse_windows_version(raw: &str) -> Option<(String, OsVersion)> {
    let inside = raw.split_once("Version ")?.1;
    let inside = inside.trim_end_matches(']').trim();
    let mut parts = inside.split('.').map(str::trim);
    let major: u32 = parts.next()?.parse().ok()?;
    let minor: u32 = parts.next().unwrap_or("0").parse().unwrap_or(0);
    let build: u32 = parts.next().unwrap_or("0").parse().unwrap_or(0);
    let edition = if build >= 22000 {
        "Windows 11"
    } else {
        "Windows 10"
    };
    let label = if build > 0 {
        format!("{edition} (build {build})")
    } else {
        edition.to_string()
    };
    Some((
        label,
        OsVersion {
            major,
            minor,
            build,
        },
    ))
}

/// `PRETTY_NAME="Ubuntu 24.04.1 LTS"` out of `/etc/os-release`.
#[cfg(any(all(unix, not(target_os = "macos")), test))]
fn parse_os_release(contents: &str) -> Option<String> {
    contents.lines().find_map(|line| {
        let (key, value) = line.split_once('=')?;
        (key.trim() == "PRETTY_NAME").then(|| value.trim().trim_matches('"').to_owned())
    })
}

// ── window chrome ───────────────────────────────────────────────────────

/// Clearance the app's own titlebar controls must leave for the OS's window
/// buttons. macOS draws its traffic lights *inside* the transparent titlebar
/// (see [`titlebar_options`]), so the controls start past them; every other
/// platform keeps the system titlebar, whose buttons sit above the client
/// area, and only needs a plain inset from the window edge.
pub const WINDOW_CONTROLS_CLEARANCE: f32 = if cfg!(target_os = "macos") { 80. } else { 12. };

/// What one of the app's caption buttons asks the window to do. These mirror
/// the system commands, so the platform performs the action — the app never
/// reimplements window management.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowCommand {
    Minimize,
    /// Maximize when the window is not maximized, restore it when it is —
    /// what the system's own maximize button does.
    ToggleMaximize,
    Close,
}

/// Windows is the one platform where the app paints the caption itself: macOS
/// gets AppKit's traffic lights inside the transparent titlebar, and Linux
/// decorates through the window manager. See [`titlebar_options`].
pub fn draws_window_controls() -> bool {
    cfg!(windows)
}

/// Begin an OS-driven window move, the way grabbing a titlebar does.
///
/// Windows only, and not through GPUI's `WindowControlArea::Drag`: that path
/// needs the press to reach the platform unhandled, and this app's root
/// tracks focus, so GPUI's focus-transfer listener calls
/// `Window::prevent_default` on every press inside the window. A prevented
/// press is treated as handled, which makes GPUI drop the window-control
/// path entirely — no move loop, and no caption-button commands. So the press
/// hands the move to the OS itself (`WM_SYSCOMMAND` with `SC_MOVE | HTCAPTION`),
/// the same command `DefWindowProc` runs for a caption drag. That message is
/// posted rather than sent so the move loop does not nest inside the
/// mouse-down update — see `windows_chrome::start_drag` for why that matters.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn start_window_drag(window: &Window) {
    #[cfg(windows)]
    windows_chrome::start_drag(window);
    #[cfg(not(windows))]
    let _ = window;
}

/// Perform [`WindowCommand`] — the same system command the corresponding
/// caption button sends.
pub fn window_command(window: &Window, command: WindowCommand) {
    #[cfg(windows)]
    windows_chrome::command(window, command);
    #[cfg(not(windows))]
    let _ = (window, command);
}

/// The raw `user32` calls behind [`start_window_drag`] and [`window_command`].
///
/// Declared here rather than pulled in with a windows-sys feature: four
/// functions and six constants is less code than the dependency, and the
/// signatures are documented on MSDN (`ReleaseCapture`, `SendMessageW`,
/// `PostMessageW`).
#[cfg(windows)]
mod windows_chrome {
    use std::ffi::c_void;

    use gpui::Window;
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    use super::WindowCommand;

    const WM_SYSCOMMAND: u32 = 0x0112;
    const SC_MOVE: usize = 0xF010;
    const HTCAPTION: usize = 2;
    const SC_MINIMIZE: usize = 0xF020;
    const SC_MAXIMIZE: usize = 0xF030;
    const SC_RESTORE: usize = 0xF120;
    const SC_CLOSE: usize = 0xF060;

    #[link(name = "user32")]
    extern "system" {
        fn ReleaseCapture() -> i32;
        fn PostMessageW(hwnd: *mut c_void, msg: u32, wparam: usize, lparam: isize) -> i32;
    }

    /// The window's `HWND`. `None` if the platform refuses to hand out a
    /// handle, in which case the caller simply does nothing.
    fn hwnd(window: &Window) -> Option<*mut c_void> {
        // `Window::window_handle` is GPUI's own accessor; the raw handle is
        // the trait method, so it has to be named through the trait.
        let handle = HasWindowHandle::window_handle(window).ok()?;
        match handle.as_raw() {
            RawWindowHandle::Win32(handle) => Some(handle.hwnd.get() as *mut c_void),
            _ => None,
        }
    }

    pub(super) fn start_drag(window: &Window) {
        let Some(hwnd) = hwnd(window) else {
            return;
        };
        // SAFETY: `hwnd` is the window's own handle for as long as `window`
        // lives. `ReleaseCapture` drops the current capture so the window can
        // take it, and `WM_SYSCOMMAND` with `SC_MOVE | HTCAPTION` is how
        // `DefWindowProc` starts a caption drag — including the restore of a
        // maximized window — so the system performs the move and the app never
        // reimplements window management.
        //
        // Posted, not sent. `SendMessageW` runs the move loop *synchronously*,
        // i.e. still inside the mouse-down event this handler is called from.
        // GPUI moves a window's state out of its window map for the duration
        // of that event update (`App::update_window_id` takes it), so every
        // `WM_SIZE` the loop delivers re-enters `handle.update` while the
        // window is already taken — the update fails, `bounds_changed` never
        // runs, and `viewport_size` stays stuck at the maximized size. The
        // layout then paints at the old width inside the smaller restored
        // window (issue #15). Posting defers the loop to the message queue, so
        // it runs *after* the update has put the window back and its resize
        // callbacks can land. `PostMessageW` returns immediately; the move
        // loop owns the mouse until the user releases it.
        //
        // `WM_NCLBUTTONDOWN` with `HTCAPTION` deliberately is not used here:
        // GPUI dispatches a synthetic `MouseDown` for that message, and when
        // its coordinates land back in a header drag region the handler posts
        // another one. A window that covers the screen origin — every window
        // maximized on the primary display — never drains that queue and the
        // app spins forever (issue #26). `WM_SYSCOMMAND` starts the same move
        // loop without re-entering the app's input dispatch.
        unsafe {
            ReleaseCapture();
            PostMessageW(hwnd, WM_SYSCOMMAND, SC_MOVE | HTCAPTION, 0);
        }
    }

    pub(super) fn command(window: &Window, command: WindowCommand) {
        let Some(hwnd) = hwnd(window) else {
            return;
        };
        let sc = match command {
            WindowCommand::Minimize => SC_MINIMIZE,
            WindowCommand::Close => SC_CLOSE,
            WindowCommand::ToggleMaximize => {
                if window.is_maximized() {
                    SC_RESTORE
                } else {
                    SC_MAXIMIZE
                }
            }
        };
        // SAFETY: as above — the handle belongs to this window, and
        // `WM_SYSCOMMAND` is how a window asks the system to run one of its
        // own commands. Posted rather than sent so the command is handled
        // after the click returns, like a real caption button.
        unsafe {
            PostMessageW(hwnd, WM_SYSCOMMAND, sc, 0);
        }
    }
}

/// Width the app's caption buttons occupy at the right of the header row —
/// three 46px buttons, the metric Windows uses for its own. Headers that reach
/// the window's right edge keep their content clear of it.
pub const WINDOW_CONTROLS_W: f32 = 46. * 3.;

/// The window's titlebar configuration.
///
/// macOS gets the transparent titlebar the app draws its own controls into,
/// with the traffic lights moved onto the sidebar's 44px row; Windows gets one
/// too, because it paints its own caption buttons in that same row
/// (`draws_window_controls`) and a system caption above them would
/// double the header. That trade is deliberate: the app's buttons carry
/// `WindowControlArea` hit areas, so minimize/maximize/close, `Alt+Space`, and
/// double-click-to-maximize all still run the system's own commands, but the
/// Win11 snap-layouts flyout — which only a real system caption button opens —
/// is not available. Linux ignores [`TitlebarOptions`] (it decorates through
/// `WindowOptions::window_decorations`), so neither branch has to be right for
/// it.
#[cfg(target_os = "macos")]
pub fn titlebar_options() -> TitlebarOptions {
    TitlebarOptions {
        title: Some(SharedString::from("Orbit Pi")),
        // Transparent titlebar: the sidebar extends to the top and the native
        // traffic lights sit inside it.
        appears_transparent: true,
        // Center the lights in the 44px titlebar row so they share a line with
        // the window controls beside them.
        traffic_light_position: Some(point(px(12.), px(16.))),
    }
}

/// Transparent on Windows for the same reason as macOS — the app draws the
/// caption buttons itself — and `false` anywhere else, where nothing would.
#[cfg(not(target_os = "macos"))]
pub fn titlebar_options() -> TitlebarOptions {
    TitlebarOptions {
        title: Some(SharedString::from("Orbit Pi")),
        appears_transparent: draws_window_controls(),
        traffic_light_position: None,
    }
}

/// Files copied by the native file manager, distinct from ordinary path text.
pub fn clipboard_file_paths() -> Vec<std::path::PathBuf> {
    #[cfg(target_os = "macos")]
    {
        use objc2_app_kit::{NSPasteboard, NSPasteboardTypeFileURL};

        let Some(items) = NSPasteboard::generalPasteboard().pasteboardItems() else {
            return Vec::new();
        };
        items
            .iter()
            .filter_map(|item| {
                // SAFETY: NSPasteboardTypeFileURL is a system-defined constant.
                let value = item.stringForType(unsafe { NSPasteboardTypeFileURL })?;
                macos_file_url_path(&value)
            })
            .collect()
    }
    #[cfg(windows)]
    {
        windows_clipboard_file_paths()
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        Vec::new()
    }
}

#[cfg(windows)]
fn windows_clipboard_file_paths() -> Vec<std::path::PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, GetClipboardData, OpenClipboard,
    };
    use windows_sys::Win32::UI::Shell::DragQueryFileW;

    // CF_HDROP is the standard file-list clipboard format.
    const CF_HDROP: u32 = 15;
    // SAFETY: a null owner opens the clipboard for this thread.
    if unsafe { OpenClipboard(std::ptr::null_mut()) } == 0 {
        return Vec::new();
    }
    struct ClipboardGuard;
    impl Drop for ClipboardGuard {
        fn drop(&mut self) {
            // SAFETY: this guard is created only after OpenClipboard succeeds.
            unsafe { CloseClipboard() };
        }
    }
    let _guard = ClipboardGuard;
    // SAFETY: the clipboard is open and the handle remains valid until closed.
    let handle = unsafe { GetClipboardData(CF_HDROP) };
    if handle.is_null() {
        return Vec::new();
    }
    let count = unsafe { DragQueryFileW(handle, u32::MAX, std::ptr::null_mut(), 0) };
    (0..count)
        .filter_map(|index| {
            // SAFETY: querying the length requires no output buffer.
            let len = unsafe { DragQueryFileW(handle, index, std::ptr::null_mut(), 0) };
            if len == 0 {
                return None;
            }
            let mut buffer = vec![0u16; len as usize + 1];
            // SAFETY: the buffer has room for the path and terminating NUL.
            let written = unsafe { DragQueryFileW(handle, index, buffer.as_mut_ptr(), len + 1) };
            (written == len).then(|| {
                std::path::PathBuf::from(std::ffi::OsString::from_wide(&buffer[..len as usize]))
            })
        })
        .collect()
}

#[cfg(any(target_os = "linux", test))]
pub fn clipboard_uri_list(text: &str) -> Option<Vec<std::path::PathBuf>> {
    // GNOME Files publishes a file clipboard as `x-special/nautilus-clipboard`,
    // a `copy`/`cut` verb, then the file URLs. Skipping only those header lines
    // keeps the mixed-text guard: any other non-URL line still means "this is
    // prose, not a file list".
    const URI_LIST_HEADER: [&str; 3] = ["x-special/nautilus-clipboard", "copy", "cut"];
    let mut paths = Vec::new();
    for line in text.lines().map(str::trim).filter(|line| !line.is_empty()) {
        if line.starts_with('#') {
            continue;
        }
        if paths.is_empty() && URI_LIST_HEADER.contains(&line) {
            continue;
        }
        let url = url::Url::parse(line).ok()?;
        if url.scheme() != "file" {
            return None;
        }
        paths.push(url.to_file_path().ok()?);
    }
    (!paths.is_empty()).then_some(paths)
}

#[cfg(target_os = "macos")]
fn macos_file_url_path(value: &objc2_foundation::NSString) -> Option<std::path::PathBuf> {
    use objc2_foundation::NSURL;

    let url = NSURL::URLWithString(value)?;
    if !url.isFileURL() {
        return None;
    }
    let path = url.filePathURL()?.path()?;
    Some(std::path::PathBuf::from(path.to_string()))
}

/// PNG bytes of a picture on the system clipboard.
///
/// GPUI's clipboard read is what `ComposerInput::paste` tries first. It misses
/// the formats screenshot tools actually publish: a `CF_DIB` bitmap on Windows,
/// and a TIFF on macOS that never gets read once the pasteboard also holds a
/// path or a caption. Both platforms come back as PNG so the composer can hand
/// the bytes to the existing attachment path. Linux has no fallback.
pub fn clipboard_image_png() -> Option<Vec<u8>> {
    #[cfg(windows)]
    {
        windows_clipboard_png()
    }
    #[cfg(target_os = "macos")]
    {
        macos_clipboard_png()
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        None
    }
}

/// Decode an already-encoded picture (PNG, JPEG, GIF, TIFF, BMP) and return
/// PNG bytes. A buffer that is already a PNG is returned without its trailing
/// padding: the clipboard reports the allocation size, which is larger than
/// the file.
pub(crate) fn raster_to_png(bytes: &[u8]) -> Option<Vec<u8>> {
    if let Some(png) = png_without_padding(bytes) {
        return Some(png);
    }
    let decoded = image::load_from_memory(bytes).ok()?;
    let mut png = Vec::new();
    decoded
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .ok()?;
    Some(png)
}

/// The PNG file inside `bytes`, dropping anything after the `IEND` chunk.
fn png_without_padding(bytes: &[u8]) -> Option<Vec<u8>> {
    if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return None;
    }
    // Signature, then chunks of length + type + data + CRC.
    let mut index = 8usize;
    while index + 8 <= bytes.len() {
        let len = u32::from_be_bytes(bytes.get(index..index + 4)?.try_into().ok()?) as usize;
        let kind = bytes.get(index + 4..index + 8)?;
        let next = index.checked_add(12)?.checked_add(len)?;
        if next > bytes.len() {
            return None;
        }
        if kind == b"IEND" {
            return Some(bytes[..next].to_vec());
        }
        index = next;
    }
    None
}

/// A device-independent bitmap (`CF_DIB` / `CF_DIBV5`, a BMP without its
/// 14-byte file header) re-encoded as PNG.
#[cfg(any(windows, test))]
pub(crate) fn dib_to_png(dib: &[u8]) -> Option<Vec<u8>> {
    raster_to_png(&dib_to_bmp(dib)?)
}

/// Prepend a `BITMAPFILEHEADER` so the `image` crate's BMP decoder can read a
/// raw DIB. The pixel offset accounts for a palette and for the bitfield masks
/// that follow a classic 40-byte header; V4/V5 headers already contain theirs.
#[cfg(any(windows, test))]
fn dib_to_bmp(dib: &[u8]) -> Option<Vec<u8>> {
    if dib.len() < 40 {
        return None;
    }
    let header_size = u32::from_le_bytes(dib.get(0..4)?.try_into().ok()?);
    if header_size < 40 || dib.len() < header_size as usize {
        return None;
    }
    let bit_count = u16::from_le_bytes(dib.get(14..16)?.try_into().ok()?);
    let compression = u32::from_le_bytes(dib.get(16..20)?.try_into().ok()?);
    // BI_RGB = 0, BI_BITFIELDS = 3, BI_ALPHABITFIELDS = 6. Only a 40-byte
    // BITMAPINFOHEADER stores those masks after the header.
    let mask_bytes = if header_size == 40 {
        match compression {
            3 => 12,
            6 => 16,
            _ => 0,
        }
    } else {
        0
    };
    let palette_bytes = if bit_count <= 8 {
        let colors_used = u32::from_le_bytes(dib.get(32..36)?.try_into().ok()?);
        let colors = if colors_used == 0 {
            1u32 << bit_count
        } else {
            colors_used
        };
        colors.saturating_mul(4)
    } else {
        0
    };
    let pixel_offset = 14u32
        .saturating_add(header_size)
        .saturating_add(mask_bytes)
        .saturating_add(palette_bytes);
    let file_size = u32::try_from(dib.len()).ok()?.checked_add(14)?;
    let mut bmp = Vec::with_capacity(file_size as usize);
    bmp.extend_from_slice(b"BM");
    bmp.extend_from_slice(&file_size.to_le_bytes());
    bmp.extend_from_slice(&0u32.to_le_bytes());
    bmp.extend_from_slice(&pixel_offset.to_le_bytes());
    bmp.extend_from_slice(dib);
    Some(bmp)
}

/// Copy one clipboard format out and close the clipboard before decoding, so a
/// slow PNG encode does not keep the clipboard locked.
#[cfg(windows)]
fn windows_clipboard_png() -> Option<Vec<u8>> {
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, GetClipboardData, OpenClipboard, RegisterClipboardFormatW,
    };
    // `CF_DIB` / `CF_DIBV5` live in windows-sys's Ole module. That feature pulls
    // in COM, which this read does not need; the format ids are stable.
    const CF_DIB: u32 = 8;
    const CF_DIBV5: u32 = 17;
    use windows_sys::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};

    struct Guard;
    impl Guard {
        fn open() -> Option<Self> {
            // SAFETY: a null owner attaches the clipboard to this thread.
            // `HWND` is already `*mut c_void`, so the null is that pointer.
            if unsafe { OpenClipboard(std::ptr::null_mut()) } == 0 {
                return None;
            }
            Some(Self)
        }
    }
    impl Drop for Guard {
        fn drop(&mut self) {
            // SAFETY: `open` succeeded, so this thread owns the clipboard.
            unsafe { CloseClipboard() };
        }
    }

    // SAFETY: `format` is a clipboard format id, and the returned handle is
    // only read while this thread still holds the clipboard open.
    unsafe fn copy_format(format: u32) -> Option<Vec<u8>> {
        let handle = unsafe { GetClipboardData(format) };
        if handle.is_null() {
            return None;
        }
        let ptr = unsafe { GlobalLock(handle) };
        if ptr.is_null() {
            return None;
        }
        let size = unsafe { GlobalSize(handle) };
        let bytes = if size == 0 {
            None
        } else {
            Some(unsafe { std::slice::from_raw_parts(ptr as *const u8, size) }.to_vec())
        };
        unsafe { GlobalUnlock(handle) };
        bytes
    }

    fn named(name: &str) -> Option<Vec<u8>> {
        let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: `wide` is a null-terminated UTF-16 string. Registering a
        // format only looks up its id; it does not write clipboard data.
        let format = unsafe { RegisterClipboardFormatW(wide.as_ptr()) };
        if format == 0 {
            return None;
        }
        unsafe { copy_format(format) }
    }

    enum Raw {
        Raster(Vec<u8>),
        Dib(Vec<u8>),
    }

    let raw = {
        let _guard = Guard::open()?;
        if let Some(bytes) = named("PNG").or_else(|| named("image/png")) {
            Raw::Raster(bytes)
        } else if let Some(bytes) = named("JFIF").or_else(|| named("image/jpeg")) {
            Raw::Raster(bytes)
        } else if let Some(bytes) = named("GIF").or_else(|| named("image/gif")) {
            Raw::Raster(bytes)
        } else if let Some(bytes) =
            unsafe { copy_format(CF_DIBV5) }.or_else(|| unsafe { copy_format(CF_DIB) })
        {
            Raw::Dib(bytes)
        } else {
            return None;
        }
    };
    match raw {
        Raw::Raster(bytes) => raster_to_png(&bytes),
        Raw::Dib(bytes) => dib_to_png(&bytes),
    }
}

/// Screenshot (⌘⌃⇧4) publishes TIFF. A copied picture is usually PNG, sometimes
/// JPEG or GIF. The same picture is often offered as several of these; the
/// first one that decodes wins.
#[cfg(target_os = "macos")]
fn macos_clipboard_png() -> Option<Vec<u8>> {
    use objc2_app_kit::NSPasteboard;
    use objc2_foundation::NSString;

    let pasteboard = NSPasteboard::generalPasteboard();
    for uti in ["public.png", "public.jpeg", "public.gif", "public.tiff"] {
        let kind = NSString::from_str(uti);
        let Some(data) = pasteboard.dataForType(&kind) else {
            continue;
        };
        // SAFETY: `data` is a live `NSData` returned by the pasteboard.
        let bytes = unsafe { data.as_bytes_unchecked() };
        if bytes.is_empty() {
            continue;
        }
        if let Some(png) = raster_to_png(bytes) {
            return Some(png);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_markdown_file_link_default_open_requires_a_safe_extension() {
        for name in ["README.md", "notes.TXT", "report.pdf", "photo.PNG"] {
            assert!(
                windows_markdown_file_link_can_shell_open(Path::new(name)),
                "{name}"
            );
        }
        for name in [
            "setup.exe",
            "setup.txt.EXE",
            "legacy.com",
            "run.bat",
            "run.cmd",
            "run.ps1",
            "run.vbs",
            "run.js",
            "shortcut.lnk",
            "site.url",
            "installer.msi",
            "unknown.xyz",
            "README",
            "notes.txt.",
            "notes.txt ",
        ] {
            assert!(
                !windows_markdown_file_link_can_shell_open(Path::new(name)),
                "{name}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn scratch_root_is_private_and_hostile_entries_are_rejected() {
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

        let temp = tempfile::tempdir().expect("test directory");
        let scratch = temp.path().join("scratch");
        secure_scratch_dir(&scratch).expect("create a private scratch root");
        std::fs::set_permissions(&scratch, std::fs::Permissions::from_mode(0o777))
            .expect("make the fixture permissive");
        secure_scratch_dir(&scratch).expect("restrict an existing scratch root");
        let metadata = std::fs::symlink_metadata(&scratch).expect("scratch metadata");
        assert_eq!(metadata.permissions().mode() & 0o7777, 0o700);
        assert!(
            validate_scratch_dir(&scratch, metadata.uid().wrapping_add(1), &metadata).is_err(),
            "a root owned by another effective user must not be accepted"
        );

        let regular_file = temp.path().join("regular-file");
        std::fs::write(&regular_file, b"not a directory").expect("write hostile root");
        assert!(secure_scratch_dir(&regular_file).is_err());

        let target = temp.path().join("symlink-target");
        std::fs::create_dir(&target).expect("create symlink target");
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755))
            .expect("set target permissions");
        let symlink = temp.path().join("symlink");
        std::os::unix::fs::symlink(&target, &symlink).expect("create hostile root");
        assert!(secure_scratch_dir(&symlink).is_err());
        assert_eq!(
            std::fs::symlink_metadata(&target)
                .expect("target metadata")
                .permissions()
                .mode()
                & 0o7777,
            0o755,
            "rejecting a symlink must not chmod its target"
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn clipboard_uri_list_accepts_files_but_not_plain_paths_or_mixed_text() {
        assert_eq!(
            clipboard_uri_list("file:///tmp/a%20b.png\r\nfile:///tmp/notes.txt\r\n"),
            Some(vec!["/tmp/a b.png".into(), "/tmp/notes.txt".into()])
        );
        // GNOME Files prefixes the URLs with its own two-line header.
        assert_eq!(
            clipboard_uri_list("x-special/nautilus-clipboard\ncopy\nfile:///tmp/a%20b.png\n"),
            Some(vec!["/tmp/a b.png".into()])
        );
        assert_eq!(clipboard_uri_list("/tmp/notes.txt"), None);
        assert_eq!(
            clipboard_uri_list("file:///tmp/a\nhttps://example.com"),
            None
        );
        // A header-less line of prose means text, not a file list.
        assert_eq!(clipboard_uri_list("here is a file\nfile:///tmp/a"), None);
        // And the header is only skipped ahead of the URLs.
        assert_eq!(clipboard_uri_list("file:///tmp/a\ncopy"), None);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn finder_file_reference_url_resolves_to_real_path() {
        use objc2_foundation::{NSString, NSURL};

        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        let path_string = NSString::from_str(path.to_str().unwrap());
        let url = NSURL::fileURLWithPath(&path_string);
        let reference = url.fileReferenceURL().expect("file reference URL");
        let value = reference.absoluteString().expect("URL string");
        assert!(value.to_string().contains("/.file/id="));
        assert_eq!(macos_file_url_path(&value), Some(path));
    }

    #[test]
    fn chord_labels_use_the_platform_vocabulary() {
        assert_eq!(
            shortcuts::label("secondary-n"),
            if cfg!(target_os = "macos") {
                "⌘N"
            } else {
                "Ctrl+N"
            }
        );
        assert_eq!(shortcuts::label("escape"), "Esc");
        assert_eq!(shortcuts::label("tab"), "Tab");
        assert_eq!(
            shortcuts::label("secondary-up"),
            if cfg!(target_os = "macos") {
                "⌘↑"
            } else {
                "Ctrl+↑"
            }
        );
        assert_eq!(
            shortcuts::label("secondary-shift-enter"),
            if cfg!(target_os = "macos") {
                "⌘⇧↵"
            } else {
                "Ctrl+Shift+Enter"
            }
        );
        // The tab-cycle chord is the shifted symbol the backends deliver, but
        // the chip still advertises the shift chord it takes to type it.
        assert_eq!(
            shortcuts::label(shortcuts::NEXT_TERMINAL_TAB),
            if cfg!(target_os = "macos") {
                "⌘⇧]"
            } else {
                "Ctrl+Shift+]"
            }
        );
        assert_eq!(
            shortcuts::label(shortcuts::PREV_TERMINAL_TAB),
            if cfg!(target_os = "macos") {
                "⌘⇧["
            } else {
                "Ctrl+Shift+["
            }
        );
    }

    fn open_in_test_apps() -> Vec<ExternalApp> {
        ["vscode", "rider", DEFAULT_OPEN_IN_FILE_MANAGER]
            .into_iter()
            .map(|id| ExternalApp {
                id,
                label: id,
                target: id.to_string(),
                icon: Arc::new(Image::from_bytes(gpui::ImageFormat::Png, Vec::new())),
            })
            .collect()
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn open_in_catalog_includes_rider_stable_and_eap() {
        let rider = OPEN_IN_CATALOG
            .iter()
            .find(|entry| entry.0 == "rider")
            .unwrap();
        assert_eq!(rider.1, "Rider");
        assert_eq!(rider.2, &["com.jetbrains.rider", "com.jetbrains.rider-EAP"]);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn open_in_catalog_offers_every_terminal() {
        for (id, label) in [
            ("terminal", "Terminal"),
            ("rex", "Rex"),
            ("termy", "Termy"),
            ("iterm2", "iTerm2"),
            ("ghostty", "Ghostty"),
            ("kitty", "Kitty"),
            ("alacritty", "Alacritty"),
            ("wezterm", "WezTerm"),
            ("tabby", "Tabby"),
            ("hyper", "Hyper"),
            ("rio", "Rio"),
            ("wave", "Wave"),
            ("warp", "Warp"),
            (TMUX_APP_ID, "tmux"),
        ] {
            let entry = OPEN_IN_CATALOG
                .iter()
                .find(|entry| entry.0 == id)
                .unwrap_or_else(|| panic!("{id} is missing from the catalog"));
            assert_eq!(entry.1, label);
            assert!(!entry.2.is_empty());
        }
    }

    /// The tmux row borrows Terminal.app's icon, so it must never be the
    /// bundle id that decides whether the row exists — the binary does.
    #[cfg(target_os = "macos")]
    #[test]
    fn open_in_tmux_row_follows_the_binary_not_the_bundle() {
        let entry = OPEN_IN_CATALOG
            .iter()
            .find(|entry| entry.0 == TMUX_APP_ID)
            .unwrap();
        assert_eq!(entry.2, &["com.apple.Terminal"]);
        let offered = detect_open_in_apps()
            .iter()
            .any(|app| app.id == TMUX_APP_ID);
        assert_eq!(offered, tmux_path().is_some());
    }

    /// Paths handed to a `.command` script reach `cd` as written, spaces and
    /// quotes included.
    #[cfg(target_os = "macos")]
    #[test]
    fn open_in_shell_quotes_awkward_directories() {
        assert_eq!(shell_quote(Path::new("/a/b")), "'/a/b'");
        assert_eq!(
            shell_quote(Path::new("/a/Game with spaces")),
            "'/a/Game with spaces'"
        );
        assert_eq!(shell_quote(Path::new("/a/it's here")), r"'/a/it'\''s here'");
    }

    /// The icon the menu embeds must be exactly the pixel size the 18px slot
    /// blits 1:1 on a Retina window — not whatever representation AppKit
    /// happens to hold.
    #[cfg(target_os = "macos")]
    #[test]
    fn open_in_app_icon_is_rasterized_at_the_menu_pixel_size() {
        use objc2_foundation::NSString;

        let path = NSString::from_str("/System/Library/CoreServices/Finder.app");
        let png = app_icon_png(&path, APP_ICON_PX).expect("Finder always yields an icon");
        let icon = image::load_from_memory(&png).expect("the rasterizer emits a decodable PNG");
        assert_eq!(icon.width(), APP_ICON_PX as u32);
        assert_eq!(icon.height(), APP_ICON_PX as u32);
    }

    #[test]
    fn editor_file_args_keep_locations_and_path_in_argv() {
        use crate::markdown_links::FileLocation;
        use std::ffi::OsString;

        let path = Path::new("/tmp/文档 (draft) #100% & '$.rs");
        let location = FileLocation { line: 12, column: Some(3) };
        let positioned = OsString::from("/tmp/文档 (draft) #100% & '$.rs:12:3");
        assert_eq!(editor_file_args("vscode", path, location), vec![OsString::from("--goto"), positioned.clone()]);
        assert_eq!(editor_file_args("cursor", path, location), vec![OsString::from("--goto"), positioned.clone()]);
        assert_eq!(editor_file_args("zed", path, location), vec![positioned]);
        assert_eq!(editor_file_args("rider", path, location), ["--line", "12", "--column", "3"].map(OsString::from).into_iter().chain([path.as_os_str().to_os_string()]).collect::<Vec<_>>());
        assert_eq!(editor_file_args("zed", path, FileLocation { line: 12, column: None }), vec![OsString::from("/tmp/文档 (draft) #100% & '$.rs:12")]);
    }

    #[test]
    fn preferred_file_editor_reuses_open_in_workspace_choice() {
        let mut prefs: OpenInPrefs = serde_json::from_str(r#"{"open_in_app":"vscode"}"#).unwrap();
        let apps = open_in_test_apps();
        let workspace = Path::new("/worktree");
        prefs.remember(workspace, "rider");
        assert_eq!(prefs.preferred_editor(Some(workspace), &apps).unwrap().id, "rider");
        prefs.remember(workspace, DEFAULT_OPEN_IN_FILE_MANAGER);
        assert_eq!(prefs.preferred_editor(Some(workspace), &apps).unwrap().id, "vscode");
        assert!(OpenInPrefs::default().preferred_editor(Some(workspace), &apps).is_none());
    }

    #[test]
    fn open_in_legacy_global_choice_is_preserved_as_fallback() {
        let prefs: OpenInPrefs = serde_json::from_str(r#"{"open_in_app":"vscode"}"#).unwrap();
        let apps = open_in_test_apps();
        assert_eq!(
            prefs
                .preferred_app(Some(Path::new("/new-project")), &apps)
                .unwrap()
                .id,
            "vscode"
        );
        assert_eq!(prefs.preferred_app(None, &apps).unwrap().id, "vscode");
    }

    #[test]
    fn open_in_workspace_choices_are_independent_and_survive_reload() {
        let mut prefs: OpenInPrefs = serde_json::from_str(r#"{"open_in_app":"vscode"}"#).unwrap();
        let project_a = Path::new("/projects/Game with spaces");
        let project_b = Path::new("/projects/游戏");
        prefs.remember(project_a, "rider");
        prefs.remember(project_b, DEFAULT_OPEN_IN_FILE_MANAGER);
        let raw = serde_json::to_string(&prefs).unwrap();
        let mut prefs: OpenInPrefs = serde_json::from_str(&raw).unwrap();
        let apps = open_in_test_apps();
        for (path, expected) in [
            (project_a, "rider"),
            (project_b, DEFAULT_OPEN_IN_FILE_MANAGER),
            (project_a, "rider"),
        ] {
            assert_eq!(prefs.preferred_app(Some(path), &apps).unwrap().id, expected);
        }
        prefs.remember(project_a, "vscode");
        assert_eq!(
            prefs.preferred_app(Some(project_a), &apps).unwrap().id,
            "vscode"
        );
        assert_eq!(
            prefs.preferred_app(Some(project_b), &apps).unwrap().id,
            DEFAULT_OPEN_IN_FILE_MANAGER
        );
        assert_eq!(prefs.preferred_app(None, &apps).unwrap().id, "vscode");
    }

    #[test]
    fn open_in_unavailable_workspace_app_falls_back_without_forgetting_choice() {
        let mut prefs: OpenInPrefs = serde_json::from_str(r#"{"open_in_app":"vscode"}"#).unwrap();
        let workspace = Path::new("/project");
        prefs.remember(workspace, "rider");
        let apps = open_in_test_apps();
        let without_rider: Vec<_> = apps
            .iter()
            .filter(|app| app.id != "rider")
            .cloned()
            .collect();
        assert_eq!(
            prefs
                .preferred_app(Some(workspace), &without_rider)
                .unwrap()
                .id,
            "vscode"
        );
        assert_eq!(
            prefs.preferred_app(Some(workspace), &apps).unwrap().id,
            "rider"
        );
    }

    #[test]
    fn open_in_defaults_to_file_manager_then_first_installed_app() {
        let prefs: OpenInPrefs = serde_json::from_str(r#"{"open_in_app":"uninstalled"}"#).unwrap();
        let apps = open_in_test_apps();
        assert_eq!(
            prefs.preferred_app(None, &apps).unwrap().id,
            DEFAULT_OPEN_IN_FILE_MANAGER
        );
        assert_eq!(prefs.preferred_app(None, &apps[..1]).unwrap().id, "vscode");
        assert!(prefs.preferred_app(None, &[]).is_none());
        assert!(OpenInPrefs::default().preferred_app(None, &[]).is_none());
    }

    /// End-to-end smoke test for the Windows icon path: the file manager is
    /// always installed, and its executable must decode to a real PNG.
    #[cfg(windows)]
    #[test]
    fn windows_extracts_a_png_icon_for_explorer() {
        let explorer = std::env::var("WINDIR")
            .map(PathBuf::from)
            .expect("WINDIR is set on Windows")
            .join("explorer.exe");
        let png = windows_open_in::extract_icon_png(&explorer).expect("explorer has an icon");
        assert_eq!(&png[..4], b"\x89PNG");
        assert!(png.len() > 64);
    }

    /// Detection always offers File Explorer on Windows — it ships with the OS.
    #[cfg(windows)]
    #[test]
    fn windows_always_detects_file_explorer() {
        let apps = detect_open_in_apps();
        let explorer = apps
            .iter()
            .find(|app| app.id == "explorer")
            .expect("File Explorer is always present");
        assert!(!explorer.target.is_empty());
        assert!(Path::new(&explorer.target).is_file());
    }

    /// A `%VAR%` path with an unknown variable cannot resolve, and one with a
    /// present variable resolves to that variable's value.
    #[cfg(windows)]
    #[test]
    fn windows_expands_environment_paths() {
        assert!(windows_open_in::expand_env("%ORBIT_DEFINITELY_UNSET_VAR%\\x").is_none());
        let windir = std::env::var("WINDIR").unwrap();
        assert_eq!(
            windows_open_in::expand_env("%WINDIR%\\explorer.exe").unwrap(),
            PathBuf::from(windir).join("explorer.exe")
        );
    }

    #[test]
    fn open_in_persistence_creates_and_replaces_preferences() {
        let dir = std::env::temp_dir().join(format!(
            "orbit-open-in-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let path = dir.join("open-in.json");
        let mut prefs = OpenInPrefs::load_from(&path).unwrap();
        assert!(prefs.workspaces.is_empty());
        prefs.remember(Path::new("/project"), "rider");
        prefs.persist_to(&path).unwrap();
        prefs.remember(Path::new("/project"), "vscode");
        prefs.persist_to(&path).unwrap();
        let reloaded = OpenInPrefs::load_from(&path).unwrap();
        assert_eq!(
            reloaded.workspaces.get(Path::new("/project")).unwrap(),
            "vscode"
        );
        std::fs::write(&path, "not JSON").unwrap();
        assert!(OpenInPrefs::load_from(&path).is_err());
        assert!(prefs.persist_to(&path.join("invalid-child")).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn only_http_urls_are_opened() {
        assert!(is_safe_browser_url("https://claude.ai/oauth"));
        assert!(is_safe_browser_url("http://127.0.0.1:1455/callback"));
        assert!(!is_safe_browser_url("file:///etc/passwd"));
        assert!(!is_safe_browser_url("javascript:alert(1)"));
        assert!(!is_safe_browser_url("  "));
    }

    /// The Windows label distinguishes 10 from 11 off the build number, since
    /// both report 10.0 as their version.
    #[test]
    #[cfg(any(windows, test))]
    fn windows_label_follows_the_build_number() {
        let eleven = parse_windows_version("Microsoft Windows [Version 10.0.26100.9168]");
        assert_eq!(
            eleven.map(|(label, _)| label).as_deref(),
            Some("Windows 11 (build 26100)")
        );
        let ten = parse_windows_version("Microsoft Windows [Version 10.0.17763.1]");
        assert_eq!(
            ten.map(|(label, _)| label).as_deref(),
            Some("Windows 10 (build 17763)")
        );
        assert!(parse_windows_version("not a version").is_none());
    }

    #[test]
    #[cfg(any(target_os = "macos", test))]
    fn macos_label_keeps_major_and_minor() {
        let parsed = parse_macos_version("15.2.1\n");
        assert_eq!(
            parsed.map(|(label, _)| label).as_deref(),
            Some("macOS 15.2")
        );
        assert!(parse_macos_version("Sequoia").is_none());
    }

    #[test]
    #[cfg(any(all(unix, not(target_os = "macos")), test))]
    fn os_release_prefers_pretty_name() {
        let contents =
            "NAME=\"Ubuntu\"\nVERSION_ID=\"24.04\"\nPRETTY_NAME=\"Ubuntu 24.04.1 LTS\"\n";
        assert_eq!(
            parse_os_release(contents).as_deref(),
            Some("Ubuntu 24.04.1 LTS")
        );
        assert!(parse_os_release("ID=alpine\n").is_none());
    }

    /// The floors are what the bundles declare, so a host below one is called
    /// out rather than left looking supported.
    #[cfg(target_os = "macos")]
    #[test]
    fn macos_below_the_floor_is_unsupported() {
        let old = OsVersion {
            major: 12,
            minor: 7,
            build: 0,
        };
        assert!(unsupported_reason(old).is_some());
        let floor = OsVersion {
            major: 13,
            minor: 0,
            build: 0,
        };
        assert!(unsupported_reason(floor).is_none());
    }

    #[cfg(windows)]
    #[test]
    fn windows_below_the_floor_is_unsupported() {
        let old = OsVersion {
            major: 10,
            minor: 0,
            build: 17134,
        };
        assert!(unsupported_reason(old).is_some());
        let floor = OsVersion {
            major: 10,
            minor: 0,
            build: 17763,
        };
        assert!(unsupported_reason(floor).is_none());
    }

    /// A 32-bit screenshot is a DIB: a BMP with the 14-byte file header cut
    /// off. Putting that header back must produce a PNG of the same size.
    #[test]
    fn dib_screenshot_bytes_become_a_png() {
        let mut pixels = image::RgbaImage::new(2, 2);
        pixels.put_pixel(0, 0, image::Rgba([10, 20, 30, 255]));
        pixels.put_pixel(1, 1, image::Rgba([40, 50, 60, 255]));
        let mut bmp = Vec::new();
        image::DynamicImage::ImageRgba8(pixels)
            .write_to(&mut std::io::Cursor::new(&mut bmp), image::ImageFormat::Bmp)
            .expect("encode a bmp");
        assert!(bmp.starts_with(b"BM"));
        assert!(bmp.len() > 14);
        let png = dib_to_png(&bmp[14..]).expect("a dib decodes");
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        // Clipboard `GlobalSize` rounds past the bitmap. The extra bytes must
        // not make the DIB undecodable.
        let mut padded = bmp[14..].to_vec();
        padded.extend_from_slice(&[0u8; 64]);
        assert!(dib_to_png(&padded).is_some());
        let decoded = image::load_from_memory(&png).expect("png decodes");
        assert_eq!((decoded.width(), decoded.height()), (2, 2));
        let sample = decoded.to_rgba8().get_pixel(0, 0).0;
        assert_eq!(&sample[..3], &[10, 20, 30]);
    }

    /// macOS screenshots land on the pasteboard as TIFF. The same re-encode
    /// the paste path uses must turn those bytes into a PNG.
    #[test]
    fn tiff_screenshot_bytes_become_a_png() {
        let mut pixels = image::RgbImage::new(2, 2);
        pixels.put_pixel(0, 0, image::Rgb([7, 8, 9]));
        pixels.put_pixel(1, 0, image::Rgb([1, 2, 3]));
        let mut tiff = Vec::new();
        image::DynamicImage::ImageRgb8(pixels)
            .write_to(
                &mut std::io::Cursor::new(&mut tiff),
                image::ImageFormat::Tiff,
            )
            .expect("encode a tiff");
        let png = raster_to_png(&tiff).expect("a tiff decodes");
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        let decoded = image::load_from_memory(&png).expect("png decodes");
        assert_eq!((decoded.width(), decoded.height()), (2, 2));
        assert_eq!(&decoded.to_rgb8().get_pixel(0, 0).0, &[7, 8, 9]);
    }

    /// An already-encoded PNG is not decoded and written again. Clipboard
    /// allocations are larger than the file, so bytes after `IEND` are dropped.
    #[test]
    fn png_clipboard_bytes_pass_through() {
        let image = image::RgbaImage::from_pixel(1, 1, image::Rgba([1, 2, 3, 255]));
        let mut png = Vec::new();
        image::DynamicImage::ImageRgba8(image)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        assert_eq!(raster_to_png(&png).unwrap(), png);
        let mut padded = png.clone();
        padded.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(raster_to_png(&padded).unwrap(), png);
    }

    /// The probe answers with a real label on the machine running the tests.
    #[test]
    fn host_label_is_never_empty() {
        let host = host();
        assert!(!host.label.trim().is_empty());
        assert!(!host.arch.trim().is_empty());
    }
}
