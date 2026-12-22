//! Finding out whether an update may be installed now, installing it, and going back if it fails.

use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use windows_service::service::{Service, ServiceAccess, ServiceState};
use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};

use crate::feed::{self, Res, Version};

const TASK: &str = "RADLINK Update";
const SERVICE: &str = "RadlinkGateway";
/// Programs with a user in front of them. They are never closed for an update.
const INTERACTIVE: [&str; 2] = ["radlink-desktop.exe", "radlink-web.exe"];
const RETRY_FAILED: Duration = Duration::from_secs(24 * 3600);

struct Folders {
    app: PathBuf,
    /// Inside the program folder, so only administrators can write there.
    work: PathBuf,
}

impl Folders {
    fn new() -> Res<Self> {
        let app = std::env::current_exe()?.parent().ok_or("no program folder")?.to_path_buf();
        Ok(Self { work: app.join("update"), app })
    }

    fn installed(&self) -> Res<Version> {
        let f = self.app.join("version.txt");
        Ok(fs::read_to_string(&f).map_err(|e| format!("{}: {e}", f.display()))?.parse()?)
    }

    fn log(&self, text: &str) {
        println!("{text}");
        let path = self.work.join("update.log");
        if fs::metadata(&path).is_ok_and(|m| m.len() > 1_000_000) {
            let _ = fs::rename(&path, self.work.join("update.old.log"));
        }
        let secs = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
            let _ = write!(f, "{secs} {text}\r\n");
        }
    }
}

fn system32(tool: &str) -> PathBuf {
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    PathBuf::from(root).join("System32").join(tool)
}

// -------------------------------------------------------------------- the task

/// Shortly after start-up and every hour. A run missed without a network is made up for as soon as
/// there is one. The random delay keeps all computers from asking at the same moment.
const TASK_XML: &str = r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.3" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo><Description>Installs signed RADLINK updates from GitHub.</Description></RegistrationInfo>
  <Triggers>
    <BootTrigger><Delay>PT2M</Delay></BootTrigger>
    <TimeTrigger>
      <Repetition><Interval>PT1H</Interval></Repetition>
      <StartBoundary>2026-01-01T00:00:00</StartBoundary>
      <RandomDelay>PT15M</RandomDelay>
    </TimeTrigger>
  </Triggers>
  <Principals><Principal id="Author"><UserId>S-1-5-18</UserId><RunLevel>HighestAvailable</RunLevel></Principal></Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <StartWhenAvailable>true</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>true</RunOnlyIfNetworkAvailable>
    <ExecutionTimeLimit>PT2H</ExecutionTimeLimit>
  </Settings>
  <Actions Context="Author"><Exec><Command>EXE</Command><Arguments>--update</Arguments></Exec></Actions>
</Task>
"#;

fn schtasks(args: &[&str]) -> Res<()> {
    let out = Command::new(system32("schtasks.exe")).args(args).output()?;
    if out.status.success() {
        return Ok(());
    }
    Err(format!("schtasks: {}", String::from_utf8_lossy(&out.stderr).trim()).into())
}

pub fn install_task() -> Res<()> {
    let f = Folders::new()?;
    fs::create_dir_all(&f.work)?;
    let exe = std::env::current_exe()?.display().to_string();
    let xml = TASK_XML.replace("EXE", &format!("\"{}\"", exe.replace('&', "&amp;")));
    let path = f.work.join("task.xml");
    let utf16: Vec<u8> = std::iter::once(0xFEFF).chain(xml.encode_utf16()).flat_map(u16::to_le_bytes).collect();
    fs::write(&path, utf16)?;
    let result = schtasks(&["/Create", "/F", "/TN", TASK, "/XML", &path.display().to_string()]);
    let _ = fs::remove_file(&path);
    result
}

pub fn remove_task() -> Res<()> {
    if schtasks(&["/Query", "/TN", TASK]).is_err() {
        return Ok(());
    }
    schtasks(&["/Delete", "/F", "/TN", TASK])
}

// ----------------------------------------------------------------- the service

fn service() -> Option<Service> {
    let m = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT).ok()?;
    m.open_service(SERVICE, ServiceAccess::QUERY_STATUS | ServiceAccess::START | ServiceAccess::STOP).ok()
}

fn running(s: &Service) -> bool {
    s.query_status().is_ok_and(|s| s.current_state == ServiceState::Running)
}

fn reach(s: &Service, state: ServiceState) -> bool {
    let end = Instant::now() + Duration::from_secs(30);
    loop {
        if s.query_status().is_ok_and(|s| s.current_state == state) {
            return true;
        }
        if Instant::now() >= end {
            return false;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

// ------------------------------------------------------------------ the update

/// Why now is a bad moment, if it is one.
fn busy(f: &Folders, agent: &ureq::Agent) -> Option<String> {
    for name in INTERACTIVE {
        // Windows refuses write access to a running program.
        let open = OpenOptions::new().write(true).share_mode(7).open(f.app.join(name));
        if open.is_err_and(|e| e.kind() != std::io::ErrorKind::NotFound) {
            return Some(format!("{name} is in use"));
        }
    }
    // Only the default address is asked. Elsewhere the service still releases PTT when it stops.
    let request = agent.get("http://127.0.0.1:8100/readyz").config().http_status_as_error(false);
    let answer = request.timeout_global(Some(Duration::from_secs(5))).build().call();
    let text = answer.ok()?.body_mut().read_to_string().ok()?;
    let v: serde_json::Value = serde_json::from_str(&text).ok()?;
    (v["transmitting"] == true).then(|| "a radio is transmitting".into())
}

pub fn update(feed: &str, key: &str) -> Res<()> {
    let f = Folders::new()?;
    fs::create_dir_all(&f.work)?;
    let result = try_update(&f, feed, key);
    if let Err(e) = &result {
        f.log(&format!("update failed: {e}"));
    }
    result
}

fn try_update(f: &Folders, feed: &str, key: &str) -> Res<()> {
    if key.trim().is_empty() {
        return Err("this build has no update key, so it cannot check updates".into());
    }
    let agent = feed::agent();
    let installed = f.installed()?;
    let Some(release) = feed::newer(&agent, feed, key, installed)? else {
        f.log(&format!("{installed} is up to date"));
        return Ok(());
    };
    let version = release.version().to_string();
    let failed = f.work.join("failed.txt");
    let recent = fs::metadata(&failed).and_then(|m| m.modified()).is_ok_and(|t| {
        // A clock that was set back counts as recent.
        t.elapsed().map_or(true, |age| age < RETRY_FAILED)
    });
    if recent && fs::read_to_string(&failed).is_ok_and(|v| v == version) {
        f.log(&format!("{version} failed before and is tried again a day later"));
        return Ok(());
    }
    if let Some(why) = busy(f, &agent) {
        f.log(&format!("{version} is available but has to wait: {why}"));
        return Ok(());
    }
    let setup = f.work.join(feed::SETUP);
    feed::download(&agent, feed, &release, &setup)?;
    // The download can take a while.
    if let Some(why) = busy(f, &agent) {
        f.log(&format!("{version} is available but has to wait: {why}"));
        return Ok(());
    }

    f.log(&format!("installing {version} over {installed}"));
    let was_running = service().is_some_and(|s| running(&s));
    let previous = f.work.join("previous");
    copy_programs(&f.app, &previous)?;
    step_aside(f)?;
    let result = install(f, &setup, was_running);
    let _ = fs::remove_file(&setup);
    match result {
        Ok(()) => {
            let _ = fs::remove_file(&failed);
            f.log(&format!("{version} is installed"));
            Ok(())
        }
        Err(e) => {
            let _ = fs::write(&failed, &version);
            let back = go_back(f, &previous, was_running);
            let how = back.map_or_else(|e| format!("going back failed too: {e}"), |()| format!("{installed} is back"));
            Err(format!("{version} does not work: {e}; {how}").into())
        }
    }
}

/// The installer cannot replace a running program, but Windows lets it be renamed.
fn step_aside(f: &Folders) -> Res<()> {
    let me = std::env::current_exe()?;
    let (copy, old) = (f.work.join("new.exe"), f.work.join("running.exe"));
    fs::copy(&me, &copy)?;
    let _ = fs::remove_file(&old);
    fs::rename(&me, &old)?;
    fs::rename(&copy, &me)?;
    Ok(())
}

fn install(f: &Folders, setup: &Path, was_running: bool) -> Res<()> {
    let mut log = OsString::from("/LOG=");
    log.push(f.work.join("setup.log"));
    let status = Command::new(setup)
        .args(["/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART", "/NOCLOSEAPPLICATIONS"])
        .arg(log)
        .status()?;
    if !status.success() {
        return Err(format!("the installer ended with {status}").into());
    }
    if was_running {
        // Long enough to notice a program that starts and then falls over.
        std::thread::sleep(Duration::from_secs(15));
        if !service().is_some_and(|s| running(&s)) {
            return Err("the gateway does not keep running".into());
        }
    }
    Ok(())
}

fn go_back(f: &Folders, previous: &Path, start: bool) -> Res<()> {
    let s = service();
    if let Some(s) = &s {
        let _ = s.stop();
        if !reach(s, ServiceState::Stopped) {
            return Err("the service does not stop".into());
        }
    }
    // The updater itself may be running from a file the installer has just replaced.
    copy_programs(previous, &f.app)?;
    if let (Some(s), true) = (&s, start) {
        s.start::<OsString>(&[])?;
        if !reach(s, ServiceState::Running) {
            return Err("the service does not start".into());
        }
    }
    Ok(())
}

/// Copies the files directly inside `from`, without the uninstaller, which belongs to the installer.
fn copy_programs(from: &Path, to: &Path) -> Res<()> {
    fs::create_dir_all(to)?;
    for e in fs::read_dir(from)? {
        let e = e?;
        let name = e.file_name();
        if e.file_type()?.is_file() && !name.to_string_lossy().to_lowercase().starts_with("unins") {
            fs::copy(e.path(), to.join(&name)).map_err(|e| format!("{}: {e}", name.to_string_lossy()))?;
        }
    }
    Ok(())
}
