//! Shared INI location for standalone WDX and the combined viewer/content plugin.

use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::System::LibraryLoader::{
    GetModuleFileNameW, GetModuleHandleExW, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
    GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
};
use windows::Win32::System::WindowsProgramming::GetPrivateProfileStringW;

static TC_INI_DIR: Mutex<Option<PathBuf>> = Mutex::new(None);

/// Called by either ContentSetDefaultParams or ListSetDefaultParams.
pub fn set_tc_ini_path(ini: &Path) {
    if let Some(dir) = ini.parent() {
        *TC_INI_DIR.lock().unwrap_or_else(|e| e.into_inner()) = Some(dir.to_path_buf());
    }
}

pub fn tc_ini_dir() -> Option<PathBuf> {
    TC_INI_DIR.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Resolve this code's DLL, even when loaded only as a WDX without DllMain state.
pub fn dll_path() -> Option<PathBuf> {
    static PATH: OnceLock<Option<PathBuf>> = OnceLock::new();
    PATH.get_or_init(|| {
        let mut module = HMODULE::default();
        unsafe {
            GetModuleHandleExW(
                GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS
                    | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                PCWSTR(dll_path as *const () as *const u16),
                &mut module,
            )
            .ok()?;
        }
        let mut buf = [0u16; 32768];
        let len = unsafe { GetModuleFileNameW(Some(module), &mut buf) } as usize;
        (len > 0 && len < buf.len())
            .then(|| PathBuf::from(std::ffi::OsString::from_wide(&buf[..len])))
    })
    .clone()
}

/// Default INI next to the DLL when writable (or already present); otherwise use an existing
/// INI in TC's plugin INI directory, or fall back there if the DLL folder is read-only.
pub fn ini_path() -> PathBuf {
    let portable = dll_path().map(|p| p.with_file_name("mediares.ini"));
    let tc_ini = tc_ini_dir().map(|d| d.join("mediares.ini"));
    resolve_ini_path(portable, tc_ini, dll_dir_is_writable)
}

fn dll_dir_is_writable(dir: &Path) -> bool {
    static WRITABLE: OnceLock<bool> = OnceLock::new();
    *WRITABLE.get_or_init(|| dir_is_writable(dir))
}

fn dir_is_writable(dir: &Path) -> bool {
    let probe = dir.join(format!(".mediares_probe_{}", std::process::id()));
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
    {
        Ok(_) => {
            let _ = std::fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

fn resolve_ini_path(
    portable: Option<PathBuf>,
    tc_ini: Option<PathBuf>,
    is_writable: impl FnOnce(&Path) -> bool,
) -> PathBuf {
    if let Some(p) = portable.as_ref().filter(|p| p.exists()) {
        return p.clone();
    }
    if let Some(t) = tc_ini.as_ref().filter(|t| t.exists()) {
        return t.clone();
    }
    if let Some(p) = portable.as_ref() {
        if tc_ini.is_none() || p.parent().is_some_and(is_writable) {
            return p.clone();
        }
    }
    tc_ini
        .or(portable)
        .unwrap_or_else(|| PathBuf::from("mediares.ini"))
}

/// Directory for persistent local data (SQLite caches, shader cache, wallpaper).
/// Overridden by `[Settings] DataLocation` in `mediares.ini`; defaults to `%LOCALAPPDATA%\mediares`.
pub fn data_dir() -> Option<PathBuf> {
    data_dir_from(&ini_path())
}

fn data_dir_from(ini: &Path) -> Option<PathBuf> {
    if let Some(dir) = read_path_setting(ini, w!("DataLocation")) {
        return Some(dir);
    }
    std::env::var_os("LOCALAPPDATA").map(|dir| PathBuf::from(dir).join("mediares"))
}

/// Directory for temporary clipboard exports.
/// Overridden by `[Settings] TempLocation` in `mediares.ini`; defaults to `%TEMP%\Mediares`.
pub fn temp_dir() -> PathBuf {
    temp_dir_from(&ini_path())
}

fn temp_dir_from(ini: &Path) -> PathBuf {
    if let Some(dir) = read_path_setting(ini, w!("TempLocation")) {
        let has_mediares = dir
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case("Mediares"));
        return if has_mediares {
            dir
        } else {
            dir.join("Mediares")
        };
    }
    std::env::temp_dir().join("Mediares")
}

fn expand_env_vars(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        if let Some(end) = after.find('%') {
            let name = &after[..end];
            if !name.is_empty() {
                if let Some(val) = std::env::var_os(name) {
                    out.push_str(&val.to_string_lossy());
                    rest = &after[end + 1..];
                    continue;
                }
            }
            out.push('%');
            out.push_str(name);
            out.push('%');
            rest = &after[end + 1..];
        } else {
            out.push('%');
            rest = after;
            break;
        }
    }
    out.push_str(rest);
    out
}

fn read_path_setting(ini: &Path, key: PCWSTR) -> Option<PathBuf> {
    let mut buf = [0u16; 4096];
    let len = unsafe {
        GetPrivateProfileStringW(
            w!("Settings"),
            key,
            w!(""),
            Some(&mut buf),
            &HSTRING::from(ini.as_os_str()),
        )
    };
    let raw = String::from_utf16_lossy(&buf[..len as usize]);
    let trimmed = raw.trim().trim_matches('"').trim();
    if trimmed.is_empty() {
        return None;
    }
    let expanded = expand_env_vars(trimmed);
    let expanded = expanded.trim();
    if expanded.is_empty() {
        return None;
    }
    let path = PathBuf::from(expanded);
    if path.is_relative() {
        if let Some(base) = ini.parent().filter(|p| !p.as_os_str().is_empty()) {
            return Some(base.join(path));
        }
    }
    Some(path)
}

#[cfg(target_pointer_width = "32")]
const MAX_PREFETCH_THREADS: usize = 4;
#[cfg(not(target_pointer_width = "32"))]
const MAX_PREFETCH_THREADS: usize = 16;

pub(crate) fn default_prefetch_threads() -> usize {
    let available = std::thread::available_parallelism().map_or(1, usize::from);
    available.saturating_sub(1).min(MAX_PREFETCH_THREADS)
}

pub(crate) fn prefetch_threads() -> usize {
    read_prefetch_override(&ini_path()).unwrap_or_else(default_prefetch_threads)
}

pub(crate) fn fixed_prefetch_threads() -> Option<usize> {
    read_prefetch_override(&ini_path())
}

pub(crate) fn prefetch_remote() -> bool {
    read_bool_setting(&ini_path(), w!("PrefetchRemote"), false)
}

pub(crate) fn prefetch_removable() -> bool {
    read_bool_setting(&ini_path(), w!("PrefetchRemovable"), true)
}

fn read_bool_setting(path: &Path, key: PCWSTR, default: bool) -> bool {
    let mut buf = [0u16; 16];
    let len = unsafe {
        GetPrivateProfileStringW(
            w!("Settings"),
            key,
            w!(""),
            Some(&mut buf),
            &HSTRING::from(path.as_os_str()),
        )
    };
    match String::from_utf16_lossy(&buf[..len as usize]).trim() {
        "1" => true,
        "0" => false,
        _ => default,
    }
}

#[cfg(test)]
fn read_prefetch_threads(path: &Path) -> usize {
    read_prefetch_override(path).unwrap_or_else(default_prefetch_threads)
}

fn read_prefetch_override(path: &Path) -> Option<usize> {
    let mut buf = [0u16; 32];
    let len = unsafe {
        GetPrivateProfileStringW(
            w!("Settings"),
            w!("PrefetchThreads"),
            w!(""),
            Some(&mut buf),
            &HSTRING::from(path.as_os_str()),
        )
    };
    String::from_utf16_lossy(&buf[..len as usize])
        .trim()
        .parse::<usize>()
        .ok()
        .map(|n| n.min(MAX_PREFETCH_THREADS))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefetch_setting_accepts_zero_and_defaults_on_invalid_values() {
        let dir =
            std::env::temp_dir().join(format!("mediares_prefetch_ini_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let default = default_prefetch_threads();
        for (i, (value, expected)) in [
            ("", default),
            ("PrefetchThreads=0", 0),
            ("PrefetchThreads=7", 7.min(MAX_PREFETCH_THREADS)),
            ("PrefetchThreads=99", MAX_PREFETCH_THREADS),
            ("PrefetchThreads=-1", default),
            ("PrefetchThreads=bad", default),
        ]
        .into_iter()
        .enumerate()
        {
            let path = dir.join(format!("{i}.ini"));
            std::fs::write(&path, format!("[Settings]\r\n{value}\r\n")).unwrap();
            assert_eq!(read_prefetch_threads(&path), expected, "{value}");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn prefetch_drive_flags_default_and_parse_zero_one() {
        let dir =
            std::env::temp_dir().join(format!("mediares_prefetch_flags_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (i, (body, exp_remote, exp_removable)) in [
            ("", false, true),
            ("PrefetchRemote=1\r\nPrefetchRemovable=0", true, false),
            ("PrefetchRemote=0\r\nPrefetchRemovable=1", false, true),
            ("PrefetchRemote=yes\r\nPrefetchRemovable=bad", false, true),
        ]
        .into_iter()
        .enumerate()
        {
            let path = dir.join(format!("{i}.ini"));
            std::fs::write(&path, format!("[Settings]\r\n{body}\r\n")).unwrap();
            assert_eq!(
                read_bool_setting(&path, w!("PrefetchRemote"), false),
                exp_remote,
                "{body}"
            );
            assert_eq!(
                read_bool_setting(&path, w!("PrefetchRemovable"), true),
                exp_removable,
                "{body}"
            );
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn resolve_ini_path_prefers_existing_then_writable_dll_dir() {
        let dir = std::env::temp_dir().join(format!("mediares_ini_res_{}", std::process::id()));
        let dll_dir = dir.join("plugin");
        let tc_dir = dir.join("tc");
        std::fs::create_dir_all(&dll_dir).unwrap();
        std::fs::create_dir_all(&tc_dir).unwrap();

        let portable = dll_dir.join("mediares.ini");
        let tc_ini = tc_dir.join("mediares.ini");

        // Neither exists, DLL dir writable -> portable wins by default.
        assert_eq!(
            resolve_ini_path(Some(portable.clone()), Some(tc_ini.clone()), |_| true),
            portable
        );

        // Neither exists, DLL dir read-only -> falls back to TC dir.
        assert_eq!(
            resolve_ini_path(Some(portable.clone()), Some(tc_ini.clone()), |_| false),
            tc_ini
        );

        // Existing TC INI is preserved even when DLL dir is writable.
        std::fs::write(&tc_ini, b"[Settings]\r\n").unwrap();
        assert_eq!(
            resolve_ini_path(Some(portable.clone()), Some(tc_ini.clone()), |_| true),
            tc_ini
        );

        // Existing portable INI takes priority over existing TC INI.
        std::fs::write(&portable, b"[Settings]\r\n").unwrap();
        assert_eq!(
            resolve_ini_path(Some(portable.clone()), Some(tc_ini.clone()), |_| false),
            portable
        );

        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn data_and_temp_locations_expand_env_and_relative_paths() {
        let dir = std::env::temp_dir().join(format!("mediares_loc_ini_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let ini = dir.join("mediares.ini");

        // Relative paths resolve against INI directory.
        std::fs::write(
            &ini,
            "[Settings]\r\nDataLocation=Data\\Cache\r\nTempLocation=Temp\r\n",
        )
        .unwrap();
        assert_eq!(data_dir_from(&ini), Some(dir.join("Data\\Cache")));
        assert_eq!(temp_dir_from(&ini), dir.join("Temp").join("Mediares"));

        // TempLocation ending with Mediares does not double the folder name.
        std::fs::write(&ini, "[Settings]\r\nTempLocation=Custom\\Mediares\\\r\n").unwrap();
        assert_eq!(temp_dir_from(&ini), dir.join("Custom\\Mediares\\"));

        // Environment variables expand (case-insensitively on Windows).
        let sys_temp = std::env::var("TEMP").unwrap();
        std::fs::write(
            &ini,
            "[Settings]\r\nDataLocation=%temp%\\MRData\r\nTempLocation=%UNKNOWN_VAR_XYZ%\\MRTemp\r\n",
        )
        .unwrap();
        assert_eq!(
            data_dir_from(&ini),
            Some(PathBuf::from(format!("{sys_temp}\\MRData")))
        );
        assert_eq!(
            temp_dir_from(&ini),
            dir.join("%UNKNOWN_VAR_XYZ%\\MRTemp").join("Mediares")
        );

        std::fs::remove_dir_all(dir).unwrap();
    }
}
