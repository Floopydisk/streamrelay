use std::collections::{BTreeSet, HashMap};

use crate::state::{AppRuleConfig, ExclusionConfig};

/// Classification decision for a Windows process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrafficClass {
    /// Mandatory bypass: Dante Virtual Soundcard / Audinate local audio path.
    ExcludedDante,
    /// Protected broadcast application routed over Primary ISP tunnel.
    Tier1Broadcast,
    /// Non-selected / background traffic routed via Secondary ISP or direct path.
    Tier2Standard,
}

/// Snapshot of currently running OS executables (case-insensitive map -> (display, pids, exe_path)).
#[derive(Debug, Clone, Default)]
pub struct RunningProcessSnapshot {
    by_exe_lower: HashMap<String, (String, Vec<u32>, Option<String>)>,
}

/// Known executable alias groups for broadcast apps that ship multiple architectures,
/// launchers, or helper binaries (e.g. vMix64.exe vs vMix.exe, obs64.exe vs obs32.exe).
const KNOWN_EXE_ALIAS_GROUPS: &[&[&str]] = &[
    &["vmix64.exe", "vmix.exe", "vmix32.exe"],
    &["obs64.exe", "obs32.exe", "obs.exe"],
    &["prismlivestudio.exe", "prismlive.exe"],
    &["streamlabs desktop.exe", "streamlabs obs.exe"],
    &["mixlr.exe", "mixlr creators.exe", "mixlr desktop.exe"],
    &["easyworship.exe", "easyworshiphelper.exe"],
    &["sambc.exe", "sambroadcaster.exe"],
    &["xsplit.core.exe", "xsplit.exe"],
    &["arena.exe", "avenue.exe"],
];

/// Normalizes an executable specification (stripping surrounding quotes or directory path)
/// to a lowercase filename for reliable matching against live OS processes.
pub fn normalize_exe_name(raw: &str) -> String {
    let trimmed = raw.trim().trim_matches('"').trim();
    let base = trimmed
        .rsplit(|c| c == '\\' || c == '/')
        .next()
        .unwrap_or(trimmed)
        .trim();
    base.to_ascii_lowercase()
}

fn candidate_exe_keys(exe_name: &str) -> Vec<String> {
    let base = normalize_exe_name(exe_name);
    if base.is_empty() {
        return Vec::new();
    }
    let mut keys = Vec::with_capacity(4);
    keys.push(base.clone());
    let with_exe = if base.ends_with(".exe") {
        base.clone()
    } else {
        let s = format!("{base}.exe");
        keys.push(s.clone());
        s
    };
    for group in KNOWN_EXE_ALIAS_GROUPS {
        if group.contains(&with_exe.as_str()) {
            for &alias in *group {
                if !keys.iter().any(|k| k == alias) {
                    keys.push(alias.to_string());
                }
            }
            break;
        }
    }
    keys
}

/// Returns true when two executable names refer to the same application (case-insensitive,
/// path-stripped, optional `.exe` suffix, and known broadcast architecture/launcher aliases).
pub fn exe_names_match(a: &str, b: &str) -> bool {
    let ka = candidate_exe_keys(a);
    if ka.is_empty() {
        return false;
    }
    let kb = candidate_exe_keys(b);
    ka.iter().any(|x| kb.iter().any(|y| x == y))
}

impl RunningProcessSnapshot {
    pub fn pids_for_exe(&self, exe_name: &str) -> &[u32] {
        for key in candidate_exe_keys(exe_name) {
            if let Some((_, pids, _)) = self.by_exe_lower.get(&key) {
                if !pids.is_empty() {
                    return pids.as_slice();
                }
            }
        }
        &[]
    }

    /// Returns total live PIDs matching `exe_name` or any known architecture/launcher alias.
    pub fn matching_pid_count(&self, exe_name: &str) -> usize {
        let mut total = 0usize;
        for key in candidate_exe_keys(exe_name) {
            if let Some((_, pids, _)) = self.by_exe_lower.get(&key) {
                total += pids.len();
            }
        }
        total
    }

    pub fn path_for_exe(&self, exe_name: &str) -> Option<&str> {
        for key in candidate_exe_keys(exe_name) {
            if let Some((_, _, Some(path))) = self.by_exe_lower.get(&key) {
                return Some(path.as_str());
            }
        }
        None
    }

    /// Builds a flat `PID -> exe_name` lookup map for the per-process capture engine.
    pub fn pid_to_exe_map(&self) -> HashMap<u32, String> {
        let mut map = HashMap::new();
        for (display, pids, _) in self.by_exe_lower.values() {
            for &pid in pids {
                map.insert(pid, display.clone());
            }
        }
        map
    }

    /// Returns deduplicated executable names suitable for the UI process picker,
    /// strictly omitting Dante/Audinate audio services and system kernel pseudo-processes.
    pub fn selectable_candidates(&self, exclusions: &ExclusionConfig) -> Vec<String> {
        let mut names = BTreeSet::new();
        for (display, pids, _) in self.by_exe_lower.values() {
            if pids.is_empty() || is_dante_process(display, exclusions) {
                continue;
            }
            let lower = display.to_ascii_lowercase();
            if lower.starts_with("svchost")
                || lower == "system"
                || lower == "registry"
                || lower == "memory compression"
                || lower == "idle"
                || lower == "[system process]"
                || lower == "werfault.exe"
                || lower == "wermgr.exe"
            {
                continue;
            }
            names.insert(display.clone());
        }
        names.into_iter().collect()
    }
}

/// Hard-enforced check ensuring Dante Virtual Soundcard and related Audinate local audio
/// processes are never placed into the WAN tunnel.
pub fn is_dante_process(exe_name: &str, exclusions: &ExclusionConfig) -> bool {
    let lower = normalize_exe_name(exe_name);
    if lower.contains("dante") || lower.contains("audinate") || lower == "conmon.exe" {
        return true;
    }
    exclusions
        .dante_processes
        .iter()
        .any(|p| normalize_exe_name(p) == lower)
}

/// Classifies an executable against mandatory Dante exclusions and live Tier 1 app rules.
pub fn classify_process(
    exe_name: &str,
    rules: &[AppRuleConfig],
    exclusions: &ExclusionConfig,
) -> TrafficClass {
    if is_dante_process(exe_name, exclusions) {
        return TrafficClass::ExcludedDante;
    }
    if rules
        .iter()
        .any(|r| r.tunneled && exe_names_match(&r.exe_name, exe_name))
    {
        return TrafficClass::Tier1Broadcast;
    }
    TrafficClass::Tier2Standard
}

/// Returns true if a rule exists for `exe_name` and the user explicitly toggled it OFF.
pub fn has_explicit_disabled_rule(exe_name: &str, rules: &[AppRuleConfig]) -> bool {
    let mut matched_any = false;
    for r in rules {
        if exe_names_match(&r.exe_name, exe_name) {
            if r.tunneled {
                return false;
            }
            matched_any = true;
        }
    }
    matched_any
}

/// Enumerates live running processes on Windows using `CreateToolhelp32Snapshot`,
/// filtering out dead/zombie processes (0 active threads or exited with a non-STILL_ACTIVE code,
/// such as a crashed OBS instance still referenced by Windows Error Reporting).
#[cfg(windows)]
pub fn scan_running_processes() -> RunningProcessSnapshot {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };

    let mut snap = RunningProcessSnapshot::default();
    unsafe {
        let handle = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if handle == INVALID_HANDLE_VALUE || handle.is_null() {
            return snap;
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;

        if Process32FirstW(handle, &mut entry) != 0 {
            loop {
                // Skip kernel idle/pseudo processes and zombie/crashed processes with 0 live threads
                if entry.th32ProcessID != 0 && entry.cntThreads > 0 {
                    let nul_pos = entry
                        .szExeFile
                        .iter()
                        .position(|&c| c == 0)
                        .unwrap_or(entry.szExeFile.len());
                    let exe = String::from_utf16_lossy(&entry.szExeFile[..nul_pos]);
                    if !exe.is_empty() {
                        let (is_alive, full_path) = inspect_windows_process(entry.th32ProcessID);
                        if is_alive {
                            let key = exe.to_ascii_lowercase();
                            let slot = snap
                                .by_exe_lower
                                .entry(key)
                                .or_insert_with(|| (exe, Vec::new(), None));
                            slot.1.push(entry.th32ProcessID);
                            if slot.2.is_none() {
                                slot.2 = full_path;
                            }
                        }
                    }
                }
                if Process32NextW(handle, &mut entry) == 0 {
                    break;
                }
            }
        }
        CloseHandle(handle);
    }
    snap
}

/// Checks whether a Windows PID is genuinely still running (`GetExitCodeProcess == STILL_ACTIVE`)
/// and extracts its full executable path in a single `OpenProcess` handle round-trip.
/// If `OpenProcess` is denied (e.g. elevated Admin vMix while agent is non-elevated), the process
/// is treated as alive because `cntThreads > 0` already confirmed it has active OS threads.
#[cfg(windows)]
fn inspect_windows_process(pid: u32) -> (bool, Option<String>) {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW,
    };

    const STILL_ACTIVE: u32 = 259;

    unsafe {
        let proc_handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if proc_handle.is_null() {
            return (true, None);
        }

        let mut exit_code: u32 = STILL_ACTIVE;
        if GetExitCodeProcess(proc_handle, &mut exit_code) != 0 && exit_code != STILL_ACTIVE {
            CloseHandle(proc_handle);
            return (false, None);
        }

        let mut buf = vec![0u16; 512];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(proc_handle, 0, buf.as_mut_ptr(), &mut len);
        CloseHandle(proc_handle);
        let path = if ok != 0 && len > 0 {
            Some(String::from_utf16_lossy(&buf[..len as usize]))
        } else {
            None
        };
        (true, path)
    }
}

#[cfg(not(windows))]
pub fn scan_running_processes() -> RunningProcessSnapshot {
    RunningProcessSnapshot::default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::AgentConfig;

    #[test]
    fn dante_is_always_excluded_even_if_configured() {
        let cfg = AgentConfig::default();
        let mut rules = cfg.apps.clone();
        rules.push(AppRuleConfig {
            display_name: "vMix".into(),
            exe_name: "vMix64.exe".into(),
            tunneled: true,
            category: "Video Production".into(),
        });
        rules.push(AppRuleConfig {
            display_name: "DVS".into(),
            exe_name: "DanteVirtualSoundcard.exe".into(),
            tunneled: true,
            category: "Audio".into(),
        });
        assert_eq!(
            classify_process("DanteVirtualSoundcard.exe", &rules, &cfg.exclusions),
            TrafficClass::ExcludedDante
        );
        assert_eq!(
            classify_process("vMix64.exe", &rules, &cfg.exclusions),
            TrafficClass::Tier1Broadcast
        );
        assert_eq!(
            classify_process("vMix.exe", &rules, &cfg.exclusions),
            TrafficClass::Tier1Broadcast
        );
        assert_eq!(
            classify_process("chrome.exe", &rules, &cfg.exclusions),
            TrafficClass::Tier2Standard
        );
    }

    #[test]
    fn matches_vmix_and_obs_aliases_and_normalized_paths() {
        let mut snap = RunningProcessSnapshot::default();
        snap.by_exe_lower.insert(
            "vmix64.exe".into(),
            (
                "vMix64.exe".into(),
                vec![4242],
                Some(r"C:\Program Files (x86)\vMix\vMix64.exe".into()),
            ),
        );

        assert_eq!(snap.pids_for_exe("vMix.exe"), &[4242]);
        assert_eq!(snap.pids_for_exe("vMix64"), &[4242]);
        assert_eq!(
            snap.pids_for_exe(r"C:\Program Files (x86)\vMix\vMix.exe"),
            &[4242]
        );
        assert_eq!(snap.matching_pid_count("vMix.exe"), 1);
        assert_eq!(
            snap.path_for_exe("vMix.exe"),
            Some(r"C:\Program Files (x86)\vMix\vMix64.exe")
        );
        assert!(exe_names_match("obs64.exe", "obs32.exe"));
        assert!(exe_names_match("PRISMLiveStudio.exe", "PRISMLive"));
    }
}
