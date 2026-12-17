//! Registers this DLL as a content plugin (WDX) in TC's `wincmd.ini`.
//!
//! `pluginst.inf` installs the combo build as a Lister plugin only; its content functions are the
//! same file listed in `[ContentPlugins]`. TC reads that list at startup, so a new entry takes
//! effect after a restart.

use std::collections::BTreeSet;
use std::ops::Range;
use std::path::{Path, PathBuf};

use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::System::WindowsProgramming::{
    GetPrivateProfileStringW, WritePrivateProfileStringW,
};

use crate::i18n::tr;

const SECTION: PCWSTR = w!("ContentPlugins");
const LISTER_SECTION: PCWSTR = w!("ListerPlugins");

/// Where our entry would go, and whether it is already there.
pub struct Registration {
    /// The INI holding `[ContentPlugins]` (`wincmd.ini`, or the file its `RedirectSection` names).
    ini: PathBuf,
    dll: PathBuf,
    pub registered: bool,
}

impl Registration {
    /// Looks up `wincmd.ini`; `None` if it can't be found (e.g. not running inside TC).
    pub fn find() -> Option<Self> {
        let ini = section_ini(&wincmd_ini()?, SECTION);
        let dll = crate::config::dll_path()?;
        let registered = read_section(&ini, SECTION).iter().any(|(key, value)| {
            plugin_index(key).is_some() && is_ours(value, &dll, |name| std::env::var(name).ok())
        });
        Some(Self {
            ini,
            dll,
            registered,
        })
    }

    /// Adds our entry under the first free number. Err: what to tell the user to add by hand.
    pub fn register(&mut self) -> Result<(), String> {
        let entries = read_section(&self.ini, SECTION);
        let index = first_free_index(entries.iter().map(|(key, _)| key.as_str()));
        let value = ini_value(&self.dll, std::env::var("COMMANDER_PATH").ok().as_deref());

        let file = HSTRING::from(self.ini.as_os_str());
        // Leftovers of a removed plugin under this number (its cached detect string etc.).
        let stale = format!("{}_", index);
        for (key, _) in entries.iter().filter(|(key, _)| key.starts_with(&stale)) {
            unsafe {
                let _ = WritePrivateProfileStringW(
                    SECTION,
                    &HSTRING::from(key.as_str()),
                    PCWSTR::null(),
                    &file,
                );
            }
        }
        let key = HSTRING::from(index.to_string());
        if unsafe {
            WritePrivateProfileStringW(SECTION, &key, &HSTRING::from(value.as_str()), &file)
        }
        .is_err()
        {
            return Err(format!(
                "{} {}.\n\n{} [ContentPlugins]:\n{}={}",
                tr("Could not write to"),
                self.ini.display(),
                tr("Add it manually to the section"),
                index,
                value
            ));
        }
        self.registered = true;
        Ok(())
    }
}

struct DetectTarget {
    ini: PathBuf,
    section: &'static str,
    index: u32,
    entry: String,
    original: String,
    detect: String,
    replaces_custom_rule: bool,
}

/// Checks and updates our plugin's cached `N_detect=` strings in `wincmd.ini` (or redirected INIs).
pub struct DetectSync {
    targets: Vec<DetectTarget>,
}

impl DetectSync {
    pub fn find() -> Option<Self> {
        crate::init_formats();
        let wincmd = wincmd_ini()?;
        let dll = crate::config::dll_path()?;
        Some(Self::find_in(
            &wincmd,
            &dll,
            crate::wlx_detect_string(),
            mediares_core::wdx_api::wdx_detect_string(),
            |name| std::env::var(name).ok(),
        ))
    }

    fn find_in(
        wincmd: &Path,
        dll: &Path,
        wlx_detect: &str,
        wdx_detect: &str,
        lookup: impl Fn(&str) -> Option<String>,
    ) -> Self {
        let mut targets = Vec::new();
        for (section, name, expected) in [
            (LISTER_SECTION, "ListerPlugins", wlx_detect),
            (SECTION, "ContentPlugins", wdx_detect),
        ] {
            let ini = section_ini_with(wincmd, section, &lookup);
            for (key, entry) in read_section(&ini, section) {
                let Some(index) = plugin_index(&key) else {
                    continue;
                };
                if !is_combo_dll(&entry, dll, &lookup) {
                    continue;
                }
                let original = read_string(&ini, section, &format!("{index}_detect"));
                if name == "ContentPlugins" && original.trim().is_empty() {
                    continue;
                }
                if let Some((detect, replaces_custom_rule)) = detect_update(&original, expected) {
                    targets.push(DetectTarget {
                        ini: ini.clone(),
                        section: name,
                        index,
                        entry,
                        original,
                        detect,
                        replaces_custom_rule,
                    });
                }
            }
        }

        Self { targets }
    }

    pub fn needs_update(&self) -> bool {
        !self.targets.is_empty()
    }

    pub fn replaces_custom_rule(&self) -> bool {
        self.targets
            .iter()
            .any(|target| target.replaces_custom_rule)
    }

    pub fn skip_custom_rules(&mut self) {
        self.targets.retain(|target| !target.replaces_custom_rule);
    }

    pub fn update(self) -> Result<(), String> {
        for target in self.targets {
            let section = HSTRING::from(target.section);
            let key = format!("{}_detect", target.index);
            let section_name = PCWSTR(section.as_ptr());
            if read_string(&target.ini, section_name, &target.index.to_string()) != target.entry
                || read_string(&target.ini, section_name, &key) != target.original
            {
                return Err(tr("Plugin configuration changed. Try again.").to_string());
            }
            let value = format!("\"{}\"", target.detect);
            let file = HSTRING::from(target.ini.as_os_str());
            if unsafe {
                WritePrivateProfileStringW(
                    &section,
                    &HSTRING::from(key),
                    &HSTRING::from(value.as_str()),
                    &file,
                )
            }
            .is_err()
            {
                return Err(format!(
                    "{} {}.\n\n{} [{}]:\n{}_detect={}",
                    tr("Could not write to"),
                    target.ini.display(),
                    tr("Replace it manually in the section"),
                    target.section,
                    target.index,
                    value
                ));
            }
        }
        Ok(())
    }
}

/// TC puts its INI path into its own environment; failing that, it sits next to the plugin INI.
pub fn wincmd_ini() -> Option<PathBuf> {
    if let Some(ini) = std::env::var_os("COMMANDER_INI")
        .map(PathBuf::from)
        .filter(|p| p.is_file())
    {
        return Some(ini);
    }
    crate::config::tc_ini_dir()
        .map(|d| d.join("wincmd.ini"))
        .filter(|p| p.is_file())
}

/// Follows `RedirectSection=` (a shared install may keep a plugin list in another file).
fn section_ini(wincmd: &Path, section: PCWSTR) -> PathBuf {
    section_ini_with(wincmd, section, |name| std::env::var(name).ok())
}

fn section_ini_with(
    wincmd: &Path,
    section: PCWSTR,
    lookup: impl Fn(&str) -> Option<String>,
) -> PathBuf {
    let redirect = read_string(wincmd, section, "RedirectSection");
    let redirect = match redirect.trim() {
        "0" => return wincmd.to_path_buf(),
        "1" => read_string(wincmd, w!("Configuration"), "AlternateUserIni"),
        _ => redirect,
    };
    if redirect.trim().is_empty() {
        return wincmd.to_path_buf();
    }
    let target = PathBuf::from(expand_vars(redirect.trim(), lookup));
    match wincmd.parent() {
        Some(dir) if target.is_relative() => dir.join(target),
        _ => target,
    }
}

fn read_string(ini: &Path, section: PCWSTR, key: &str) -> String {
    let (key, file) = (HSTRING::from(key), HSTRING::from(ini.as_os_str()));
    let mut buf = vec![0u16; 4096];
    loop {
        let len = unsafe { GetPrivateProfileStringW(section, &key, w!(""), Some(&mut buf), &file) }
            as usize;
        if len + 1 < buf.len() || buf.len() >= 1 << 20 {
            return String::from_utf16_lossy(&buf[..len]);
        }
        buf = vec![0u16; buf.len() * 2];
    }
}

/// All `(key, value)` pairs of `section`.
fn read_section(ini: &Path, section: PCWSTR) -> Vec<(String, String)> {
    let file = HSTRING::from(ini.as_os_str());
    // With no key name the API returns all key names, each NUL-terminated; retry until they fit.
    let mut buf = vec![0u16; 8192];
    let len = loop {
        let len = unsafe {
            GetPrivateProfileStringW(section, PCWSTR::null(), w!(""), Some(&mut buf), &file)
        } as usize;
        if len + 2 < buf.len() || buf.len() >= 1 << 20 {
            break len;
        }
        buf = vec![0u16; buf.len() * 4];
    };
    buf[..len]
        .split(|&c| c == 0)
        .filter(|key| !key.is_empty())
        .map(|key| {
            let key = String::from_utf16_lossy(key);
            let value = read_string(ini, section, &key);
            (key, value)
        })
        .collect()
}

/// `N` for a plugin entry `N=path`; other keys (`N_detect`, `RedirectSection`...) are `None`.
fn plugin_index(key: &str) -> Option<u32> {
    key.bytes()
        .all(|b| b.is_ascii_digit())
        .then(|| key.parse().ok())
        .flatten()
}

/// The lowest number without a plugin entry (fills gaps left by hand edits).
fn first_free_index<'a>(keys: impl Iterator<Item = &'a str>) -> u32 {
    let mut used: Vec<u32> = keys.filter_map(plugin_index).collect();
    used.sort_unstable();
    let mut free = 0;
    for n in used {
        if n == free {
            free += 1;
        } else if n > free {
            break;
        }
    }
    free
}

/// Replaces `%NAME%` with `lookup(NAME)`; unknown variables stay as written.
fn expand_vars(s: &str, lookup: impl Fn(&str) -> Option<String>) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        match after.find('%') {
            Some(end) => {
                let name = &after[..end];
                match lookup(name) {
                    Some(value) if !name.is_empty() => out.push_str(&value),
                    _ => out.push_str(&rest[start..start + end + 2]),
                }
                rest = &after[end + 1..];
            }
            None => {
                out.push_str(&rest[start..]);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

fn normalize(path: &str) -> String {
    path.trim()
        .trim_matches('"')
        .replace('/', "\\")
        .to_lowercase()
}

/// Whether the entry `value` points at `dll`. A standalone `mediares.wdx64` counts too: it has the
/// same fields, and a second copy would only duplicate them.
fn is_ours(value: &str, dll: &Path, lookup: impl Fn(&str) -> Option<String>) -> bool {
    let entry = normalize(&expand_vars(value, lookup));
    if entry == normalize(&dll.to_string_lossy()) {
        return true;
    }
    let name = entry.rsplit('\\').next().unwrap_or("");
    let own_name = dll
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    name == own_name
        || matches!(
            name,
            "mediares.wdx64" | "mediares.wdx" | "mediares.wlx64" | "mediares.wlx"
        )
}

/// Whether `value` points at our combo DLL (`mediares.wlx64` / `mediares.wlx`), never standalone WDX.
fn is_combo_dll(value: &str, dll: &Path, lookup: impl Fn(&str) -> Option<String>) -> bool {
    let expanded = expand_vars(value, &lookup);
    let mut entry = PathBuf::from(expanded.trim().trim_matches('"'));
    if entry.is_relative() {
        let Some(root) = lookup("COMMANDER_PATH").filter(|p| Path::new(p).is_absolute()) else {
            return false;
        };
        entry = Path::new(&root).join(entry);
    }
    if !entry.is_absolute() {
        return false;
    }
    let full_path = |path: &Path| {
        let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
        let mut path = normalize(&path.to_string_lossy());
        // TC can store the 32-bit name even when it loads the sibling .wlx64.
        if path.ends_with(".wlx64") {
            path.truncate(path.len() - 2);
        }
        path
    };
    full_path(&entry) == full_path(dll)
}

/// Finds the generated OR-list in a WLX or WDX rule. A parenthesized list may
/// be followed by user filters, which stay outside the replacement range.
fn detect_extensions(detect: &str) -> Option<(Range<usize>, BTreeSet<String>)> {
    const MULTIMEDIA: &str = "MULTIMEDIA";
    let mut list = detect.trim_start();
    let multimedia = list
        .get(..MULTIMEDIA.len())
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(MULTIMEDIA));
    if multimedia {
        list = list[MULTIMEDIA.len()..]
            .trim_start()
            .strip_prefix('&')?
            .trim_start();
    }
    let (start, list) = if let Some(group) = list.strip_prefix('(') {
        (detect.len() - group.len(), group.split_once(')')?.0)
    } else {
        if multimedia && list.contains('|') {
            return None;
        }
        (detect.len() - list.len(), list)
    };
    let extensions = list
        .split('|')
        .map(|clause| {
            let (field, value) = clause.split_once('=')?;
            let ext = value.trim().strip_prefix('"')?.strip_suffix('"')?;
            (field.trim().eq_ignore_ascii_case("EXT")
                && ext.bytes().all(|b| b.is_ascii_alphanumeric()))
            .then(|| ext.to_ascii_uppercase())
        })
        .collect::<Option<BTreeSet<_>>>()?;
    Some((start..start + list.len(), extensions))
}

fn detect_update(current: &str, expected: &str) -> Option<(String, bool)> {
    if current.trim().is_empty() {
        return Some((expected.to_string(), false));
    }
    let (new_list, new_extensions) = detect_extensions(expected)?;
    let Some((old_list, old_extensions)) = detect_extensions(current) else {
        return Some((expected.to_string(), true));
    };
    if old_extensions == new_extensions {
        return None;
    }
    // A bare list after MULTIMEDIA needs parentheses when adding alternatives.
    let new_list = &expected[new_list];
    let prefix = &current[..old_list.start];
    let replacement = if !prefix.trim().is_empty() && !prefix.ends_with('(') {
        format!("({new_list})")
    } else {
        new_list.to_string()
    };
    let mut updated = current.to_string();
    updated.replace_range(old_list, &replacement);
    Some((updated, false))
}

/// The path as TC itself writes it: relative to `%COMMANDER_PATH%` when inside it (portable installs).
fn ini_value(dll: &Path, commander_path: Option<&str>) -> String {
    let full = dll.to_string_lossy().into_owned();
    if let Some(root) = commander_path
        .map(|r| r.trim_end_matches('\\'))
        .filter(|r| !r.is_empty())
    {
        // Compared within the path itself: changing the case may change the length in bytes.
        let len = root.len() + 1;
        let inside = full
            .get(..len)
            .is_some_and(|head| head.to_lowercase() == format!("{}\\", root.to_lowercase()));
        if inside {
            return format!("%COMMANDER_PATH%\\{}", &full[len..]);
        }
    }
    full
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(name: &str) -> Option<String> {
        (name == "COMMANDER_PATH").then(|| r"C:\TC".to_string())
    }

    #[test]
    fn only_numeric_keys_are_plugins() {
        assert_eq!(plugin_index("3"), Some(3));
        assert_eq!(plugin_index("3_detect"), None);
        assert_eq!(plugin_index("RedirectSection"), None);
        assert_eq!(plugin_index(""), None);
    }

    #[test]
    fn free_index_fills_gaps() {
        assert_eq!(first_free_index([].into_iter()), 0);
        assert_eq!(
            first_free_index(["0", "0_detect", "1", "1_detect"].into_iter()),
            2
        );
        assert_eq!(first_free_index(["2", "0", "3"].into_iter()), 1);
    }

    #[test]
    fn vars_are_expanded() {
        assert_eq!(
            expand_vars(r"%COMMANDER_PATH%\plugins", env),
            r"C:\TC\plugins"
        );
        assert_eq!(expand_vars("100% sure", env), "100% sure");
        assert_eq!(expand_vars("%NOPE%\\x", env), "%NOPE%\\x");
    }

    #[test]
    fn recognizes_own_entry() {
        let dll = Path::new(r"C:\TC\Plugins\wlx\mediares\mediares.wlx64");
        assert!(is_ours(
            r"%COMMANDER_PATH%\plugins\WLX\mediares\Mediares.wlx64",
            dll,
            env
        ));
        assert!(is_ours(r"D:\other\mediares.wlx64", dll, env));
        assert!(is_ours(
            r"C:\TC\Plugins\wdx\mediares\mediares.wdx64",
            dll,
            env
        ));
        assert!(is_ours(
            r"C:\TC\Plugins\wdx\mediares\mediares.wdx",
            dll,
            env
        ));
        assert!(is_ours(r"D:\other\mediares.wlx", dll, env));
        assert!(!is_ours(r"C:\TC\Plugins\wdx\exif\exif.wdx64", dll, env));
    }

    #[test]
    fn registers_in_real_ini() {
        let dir = std::env::temp_dir().join(format!("mediares_tc_register_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let wincmd = dir.join("wincmd.ini");
        std::fs::write(
            &wincmd,
            "[ContentPlugins]\r\nRedirectSection=plugins.ini\r\n",
        )
        .unwrap();
        let plugins = dir.join("plugins.ini");
        let list =
            "[ContentPlugins]\r\n0=C:\\x\\exif.wdx64\r\n0_detect=EXT=\"JPG\"\r\n1_detect=old\r\n";
        std::fs::write(&plugins, list).unwrap();

        let ini = section_ini(&wincmd, SECTION);
        assert_eq!(ini, plugins);
        let dll = PathBuf::from(r"D:\nowhere\mediares.wlx64");
        let mut reg = Registration {
            ini: ini.clone(),
            dll: dll.clone(),
            registered: false,
        };
        reg.register().unwrap();

        let entries = read_section(&ini, SECTION);
        assert!(entries.contains(&("1".to_string(), dll.to_string_lossy().into_owned())));
        assert!(!entries.iter().any(|(key, _)| key == "1_detect"));
        assert!(entries.iter().any(|(key, _)| key == "0_detect"));
        for (setting, expected) in [(0, &wincmd), (1, &plugins)] {
            std::fs::write(&wincmd, format!("[Configuration]\r\nAlternateUserIni=plugins.ini\r\n[ContentPlugins]\r\nRedirectSection={setting}\r\n")).unwrap();
            assert_eq!(&section_ini(&wincmd, SECTION), expected);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn value_is_relative_to_commander_path() {
        let dll = Path::new(r"C:\TC\Plugins\wlx\mediares\mediares.wlx64");
        assert_eq!(
            ini_value(dll, Some(r"c:\tc\")),
            r"%COMMANDER_PATH%\Plugins\wlx\mediares\mediares.wlx64"
        );
        assert_eq!(ini_value(dll, Some(r"C:\TCX")), dll.to_string_lossy());
        assert_eq!(ini_value(dll, None), dll.to_string_lossy());
    }

    #[test]
    fn detect_update_changes_formats_and_preserves_surrounding_filters() {
        let base = r#"MULTIMEDIA & (EXT="LNK" | EXT="MP4")"#;
        let mpv = r#"MULTIMEDIA & (EXT="LNK" | EXT="MP4" | EXT="M2TS")"#;
        let filter = r#" & [0]=0 & EXT!="TMP""#;
        assert_eq!(
            detect_update(&format!("{base}{filter}"), mpv),
            Some((format!("{mpv}{filter}"), false))
        );
        assert_eq!(
            detect_update(&format!("{mpv}{filter}"), base),
            Some((format!("{base}{filter}"), false))
        );
        assert_eq!(
            detect_update(r#"MULTIMEDIA&(ext = "MP4"|EXT="lnk") & [0]=0"#, base),
            None
        );
        assert_eq!(
            detect_update(r#"MULTIMEDIA & EXT="MP4""#, base),
            Some((base.to_string(), false))
        );
        assert_eq!(
            detect_update(r#"MULTIMEDIA & (EXT="MP4" & [0]=0)"#, base),
            Some((base.to_string(), true))
        );
        assert_eq!(
            detect_update(r#"MULTIMEDIA & EXT="MP4" | EXT="AVI""#, base),
            Some((base.to_string(), true))
        );
        assert_eq!(
            detect_update(r#"(EXT="MP4") & SIZE>0"#, r#"EXT="MP4" | EXT="M2TS""#),
            Some((r#"(EXT="MP4" | EXT="M2TS") & SIZE>0"#.to_string(), false))
        );

        let with_empty = r#"MULTIMEDIA & (EXT="" | EXT="LNK" | EXT="MP4")"#;
        assert_eq!(
            detect_update(&format!("{base}{filter}"), with_empty),
            Some((format!("{with_empty}{filter}"), false))
        );
        assert_eq!(
            detect_update(
                r#"MULTIMEDIA & (ext="mp4" | EXT="" | EXT="LNK")"#,
                with_empty
            ),
            None
        );
    }

    #[test]
    fn combo_detect_matches_only_the_current_installation() {
        let dll = Path::new(r"C:\TC\Plugins\wlx\mediares\mediares.wlx64");
        assert!(is_combo_dll(
            r"%COMMANDER_PATH%/Plugins/WLX/mediares/MEDIARES.WLX",
            dll,
            env
        ));
        assert!(is_combo_dll(
            r"Plugins\wlx\mediares\mediares.wlx64",
            dll,
            env
        ));
        assert!(!is_combo_dll(r"D:\Other\mediares.wlx64", dll, env));
        assert!(!is_combo_dll(
            r"C:\TC\Plugins\wlx\mediares\mediares.wdx64",
            dll,
            env
        ));
    }

    #[test]
    fn detect_sync_checks_and_updates_redirected_ini() {
        let dir = std::env::temp_dir().join(format!("mediares_detect_sync_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let wincmd = dir.join("wincmd.ini");
        let plugins = dir.join("plugins.ini");
        std::fs::write(
            &wincmd,
            "[ListerPlugins]\r\nRedirectSection=plugins.ini\r\n[ContentPlugins]\r\n0=C:\\TC\\Plugins\\wdx\\mediares\\mediares.wdx64\r\n0_detect=\"EXT=\"OLD\"\"\r\n1=%COMMANDER_PATH%\\Plugins\\wlx\\mediares\\mediares.wlx64\r\n1_detect=\"EXT=\"JPG\"\"\r\n",
        )
        .unwrap();
        std::fs::write(
            &plugins,
            "[ListerPlugins]\r\n0=%COMMANDER_PATH%\\Plugins\\wlx\\mediares\\mediares.wlx\r\n0_detect=\"MULTIMEDIA & (EXT=\"JPG\" | EXT=\"MP4\") & [0]=0\"\r\n1=D:\\Other\\mediares.wlx64\r\n1_detect=\"EXT=\"AVI\"\"\r\n",
        )
        .unwrap();

        let dll = PathBuf::from(r"C:\TC\Plugins\wlx\mediares\mediares.wlx64");
        let wlx = r#"MULTIMEDIA & (EXT="LNK" | EXT="JPG" | EXT="MP4" | EXT="M2TS")"#;
        let wdx = r#"EXT="JPG" | EXT="MP4""#;

        let sync = DetectSync::find_in(&wincmd, &dll, wlx, wdx, env);
        assert!(sync.needs_update());
        assert!(!sync.replaces_custom_rule());
        sync.update().unwrap();

        assert_eq!(
            read_string(&plugins, LISTER_SECTION, "0_detect"),
            format!("{wlx} & [0]=0")
        );
        assert_eq!(
            read_string(&plugins, LISTER_SECTION, "1_detect"),
            r#"EXT="AVI""#
        );
        assert_eq!(read_string(&wincmd, SECTION, "0_detect"), r#"EXT="OLD""#);
        assert_eq!(read_string(&wincmd, SECTION, "1_detect"), wdx);

        let resync = DetectSync::find_in(&wincmd, &dll, wlx, wdx, env);
        assert!(!resync.needs_update());

        // Reordering/lowercasing in INI does not trigger update.
        std::fs::write(
            &plugins,
            "[ListerPlugins]\r\n0=%COMMANDER_PATH%\\Plugins\\wlx\\mediares\\mediares.wlx64\r\n0_detect=\"MULTIMEDIA & (ext=\"m2ts\"|EXT=\"mp4\"|EXT=\"JPG\"|EXT=\"LNK\")\"\r\n",
        )
        .unwrap();
        let reordered = DetectSync::find_in(&wincmd, &dll, wlx, wdx, env);
        assert!(!reordered.needs_update());

        let pending = DetectSync::find_in(&wincmd, &dll, r#"MULTIMEDIA & (EXT="MP4")"#, wdx, env);
        std::fs::write(
            &plugins,
            "[ListerPlugins]\r\n0=D:\\Other\\mediares.wlx64\r\n",
        )
        .unwrap();
        assert!(pending.update().is_err());
        assert!(read_string(&plugins, LISTER_SECTION, "0_detect").is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
