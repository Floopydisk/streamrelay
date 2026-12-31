use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use slint::{Image, Rgba8Pixel, SharedPixelBuffer};

use crate::process::{RunningProcessSnapshot, is_dante_process};
use crate::state::{AppRuleConfig, ExclusionConfig};

/// Catalog entry for well-known broadcast, church AV, streaming, and live-audio Windows apps.
/// Used ONLY to discover software that is genuinely installed or running on this workstation.
struct KnownBroadcastApp {
    display_name: &'static str,
    primary_exe: &'static str,
    alt_exes: &'static [&'static str],
    registry_keywords: &'static [&'static str],
    category: &'static str,
}

const KNOWN_BROADCAST_APPS: &[KnownBroadcastApp] = &[
    KnownBroadcastApp {
        display_name: "vMix",
        primary_exe: "vMix64.exe",
        alt_exes: &["vMix.exe", "vMix32.exe"],
        registry_keywords: &["vmix"],
        category: "Video Production",
    },
    KnownBroadcastApp {
        display_name: "OBS Studio",
        primary_exe: "obs64.exe",
        alt_exes: &["obs32.exe", "obs.exe"],
        registry_keywords: &["obs studio"],
        category: "Video Production",
    },
    KnownBroadcastApp {
        display_name: "PRISM Live Studio",
        primary_exe: "PRISMLiveStudio.exe",
        alt_exes: &["PRISMLive.exe"],
        registry_keywords: &["prism live"],
        category: "Video Production",
    },
    KnownBroadcastApp {
        display_name: "Streamlabs Desktop",
        primary_exe: "Streamlabs Desktop.exe",
        alt_exes: &["Streamlabs OBS.exe"],
        registry_keywords: &["streamlabs"],
        category: "Video Production",
    },
    KnownBroadcastApp {
        display_name: "Mixlr",
        primary_exe: "Mixlr.exe",
        alt_exes: &["Mixlr Creators.exe", "Mixlr Desktop.exe", "mixlr.exe"],
        registry_keywords: &["mixlr"],
        category: "Live Audio",
    },
    KnownBroadcastApp {
        display_name: "EasyWorship",
        primary_exe: "EasyWorship.exe",
        alt_exes: &["EasyWorshipHelper.exe"],
        registry_keywords: &["easyworship"],
        category: "Presentation & Broadcast",
    },
    KnownBroadcastApp {
        display_name: "ProPresenter",
        primary_exe: "ProPresenter.exe",
        alt_exes: &[],
        registry_keywords: &["propresenter"],
        category: "Presentation & Broadcast",
    },
    KnownBroadcastApp {
        display_name: "SAM Broadcaster",
        primary_exe: "SAMBC.exe",
        alt_exes: &["SAMBroadcaster.exe"],
        registry_keywords: &["sam broadcaster", "spacialaudio"],
        category: "Broadcast Automation",
    },
    KnownBroadcastApp {
        display_name: "RadioBOSS",
        primary_exe: "radioboss.exe",
        alt_exes: &[],
        registry_keywords: &["radioboss"],
        category: "Broadcast Automation",
    },
    KnownBroadcastApp {
        display_name: "BUTT",
        primary_exe: "butt.exe",
        alt_exes: &[],
        registry_keywords: &["broadcast using this tool", "butt "],
        category: "Live Audio Encoder",
    },
    KnownBroadcastApp {
        display_name: "Wirecast",
        primary_exe: "Wirecast.exe",
        alt_exes: &[],
        registry_keywords: &["wirecast"],
        category: "Video Production",
    },
    KnownBroadcastApp {
        display_name: "XSplit Broadcaster",
        primary_exe: "XSplit.Core.exe",
        alt_exes: &["XSplit.exe"],
        registry_keywords: &["xsplit"],
        category: "Video Production",
    },
    KnownBroadcastApp {
        display_name: "VLC media player",
        primary_exe: "vlc.exe",
        alt_exes: &[],
        registry_keywords: &["vlc media player"],
        category: "Media & Streaming",
    },
    KnownBroadcastApp {
        display_name: "Zoom",
        primary_exe: "Zoom.exe",
        alt_exes: &[],
        registry_keywords: &["zoom workplace", "zoom"],
        category: "Remote Conferencing",
    },
    KnownBroadcastApp {
        display_name: "Resolume Arena",
        primary_exe: "Arena.exe",
        alt_exes: &["Avenue.exe"],
        registry_keywords: &["resolume"],
        category: "Live Visuals",
    },
    KnownBroadcastApp {
        display_name: "FFmpeg",
        primary_exe: "ffmpeg.exe",
        alt_exes: &[],
        registry_keywords: &[],
        category: "CLI Encoder",
    },
];

/// Installed application entry harvested from Windows Uninstall registry hives.
#[derive(Debug, Clone)]
pub struct RegistryAppEntry {
    pub display_name: String,
    pub display_icon: Option<String>,
    pub install_location: Option<String>,
    pub uninstall_string: Option<String>,
}

/// Cached index of installed Windows applications (Registry Uninstall + App Paths + Filesystem)
/// so live 250ms UI snapshots never perform repeated disk or registry I/O.
#[derive(Debug, Clone, Default)]
pub struct InstalledAppIndex {
    registry_entries: Vec<RegistryAppEntry>,
    app_paths: HashMap<String, String>,
    resolved_cache: HashMap<String, Option<String>>,
}

impl InstalledAppIndex {
    /// Scans Windows Registry (HKLM, HKLM\WOW6432Node, HKCU Uninstall + App Paths).
    pub fn scan() -> Self {
        #[cfg(windows)]
        {
            let registry_entries = scan_windows_uninstall_registry();
            let app_paths = scan_windows_app_paths();
            Self {
                registry_entries,
                app_paths,
                resolved_cache: HashMap::new(),
            }
        }
        #[cfg(not(windows))]
        {
            Self::default()
        }
    }

    /// Discovers which known broadcast/streaming/church-AV applications are actually installed
    /// or currently running on this Windows machine. Never fabricates uninstalled apps.
    pub fn discover_broadcast_apps(
        &mut self,
        running: &RunningProcessSnapshot,
        exclusions: &ExclusionConfig,
    ) -> Vec<AppRuleConfig> {
        let mut found = Vec::new();
        let mut seen_exes: HashSet<String> = HashSet::new();

        for spec in KNOWN_BROADCAST_APPS {
            let mut matched_exe: Option<String> = None;

            // 1. Check currently running processes first (exact live exe name + path)
            let all_exes = std::iter::once(spec.primary_exe).chain(spec.alt_exes.iter().copied());
            for exe in all_exes {
                if !running.pids_for_exe(exe).is_empty() {
                    matched_exe = Some(exe.to_string());
                    break;
                }
            }

            // 2. Check on-disk / Registry installation for each known exe variant
            if matched_exe.is_none() {
                let all_exes =
                    std::iter::once(spec.primary_exe).chain(spec.alt_exes.iter().copied());
                for exe in all_exes {
                    if let Some(resolved) = self.resolve_exe_path(exe, Some(spec.display_name)) {
                        let resolved_path = Path::new(&resolved);
                        // If a registry DisplayIcon pointed to a launcher/helper (e.g. vMix.exe)
                        // inside the same folder as primary_exe (e.g. vMix64.exe), prefer primary_exe.
                        let primary_sibling = resolved_path
                            .parent()
                            .map(|dir| dir.join(spec.primary_exe))
                            .filter(|p| p.is_file());
                        let actual_name = if primary_sibling.is_some() {
                            spec.primary_exe.to_string()
                        } else {
                            resolved_path
                                .file_name()
                                .map(|f| f.to_string_lossy().into_owned())
                                .filter(|f| f.to_ascii_lowercase().ends_with(".exe"))
                                .unwrap_or_else(|| exe.to_string())
                        };
                        matched_exe = Some(actual_name);
                        break;
                    }
                }
            }

            // 3. Check Uninstall Registry DisplayName keywords (e.g. Mixlr Creators, EasyWorship 7)
            if matched_exe.is_none() && !spec.registry_keywords.is_empty() {
                if let Some((exe_name, full_path)) =
                    self.find_in_registry_by_keywords(spec.registry_keywords, spec.primary_exe, spec.alt_exes)
                {
                    self.resolved_cache
                        .insert(exe_name.to_ascii_lowercase(), Some(full_path));
                    matched_exe = Some(exe_name);
                }
            }

            if let Some(exe_name) = matched_exe {
                if is_dante_process(&exe_name, exclusions) {
                    continue;
                }
                let key = exe_name.to_ascii_lowercase();
                if seen_exes.insert(key) {
                    found.push(AppRuleConfig {
                        display_name: spec.display_name.to_string(),
                        exe_name,
                        tunneled: true,
                        category: spec.category.to_string(),
                    });
                }
            }
        }

        found
    }

    /// Resolves the best real on-disk `.exe` or `.ico` icon/binary path for any application.
    /// Priority: live running process path -> cached lookup -> App Paths registry ->
    /// Uninstall registry (DisplayIcon / InstallLocation) -> known install directories -> PATH.
    pub fn resolve_exe_path(
        &mut self,
        exe_name: &str,
        display_name_hint: Option<&str>,
    ) -> Option<String> {
        let key = exe_name.to_ascii_lowercase();
        if let Some(cached) = self.resolved_cache.get(&key) {
            return cached.clone();
        }

        let resolved = self.resolve_exe_path_uncached(exe_name, display_name_hint);
        self.resolved_cache.insert(key, resolved.clone());
        resolved
    }

    fn resolve_exe_path_uncached(
        &self,
        exe_name: &str,
        display_name_hint: Option<&str>,
    ) -> Option<String> {
        #[cfg(windows)]
        {
            let cleaned = strip_icon_index_and_quotes(exe_name).0;
            let p = Path::new(&cleaned);
            if p.is_absolute() && p.is_file() {
                return Some(cleaned);
            }

            let lower = cleaned.to_ascii_lowercase();

            // 1. Windows Registry "App Paths\<exe>"
            if let Some(path) = self.app_paths.get(&lower) {
                if Path::new(path).is_file() {
                    return Some(path.clone());
                }
            }

            // 2. Windows Registry Uninstall entries matching exe stem or display name
            let exe_stem = lower.trim_end_matches(".exe");
            let hint_lower = display_name_hint.map(|s| s.to_ascii_lowercase());
            if let Some(path) = self.lookup_registry_entry_path(exe_name, exe_stem, hint_lower.as_deref()) {
                return Some(path);
            }

            // 3. Standard Windows install directories + Squirrel/Electron versioned folders
            if let Some(path) = probe_standard_windows_paths(exe_name) {
                return Some(path);
            }

            // 4. Search PATH environment variable
            if let Some(path_var) = std::env::var_os("PATH") {
                for dir in std::env::split_paths(&path_var) {
                    let full = dir.join(exe_name);
                    if full.is_file() {
                        return Some(full.to_string_lossy().into_owned());
                    }
                }
            }
            None
        }

        #[cfg(not(windows))]
        {
            let _ = (exe_name, display_name_hint);
            None
        }
    }

    #[cfg(windows)]
    fn lookup_registry_entry_path(
        &self,
        exe_name: &str,
        exe_stem: &str,
        hint_lower: Option<&str>,
    ) -> Option<String> {
        let mut fallback_ico: Option<String> = None;

        for entry in &self.registry_entries {
            let name_l = entry.display_name.to_ascii_lowercase();
            let icon_l = entry
                .display_icon
                .as_deref()
                .unwrap_or("")
                .to_ascii_lowercase();
            let loc_l = entry
                .install_location
                .as_deref()
                .unwrap_or("")
                .to_ascii_lowercase();

            let matches_exe = icon_l.contains(&exe_name.to_ascii_lowercase())
                || (exe_stem.len() >= 3
                    && (name_l.contains(exe_stem) || icon_l.contains(exe_stem) || loc_l.contains(exe_stem)));
            let matches_hint = hint_lower
                .filter(|h| h.len() >= 3)
                .map(|h| name_l.contains(h))
                .unwrap_or(false);

            if !matches_exe && !matches_hint {
                continue;
            }

            // Prefer exact executable inside InstallLocation
            if let Some(ref loc) = entry.install_location {
                if let Some(found) = find_exe_in_dir(Path::new(loc), &[exe_name]) {
                    return Some(found);
                }
            }

            // Prefer DisplayIcon if it points directly to an existing .exe (not an uninstaller!)
            if let Some(ref icon_raw) = entry.display_icon {
                let (icon_file, _) = strip_icon_index_and_quotes(icon_raw);
                let icon_file_l = icon_file.to_ascii_lowercase();
                if Path::new(&icon_file).is_file() {
                    if icon_file_l.ends_with(".exe") && !is_uninstaller_name(&icon_file_l) {
                        return Some(icon_file);
                    }
                    if icon_file_l.ends_with(".ico") && fallback_ico.is_none() {
                        fallback_ico = Some(icon_file);
                    }
                }
            }

            // Check directory of UninstallString / Update.exe (e.g. Electron/Squirrel Mixlr, Discord)
            if let Some(ref uninst) = entry.uninstall_string {
                let (uninst_file, _) = strip_icon_index_and_quotes(uninst);
                if let Some(parent) = Path::new(&uninst_file).parent() {
                    if let Some(found) = find_exe_in_dir(parent, &[exe_name]) {
                        return Some(found);
                    }
                }
            }
        }

        fallback_ico
    }

    #[cfg(windows)]
    fn find_in_registry_by_keywords(
        &self,
        keywords: &[&str],
        primary_exe: &str,
        alt_exes: &[&str],
    ) -> Option<(String, String)> {
        let mut target_exes = Vec::with_capacity(1 + alt_exes.len());
        target_exes.push(primary_exe);
        target_exes.extend_from_slice(alt_exes);

        for entry in &self.registry_entries {
            let name_l = entry.display_name.to_ascii_lowercase();
            if !keywords.iter().any(|kw| name_l.contains(kw)) {
                continue;
            }

            // 1. Search InstallLocation for target exe (including Squirrel app-* & bin subdirs)
            if let Some(ref loc) = entry.install_location {
                if let Some(found) = find_exe_in_dir(Path::new(loc), &target_exes) {
                    let fname = Path::new(&found)
                        .file_name()
                        .map(|f| f.to_string_lossy().into_owned())
                        .unwrap_or_else(|| primary_exe.to_string());
                    return Some((fname, found));
                }
            }

            // 2. Check DisplayIcon pointing to an .exe
            if let Some(ref icon_raw) = entry.display_icon {
                let (icon_file, _) = strip_icon_index_and_quotes(icon_raw);
                let icon_l = icon_file.to_ascii_lowercase();
                if Path::new(&icon_file).is_file() {
                    if icon_l.ends_with(".exe") && !is_uninstaller_name(&icon_l) {
                        let fname = Path::new(&icon_file)
                            .file_name()
                            .map(|f| f.to_string_lossy().into_owned())
                            .unwrap_or_else(|| primary_exe.to_string());
                        return Some((fname, icon_file));
                    }
                    if icon_l.ends_with(".ico") {
                        return Some((primary_exe.to_string(), icon_file));
                    }
                }
            }

            // 3. Check parent folder of UninstallString
            if let Some(ref uninst) = entry.uninstall_string {
                let (uninst_file, _) = strip_icon_index_and_quotes(uninst);
                if let Some(parent) = Path::new(&uninst_file).parent() {
                    if let Some(found) = find_exe_in_dir(parent, &target_exes) {
                        let fname = Path::new(&found)
                            .file_name()
                            .map(|f| f.to_string_lossy().into_owned())
                            .unwrap_or_else(|| primary_exe.to_string());
                        return Some((fname, found));
                    }
                }
            }
        }
        None
    }

    #[cfg(not(windows))]
    fn find_in_registry_by_keywords(
        &self,
        _keywords: &[&str],
        _primary_exe: &str,
        _alt_exes: &[&str],
    ) -> Option<(String, String)> {
        None
    }
}

/// Backward-compatible single-shot path resolver for standalone callers & unit tests.
pub fn resolve_installed_exe_path(exe_name: &str) -> Option<String> {
    let mut index = InstalledAppIndex::scan();
    index.resolve_exe_path(exe_name, None)
}

#[cfg(windows)]
fn is_uninstaller_name(path_lower: &str) -> bool {
    let fname = Path::new(path_lower)
        .file_name()
        .map(|f| f.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    fname.contains("unins") || fname == "update.exe" || fname.contains("setup") || fname == "msiexec.exe"
}

/// Strips surrounding quotes and optional `,icon_index` suffix from Windows registry paths.
fn strip_icon_index_and_quotes(raw: &str) -> (String, i32) {
    let trimmed = raw.trim();
    // Handle quoted path like `"C:\Program Files\App\app.exe",0` or `"C:\...\app.exe" /uninstall`
    if let Some(rest) = trimmed.strip_prefix('"') {
        if let Some(end_q) = rest.find('"') {
            let path = rest[..end_q].trim().to_string();
            let tail = rest[end_q + 1..].trim();
            let idx = tail
                .strip_prefix(',')
                .and_then(|s| s.trim().parse::<i32>().ok())
                .unwrap_or(0);
            return (path, idx);
        }
    }
    // Unquoted path with `,index`
    if let Some(comma) = trimmed.rfind(',') {
        let maybe_idx = trimmed[comma + 1..].trim();
        if let Ok(idx) = maybe_idx.parse::<i32>() {
            return (trimmed[..comma].trim().to_string(), idx);
        }
    }
    // Unquoted command line like `C:\App\unins000.exe /SILENT`
    if let Some(exe_pos) = trimmed.to_ascii_lowercase().find(".exe") {
        return (trimmed[..exe_pos + 4].trim().to_string(), 0);
    }
    (trimmed.to_string(), 0)
}

/// Searches `dir` and common subdirs (`bin`, `bin\64bit`, Squirrel `app-*`, versioned subfolders)
/// for any of the candidate executable filenames.
#[cfg(windows)]
fn find_exe_in_dir(dir: &Path, exe_names: &[&str]) -> Option<String> {
    if !dir.is_dir() {
        return None;
    }

    // Direct match inside dir
    for &exe in exe_names {
        let direct = dir.join(exe);
        if direct.is_file() {
            return Some(direct.to_string_lossy().into_owned());
        }
    }

    // Common nested bin layouts (OBS, Zoom, etc.)
    for sub in ["bin", r"bin\64bit", r"bin\32bit"] {
        let sub_dir = dir.join(sub);
        if sub_dir.is_dir() {
            for &exe in exe_names {
                let p = sub_dir.join(exe);
                if p.is_file() {
                    return Some(p.to_string_lossy().into_owned());
                }
            }
        }
    }

    // Squirrel/Electron `app-X.Y.Z` or versioned subdirectories (sorted descending so newest wins)
    let mut subdirs: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_dir())
        .collect();
    subdirs.sort();
    subdirs.reverse();

    for sub_dir in subdirs {
        for &exe in exe_names {
            let p = sub_dir.join(exe);
            if p.is_file() {
                return Some(p.to_string_lossy().into_owned());
            }
        }
    }
    None
}

#[cfg(windows)]
fn probe_standard_windows_paths(exe_name: &str) -> Option<String> {
    let lower = exe_name.to_ascii_lowercase();
    let pf = std::env::var_os("ProgramFiles").map(PathBuf::from);
    let pf86 = std::env::var_os("ProgramFiles(x86)").map(PathBuf::from);
    let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    let roaming = std::env::var_os("APPDATA").map(PathBuf::from);

    let mut dirs_to_search: Vec<PathBuf> = Vec::new();
    let push_dir = |list: &mut Vec<PathBuf>, base: &Option<PathBuf>, rel: &str| {
        if let Some(b) = base {
            list.push(b.join(rel));
        }
    };

    if lower.contains("vmix") {
        push_dir(&mut dirs_to_search, &pf86, "vMix");
        push_dir(&mut dirs_to_search, &pf, "vMix");
    } else if lower.contains("obs") && !lower.contains("streamlabs") {
        push_dir(&mut dirs_to_search, &pf, "obs-studio");
        push_dir(&mut dirs_to_search, &pf86, "obs-studio");
    } else if lower.contains("prism") {
        push_dir(&mut dirs_to_search, &pf, r"PRISMLiveStudio");
        push_dir(&mut dirs_to_search, &pf, r"NAVER\PRISMLiveStudio");
        push_dir(&mut dirs_to_search, &local, r"Programs\PRISMLiveStudio");
        push_dir(&mut dirs_to_search, &pf86, r"PRISMLiveStudio");
    } else if lower.contains("streamlabs") {
        push_dir(&mut dirs_to_search, &pf, "Streamlabs OBS");
        push_dir(&mut dirs_to_search, &pf, "Streamlabs Desktop");
        push_dir(&mut dirs_to_search, &local, r"Programs\Streamlabs Desktop");
    } else if lower.contains("mixlr") {
        push_dir(&mut dirs_to_search, &local, r"Programs\Mixlr");
        push_dir(&mut dirs_to_search, &local, r"Programs\mixlr");
        push_dir(&mut dirs_to_search, &local, r"Programs\Mixlr Creators");
        push_dir(&mut dirs_to_search, &local, "Mixlr");
        push_dir(&mut dirs_to_search, &local, "mixlr");
        push_dir(&mut dirs_to_search, &pf, "Mixlr");
        push_dir(&mut dirs_to_search, &pf86, "Mixlr");
    } else if lower.contains("easyworship") {
        push_dir(&mut dirs_to_search, &pf86, "Softouch");
        push_dir(&mut dirs_to_search, &pf, "Softouch");
        push_dir(&mut dirs_to_search, &pf86, r"Softouch\EasyWorship 7");
        push_dir(&mut dirs_to_search, &pf86, r"Softouch\EasyWorship 6");
    } else if lower.contains("propresenter") {
        push_dir(&mut dirs_to_search, &pf, r"Renewed Vision\ProPresenter");
        push_dir(&mut dirs_to_search, &pf, "Renewed Vision");
    } else if lower.contains("sam") {
        push_dir(&mut dirs_to_search, &pf86, r"SpacialAudio\SAMBC");
        push_dir(&mut dirs_to_search, &pf, r"SpacialAudio\SAMBC");
        push_dir(&mut dirs_to_search, &pf86, "SAM Broadcaster");
        push_dir(&mut dirs_to_search, &pf, "SAM Broadcaster");
    } else if lower.contains("radioboss") {
        push_dir(&mut dirs_to_search, &pf86, "RadioBOSS");
        push_dir(&mut dirs_to_search, &pf, "RadioBOSS");
    } else if lower == "butt.exe" {
        push_dir(&mut dirs_to_search, &local, "butt");
        push_dir(&mut dirs_to_search, &pf, "butt");
        push_dir(&mut dirs_to_search, &pf86, "butt");
    } else if lower.contains("wirecast") {
        push_dir(&mut dirs_to_search, &pf, r"Telestream\Wirecast");
    } else if lower.contains("xsplit") {
        push_dir(&mut dirs_to_search, &pf86, r"SplitmediaLabs\XSplit Broadcaster");
        push_dir(&mut dirs_to_search, &pf, r"SplitmediaLabs\XSplit Broadcaster");
    } else if lower.contains("vlc") {
        push_dir(&mut dirs_to_search, &pf, r"VideoLAN\VLC");
        push_dir(&mut dirs_to_search, &pf86, r"VideoLAN\VLC");
    } else if lower.contains("zoom") {
        push_dir(&mut dirs_to_search, &roaming, "Zoom");
        push_dir(&mut dirs_to_search, &pf, "Zoom");
        push_dir(&mut dirs_to_search, &pf86, "Zoom");
    } else if lower.contains("arena") || lower.contains("avenue") {
        push_dir(&mut dirs_to_search, &pf, "Resolume Arena");
        push_dir(&mut dirs_to_search, &pf, "Resolume Avenue");
    } else if lower.contains("chrome") {
        push_dir(&mut dirs_to_search, &pf, r"Google\Chrome\Application");
        push_dir(&mut dirs_to_search, &pf86, r"Google\Chrome\Application");
        push_dir(&mut dirs_to_search, &local, r"Google\Chrome\Application");
    } else if lower.contains("discord") {
        push_dir(&mut dirs_to_search, &local, "Discord");
    }

    for dir in dirs_to_search {
        if let Some(found) = find_exe_in_dir(&dir, &[exe_name]) {
            return Some(found);
        }
    }
    None
}

#[cfg(windows)]
fn scan_windows_uninstall_registry() -> Vec<RegistryAppEntry> {
    use windows_sys::Win32::System::Registry::{HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};

    let roots: &[(HKEY, &str)] = &[
        (
            HKEY_LOCAL_MACHINE,
            r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall",
        ),
        (
            HKEY_LOCAL_MACHINE,
            r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall",
        ),
        (
            HKEY_CURRENT_USER,
            r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall",
        ),
    ];

    let mut results = Vec::new();
    for &(root, path) in roots {
        for subkey_name in reg_enum_subkeys(root, path) {
            let full_sub = format!(r"{path}\{subkey_name}");
            let Some(display_name) = reg_read_string(root, &full_sub, "DisplayName") else {
                continue;
            };
            if display_name.trim().is_empty() {
                continue;
            }
            let display_icon = reg_read_string(root, &full_sub, "DisplayIcon");
            let install_location = reg_read_string(root, &full_sub, "InstallLocation");
            let uninstall_string = reg_read_string(root, &full_sub, "UninstallString");
            results.push(RegistryAppEntry {
                display_name,
                display_icon,
                install_location,
                uninstall_string,
            });
        }
    }
    results
}

#[cfg(windows)]
fn scan_windows_app_paths() -> HashMap<String, String> {
    use windows_sys::Win32::System::Registry::{HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};

    let roots: &[(HKEY, &str)] = &[
        (
            HKEY_LOCAL_MACHINE,
            r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths",
        ),
        (
            HKEY_CURRENT_USER,
            r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths",
        ),
    ];

    let mut map = HashMap::new();
    for &(root, path) in roots {
        for subkey_name in reg_enum_subkeys(root, path) {
            let full_sub = format!(r"{path}\{subkey_name}");
            if let Some(raw_val) = reg_read_string(root, &full_sub, "") {
                let (clean, _) = strip_icon_index_and_quotes(&raw_val);
                if !clean.is_empty() {
                    map.entry(subkey_name.to_ascii_lowercase())
                        .or_insert(clean);
                }
            }
        }
    }
    map
}

#[cfg(windows)]
fn to_wide_nul(s: &str) -> Vec<u16> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

#[cfg(windows)]
fn reg_enum_subkeys(root: windows_sys::Win32::System::Registry::HKEY, subkey: &str) -> Vec<String> {
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{
        HKEY, KEY_READ, RegCloseKey, RegEnumKeyExW, RegOpenKeyExW,
    };

    let wide = to_wide_nul(subkey);
    let mut hkey: HKEY = std::ptr::null_mut();
    let mut out = Vec::new();
    unsafe {
        if RegOpenKeyExW(root, wide.as_ptr(), 0, KEY_READ, &mut hkey) != ERROR_SUCCESS {
            return out;
        }
        let mut idx: u32 = 0;
        let mut name_buf = [0u16; 256];
        loop {
            let mut len = name_buf.len() as u32;
            let rc = RegEnumKeyExW(
                hkey,
                idx,
                name_buf.as_mut_ptr(),
                &mut len,
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            );
            if rc != ERROR_SUCCESS {
                break;
            }
            if len > 0 {
                out.push(String::from_utf16_lossy(&name_buf[..len as usize]));
            }
            idx += 1;
        }
        RegCloseKey(hkey);
    }
    out
}

#[cfg(windows)]
fn reg_read_string(
    root: windows_sys::Win32::System::Registry::HKEY,
    subkey: &str,
    value_name: &str,
) -> Option<String> {
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{
        HKEY, KEY_READ, REG_EXPAND_SZ, REG_SZ, RegCloseKey, RegOpenKeyExW, RegQueryValueExW,
    };

    let wide_sub = to_wide_nul(subkey);
    let wide_val = to_wide_nul(value_name);
    let mut hkey: HKEY = std::ptr::null_mut();
    unsafe {
        if RegOpenKeyExW(root, wide_sub.as_ptr(), 0, KEY_READ, &mut hkey) != ERROR_SUCCESS {
            return None;
        }
        let mut val_type: u32 = 0;
        let mut byte_len: u32 = 0;
        let rc = RegQueryValueExW(
            hkey,
            wide_val.as_ptr(),
            std::ptr::null(),
            &mut val_type,
            std::ptr::null_mut(),
            &mut byte_len,
        );
        if rc != ERROR_SUCCESS || byte_len < 2 || (val_type != REG_SZ && val_type != REG_EXPAND_SZ) {
            RegCloseKey(hkey);
            return None;
        }
        let mut buf = vec![0u16; (byte_len as usize).div_ceil(2)];
        let rc2 = RegQueryValueExW(
            hkey,
            wide_val.as_ptr(),
            std::ptr::null(),
            &mut val_type,
            buf.as_mut_ptr().cast(),
            &mut byte_len,
        );
        RegCloseKey(hkey);
        if rc2 != ERROR_SUCCESS {
            return None;
        }
        let nul_pos = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let raw = String::from_utf16_lossy(&buf[..nul_pos]).trim().to_string();
        if raw.is_empty() {
            return None;
        }
        Some(if val_type == REG_EXPAND_SZ {
            expand_env_vars(&raw)
        } else {
            raw
        })
    }
}

#[cfg(windows)]
fn expand_env_vars(input: &str) -> String {
    let mut out = input.to_string();
    for var in [
        "LOCALAPPDATA",
        "APPDATA",
        "ProgramFiles",
        "ProgramFiles(x86)",
        "USERPROFILE",
        "SystemRoot",
    ] {
        if let Ok(val) = std::env::var(var) {
            let needle = format!("%{var}%");
            if out.to_ascii_lowercase().contains(&needle.to_ascii_lowercase()) {
                // Case-insensitive replacement
                let lower_out = out.to_ascii_lowercase();
                let lower_needle = needle.to_ascii_lowercase();
                if let Some(pos) = lower_out.find(&lower_needle) {
                    out.replace_range(pos..pos + needle.len(), &val);
                }
            }
        }
    }
    out
}

/// UI-thread cache mapping executable/icon paths to extracted native Slint `Image` icons.
#[derive(Default)]
pub struct NativeIconCache {
    entries: HashMap<String, Option<Image>>,
}

impl NativeIconCache {
    pub fn get_or_extract(&mut self, exe_path: &str) -> Option<Image> {
        let trimmed = exe_path.trim();
        if trimmed.is_empty() {
            return None;
        }
        let key = trimmed.to_ascii_lowercase();
        if let Some(cached) = self.entries.get(&key) {
            return cached.clone();
        }
        let extracted = extract_exe_icon_rgba(trimmed).map(|(w, h, rgba)| {
            let buf = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&rgba, w, h);
            Image::from_rgba8(buf)
        });
        self.entries.insert(key, extracted.clone());
        extracted
    }

    /// Drops failed lookups so newly installed/started apps retry icon extraction immediately.
    pub fn clear_misses(&mut self) {
        self.entries.retain(|_, v| v.is_some());
    }
}

#[cfg(windows)]
fn extract_exe_icon_rgba(raw_path: &str) -> Option<(u32, u32, Vec<u8>)> {
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL;
    use windows_sys::Win32::UI::Shell::{
        ExtractIconExW, SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGetFileInfoW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{DestroyIcon, HICON, PrivateExtractIconsW};

    let (clean_path, icon_index) = strip_icon_index_and_quotes(raw_path);
    if !Path::new(&clean_path).is_file() {
        return None;
    }
    let wide_path = to_wide_nul(&clean_path);

    unsafe {
        // 1. Prefer PrivateExtractIconsW at crisp 48x48 straight from the .exe / .ico PE resource.
        let mut hicon: HICON = std::ptr::null_mut();
        let mut icon_id: u32 = 0;
        let extracted = PrivateExtractIconsW(
            wide_path.as_ptr(),
            icon_index,
            48,
            48,
            &mut hicon,
            &mut icon_id,
            1,
            0,
        );
        if extracted != 0 && extracted != u32::MAX && !hicon.is_null() {
            let res = hicon_to_rgba(hicon);
            DestroyIcon(hicon);
            if res.is_some() {
                return res;
            }
        }

        // 2. Fallback: ExtractIconExW (system large icon from PE resource).
        let mut large: HICON = std::ptr::null_mut();
        let mut small: HICON = std::ptr::null_mut();
        let count = ExtractIconExW(wide_path.as_ptr(), icon_index, &mut large, &mut small, 1);
        if count > 0 {
            let chosen = if !large.is_null() { large } else { small };
            let res = if !chosen.is_null() {
                hicon_to_rgba(chosen)
            } else {
                None
            };
            if !large.is_null() {
                DestroyIcon(large);
            }
            if !small.is_null() {
                DestroyIcon(small);
            }
            if res.is_some() {
                return res;
            }
        }

        // 3. Fallback: Shell SHGetFileInfoW.
        let mut shfi: SHFILEINFOW = std::mem::zeroed();
        let ok = SHGetFileInfoW(
            wide_path.as_ptr(),
            FILE_ATTRIBUTE_NORMAL,
            &mut shfi,
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_ICON | SHGFI_LARGEICON,
        );
        if ok != 0 && !shfi.hIcon.is_null() {
            let res = hicon_to_rgba(shfi.hIcon);
            DestroyIcon(shfi.hIcon);
            return res;
        }
        None
    }
}

#[cfg(windows)]
unsafe fn hicon_to_rgba(
    hicon: windows_sys::Win32::UI::WindowsAndMessaging::HICON,
) -> Option<(u32, u32, Vec<u8>)> {
    use windows_sys::Win32::Graphics::Gdi::{
        BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DeleteObject, GetDC,
        GetDIBits, GetObjectW, ReleaseDC,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetIconInfo, ICONINFO};

    let mut icon_info: ICONINFO = unsafe { std::mem::zeroed() };
    if unsafe { GetIconInfo(hicon, &mut icon_info) } == 0 {
        return None;
    }

    let result = (|| -> Option<(u32, u32, Vec<u8>)> {
        let is_mono = icon_info.hbmColor.is_null();
        let hbm = if !is_mono {
            icon_info.hbmColor
        } else {
            icon_info.hbmMask
        };
        if hbm.is_null() {
            return None;
        }

        let mut bmp: BITMAP = unsafe { std::mem::zeroed() };
        if unsafe {
            GetObjectW(
                hbm as _,
                std::mem::size_of::<BITMAP>() as i32,
                (&mut bmp as *mut BITMAP).cast(),
            )
        } == 0
        {
            return None;
        }

        let width = bmp.bmWidth.max(0) as u32;
        // Monochrome icons pack AND + XOR bitmaps vertically in hbmMask (2 * height)
        let raw_height = bmp.bmHeight.max(0) as u32;
        let height = if is_mono { raw_height / 2 } else { raw_height };
        if width == 0 || height == 0 || width > 256 || height > 256 {
            return None;
        }

        let hdc = unsafe { GetDC(std::ptr::null_mut()) };
        if hdc.is_null() {
            return None;
        }

        let mut bmi: BITMAPINFO = unsafe { std::mem::zeroed() };
        bmi.bmiHeader = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width as i32,
            biHeight: -(height as i32), // top-down DIB
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..unsafe { std::mem::zeroed() }
        };

        let pixel_count = (width * height) as usize;
        let mut bgra = vec![0u8; pixel_count * 4];
        let lines = unsafe {
            GetDIBits(
                hdc,
                hbm,
                0,
                height,
                bgra.as_mut_ptr().cast(),
                &mut bmi,
                DIB_RGB_COLORS,
            )
        };

        if lines == 0 {
            unsafe { ReleaseDC(std::ptr::null_mut(), hdc) };
            return None;
        }

        let has_alpha = !is_mono && bgra.chunks_exact(4).any(|px| px[3] != 0);
        let mask_bgra = if !has_alpha && !icon_info.hbmMask.is_null() {
            let mut m = vec![0u8; pixel_count * 4];
            let ml = unsafe {
                GetDIBits(
                    hdc,
                    icon_info.hbmMask,
                    0,
                    height,
                    m.as_mut_ptr().cast(),
                    &mut bmi,
                    DIB_RGB_COLORS,
                )
            };
            if ml > 0 { Some(m) } else { None }
        } else {
            None
        };

        unsafe { ReleaseDC(std::ptr::null_mut(), hdc) };

        let mut rgba = vec![0u8; pixel_count * 4];
        for i in 0..pixel_count {
            let idx = i * 4;
            rgba[idx] = bgra[idx + 2]; // R
            rgba[idx + 1] = bgra[idx + 1]; // G
            rgba[idx + 2] = bgra[idx]; // B
            rgba[idx + 3] = if has_alpha {
                bgra[idx + 3]
            } else if let Some(ref mask) = mask_bgra {
                // In Windows icon AND mask, white (255) = transparent, black (0) = opaque
                if mask[idx] > 127 { 0 } else { 255 }
            } else {
                255
            };
        }

        // Guard against completely blank/invisible extracted icons
        if !rgba.chunks_exact(4).any(|px| px[3] > 0) {
            return None;
        }

        Some((width, height, rgba))
    })();

    unsafe {
        if !icon_info.hbmColor.is_null() {
            DeleteObject(icon_info.hbmColor as _);
        }
        if !icon_info.hbmMask.is_null() {
            DeleteObject(icon_info.hbmMask as _);
        }
    }
    result
}

#[cfg(not(windows))]
fn extract_exe_icon_rgba(_exe_path: &str) -> Option<(u32, u32, Vec<u8>)> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_registry_icon_strings_cleanly() {
        assert_eq!(
            strip_icon_index_and_quotes(r#""C:\Program Files\Mixlr\Mixlr.exe",0"#),
            (r"C:\Program Files\Mixlr\Mixlr.exe".to_string(), 0)
        );
        assert_eq!(
            strip_icon_index_and_quotes(r"C:\Softouch\EasyWorship 7\EasyWorship.exe,-101"),
            (r"C:\Softouch\EasyWorship 7\EasyWorship.exe".to_string(), -101)
        );
    }

    #[cfg(windows)]
    #[test]
    fn extracts_real_windows_exe_icon_pixels() {
        let target = resolve_installed_exe_path("obs64.exe")
            .or_else(|| resolve_installed_exe_path("vlc.exe"))
            .unwrap_or_else(|| r"C:\Windows\System32\notepad.exe".to_string());
        if Path::new(&target).is_file() {
            let icon = extract_exe_icon_rgba(&target);
            assert!(icon.is_some(), "expected native icon from {target}");
            let (w, h, rgba) = icon.unwrap();
            assert!(w >= 16 && h >= 16);
            assert_eq!(rgba.len(), (w * h * 4) as usize);
            assert!(
                rgba.chunks_exact(4).any(|px| px[3] > 0),
                "icon should have visible pixels"
            );
        }
    }
}
