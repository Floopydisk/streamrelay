use std::ffi::c_void;
use std::path::PathBuf;
use std::ptr;
use std::sync::{Arc, Mutex, OnceLock};

use anyhow::{Context, Result, bail};
use linux_relay::{
    LiveRelayController, RelayConfig, print_startup_auth_notice, spawn_relay_config_watcher,
    start_relay_with_options,
};
use tokio::sync::watch;
use tracing::{error, info, warn};
use windows_sys::Win32::Foundation::{ERROR_CALL_NOT_IMPLEMENTED, ERROR_SUCCESS, GetLastError};
use windows_sys::Win32::System::Services::{
    RegisterServiceCtrlHandlerExW, SERVICE_ACCEPT_PARAMCHANGE, SERVICE_ACCEPT_SHUTDOWN,
    SERVICE_ACCEPT_STOP, SERVICE_CONTROL_INTERROGATE, SERVICE_CONTROL_PARAMCHANGE,
    SERVICE_CONTROL_SHUTDOWN, SERVICE_CONTROL_STOP, SERVICE_RUNNING, SERVICE_START_PENDING,
    SERVICE_STATUS, SERVICE_STATUS_HANDLE, SERVICE_STOP_PENDING, SERVICE_STOPPED,
    SERVICE_TABLE_ENTRYW, SERVICE_WIN32_OWN_PROCESS, SetServiceStatus,
    StartServiceCtrlDispatcherW,
};

pub const SERVICE_NAME: &str = "StreamBondRelay";

struct ServiceLaunchParams {
    config_path: PathBuf,
    bind_override: Option<String>,
    auth_token_override: Option<String>,
    health_bind_override: Option<String>,
}

#[derive(Default)]
struct ServiceRuntimeState {
    status_handle: usize,
    current_state: u32,
    shutdown_tx: Option<watch::Sender<bool>>,
    controller: Option<Arc<LiveRelayController>>,
}

static LAUNCH_PARAMS: OnceLock<ServiceLaunchParams> = OnceLock::new();
static RUNTIME_STATE: OnceLock<Mutex<ServiceRuntimeState>> = OnceLock::new();

fn runtime_state() -> &'static Mutex<ServiceRuntimeState> {
    RUNTIME_STATE.get_or_init(|| Mutex::new(ServiceRuntimeState::default()))
}

fn wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn report_status(
    handle_raw: usize,
    current_state: u32,
    win32_exit_code: u32,
    check_point: u32,
    wait_hint: u32,
) {
    if handle_raw == 0 {
        return;
    }
    let controls_accepted = if current_state == SERVICE_RUNNING {
        SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN | SERVICE_ACCEPT_PARAMCHANGE
    } else {
        0
    };
    let status = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: current_state,
        dwControlsAccepted: controls_accepted,
        dwWin32ExitCode: win32_exit_code,
        dwServiceSpecificExitCode: 0,
        dwCheckPoint: check_point,
        dwWaitHint: wait_hint,
    };
    unsafe {
        let _ = SetServiceStatus(handle_raw as SERVICE_STATUS_HANDLE, &status);
    }
}

/// Connects this process to the Windows Service Control Manager (SCM) and blocks
/// until the service stops.
pub fn run_windows_service(
    config_path: PathBuf,
    bind_override: Option<String>,
    auth_token_override: Option<String>,
    health_bind_override: Option<String>,
) -> Result<()> {
    let _ = LAUNCH_PARAMS.set(ServiceLaunchParams {
        config_path,
        bind_override,
        auth_token_override,
        health_bind_override,
    });

    let mut svc_name = wide_null(SERVICE_NAME);
    let table = [
        SERVICE_TABLE_ENTRYW {
            lpServiceName: svc_name.as_mut_ptr(),
            lpServiceProc: Some(service_main),
        },
        SERVICE_TABLE_ENTRYW {
            lpServiceName: ptr::null_mut(),
            lpServiceProc: None,
        },
    ];

    let ok = unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) };
    if ok == 0 {
        let err = unsafe { GetLastError() };
        bail!(
            "StartServiceCtrlDispatcherW failed (Win32 error {err}). \
             Run without --service for interactive console mode, or start via Services / setup-relay.ps1."
        );
    }
    Ok(())
}

unsafe extern "system" fn service_ctrl_handler(
    control: u32,
    _event_type: u32,
    _event_data: *mut c_void,
    _context: *mut c_void,
) -> u32 {
    match control {
        SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => {
            let (handle_raw, tx) = {
                let mut guard = runtime_state().lock().unwrap();
                guard.current_state = SERVICE_STOP_PENDING;
                (guard.status_handle, guard.shutdown_tx.clone())
            };
            report_status(handle_raw, SERVICE_STOP_PENDING, ERROR_SUCCESS, 1, 10_000);
            if let Some(tx) = tx {
                let _ = tx.send(true);
            }
            ERROR_SUCCESS
        }
        SERVICE_CONTROL_PARAMCHANGE => {
            // Native Windows Service equivalent of SIGHUP (`sc.exe paramchange StreamBondRelay`).
            let controller = {
                let guard = runtime_state().lock().unwrap();
                guard.controller.clone()
            };
            if let Some(ctrl) = controller {
                match ctrl.reload_from_disk() {
                    Ok(()) => info!("Windows Service PARAMCHANGE triggered live config reload"),
                    Err(err) => {
                        warn!("Windows Service PARAMCHANGE reload failed (keeping existing config): {err:#}");
                    }
                }
            }
            ERROR_SUCCESS
        }
        SERVICE_CONTROL_INTERROGATE => {
            let (handle_raw, cur_state) = {
                let guard = runtime_state().lock().unwrap();
                (guard.status_handle, guard.current_state)
            };
            report_status(handle_raw, cur_state, ERROR_SUCCESS, 0, 0);
            ERROR_SUCCESS
        }
        _ => ERROR_CALL_NOT_IMPLEMENTED,
    }
}

unsafe extern "system" fn service_main(_argc: u32, _argv: *mut *mut u16) {
    let svc_name = wide_null(SERVICE_NAME);
    let status_handle = unsafe {
        RegisterServiceCtrlHandlerExW(svc_name.as_ptr(), Some(service_ctrl_handler), ptr::null())
    };
    if status_handle.is_null() {
        error!("RegisterServiceCtrlHandlerExW failed");
        return;
    }
    let handle_raw = status_handle as usize;
    {
        let mut guard = runtime_state().lock().unwrap();
        guard.status_handle = handle_raw;
        guard.current_state = SERVICE_START_PENDING;
    }
    report_status(handle_raw, SERVICE_START_PENDING, ERROR_SUCCESS, 1, 10_000);

    let exit_code = match run_service_runtime(handle_raw) {
        Ok(()) => ERROR_SUCCESS,
        Err(err) => {
            error!("StreamBondRelay Windows Service exited with error: {err:#}");
            1
        }
    };

    {
        let mut guard = runtime_state().lock().unwrap();
        guard.shutdown_tx = None;
        guard.controller = None;
        guard.current_state = SERVICE_STOPPED;
    }
    report_status(handle_raw, SERVICE_STOPPED, exit_code, 0, 0);
}

fn run_service_runtime(handle_raw: usize) -> Result<()> {
    let params = LAUNCH_PARAMS
        .get()
        .context("missing service launch parameters")?;

    let loaded = RelayConfig::load_with_env_overrides(
        &params.config_path,
        params.bind_override.as_deref(),
        params.auth_token_override.as_deref(),
        params.health_bind_override.as_deref(),
    )?;
    print_startup_auth_notice(&loaded);
    let config = loaded.config;

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("failed to start Tokio runtime for Windows Service")?;

    rt.block_on(async move {
        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
        let running = start_relay_with_options(
            config,
            Some(params.config_path.clone()),
            loaded.env_auth_override.clone(),
            shutdown_rx.clone(),
        )
        .await?;

        if loaded.config_exists_on_disk {
            if let Err(err) = spawn_relay_config_watcher(
                params.config_path.clone(),
                Arc::clone(&running.controller),
                shutdown_rx.clone(),
            ) {
                warn!("could not start relay config file watcher ({err:#}); remote RPC and sc paramchange remain active");
            }
        }

        {
            let mut guard = runtime_state().lock().unwrap();
            guard.shutdown_tx = Some(shutdown_tx);
            guard.controller = Some(Arc::clone(&running.controller));
            guard.current_state = SERVICE_RUNNING;
        }
        report_status(handle_raw, SERVICE_RUNNING, ERROR_SUCCESS, 0, 0);
        info!(
            local_addr = %running.local_addr,
            health_addr = running
                .health_addr
                .map(|a| format!("http://{a}/health"))
                .unwrap_or_else(|| "disabled".into()),
            config = %params.config_path.display(),
            "StreamBondRelay Windows Service running (live disk hot-reload + health endpoint + remote RPC armed)"
        );

        loop {
            if *shutdown_rx.borrow() {
                break;
            }
            if shutdown_rx.changed().await.is_err() {
                break;
            }
        }

        info!("StreamBondRelay Windows Service stopping — draining active streams");
        let _ = running.join_handle.await;
        info!("StreamBondRelay Windows Service stopped cleanly");
        Ok(())
    })
}
