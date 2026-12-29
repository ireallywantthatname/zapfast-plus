//! Keeps the installed launcher in step with the icon selected in GB settings.

use std::io;

use crate::gb::AppIconStyle;
use crate::paths::AppDirs;

fn rendered_icon_filename(style: AppIconStyle, bytes: &[u8], extension: &str) -> String {
    use sha2::{Digest, Sha256};

    let name = match style {
        AppIconStyle::ZapFastPlus => "zapfast-plus",
        AppIconStyle::WhatsAppDesktop => "whatsapp-desktop",
        AppIconStyle::WhatsAppPlus => "whatsapp-plus",
    };
    let digest = Sha256::digest(bytes);
    format!(
        "{name}-{:02x}{:02x}{:02x}{:02x}.{extension}",
        digest[0], digest[1], digest[2], digest[3]
    )
}

/// Run shell work off the interface thread. New selections supersede queued ones.
pub fn sync_launcher_async(style: AppIconStyle, dirs: &AppDirs) {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU64, Ordering};

    static GENERATION: AtomicU64 = AtomicU64::new(0);
    static RUNNING: Mutex<()> = Mutex::new(());
    let generation = GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
    let dirs = dirs.clone();
    let _ = std::thread::Builder::new()
        .name("app-icon".into())
        .spawn(move || {
            let Ok(_guard) = RUNNING.lock() else { return };
            if GENERATION.load(Ordering::SeqCst) != generation {
                return;
            }
            if let Err(error) = sync_launcher(style, &dirs) {
                log::warn!("could not update the installed launcher icon: {error}");
            }
        });
}

pub fn sync_launcher(style: AppIconStyle, dirs: &AppDirs) -> io::Result<()> {
    #[cfg(windows)]
    return windows::sync(style, dirs);
    #[cfg(target_os = "linux")]
    return linux::sync(style, dirs);
    #[cfg(target_os = "macos")]
    return macos::sync(style, dirs);
}

/// Windows keeps distinct small (title bar) and large (taskbar) HWND icons.
#[cfg(windows)]
pub fn set_window_icon(frame: &eframe::Frame, style: AppIconStyle) {
    windows::set_window_icon(frame, style);
}

#[cfg(target_os = "macos")]
mod macos {
    use std::io;
    use std::path::PathBuf;

    use objc2::AnyThread;
    use objc2_app_kit::{NSImage, NSWorkspace, NSWorkspaceIconCreationOptions};
    use objc2_foundation::{NSData, NSString};

    use super::{AppDirs, AppIconStyle};

    fn bundle() -> io::Result<Option<PathBuf>> {
        let exe = std::env::current_exe()?;
        let Some(macos) = exe.parent() else {
            return Ok(None);
        };
        let Some(contents) = macos.parent() else {
            return Ok(None);
        };
        let Some(app) = contents.parent() else {
            return Ok(None);
        };
        if macos.file_name().is_some_and(|name| name == "MacOS")
            && contents.file_name().is_some_and(|name| name == "Contents")
            && app.extension().is_some_and(|extension| extension == "app")
        {
            Ok(Some(app.to_path_buf()))
        } else {
            Ok(None)
        }
    }

    pub(super) fn sync(style: AppIconStyle, dirs: &AppDirs) -> io::Result<()> {
        let Some(app) = bundle()? else { return Ok(()) };
        let mark = dirs.state.join("app-icons").join("macos-bundle");
        let own_icon =
            std::fs::read_to_string(&mark).is_ok_and(|saved| saved == app.to_string_lossy());
        if style == AppIconStyle::ZapFastPlus && !own_icon {
            return Ok(());
        }
        let data = NSData::with_bytes(crate::util::app_icon_png(style));
        let image = if style == AppIconStyle::ZapFastPlus {
            None
        } else {
            Some(
                NSImage::initWithData(NSImage::alloc(), &data)
                    .ok_or_else(|| io::Error::other("AppKit could not decode the selected icon"))?,
            )
        };
        let path = NSString::from_str(&app.to_string_lossy());
        if !NSWorkspace::sharedWorkspace().setIcon_forFile_options(
            image.as_deref(),
            &path,
            NSWorkspaceIconCreationOptions(0),
        ) {
            return Err(io::Error::other(
                "macOS could not change the app bundle icon",
            ));
        }
        if style == AppIconStyle::ZapFastPlus {
            let _ = std::fs::remove_file(&mark);
        } else {
            std::fs::create_dir_all(mark.parent().unwrap())?;
            std::fs::write(&mark, app.to_string_lossy().as_bytes())?;
        }
        Ok(())
    }
}

#[cfg(windows)]
mod windows {
    use std::ffi::OsStr;
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;

    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
        CoTaskMemFree, CoUninitialize, IPersistFile, STGM_READ,
    };
    use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
    use windows::Win32::UI::Shell::{
        FOLDERID_Desktop, FOLDERID_Programs, FOLDERID_RoamingAppData, IShellLinkW,
        KNOWN_FOLDER_FLAG, SHCNE_ASSOCCHANGED, SHCNE_UPDATEITEM, SHCNF_IDLIST, SHCNF_PATHW,
        SHChangeNotify, SHGetKnownFolderPath, ShellLink,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateIconFromResourceEx, DestroyIcon, ICON_BIG, ICON_SMALL, LR_DEFAULTCOLOR, SM_CXICON,
        SM_CXSMICON, SendMessageW, WM_GETICON, WM_SETICON,
    };
    use windows::core::{Interface, PCWSTR};

    use super::{AppDirs, AppIconStyle};

    static WINDOW_ICONS: Mutex<Option<(usize, AppIconStyle, Vec<usize>)>> = Mutex::new(None);

    pub(super) fn set_window_icon(frame: &eframe::Frame, style: AppIconStyle) {
        let Ok(handle) = frame.window_handle() else {
            return;
        };
        let RawWindowHandle::Win32(handle) = handle.as_raw() else {
            return;
        };
        let key = handle.hwnd.get() as usize;
        let mut applied = WINDOW_ICONS
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let window = HWND(key as *mut _);
        if applied
            .as_ref()
            .is_some_and(|(previous_window, old_style, icons)| {
                *previous_window == key
                    && *old_style == style
                    && icons.first().is_some_and(|icon| unsafe {
                        SendMessageW(window, WM_GETICON, Some(WPARAM(ICON_BIG as usize)), None).0
                            as usize
                            == *icon
                    })
            })
        {
            return;
        }
        let Ok(file) = ico(style) else { return };
        let mut icons = Vec::new();
        // SAFETY: the handle is this process's live window. WM_SETICON keeps
        // using each HICON until it is replaced, so destroy old ones afterward.
        unsafe {
            let dpi = GetDpiForWindow(window);
            for (kind, metric) in [(ICON_BIG, SM_CXICON), (ICON_SMALL, SM_CXSMICON)] {
                let size = GetSystemMetricsForDpi(metric, dpi).max(16);
                match CreateIconFromResourceEx(
                    &file[22..],
                    true,
                    0x0003_0000,
                    size,
                    size,
                    LR_DEFAULTCOLOR,
                ) {
                    Ok(icon) => icons.push((kind, icon.0 as usize)),
                    Err(error) => {
                        for (_, icon) in icons {
                            let _ = DestroyIcon(windows::Win32::UI::WindowsAndMessaging::HICON(
                                icon as *mut _,
                            ));
                        }
                        log::warn!("could not set the Windows taskbar icon: {error}");
                        return;
                    }
                }
            }
            for (kind, icon) in &icons {
                SendMessageW(
                    window,
                    WM_SETICON,
                    Some(WPARAM(*kind as usize)),
                    Some(LPARAM(*icon as isize)),
                );
            }
            if let Some((_, _, previous)) = applied.replace((
                key,
                style,
                icons.into_iter().map(|(_, icon)| icon).collect(),
            )) {
                for icon in previous {
                    let _ = DestroyIcon(windows::Win32::UI::WindowsAndMessaging::HICON(
                        icon as *mut _,
                    ));
                }
            }
        }
    }

    fn wide(value: &OsStr) -> Vec<u16> {
        value.encode_wide().chain(std::iter::once(0)).collect()
    }

    fn same_path(left: &Path, right: &Path) -> bool {
        let normalized =
            |path: &Path| std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        normalized(left)
            .to_string_lossy()
            .eq_ignore_ascii_case(&normalized(right).to_string_lossy())
    }

    fn folder(id: &windows::core::GUID) -> io::Result<PathBuf> {
        // SAFETY: the shell allocates the returned string; CoTaskMemFree releases it.
        let raw = unsafe { SHGetKnownFolderPath(id, KNOWN_FOLDER_FLAG(0), None) }
            .map_err(io::Error::other)?;
        let value = unsafe { raw.to_string() }.map_err(io::Error::other);
        unsafe { CoTaskMemFree(Some(raw.0.cast())) };
        value.map(PathBuf::from)
    }

    fn ico(style: AppIconStyle) -> io::Result<Vec<u8>> {
        let rgba = crate::util::app_icon_rgba_for(style, 256);
        let image = image::RgbaImage::from_raw(256, 256, rgba)
            .ok_or_else(|| io::Error::other("invalid app icon pixels"))?;
        let mut png = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(image)
            .write_to(&mut png, image::ImageFormat::Png)
            .map_err(io::Error::other)?;
        let png = png.into_inner();
        let len = u32::try_from(png.len()).map_err(io::Error::other)?;
        // Windows Vista and newer accept PNG images inside an ICO container.
        let mut output = Vec::with_capacity(22 + png.len());
        output.extend_from_slice(&[0, 0, 1, 0, 1, 0]); // ICO header, one image
        output.extend_from_slice(&[0, 0, 0, 0]); // 256x256, no palette
        output.extend_from_slice(&1u16.to_le_bytes());
        output.extend_from_slice(&32u16.to_le_bytes());
        output.extend_from_slice(&len.to_le_bytes());
        output.extend_from_slice(&22u32.to_le_bytes());
        output.extend_from_slice(&png);
        Ok(output)
    }

    fn update_shortcut(path: &Path, executable: &Path, icon: &Path) -> io::Result<bool> {
        if !path.is_file() {
            return Ok(false);
        }
        // SAFETY: this function runs in an initialized COM apartment. The
        // shortcut's target is checked before it is changed.
        unsafe {
            let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)
                .map_err(io::Error::other)?;
            let persist: IPersistFile = link.cast().map_err(io::Error::other)?;
            let link_path = wide(path.as_os_str());
            persist
                .Load(PCWSTR(link_path.as_ptr()), STGM_READ)
                .map_err(io::Error::other)?;
            let mut target = [0u16; 32768];
            link.GetPath(&mut target, std::ptr::null_mut(), 0)
                .map_err(io::Error::other)?;
            let end = target
                .iter()
                .position(|&unit| unit == 0)
                .unwrap_or(target.len());
            let target = String::from_utf16_lossy(&target[..end]);
            if !same_path(Path::new(&target), executable) {
                return Ok(false);
            }
            let mut current_icon = [0u16; 32768];
            let mut index = 0;
            link.GetIconLocation(&mut current_icon, &mut index)
                .map_err(io::Error::other)?;
            let end = current_icon
                .iter()
                .position(|&unit| unit == 0)
                .unwrap_or(current_icon.len());
            let shown = if end == 0 {
                executable.to_path_buf()
            } else {
                PathBuf::from(String::from_utf16_lossy(&current_icon[..end]))
            };
            if index == 0 && same_path(&shown, icon) {
                return Ok(false);
            }
            let icon_path = wide(icon.as_os_str());
            link.SetIconLocation(PCWSTR(icon_path.as_ptr()), 0)
                .map_err(io::Error::other)?;
            persist
                .Save(PCWSTR(link_path.as_ptr()), true)
                .map_err(io::Error::other)?;
            SHChangeNotify(
                SHCNE_UPDATEITEM,
                SHCNF_PATHW,
                Some(link_path.as_ptr().cast()),
                None,
            );
        }
        Ok(true)
    }

    pub(super) fn sync(style: AppIconStyle, dirs: &AppDirs) -> io::Result<()> {
        let executable = std::env::current_exe()?;
        let icon = if style == AppIconStyle::ZapFastPlus {
            executable.clone()
        } else {
            let bytes = ico(style)?;
            let file = dirs
                .state
                .join("app-icons")
                .join(super::rendered_icon_filename(style, &bytes, "ico"));
            std::fs::create_dir_all(file.parent().unwrap())?;
            if std::fs::read(&file).ok().as_deref() != Some(bytes.as_slice()) {
                std::fs::write(&file, bytes)?;
            }
            file
        };

        // The MSI and legacy Inno installer create these shortcuts. A pinned
        // taskbar copy may hold its own icon location, so update it too.
        let mut candidates = vec![
            folder(&FOLDERID_Programs)?.join("ZapFast.lnk"),
            folder(&FOLDERID_Desktop)?.join("ZapFast.lnk"),
        ];
        let pinned = folder(&FOLDERID_RoamingAppData)?
            .join("Microsoft/Internet Explorer/Quick Launch/User Pinned/TaskBar");
        if pinned.is_dir() {
            for item in std::fs::read_dir(pinned)? {
                let path = item?.path();
                if path
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("lnk"))
                {
                    candidates.push(path);
                }
            }
        }

        // An existing COM apartment may have a different threading model.
        let initialized = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        if initialized.is_err() && initialized != windows::Win32::Foundation::RPC_E_CHANGED_MODE {
            return Err(io::Error::other(format!(
                "COM initialization failed: {initialized:?}"
            )));
        }
        let mut changed = false;
        let result: io::Result<()> = candidates.iter().try_for_each(|path| {
            changed |= update_shortcut(path, &executable, &icon)?;
            Ok(())
        });
        if changed {
            unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
        }
        if initialized.is_ok() {
            unsafe { CoUninitialize() };
        }
        result
    }

    #[cfg(test)]
    #[test]
    fn alternate_icon_is_a_png_backed_ico() {
        let bytes = ico(AppIconStyle::WhatsAppPlus).unwrap();
        assert_eq!(&bytes[..6], &[0, 0, 1, 0, 1, 0]);
        assert_eq!(&bytes[22..30], b"\x89PNG\r\n\x1a\n");
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::io;
    use std::path::{Path, PathBuf};

    use super::{AppDirs, AppIconStyle};

    const MANAGED: &str = "X-ZapFast-Icon-Managed=";
    const ORIGINAL: &str = "X-ZapFast-Icon-Original=";

    fn write_entry(path: &Path, content: &str) -> io::Result<()> {
        let parent = path
            .parent()
            .ok_or_else(|| io::Error::other("invalid desktop entry"))?;
        std::fs::create_dir_all(parent)?;
        let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
        use std::io::Write;
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(temporary.path(), std::fs::Permissions::from_mode(0o644))?;
        temporary.write_all(content.as_bytes())?;
        temporary.persist(path).map_err(|error| error.error)?;
        // A user override also needs to appear in the MIME handler cache.
        let _ = std::process::Command::new("update-desktop-database")
            .arg("-q")
            .arg(parent)
            .status();
        Ok(())
    }

    fn refresh_database(entry: &Path) {
        if let Some(parent) = entry.parent() {
            let _ = std::process::Command::new("update-desktop-database")
                .arg("-q")
                .arg(parent)
                .status();
        }
    }

    fn data_home() -> Option<PathBuf> {
        std::env::var_os("XDG_DATA_HOME")
            .filter(|path| !path.is_empty())
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .or_else(|| {
                std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share"))
            })
    }

    fn installed_entry(name: &str, user: &Path) -> Option<PathBuf> {
        let local = user.join("applications").join(name);
        if local.is_file() {
            return Some(local);
        }
        let roots = std::env::var_os("XDG_DATA_DIRS")
            .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
        std::env::split_paths(&roots)
            .map(|root| root.join("applications").join(name))
            .find(|path| path.is_file())
    }

    fn appimage_entry(applications: &Path, image: &Path) -> io::Result<Option<PathBuf>> {
        let entries = match std::fs::read_dir(applications) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        for entry in entries {
            let path = entry?.path();
            if path
                .extension()
                .is_none_or(|extension| extension != "desktop")
                || path.is_symlink()
            {
                continue;
            }
            let Ok(content) = std::fs::read_to_string(&path) else {
                continue;
            };
            if content
                .lines()
                .any(|line| line.starts_with("Exec=") && line.contains(&*image.to_string_lossy()))
            {
                return Ok(Some(path));
            }
        }
        Ok(None)
    }

    fn update_entry(source: &str, icon: Option<&Path>, managed: bool) -> io::Result<String> {
        let mut in_main = false;
        let mut original = None;
        for line in source.lines() {
            if line.starts_with('[') {
                in_main = line == "[Desktop Entry]";
            } else if in_main && let Some(value) = line.strip_prefix(ORIGINAL) {
                original = Some(value.to_owned());
            }
        }
        let mut in_main = false;
        let mut changed = false;
        let mut result = Vec::new();
        for line in source.lines() {
            if line.starts_with('[') {
                in_main = line == "[Desktop Entry]";
            }
            if in_main && (line.starts_with(MANAGED) || line.starts_with(ORIGINAL)) {
                continue;
            }
            if in_main && line.starts_with("Icon=") {
                let base = original.as_deref().unwrap_or(&line[5..]);
                if let Some(icon) = icon {
                    result.push(format!("Icon={}", icon.display()));
                    result.push(format!("{ORIGINAL}{base}"));
                    result.push(format!(
                        "{MANAGED}{}",
                        if managed { "true" } else { "false" }
                    ));
                } else {
                    result.push(format!("Icon={base}"));
                }
                changed = true;
            } else {
                result.push(line.to_owned());
            }
        }
        if !changed {
            return Err(io::Error::other("desktop entry has no Icon key"));
        }
        Ok(result.join("\n") + "\n")
    }

    pub(super) fn sync(style: AppIconStyle, dirs: &AppDirs) -> io::Result<()> {
        let Some(data_home) = data_home() else {
            return Ok(());
        };
        // A Flatpak's data home is private to the sandbox. The host launcher
        // is outside it and cannot be modified from here.
        if std::env::var_os("FLATPAK_ID").is_some() {
            return if style == AppIconStyle::ZapFastPlus {
                Ok(())
            } else {
                Err(io::Error::other(
                    "Flatpak cannot change the host launcher icon",
                ))
            };
        }
        let applications = data_home.join("applications");
        let appimage = std::env::var_os("APPIMAGE")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute());
        let user_entry = if let Some(ref image) = appimage {
            appimage_entry(&applications, image)?
        } else {
            Some(applications.join("zapfast.desktop"))
        };
        let Some(user_entry) = user_entry else {
            return Ok(());
        };
        let Some(source_path) = (if appimage.is_some() {
            Some(user_entry.clone())
        } else {
            installed_entry("zapfast.desktop", &data_home)
        }) else {
            return Ok(()); // source build with no launcher installed
        };
        if source_path.is_symlink() {
            return Ok(()); // leave a link into the user's dotfiles alone
        }
        let source = std::fs::read_to_string(&source_path)?;
        if appimage.is_none()
            && !source.lines().any(|line| line == "Name=ZapFast Plus")
            && !source.contains(ORIGINAL)
        {
            return Ok(()); // another program owns this desktop ID
        }
        let user_owned = source_path == user_entry;
        if style == AppIconStyle::ZapFastPlus {
            if !source.contains(ORIGINAL) {
                return Ok(());
            }
            if appimage.is_none() && source.contains(&format!("{MANAGED}true")) {
                std::fs::remove_file(user_entry)?;
                refresh_database(&applications.join("zapfast.desktop"));
            } else {
                write_entry(&user_entry, &update_entry(&source, None, false)?)?;
            }
            return Ok(());
        }
        let bytes = crate::util::app_icon_png(style);
        let icon_path = dirs
            .state
            .join("app-icons")
            .join(super::rendered_icon_filename(style, bytes, "png"));
        std::fs::create_dir_all(icon_path.parent().unwrap())?;
        if std::fs::read(&icon_path).ok().as_deref() != Some(bytes) {
            std::fs::write(&icon_path, bytes)?;
        }
        let updated = update_entry(
            &source,
            Some(&icon_path),
            !user_owned || source.contains(&format!("{MANAGED}true")),
        )?;
        if source != updated {
            write_entry(&user_entry, &updated)?;
        }
        Ok(())
    }

    #[cfg(test)]
    #[test]
    fn desktop_override_keeps_other_groups_and_restores_original_icon() {
        let source =
            "[Desktop Entry]\nName=ZapFast Plus\nIcon=zapfast\n[Desktop Action quit]\nIcon=other\n";
        let selected = update_entry(source, Some(Path::new("/home/me/icon.png")), true).unwrap();
        assert!(selected.contains("Icon=/home/me/icon.png"));
        assert!(selected.contains("X-ZapFast-Icon-Original=zapfast"));
        assert!(selected.contains("[Desktop Action quit]\nIcon=other"));
        assert_eq!(update_entry(&selected, None, false).unwrap(), source);
    }
}
