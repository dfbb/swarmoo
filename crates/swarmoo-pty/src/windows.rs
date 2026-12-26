use std::ffi::c_void;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use windows::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows::Win32::Storage::FileSystem::{ReadFile, WriteFile};
use windows::Win32::System::Console::{
    COORD, ClosePseudoConsole, CreatePseudoConsole, HPCON, ResizePseudoConsole,
};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject, TerminateJobObject,
};
use windows::Win32::System::LibraryLoader::{FreeLibrary, GetProcAddress, LoadLibraryW};
use windows::Win32::System::Pipes::CreatePipe;
use windows::Win32::System::Threading::{
    CREATE_UNICODE_ENVIRONMENT, CreateProcessW, DeleteProcThreadAttributeList,
    EXTENDED_STARTUPINFO_PRESENT, GetExitCodeProcess, INFINITE,
    InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST, PROCESS_INFORMATION,
    STARTUPINFOEXW, UpdateProcThreadAttribute, WaitForSingleObject,
};
use windows::core::{PCWSTR, PWSTR};

use crate::{PtyExitStatus, PtyOutputMsg, PtySize, PtySpawnOpts};

const PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE: usize = 0x0002_0016;
const READ_BUF_SIZE: usize = 65_536;

type ConptyCreateFn =
    unsafe extern "system" fn(COORD, HANDLE, HANDLE, u32, *mut HPCON) -> windows::core::HRESULT;
type ConptyResizeFn = unsafe extern "system" fn(HPCON, COORD) -> windows::core::HRESULT;
type ConptyCloseFn = unsafe extern "system" fn(HPCON);

struct ConPtyApi {
    create: ConptyCreateFn,
    resize: ConptyResizeFn,
    close: ConptyCloseFn,
    is_fallback: bool,
}

fn load_conpty_api() -> ConPtyApi {
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let dll = dir.join("_internal").join("conpty.dll");
        let oc = dir.join("_internal").join("OpenConsole.exe");
        if dll.is_file() && oc.is_file() {
            let wide: Vec<u16> = dll.as_os_str().encode_wide().chain(Some(0)).collect();
            if let Ok(module) = unsafe { LoadLibraryW(PCWSTR(wide.as_ptr())) } {
                let create = unsafe {
                    GetProcAddress(module, windows::core::s!("ConptyCreatePseudoConsole"))
                        .map(|p| std::mem::transmute::<_, ConptyCreateFn>(p))
                };
                let resize = unsafe {
                    GetProcAddress(module, windows::core::s!("ConptyResizePseudoConsole"))
                        .map(|p| std::mem::transmute::<_, ConptyResizeFn>(p))
                };
                let close = unsafe {
                    GetProcAddress(module, windows::core::s!("ConptyClosePseudoConsole"))
                        .map(|p| std::mem::transmute::<_, ConptyCloseFn>(p))
                };
                if let (Some(create), Some(resize), Some(close)) = (create, resize, close) {
                    return ConPtyApi {
                        create,
                        resize,
                        close,
                        is_fallback: false,
                    };
                }
                unsafe {
                    let _ = FreeLibrary(module);
                }
            }
        }
    }
    tracing::warn!(
        "bundled _internal\\conpty.dll + _internal\\OpenConsole.exe unavailable; falling back to system kernel32.dll ConPTY"
    );
    ConPtyApi {
        create: CreatePseudoConsole,
        resize: ResizePseudoConsole,
        close: ClosePseudoConsole,
        is_fallback: true,
    }
}

struct SendHandle(HANDLE);
unsafe impl Send for SendHandle {}
unsafe impl Sync for SendHandle {}

struct SendHpcon(HPCON);
unsafe impl Send for SendHpcon {}
unsafe impl Sync for SendHpcon {}

struct SharedState {
    shutdown: AtomicBool,
    exit_status: Mutex<Option<PtyExitStatus>>,
}

pub(crate) struct WindowsPty {
    api: ConPtyApi,
    hpcon: Mutex<Option<SendHpcon>>,
    input_write: Mutex<Option<SendHandle>>,
    output_read: Mutex<Option<SendHandle>>,
    job: SendHandle,
    process: SendHandle,
    child_pid: u32,
    shared: Arc<SharedState>,
    read_thread: Mutex<Option<JoinHandle<()>>>,
}

impl WindowsPty {
    pub(crate) fn spawn<F>(opts: PtySpawnOpts, mut on_output: F) -> io::Result<Self>
    where
        F: FnMut(PtyOutputMsg) + Send + 'static,
    {
        let api = load_conpty_api();
        let mut pty_in_read = INVALID_HANDLE_VALUE;
        let mut pty_in_write = INVALID_HANDLE_VALUE;
        let mut pty_out_read = INVALID_HANDLE_VALUE;
        let mut pty_out_write = INVALID_HANDLE_VALUE;
        unsafe {
            CreatePipe(&mut pty_in_read, &mut pty_in_write, None, 0)
                .map_err(|e| io::Error::other(e.to_string()))?;
            CreatePipe(&mut pty_out_read, &mut pty_out_write, None, 0)
                .map_err(|e| io::Error::other(e.to_string()))?;
        }

        let coord = COORD {
            X: opts.size.cols.max(1) as i16,
            Y: opts.size.rows.max(1) as i16,
        };
        let mut hpcon = HPCON::default();
        let hr = unsafe { (api.create)(coord, pty_in_read, pty_out_write, 0, &mut hpcon) };
        unsafe {
            let _ = CloseHandle(pty_in_read);
            let _ = CloseHandle(pty_out_write);
        }
        if hr.is_err() {
            unsafe {
                let _ = CloseHandle(pty_in_write);
                let _ = CloseHandle(pty_out_read);
            }
            return Err(io::Error::other(format!("CreatePseudoConsole failed: {hr:?}")));
        }

        let job = unsafe { CreateJobObjectW(None, PCWSTR::null()) }
            .map_err(|e| io::Error::other(e.to_string()))?;
        let mut limit = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limit.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        unsafe {
            SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                (&limit as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
            .map_err(|e| io::Error::other(e.to_string()))?;
        }

        let mut attr_size = 0usize;
        unsafe {
            let _ = InitializeProcThreadAttributeList(None, 1, None, &mut attr_size);
        }
        let mut attr_buf = vec![0u8; attr_size];
        let attr_list = LPPROC_THREAD_ATTRIBUTE_LIST(attr_buf.as_mut_ptr().cast());
        unsafe {
            InitializeProcThreadAttributeList(Some(attr_list), 1, None, &mut attr_size)
                .map_err(|e| io::Error::other(e.to_string()))?;
            UpdateProcThreadAttribute(
                attr_list,
                0,
                PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE,
                Some(hpcon.0 as *const c_void),
                std::mem::size_of::<HPCON>(),
                None,
                None,
            )
            .map_err(|e| io::Error::other(e.to_string()))?;
        }

        let mut si = STARTUPINFOEXW::default();
        si.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
        si.lpAttributeList = attr_list;

        let cmdline = build_cmdline(&opts);
        let mut cmd_wide: Vec<u16> = cmdline.encode_utf16().chain(Some(0)).collect();
        let cwd_wide: Option<Vec<u16>> = opts
            .cwd
            .as_ref()
            .map(|p: &PathBuf| p.as_os_str().encode_wide().chain(Some(0)).collect());
        let env_block = build_env_block(&opts);

        let mut pi = PROCESS_INFORMATION::default();
        let created = unsafe {
            CreateProcessW(
                PCWSTR::null(),
                Some(PWSTR(cmd_wide.as_mut_ptr())),
                None,
                None,
                false,
                EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT,
                Some(env_block.as_ptr().cast()),
                cwd_wide
                    .as_ref()
                    .map_or(PCWSTR::null(), |w| PCWSTR(w.as_ptr())),
                &si.StartupInfo,
                &mut pi,
            )
        };
        unsafe { DeleteProcThreadAttributeList(attr_list) };
        created.map_err(|e| io::Error::other(e.to_string()))?;
        unsafe {
            let _ = CloseHandle(pi.hThread);
            let _ = AssignProcessToJobObject(job, pi.hProcess);
        }

        let shared = Arc::new(SharedState {
            shutdown: AtomicBool::new(false),
            exit_status: Mutex::new(None),
        });
        let read_handle = SendHandle(pty_out_read);
        let proc_handle = SendHandle(pi.hProcess);
        let shared_rd = Arc::clone(&shared);
        let read_thread = thread::Builder::new()
            .name("swarmoo-pty-read".into())
            .spawn(move || {
                let mut buf = vec![0u8; READ_BUF_SIZE];
                loop {
                    if shared_rd.shutdown.load(Ordering::Acquire) {
                        break;
                    }
                    let mut read = 0u32;
                    let ok = unsafe { ReadFile(read_handle.0, Some(&mut buf), Some(&mut read), None) };
                    if ok.is_err() || read == 0 {
                        break;
                    }
                    on_output(PtyOutputMsg::Data(buf[..read as usize].to_vec()));
                }
                unsafe {
                    let _ = WaitForSingleObject(proc_handle.0, INFINITE);
                }
                let mut code = 0u32;
                let _ = unsafe { GetExitCodeProcess(proc_handle.0, &mut code) };
                let status = PtyExitStatus {
                    code: code as i32,
                    signal: None,
                };
                *shared_rd
                    .exit_status
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = Some(status.clone());
                on_output(PtyOutputMsg::Exited(status));
            })?;

        Ok(Self {
            api,
            hpcon: Mutex::new(Some(SendHpcon(hpcon))),
            input_write: Mutex::new(Some(SendHandle(pty_in_write))),
            output_read: Mutex::new(None),
            job: SendHandle(job),
            process: SendHandle(pi.hProcess),
            child_pid: pi.dwProcessId,
            shared,
            read_thread: Mutex::new(Some(read_thread)),
        })
    }

    pub(crate) fn write_all(&self, data: &[u8]) -> io::Result<()> {
        let guard = self.input_write.lock().unwrap_or_else(|e| e.into_inner());
        let Some(handle) = guard.as_ref() else {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "pty closed"));
        };
        let mut offset = 0usize;
        while offset < data.len() {
            let mut written = 0u32;
            unsafe {
                WriteFile(handle.0, Some(&data[offset..]), Some(&mut written), None)
                    .map_err(|e| io::Error::other(e.to_string()))?;
            }
            if written == 0 {
                return Err(io::Error::new(io::ErrorKind::WriteZero, "pty write returned 0"));
            }
            offset += written as usize;
        }
        Ok(())
    }

    pub(crate) fn resize(&self, size: PtySize) -> io::Result<()> {
        let guard = self.hpcon.lock().unwrap_or_else(|e| e.into_inner());
        let Some(hpcon) = guard.as_ref() else {
            return Ok(());
        };
        let coord = COORD {
            X: size.cols.max(1) as i16,
            Y: size.rows.max(1) as i16,
        };
        let hr = unsafe { (self.api.resize)(hpcon.0, coord) };
        if hr.is_err() {
            return Err(io::Error::other(format!("ResizePseudoConsole failed: {hr:?}")));
        }
        Ok(())
    }

    pub(crate) fn kill(&self) -> io::Result<()> {
        if let Some(hpcon) = self.hpcon.lock().unwrap_or_else(|e| e.into_inner()).take() {
            unsafe { (self.api.close)(hpcon.0) };
        }
        unsafe {
            let _ = TerminateJobObject(self.job.0, 1);
        }
        Ok(())
    }

    pub(crate) fn shutdown(&self) {
        self.shared.shutdown.store(true, Ordering::Release);
        if let Some(h) = self.input_write.lock().unwrap_or_else(|e| e.into_inner()).take() {
            unsafe {
                let _ = CloseHandle(h.0);
            }
        }
        if let Some(h) = self.output_read.lock().unwrap_or_else(|e| e.into_inner()).take() {
            unsafe {
                let _ = CloseHandle(h.0);
            }
        }
    }

    pub(crate) fn is_conpty_fallback(&self) -> bool {
        self.api.is_fallback
    }

    pub(crate) fn child_pid(&self) -> u32 {
        self.child_pid
    }

    pub(crate) fn try_wait(&self) -> Option<PtyExitStatus> {
        self.shared
            .exit_status
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

impl Drop for WindowsPty {
    fn drop(&mut self) {
        self.shutdown();
        let _ = self.kill();
        if let Some(h) = self.read_thread.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = h.join();
        }
        unsafe {
            let _ = CloseHandle(self.process.0);
            let _ = CloseHandle(self.job.0);
        }
    }
}

fn build_cmdline(opts: &PtySpawnOpts) -> String {
    let exe = opts
        .shell
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| std::env::var("COMSPEC").ok())
        .unwrap_or_else(|| "cmd.exe".into());
    let mut parts = vec![quote_win_arg(&exe)];
    for arg in &opts.args {
        parts.push(quote_win_arg(arg));
    }
    parts.join(" ")
}

fn quote_win_arg(arg: &str) -> String {
    if !arg.is_empty() && !arg.contains([' ', '\t', '"']) {
        return arg.to_string();
    }
    format!("\"{}\"", arg.replace('"', "\\\""))
}

fn build_env_block(opts: &PtySpawnOpts) -> Vec<u16> {
    let mut vars: std::collections::BTreeMap<String, String> = std::env::vars().collect();
    vars.entry("TERM".into())
        .or_insert_with(|| "xterm-256color".into());
    vars.entry("COLORTERM".into())
        .or_insert_with(|| "truecolor".into());
    vars.insert("TERM_PROGRAM".into(), "swarmoo".into());
    for (k, v) in &opts.env {
        vars.insert(k.clone(), v.clone());
    }
    let mut block = Vec::new();
    for (k, v) in vars {
        block.extend(format!("{k}={v}").encode_utf16());
        block.push(0);
    }
    block.push(0);
    block
}
