//! Windows side of installing: folders, shortcuts, the Installed apps entry, uninstalling.

use std::path::{Path, PathBuf};

use winreg::enums::{HKEY_CURRENT_USER, KEY_READ};
use winreg::RegKey;

use crate::payload::Payload;
use crate::{APP, APP_EXE, VERSION};

const UNINSTALL_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\TSEVA";

pub fn default_dir() -> PathBuf {
    // An earlier install wins, so updating keeps the same place.
    if let Ok(k) = RegKey::predef(HKEY_CURRENT_USER).open_subkey_with_flags(UNINSTALL_KEY, KEY_READ) {
        if let Ok(p) = k.get_value::<String, _>("InstallLocation") {
            if !p.is_empty() {
                return PathBuf::from(p);
            }
        }
    }
    dirs::data_local_dir().unwrap_or_else(|| PathBuf::from(r"C:\")).join("Programs").join(APP)
}

fn start_menu_link() -> Option<PathBuf> {
    Some(dirs::data_dir()?.join(r"Microsoft\Windows\Start Menu\Programs").join(format!("{APP}.lnk")))
}

fn desktop_link() -> Option<PathBuf> {
    Some(dirs::desktop_dir()?.join(format!("{APP}.lnk")))
}

/// Whether the app in `dir` is running (Windows keeps a running exe locked against writes).
fn in_use(dir: &Path) -> bool {
    let exe = dir.join(APP_EXE);
    exe.is_file() && std::fs::OpenOptions::new().write(true).open(&exe).is_err()
}

fn folder_size(dir: &Path) -> u64 {
    std::fs::read_dir(dir).map_or(0, |rd| {
        rd.flatten().map(|e| {
            let p = e.path();
            if p.is_dir() { folder_size(&p) } else { e.metadata().map_or(0, |m| m.len()) }
        }).sum()
    })
}

pub fn install(payload: &Payload, dir: &Path, desktop: bool, magnets: bool, progress: &dyn Fn(u64)) -> Result<(), String> {
    if in_use(dir) {
        return Err(format!("{APP} is open. Close it, then click Try Again."));
    }
    std::fs::create_dir_all(dir).map_err(|e| format!("Could not create {}: {e}", dir.display()))?;
    payload.extract(dir, progress).map_err(|e| format!("Could not copy the files: {e}"))?;
    // The extensions chosen here; TSEVA reads this unless a newer choice was made in the app.
    std::fs::write(dir.join("extensions.txt"), format!("magnets={}\n", if magnets { "on" } else { "off" }))
        .map_err(|e| format!("Could not save the extension choice: {e}"))?;
    let uninstaller = dir.join("uninstall.exe");
    payload.write_program(&uninstaller).map_err(|e| format!("Could not write the uninstaller: {e}"))?;
    let exe = dir.join(APP_EXE);
    if let Some(l) = start_menu_link() {
        shortcut(&exe, dir, &l).map_err(|e| format!("Could not add the Start menu shortcut: {e}"))?;
    }
    if desktop {
        if let Some(l) = desktop_link() {
            let _ = shortcut(&exe, dir, &l);
        }
    }
    register(dir, &exe, &uninstaller).map_err(|e| format!("Could not register the app with Windows: {e}"))?;
    Ok(())
}

fn register(dir: &Path, exe: &Path, uninstaller: &Path) -> std::io::Result<()> {
    let (k, _) = RegKey::predef(HKEY_CURRENT_USER).create_subkey(UNINSTALL_KEY)?;
    k.set_value("DisplayName", &APP)?;
    k.set_value("DisplayVersion", &VERSION)?;
    k.set_value("Publisher", &APP)?;
    k.set_value("DisplayIcon", &format!("{},0", exe.display()))?;
    k.set_value("InstallLocation", &dir.display().to_string())?;
    k.set_value("UninstallString", &format!("\"{}\" --uninstall", uninstaller.display()))?;
    k.set_value("QuietUninstallString", &format!("\"{}\" --uninstall --quiet", uninstaller.display()))?;
    k.set_value("NoModify", &1u32)?;
    k.set_value("NoRepair", &1u32)?;
    k.set_value("EstimatedSize", &((folder_size(dir) / 1024) as u32))?;
    Ok(())
}

fn shortcut(target: &Path, workdir: &Path, link: &Path) -> windows::core::Result<()> {
    use windows::core::{Interface, HSTRING};
    use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, IPersistFile, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED};
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let l: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        l.SetPath(&HSTRING::from(target.as_os_str()))?;
        l.SetWorkingDirectory(&HSTRING::from(workdir.as_os_str()))?;
        l.SetIconLocation(&HSTRING::from(target.as_os_str()), 0)?;
        l.SetDescription(&HSTRING::from(crate::TAGLINE))?;
        let file: IPersistFile = l.cast()?;
        file.Save(&HSTRING::from(link.as_os_str()), true)?;
    }
    Ok(())
}

fn message(text: &str, ask: bool) -> bool {
    use windows::core::HSTRING;
    use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, IDYES, MB_ICONINFORMATION, MB_ICONQUESTION, MB_OK, MB_YESNO};
    let style = if ask { MB_YESNO | MB_ICONQUESTION } else { MB_OK | MB_ICONINFORMATION };
    unsafe { MessageBoxW(None, &HSTRING::from(text), &HSTRING::from(format!("{APP} Setup")), style) == IDYES }
}

pub fn uninstall(quiet: bool) {
    let dir = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey_with_flags(UNINSTALL_KEY, KEY_READ)
        .and_then(|k| k.get_value::<String, _>("InstallLocation"))
        .map(PathBuf::from)
        .ok()
        .or_else(|| std::env::current_exe().ok()?.parent().map(Path::to_path_buf));
    let Some(dir) = dir else { return };
    if !quiet && !message(&format!("Remove {APP} from this PC?\n\nYour catalogs, photos and settings are not touched."), true) {
        return;
    }
    if in_use(&dir) {
        if !quiet {
            message(&format!("{APP} is open. Close it and run the uninstaller again."), false);
        }
        return;
    }
    for l in [start_menu_link(), desktop_link()].into_iter().flatten() {
        let _ = std::fs::remove_file(l);
    }
    let _ = RegKey::predef(HKEY_CURRENT_USER).delete_subkey_all(UNINSTALL_KEY);
    // Everything but this running uninstaller, which a short-lived cmd removes after we exit.
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for e in rd.flatten() {
            let p = e.path();
            if p.file_name().is_some_and(|n| n.eq_ignore_ascii_case("uninstall.exe")) {
                continue;
            }
            let _ = if p.is_dir() { std::fs::remove_dir_all(&p) } else { std::fs::remove_file(&p) };
        }
    }
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let _ = std::process::Command::new("cmd")
            .raw_arg(format!("/c ping 127.0.0.1 -n 3 >nul & rmdir /s /q \"{}\"", dir.display()))
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
    }
    if !quiet {
        message(&format!("{APP} was removed."), false);
    }
}
