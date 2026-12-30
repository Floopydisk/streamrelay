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

impl RunningProcessSnapshot {
    pub fn pids_for_exe(&self, exe_name: &str) -> &[u32] {
        self.by_exe_lower
            .get(&exe_name.to_ascii_lowercase())
            .map(|(_, pids, _)| pids.as_slice())
            .unwrap_or(&[])
    }

    pub fn path_for_exe(&self, exe_name: &str) -> Option<&str> {
        self.by_exe_lower
            .get(&exe_name.to_ascii_lowercase())
            .and_then(|(_, _, path)| path.as_deref())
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
        for (display, _, _) in self.by_exe_lower.values() {
            if is_dante_process(display, exclusions) {
                continue;
            }
            let lower = display.to_ascii_lowercase();
            if lower.starts_with("svchost")
                || lower == "system"
                || lower == "registry"
                || lower == "memory compression"
                || lower == "idle"
                || lower == "[system process]"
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
    let lower = exe_name.to_ascii_lowercase();
    if lower.contains("dante") || lower.contains("audinate") || lower == "conmon.exe" {
        return true;
    }
    exclusions
        .dante_processes
        .iter()
        .any(|p| p.eq_ignore_ascii_case(exe_name))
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
        .any(|r| r.tunneled && r.exe_name.eq_ignore_ascii_case(exe_name))
    {
        return TrafficClass::Tier1Broadcast;
    }
    TrafficClass::Tier2Standard
}

/// Enumerates live running processes on Windows using `CreateToolhelp32Snapshot`.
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
                let nul_pos = entry
                    .szExeFile
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(entry.szExeFile.len());
                let exe = String::from_utf16_lossy(&entry.szExeFile[..nul_pos]);
                if !exe.is_empty() {
                    let key = exe.to_ascii_lowercase();
                    let slot = snap
                        .by_exe_lower
                        .entry(key)
                        .or_insert_with(|| (exe, Vec::new(), None));
                    slot.1.push(entry.th32ProcessID);
                    if slot.2.is_none() {
                        slot.2 = query_process_image_path(entry.th32ProcessID);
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

#[cfg(windows)]
fn query_process_image_path(pid: u32) -> Option<String> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    };

    unsafe {
        let proc_handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if proc_handle.is_null() {
            return None;
        }
        let mut buf = vec![0u16; 512];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(proc_handle, 0, buf.as_mut_ptr(), &mut len);
        CloseHandle(proc_handle);
        if ok != 0 && len > 0 {
            Some(String::from_utf16_lossy(&buf[..len as usize]))
        } else {
            None
        }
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
            classify_process("chrome.exe", &rules, &cfg.exclusions),
            TrafficClass::Tier2Standard
        );
    }
}
