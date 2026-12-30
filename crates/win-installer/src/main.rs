#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use clap::Parser;
use flate2::read::DeflateDecoder;
use slint::ComponentHandle;

slint::include_modules!();

include!(concat!(env!("OUT_DIR"), "/payload_meta.rs"));

const COMPRESSED_AGENT_EXE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/agent_payload.bin"));
const DEFAULT_AGENT_TOML: &[u8] = include_bytes!("../../../config/win-agent.toml");
const APP_ICON_ICO: &[u8] = include_bytes!("../../../deploy/windows/streambond.ico");
const APP_README: &[u8] = include_bytes!("../../../README.md");

const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
const AGENT_EXE_NAME: &str = "stream-bond-agent.exe";
const UNINSTALL_EXE_NAME: &str = "StreamBond-Uninstall.exe";
const ICON_FILE_NAME: &str = "streambond.ico";
const UNINSTALL_REG_KEY: &str =
    r"HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\StreamBond";

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Parser)]
#[command(
    name = "StreamBond-Setup",
    version,
    about = "Self-contained Windows installer for Stream.Bond Dual-ISP Broadcast Steering Agent"
)]
struct Cli {
    /// Run non-interactively without opening the setup window
    #[arg(long)]
    silent: bool,

    /// Uninstall Stream.Bond from this machine
    #[arg(long)]
    uninstall: bool,

    /// When uninstalling, also delete user configuration in %APPDATA%\StreamBond
    #[arg(long)]
    purge_config: bool,

    /// Override target installation directory
    #[arg(long)]
    install_dir: Option<PathBuf>,

    /// Do not create a Desktop shortcut
    #[arg(long)]
    no_desktop: bool,

    /// Do not create a Start Menu shortcut
    #[arg(long)]
    no_start_menu: bool,

    /// Do not launch Stream.Bond after silent install
    #[arg(long)]
    no_launch: bool,

    /// Verify embedded payload integrity and exit
    #[arg(long)]
    verify_payload: bool,
}

#[derive(Debug, Clone)]
struct InstallOptions {
    install_dir: PathBuf,
    create_desktop_shortcut: bool,
    create_start_menu_shortcut: bool,
    launch_after_install: bool,
}

fn default_install_dir() -> PathBuf {
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        PathBuf::from(local).join("Programs").join("StreamBond")
    } else {
        PathBuf::from(r"C:\StreamBond")
    }
}

fn default_config_path() -> PathBuf {
    if let Ok(appdata) = std::env::var("APPDATA") {
        PathBuf::from(appdata)
            .join("StreamBond")
            .join("win-agent.toml")
    } else {
        default_install_dir().join("win-agent.toml")
    }
}

fn decompress_and_verify_payload() -> Result<Vec<u8>> {
    if !PAYLOAD_PRESENT {
        bail!(
            "Installer binary was built without STREAM_BOND_AGENT_EXE payload. \
             Build using deploy/windows/build-installer.ps1."
        );
    }
    let mut decoder = DeflateDecoder::new(COMPRESSED_AGENT_EXE);
    let mut raw = Vec::with_capacity(PAYLOAD_RAW_SIZE);
    decoder
        .read_to_end(&mut raw)
        .context("failed to decompress embedded stream-bond-agent.exe payload")?;
    if raw.len() != PAYLOAD_RAW_SIZE {
        bail!(
            "payload size mismatch: expected {} bytes, got {}",
            PAYLOAD_RAW_SIZE,
            raw.len()
        );
    }
    let actual_crc = crc32fast::hash(&raw);
    if actual_crc != PAYLOAD_CRC32 {
        bail!(
            "payload CRC32 mismatch: expected 0x{:08X}, got 0x{:08X}",
            PAYLOAD_CRC32,
            actual_crc
        );
    }
    Ok(raw)
}

fn main() -> Result<()> {
    let cli = Cli::parse();

    if cli.verify_payload {
        let raw = decompress_and_verify_payload()?;
        println!(
            "Payload OK: {} bytes raw ({} bytes compressed), CRC32=0x{:08X}",
            raw.len(),
            COMPRESSED_AGENT_EXE.len(),
            PAYLOAD_CRC32
        );
        return Ok(());
    }

    let install_dir = cli.install_dir.clone().unwrap_or_else(default_install_dir);

    if cli.uninstall && cli.silent {
        perform_uninstall(&install_dir, cli.purge_config, |_| {})?;
        return Ok(());
    }

    if cli.silent {
        let opts = InstallOptions {
            install_dir,
            create_desktop_shortcut: !cli.no_desktop,
            create_start_menu_shortcut: !cli.no_start_menu,
            launch_after_install: !cli.no_launch,
        };
        let agent_exe = perform_install(&opts, |_, _| {})?;
        if opts.launch_after_install {
            let _ = launch_installed_agent(&agent_exe);
        }
        return Ok(());
    }

    // Interactive Slint Setup Wizard
    let ui = InstallerWindow::new()?;
    let state = ui.global::<SetupState>();
    let cfg_path = default_config_path();
    let already_installed = install_dir.join(AGENT_EXE_NAME).exists();

    state.set_app_version(APP_VERSION.into());
    state.set_install_dir(install_dir.to_string_lossy().to_string().into());
    state.set_config_path(cfg_path.to_string_lossy().to_string().into());
    state.set_already_installed(already_installed);
    state.set_create_desktop_shortcut(!cli.no_desktop);
    state.set_create_start_menu_shortcut(!cli.no_start_menu);
    state.set_launch_after_install(!cli.no_launch);

    let mb = (PAYLOAD_RAW_SIZE as f64) / (1024.0 * 1024.0);
    if PAYLOAD_PRESENT {
        state.set_payload_info(format!("Embedded x64 payload · {:.1} MB · CRC32 verified", mb).into());
    } else {
        state.set_payload_info("Placeholder build (run build-installer.ps1)".into());
    }

    if cli.uninstall {
        state.set_status_text("Click Uninstall to remove Stream.Bond from this workstation.".into());
    }

    let ui_weak = ui.as_weak();
    let actions = ui.global::<SetupActions>();

    {
        let weak = ui_weak.clone();
        actions.on_start_install(move || {
            let Some(win) = weak.upgrade() else {
                return;
            };
            let st = win.global::<SetupState>();
            let opts = InstallOptions {
                install_dir: PathBuf::from(st.get_install_dir().to_string()),
                create_desktop_shortcut: st.get_create_desktop_shortcut(),
                create_start_menu_shortcut: st.get_create_start_menu_shortcut(),
                launch_after_install: st.get_launch_after_install(),
            };
            st.set_busy(true);
            st.set_failed(false);
            st.set_progress(0.05);
            st.set_status_text("Preparing installation...".into());

            let worker_weak = weak.clone();
            std::thread::spawn(move || {
                let res = perform_install(&opts, |pct, msg| {
                    let w = worker_weak.clone();
                    let text = msg.to_string();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(win) = w.upgrade() {
                            let s = win.global::<SetupState>();
                            s.set_progress(pct);
                            s.set_status_text(text.into());
                        }
                    });
                });

                let w = worker_weak.clone();
                let should_launch = opts.launch_after_install;
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(win) = w.upgrade() {
                        let s = win.global::<SetupState>();
                        s.set_busy(false);
                        match res {
                            Ok(agent_exe) => {
                                s.set_progress(1.0);
                                s.set_finished(true);
                                s.set_already_installed(true);
                                s.set_status_text(
                                    format!(
                                        "Stream.Bond v{} installed cleanly to {}.",
                                        APP_VERSION,
                                        opts.install_dir.display()
                                    )
                                    .into(),
                                );
                                if should_launch {
                                    let _ = launch_installed_agent(&agent_exe);
                                }
                            }
                            Err(err) => {
                                s.set_failed(true);
                                s.set_status_text(format!("Installation failed: {err:#}").into());
                            }
                        }
                    }
                });
            });
        });
    }

    {
        let weak = ui_weak.clone();
        let purge = cli.purge_config;
        actions.on_start_uninstall(move || {
            let Some(win) = weak.upgrade() else {
                return;
            };
            let st = win.global::<SetupState>();
            let dir = PathBuf::from(st.get_install_dir().to_string());
            st.set_busy(true);
            st.set_failed(false);
            st.set_progress(0.15);
            st.set_status_text("Removing Stream.Bond...".into());

            let worker_weak = weak.clone();
            std::thread::spawn(move || {
                let res = perform_uninstall(&dir, purge, |msg| {
                    let w = worker_weak.clone();
                    let text = msg.to_string();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(win) = w.upgrade() {
                            win.global::<SetupState>().set_status_text(text.into());
                        }
                    });
                });
                let w = worker_weak.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(win) = w.upgrade() {
                        let s = win.global::<SetupState>();
                        s.set_busy(false);
                        match res {
                            Ok(()) => {
                                s.set_progress(1.0);
                                s.set_finished(true);
                                s.set_already_installed(false);
                                s.set_status_text(
                                    "Stream.Bond has been uninstalled. User config in %APPDATA%\\StreamBond was preserved.".into(),
                                );
                            }
                            Err(err) => {
                                s.set_failed(true);
                                s.set_status_text(format!("Uninstall failed: {err:#}").into());
                            }
                        }
                    }
                });
            });
        });
    }

    {
        let weak = ui_weak.clone();
        actions.on_launch_app(move || {
            if let Some(win) = weak.upgrade() {
                let dir = PathBuf::from(win.global::<SetupState>().get_install_dir().to_string());
                let exe = dir.join(AGENT_EXE_NAME);
                let _ = launch_installed_agent(&exe);
                let _ = win.hide();
            }
        });
    }

    {
        let weak = ui_weak;
        actions.on_close_setup(move || {
            if let Some(win) = weak.upgrade() {
                let _ = win.hide();
            }
        });
    }

    ui.run()?;
    Ok(())
}

fn perform_install<F>(opts: &InstallOptions, mut on_progress: F) -> Result<PathBuf>
where
    F: FnMut(f32, &str),
{
    on_progress(0.10, "Stopping any running Stream.Bond instance...");
    stop_running_agent();

    on_progress(0.25, "Decompressing & verifying embedded agent binary (CRC32)...");
    let agent_bytes = decompress_and_verify_payload()?;

    on_progress(0.45, "Creating installation folder and writing binaries...");
    fs::create_dir_all(&opts.install_dir).with_context(|| {
        format!(
            "failed to create install directory {}",
            opts.install_dir.display()
        )
    })?;

    let agent_exe_path = opts.install_dir.join(AGENT_EXE_NAME);
    fs::write(&agent_exe_path, &agent_bytes)
        .with_context(|| format!("failed to write {}", agent_exe_path.display()))?;

    let icon_path = opts.install_dir.join(ICON_FILE_NAME);
    fs::write(&icon_path, APP_ICON_ICO)
        .with_context(|| format!("failed to write {}", icon_path.display()))?;

    let readme_path = opts.install_dir.join("README.md");
    let _ = fs::write(&readme_path, APP_README);

    // Copy this installer into the install directory so Add/Remove Programs can invoke --uninstall
    let uninstall_exe_path = opts.install_dir.join(UNINSTALL_EXE_NAME);
    if let Ok(current_exe) = std::env::current_exe() {
        if current_exe != uninstall_exe_path {
            let _ = fs::copy(&current_exe, &uninstall_exe_path);
        }
    }

    on_progress(0.65, "Ensuring user configuration exists in %APPDATA%\\StreamBond...");
    let cfg_path = default_config_path();
    if !cfg_path.exists() {
        if let Some(parent) = cfg_path.parent() {
            fs::create_dir_all(parent).ok();
        }
        fs::write(&cfg_path, DEFAULT_AGENT_TOML)
            .with_context(|| format!("failed to write default config {}", cfg_path.display()))?;
    }

    if opts.create_start_menu_shortcut {
        on_progress(0.78, "Creating Start Menu shortcut...");
        if let Some(lnk) = start_menu_shortcut_path() {
            if let Some(parent) = lnk.parent() {
                let _ = fs::create_dir_all(parent);
            }
            create_windows_shortcut(&lnk, &agent_exe_path, &opts.install_dir)?;
        }
    }

    if opts.create_desktop_shortcut {
        on_progress(0.86, "Creating Desktop shortcut...");
        if let Some(lnk) = desktop_shortcut_path() {
            create_windows_shortcut(&lnk, &agent_exe_path, &opts.install_dir)?;
        }
    }

    if opts.create_start_menu_shortcut {
        on_progress(0.94, "Registering Windows Installed Apps entry...");
        let size_kb = (agent_bytes.len() / 1024).max(1) as u32;
        register_uninstall_entry(&opts.install_dir, &agent_exe_path, &uninstall_exe_path, size_kb)?;
    }

    notify_shell_icon_cache_refresh();
    on_progress(1.0, "Installation complete.");
    Ok(agent_exe_path)
}

fn perform_uninstall<F>(install_dir: &Path, purge_config: bool, mut on_status: F) -> Result<()>
where
    F: FnMut(&str),
{
    on_status("Stopping running Stream.Bond instance...");
    stop_running_agent();

    on_status("Removing shortcuts...");
    if let Some(lnk) = desktop_shortcut_path() {
        let _ = fs::remove_file(lnk);
    }
    if let Some(lnk) = start_menu_shortcut_path() {
        let _ = fs::remove_file(lnk);
    }

    on_status("Removing Windows Installed Apps registry entry...");
    let _ = hidden_command("reg.exe")
        .args(["delete", UNINSTALL_REG_KEY, "/f"])
        .status();

    on_status("Deleting installed files...");
    let _ = fs::remove_file(install_dir.join(AGENT_EXE_NAME));
    let _ = fs::remove_file(install_dir.join(ICON_FILE_NAME));
    let _ = fs::remove_file(install_dir.join("README.md"));

    // If not currently executing out of install_dir, remove uninstaller & directory directly
    let current_exe = std::env::current_exe().ok();
    let uninstall_exe = install_dir.join(UNINSTALL_EXE_NAME);
    if current_exe.as_deref() != Some(uninstall_exe.as_path()) {
        let _ = fs::remove_file(&uninstall_exe);
        let _ = fs::remove_dir(install_dir);
    } else {
        // Schedule self-cleanup right after this process exits
        let _ = hidden_command("cmd.exe")
            .args([
                "/C",
                "ping 127.0.0.1 -n 3 > nul & del /f /q \"%SB_SELF%\" & rmdir \"%SB_DIR%\"",
            ])
            .env("SB_SELF", &uninstall_exe)
            .env("SB_DIR", install_dir)
            .spawn();
    }

    if purge_config {
        on_status("Removing user configuration...");
        let cfg = default_config_path();
        if let Some(parent) = cfg.parent() {
            let _ = fs::remove_dir_all(parent);
        }
    }

    notify_shell_icon_cache_refresh();
    Ok(())
}

fn stop_running_agent() {
    #[cfg(windows)]
    {
        let _ = hidden_command("taskkill.exe")
            .args(["/IM", AGENT_EXE_NAME, "/F"])
            .status();
        std::thread::sleep(std::time::Duration::from_millis(300));
    }
}

fn launch_installed_agent(agent_exe: &Path) -> Result<()> {
    let mut cmd = Command::new(agent_exe);
    if let Some(dir) = agent_exe.parent() {
        cmd.current_dir(dir);
    }
    cmd.spawn()
        .with_context(|| format!("failed to launch {}", agent_exe.display()))?;
    Ok(())
}

fn start_menu_shortcut_path() -> Option<PathBuf> {
    std::env::var("APPDATA").ok().map(|appdata| {
        PathBuf::from(appdata)
            .join("Microsoft")
            .join("Windows")
            .join("Start Menu")
            .join("Programs")
            .join("Stream.Bond.lnk")
    })
}

fn desktop_shortcut_path() -> Option<PathBuf> {
    std::env::var("USERPROFILE")
        .ok()
        .map(|profile| PathBuf::from(profile).join("Desktop").join("Stream.Bond.lnk"))
}

fn create_windows_shortcut(
    lnk_path: &Path,
    target_exe: &Path,
    working_dir: &Path,
) -> Result<()> {
    #[cfg(windows)]
    {
        let icon_loc = format!("{},0", target_exe.display());
        let script = r#"
$ws = New-Object -ComObject WScript.Shell
$sc = $ws.CreateShortcut($env:SB_LNK)
$sc.TargetPath = $env:SB_TARGET
$sc.WorkingDirectory = $env:SB_WORKDIR
$sc.IconLocation = $env:SB_ICON
$sc.Description = 'Stream.Bond Dual-ISP Broadcast Steering Console'
$sc.Save()
"#;
        let status = hidden_command("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-Command",
                script,
            ])
            .env("SB_LNK", lnk_path)
            .env("SB_TARGET", target_exe)
            .env("SB_WORKDIR", working_dir)
            .env("SB_ICON", icon_loc)
            .status()
            .context("failed to run PowerShell to create Windows shortcut")?;
        if !status.success() {
            bail!("shortcut creation failed for {}", lnk_path.display());
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (lnk_path, target_exe, working_dir);
    }
    Ok(())
}

fn register_uninstall_entry(
    install_dir: &Path,
    agent_exe: &Path,
    uninstall_exe: &Path,
    estimated_size_kb: u32,
) -> Result<()> {
    #[cfg(windows)]
    {
        let uninstall_cmd = format!("\"{}\" --uninstall", uninstall_exe.display());
        let quiet_cmd = format!("\"{}\" --uninstall --silent", uninstall_exe.display());
        let display_icon = format!("{},0", agent_exe.display());
        let entries = [
            ("DisplayName", "REG_SZ", "Stream.Bond".to_string()),
            ("DisplayVersion", "REG_SZ", APP_VERSION.to_string()),
            ("Publisher", "REG_SZ", "Stream.Bond".to_string()),
            (
                "InstallLocation",
                "REG_SZ",
                install_dir.to_string_lossy().to_string(),
            ),
            ("DisplayIcon", "REG_SZ", display_icon),
            ("UninstallString", "REG_SZ", uninstall_cmd),
            ("QuietUninstallString", "REG_SZ", quiet_cmd),
            ("EstimatedSize", "REG_DWORD", estimated_size_kb.to_string()),
            ("NoModify", "REG_DWORD", "1".to_string()),
            ("NoRepair", "REG_DWORD", "1".to_string()),
        ];

        for (name, kind, val) in entries {
            let status = hidden_command("reg.exe")
                .args([
                    "add",
                    UNINSTALL_REG_KEY,
                    "/v",
                    name,
                    "/t",
                    kind,
                    "/d",
                    &val,
                    "/f",
                ])
                .status()
                .with_context(|| format!("failed to register uninstall value '{name}'"))?;
            if !status.success() {
                bail!("reg.exe failed while writing uninstall key '{name}'");
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (install_dir, agent_exe, uninstall_exe, estimated_size_kb);
    }
    Ok(())
}

fn notify_shell_icon_cache_refresh() {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::UI::Shell::{SHCNE_ASSOCCHANGED, SHCNF_IDLIST, SHChangeNotify};
        SHChangeNotify(
            SHCNE_ASSOCCHANGED as i32,
            SHCNF_IDLIST,
            std::ptr::null(),
            std::ptr::null(),
        );
    }
}

fn hidden_command(program: &str) -> Command {
    let mut cmd = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}
