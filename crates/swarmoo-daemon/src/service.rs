use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use parking_lot::Mutex;
use swarmoo_core::SwarmooPaths;

pub struct AntiSleepController {
    enable_os_inhibit: bool,
    state: Mutex<AntiSleepState>,
}

#[derive(Default)]
struct AntiSleepState {
    holders: usize,
    child: Option<Child>,
}

impl Default for AntiSleepController {
    fn default() -> Self {
        Self::new(true)
    }
}

#[cfg(windows)]
const ES_CONTINUOUS: u32 = 0x8000_0000;
#[cfg(windows)]
const ES_SYSTEM_REQUIRED: u32 = 0x0000_0001;

#[cfg(windows)]
unsafe extern "system" {
    fn SetThreadExecutionState(es_flags: u32) -> u32;
}

impl AntiSleepController {
    pub fn new(enable_os_inhibit: bool) -> Self {
        Self {
            enable_os_inhibit,
            state: Mutex::new(AntiSleepState::default()),
        }
    }

    pub fn acquire(&self) {
        let mut g = self.state.lock();
        g.holders += 1;
        if self.enable_os_inhibit && g.holders == 1 && g.child.is_none() {
            #[cfg(windows)]
            unsafe {
                let _ = SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED);
            }
            g.child = spawn_inhibitor();
        }
    }

    pub fn release(&self) {
        let mut g = self.state.lock();
        if g.holders == 0 {
            return;
        }
        g.holders -= 1;
        if g.holders == 0 {
            #[cfg(windows)]
            if self.enable_os_inhibit {
                unsafe {
                    let _ = SetThreadExecutionState(ES_CONTINUOUS);
                }
            }
            if let Some(mut child) = g.child.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }

    pub fn is_active(&self) -> bool {
        self.state.lock().holders > 0
    }
}

impl Drop for AntiSleepController {
    fn drop(&mut self) {
        #[cfg(windows)]
        if self.enable_os_inhibit {
            unsafe {
                let _ = SetThreadExecutionState(ES_CONTINUOUS);
            }
        }
        if let Some(mut child) = self.state.lock().child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn spawn_inhibitor() -> Option<Child> {
    #[cfg(target_os = "macos")]
    {
        return Command::new("caffeinate")
            .args(["-i"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .ok();
    }
    #[cfg(target_os = "linux")]
    {
        return Command::new("systemd-inhibit")
            .args([
                "--what=idle:sleep",
                "--who=swarmoo",
                "--why=active bot session",
                "sleep",
                "infinity",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .ok();
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        None
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceDescriptor {
    pub platform: &'static str,
    pub unit_path: PathBuf,
    pub content: String,
}

pub fn render_service_unit(platform: &str, exe: &Path, paths: &SwarmooPaths) -> ServiceDescriptor {
    let exe_s = exe.to_string_lossy();
    let home_s = paths.home().to_string_lossy();
    match platform {
        "macos" => ServiceDescriptor {
            platform: "macos",
            unit_path: paths
                .home()
                .join("service")
                .join("com.swarmoo.daemon.plist"),
            content: format!(
                r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>com.swarmoo.daemon</string>
  <key>ProgramArguments</key>
  <array>
    <string>{exe_s}</string>
    <string>daemon</string>
    <string>run</string>
  </array>
  <key>EnvironmentVariables</key>
  <dict><key>SWARMOO_HOME</key><string>{home_s}</string></dict>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><true/>
</dict>
</plist>
"#
            ),
        },
        "windows" => ServiceDescriptor {
            platform: "windows",
            unit_path: paths.home().join("service").join("swarmoo-task.xml"),
            content: format!(
                r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <Actions><Exec><Command>{exe_s}</Command><Arguments>daemon run</Arguments></Exec></Actions>
</Task>
"#
            ),
        },
        _ => ServiceDescriptor {
            platform: "linux",
            unit_path: paths.home().join("service").join("swarmoo.service"),
            content: format!(
                "[Unit]\nDescription=Swarmoo Headless Orchestration Daemon\n\n[Service]\nEnvironment=SWARMOO_HOME={home_s}\nExecStart={exe_s} daemon run\nRestart=on-failure\n\n[Install]\nWantedBy=default.target\n"
            ),
        },
    }
}

fn current_platform() -> &'static str {
    if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(target_os = "windows") {
        "windows"
    } else {
        "linux"
    }
}

pub fn install_service(paths: &SwarmooPaths) -> anyhow::Result<PathBuf> {
    let exe = std::env::current_exe()?;
    let desc = render_service_unit(current_platform(), &exe, paths);
    if let Some(parent) = desc.unit_path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&desc.unit_path, desc.content)?;
    Ok(desc.unit_path)
}

pub fn uninstall_service(paths: &SwarmooPaths) -> anyhow::Result<()> {
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("swarmoo"));
    let desc = render_service_unit(current_platform(), &exe, paths);
    if desc.unit_path.exists() {
        fs::remove_file(&desc.unit_path)?;
    }
    Ok(())
}
