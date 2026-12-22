//! The gateway as a Windows service.
//!
//! It runs under its own virtual account, which can read the data directory and write only the
//! `audit` and `logs` folders in it.

use std::error::Error;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use windows_service::service::{
    Service, ServiceAccess, ServiceAction, ServiceActionType, ServiceControl, ServiceControlAccept,
    ServiceErrorControl, ServiceExitCode, ServiceFailureActions, ServiceFailureResetPeriod, ServiceInfo,
    ServiceStartType, ServiceState, ServiceStatus, ServiceType,
};
use windows_service::service_control_handler::{self, ServiceControlHandlerResult};
use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};
use windows_service::{define_windows_service, service_dispatcher};

use crate::setup::DataDir;

const NAME: &str = "RadlinkGateway";
const ACCOUNT: &str = r"NT SERVICE\RadlinkGateway";
const SYSTEM: &str = "*S-1-5-18";
const ADMINS: &str = "*S-1-5-32-544";
const NO_SUCH_SERVICE: i32 = 1060;

type Res<T> = Result<T, Box<dyn Error>>;

/// Runs a service command if the arguments ask for one.
pub fn handle(args: &[String]) -> Res<bool> {
    let has = |k: &str| args.iter().any(|a| a == k);
    if has("--service") {
        service_dispatcher::start(NAME, ffi_service_main).map_err(explain)?;
    } else if has("--install-service") {
        install(&dir(args), has("--start"))?;
    } else if has("--uninstall-service") {
        uninstall()?;
    } else {
        return Ok(false);
    }
    Ok(true)
}

fn dir(args: &[String]) -> DataDir {
    crate::data_dir(args).unwrap_or_else(|| {
        let base = std::env::var_os("ProgramData").unwrap_or_else(|| r"C:\ProgramData".into());
        DataDir(PathBuf::from(base).join("RADLINK"))
    })
}

/// The crate's own message hides the reason Windows gave.
fn explain(e: windows_service::Error) -> Box<dyn Error> {
    match e {
        windows_service::Error::Winapi(e) => e.into(),
        e => e.into(),
    }
}

// ------------------------------------------------------------------- running

define_windows_service!(ffi_service_main, service_main);

fn service_main(_: Vec<OsString>) {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
    let stop_tx = Mutex::new(Some(stop_tx));
    let handler = move |c| match c {
        ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
        ServiceControl::Stop | ServiceControl::Shutdown => {
            if let Some(tx) = stop_tx.lock().unwrap_or_else(|p| p.into_inner()).take() {
                let _ = tx.send(());
            }
            ServiceControlHandlerResult::NoError
        }
        _ => ServiceControlHandlerResult::NotImplemented,
    };
    let Ok(handle) = service_control_handler::register(NAME, handler) else { return };
    let report = move |current_state, exit_code| {
        let running = current_state == ServiceState::Running;
        let settled = running || current_state == ServiceState::Stopped;
        let _ = handle.set_service_status(ServiceStatus {
            service_type: ServiceType::OWN_PROCESS,
            current_state,
            controls_accepted: if running {
                ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN
            } else {
                ServiceControlAccept::empty()
            },
            exit_code: ServiceExitCode::ServiceSpecific(exit_code),
            checkpoint: 0,
            wait_hint: if settled { Duration::ZERO } else { Duration::from_secs(20) },
            process_id: None,
        });
    };
    report(ServiceState::StartPending, 0);
    let stop = async move {
        // An error means the handler is gone; stopping is the safe reaction.
        let _ = stop_rx.await;
        report(ServiceState::StopPending, 0);
    };
    let result = crate::run(args.clone(), stop, || report(ServiceState::Running, 0));
    let failed = result.is_err();
    if let Err(e) = result {
        // A service has no console. Only the latest problem is kept.
        let _ = std::fs::write(dir(&args).0.join("logs").join("service-error.txt"), format!("{e}\r\n"));
    }
    report(ServiceState::Stopped, failed as u32);
}

// ---------------------------------------------------------------- installing

fn install(dir: &DataDir, start: bool) -> Res<()> {
    let access = ServiceManagerAccess::CONNECT | ServiceManagerAccess::CREATE_SERVICE;
    let manager = ServiceManager::local_computer(None::<&str>, access).map_err(explain)?;
    let all = ServiceAccess::QUERY_STATUS
        | ServiceAccess::QUERY_CONFIG
        | ServiceAccess::CHANGE_CONFIG
        | ServiceAccess::START
        | ServiceAccess::STOP;
    let existing = open(&manager, all)?;
    if let Some(s) = &existing {
        stop(s)?;
    }

    // Closed to other users before any secret is written. C:\ProgramData lets everyone create
    // folders, so ownership and permissions of an existing one are not trusted.
    let logs = dir.0.join("logs");
    std::fs::create_dir_all(&logs)?;
    icacls(&dir.0, &["/setowner", ADMINS, "/T"])?;
    icacls(&dir.0, &["/reset", "/T"])?;
    let full = |who: &str| format!("{who}:(OI)(CI)F");
    icacls(&dir.0, &["/inheritance:r", "/grant:r", &full(SYSTEM), &full(ADMINS)])?;
    let made = dir.init()?;

    let exe = std::env::current_exe()?;
    let service = match existing {
        // Keeps changes the owner made to the service, such as another --addr.
        Some(s) if runs(&s, &exe) => s,
        Some(s) => {
            s.change_config(&info(exe, dir)).map_err(explain)?;
            s
        }
        None => manager.create_service(&info(exe, dir), all).map_err(explain)?,
    };
    service.set_description("Audio and PTT gateway between radios.").map_err(explain)?;
    let restart = |secs| ServiceAction { action_type: ServiceActionType::Restart, delay: Duration::from_secs(secs) };
    let give_up = ServiceAction { action_type: ServiceActionType::None, delay: Duration::ZERO };
    service
        .update_failure_actions(ServiceFailureActions {
            reset_period: ServiceFailureResetPeriod::After(Duration::from_secs(24 * 3600)),
            reboot_msg: None,
            command: None,
            actions: Some(vec![restart(5), restart(30), give_up]),
        })
        .map_err(explain)?;

    // The account exists only once the service does.
    icacls(&dir.0, &["/grant", &format!("{ACCOUNT}:(OI)(CI)RX")])?;
    for writable in [&dir.audit(), &logs] {
        icacls(writable, &["/grant", &format!("{ACCOUNT}:(OI)(CI)M")])?;
    }
    if dir.first_login().exists() {
        let only = |who: &str| format!("{who}:F");
        icacls(&dir.first_login(), &["/inheritance:r", "/grant:r", &only(SYSTEM), &only(ADMINS)])?;
    }
    println!("Service {NAME} installed. Data: {}", dir.0.display());
    if made {
        println!("The generated tokens are in {}", dir.first_login().display());
    }
    if start {
        service.start::<OsString>(&[]).map_err(explain)?;
        let state = wait(&service, |s| s != ServiceState::StartPending)?;
        if state != ServiceState::Running {
            return Err(format!("the service did not start; see {}", logs.join("service-error.txt").display()).into());
        }
        println!("Service {NAME} started.");
    }
    Ok(())
}

/// Removes the service. The data directory stays.
fn uninstall() -> Res<()> {
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT).map_err(explain)?;
    let access = ServiceAccess::QUERY_STATUS | ServiceAccess::STOP | ServiceAccess::DELETE;
    let Some(s) = open(&manager, access)? else {
        println!("Service {NAME} is not installed.");
        return Ok(());
    };
    stop(&s)?;
    s.delete().map_err(explain)?;
    println!("Service {NAME} removed.");
    Ok(())
}

fn info(exe: PathBuf, dir: &DataDir) -> ServiceInfo {
    ServiceInfo {
        name: NAME.into(),
        display_name: "RADLINK Gateway".into(),
        service_type: ServiceType::OWN_PROCESS,
        start_type: ServiceStartType::AutoStart,
        error_control: ServiceErrorControl::Normal,
        executable_path: exe,
        launch_arguments: vec!["--service".into(), "--data-dir".into(), dir.0.clone().into()],
        dependencies: vec![],
        account_name: Some(ACCOUNT.into()),
        account_password: None,
    }
}

fn runs(s: &Service, exe: &Path) -> bool {
    let command = s.query_config().map(|c| c.executable_path.to_string_lossy().to_lowercase());
    command.is_ok_and(|c| c.contains(&exe.to_string_lossy().to_lowercase()))
}

fn open(m: &ServiceManager, access: ServiceAccess) -> Res<Option<Service>> {
    match m.open_service(NAME, access) {
        Ok(s) => Ok(Some(s)),
        Err(windows_service::Error::Winapi(e)) if e.raw_os_error() == Some(NO_SUCH_SERVICE) => Ok(None),
        Err(e) => Err(explain(e)),
    }
}

fn stop(s: &Service) -> Res<()> {
    if s.query_status().map_err(explain)?.current_state != ServiceState::Stopped {
        // Fails if it is stopping already; the wait below decides.
        let _ = s.stop();
        if wait(s, |s| s == ServiceState::Stopped)? != ServiceState::Stopped {
            return Err("the service does not stop".into());
        }
    }
    Ok(())
}

/// Waits up to 30 s for a state and returns the last one seen.
fn wait(s: &Service, done: impl Fn(ServiceState) -> bool) -> Res<ServiceState> {
    let end = Instant::now() + Duration::from_secs(30);
    loop {
        let state = s.query_status().map_err(explain)?.current_state;
        if done(state) || Instant::now() >= end {
            return Ok(state);
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn icacls(path: &Path, args: &[&str]) -> Res<()> {
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    let tool = PathBuf::from(root).join("System32").join("icacls.exe");
    let out = Command::new(tool).arg(path).args(args).arg("/Q").output()?;
    if out.status.success() {
        return Ok(());
    }
    let text = String::from_utf8_lossy(&out.stderr).trim().to_string();
    Err(format!("cannot set permissions on {}: {text}", path.display()).into())
}
