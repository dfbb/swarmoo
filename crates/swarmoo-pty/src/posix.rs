use std::collections::BTreeMap;
use std::ffi::{CString, OsString};
use std::io;
use std::os::fd::RawFd;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::{PtyExitStatus, PtyOutputMsg, PtySize, PtySpawnOpts};

const READ_BUF_SIZE: usize = 65_536;
const DRAIN_IDLE_TIMEOUT: Duration = Duration::from_millis(200);
const DRAIN_MAX_TOTAL: Duration = Duration::from_secs(5);
const KILL_GRACE_TIMEOUT: Duration = Duration::from_millis(300);

struct OwnedFd(RawFd);

impl OwnedFd {
    fn raw(&self) -> RawFd {
        self.0
    }

    fn into_raw(self) -> RawFd {
        let fd = self.0;
        std::mem::forget(self);
        fd
    }
}

impl Drop for OwnedFd {
    fn drop(&mut self) {
        if self.0 >= 0 {
            unsafe {
                libc::close(self.0);
            }
        }
    }
}

struct SharedState {
    child_exited: AtomicBool,
    shutdown_requested: AtomicBool,
    exit_status: Mutex<Option<PtyExitStatus>>,
    exit_cv: Condvar,
}

pub(crate) struct PosixPty {
    master_fd: RawFd,
    exit_pipe_rd: RawFd,
    exit_pipe_wr: RawFd,
    shutdown_pipe_rd: RawFd,
    shutdown_pipe_wr: RawFd,
    child_pid: libc::pid_t,
    shared: Arc<SharedState>,
    write_lock: Mutex<()>,
    kill_lock: Mutex<()>,
    read_thread: Mutex<Option<JoinHandle<()>>>,
    wait_thread: Mutex<Option<JoinHandle<()>>>,
}

impl PosixPty {
    pub(crate) fn spawn<F>(opts: PtySpawnOpts, on_output: F) -> io::Result<Self>
    where
        F: FnMut(PtyOutputMsg) + Send + 'static,
    {
        let ws = make_winsize(opts.size);
        let (master_fd, slave_fd) = open_pty_pair(ws)?;
        set_cloexec(master_fd.raw())?;
        set_cloexec(slave_fd.raw())?;
        set_iutf8(slave_fd.raw());
        apply_winsize(master_fd.raw(), ws)?;

        let (exit_pipe_rd, exit_pipe_wr) = open_cloexec_pipe(true)?;
        let (shutdown_pipe_rd, shutdown_pipe_wr) = open_cloexec_pipe(true)?;
        let (exec_err_rd, exec_err_wr) = open_cloexec_pipe(false)?;

        let (exec_path, argv_cstrings) = prepare_exec_and_argv(&opts)?;
        let env_cstrings = prepare_envp(&opts)?;
        let cwd_cstr = match &opts.cwd {
            Some(path) => Some(path_to_cstring(path)?),
            None => None,
        };

        let argv_ptrs: Vec<*const libc::c_char> = argv_cstrings
            .iter()
            .map(|s| s.as_ptr())
            .chain(std::iter::once(std::ptr::null()))
            .collect();
        let envp_ptrs: Vec<*const libc::c_char> = env_cstrings
            .iter()
            .map(|s| s.as_ptr())
            .chain(std::iter::once(std::ptr::null()))
            .collect();

        // Safety: all allocations are completed above; child executes only async-signal-safe syscalls.
        let pid = unsafe { libc::fork() };
        if pid < 0 {
            return Err(io::Error::last_os_error());
        }
        if pid == 0 {
            unsafe {
                child_exec(
                    master_fd.raw(),
                    slave_fd.raw(),
                    exit_pipe_rd.raw(),
                    exit_pipe_wr.raw(),
                    shutdown_pipe_rd.raw(),
                    shutdown_pipe_wr.raw(),
                    exec_err_rd.raw(),
                    exec_err_wr.raw(),
                    exec_path.as_ptr(),
                    argv_ptrs.as_ptr(),
                    envp_ptrs.as_ptr(),
                    cwd_cstr
                        .as_ref()
                        .map_or(std::ptr::null(), |s| s.as_ptr()),
                );
            }
        }

        drop(slave_fd);
        drop(exec_err_wr);

        if let Some(child_errno) = read_exec_errno(exec_err_rd.raw()) {
            drop(exec_err_rd);
            reap_pid_blocking(pid);
            return Err(io::Error::from_raw_os_error(child_errno));
        }
        drop(exec_err_rd);

        set_nonblock(master_fd.raw())?;

        let shared = Arc::new(SharedState {
            child_exited: AtomicBool::new(false),
            shutdown_requested: AtomicBool::new(false),
            exit_status: Mutex::new(None),
            exit_cv: Condvar::new(),
        });

        let master_raw = master_fd.raw();
        let exit_rd_raw = exit_pipe_rd.raw();
        let exit_wr_raw = exit_pipe_wr.raw();
        let shutdown_rd_raw = shutdown_pipe_rd.raw();

        let shared_read = Arc::clone(&shared);
        let read_thread = thread::Builder::new()
            .name("swarmoo-pty-read".into())
            .spawn(move || read_loop(master_raw, exit_rd_raw, shutdown_rd_raw, shared_read, on_output))
            .map_err(|err| {
                unsafe { libc::kill(-pid, libc::SIGKILL) };
                reap_pid_blocking(pid);
                err
            })?;

        let shared_wait = Arc::clone(&shared);
        let wait_thread = match thread::Builder::new()
            .name("swarmoo-pty-wait".into())
            .spawn(move || wait_loop(pid, exit_wr_raw, shared_wait))
        {
            Ok(h) => h,
            Err(err) => {
                shared.shutdown_requested.store(true, Ordering::Release);
                unsafe {
                    let b = [1u8];
                    let _ = libc::write(shutdown_pipe_wr.raw(), b.as_ptr().cast(), 1);
                    libc::kill(-pid, libc::SIGKILL);
                }
                let _ = read_thread.join();
                reap_pid_blocking(pid);
                return Err(err);
            }
        };

        Ok(Self {
            master_fd: master_fd.into_raw(),
            exit_pipe_rd: exit_pipe_rd.into_raw(),
            exit_pipe_wr: exit_pipe_wr.into_raw(),
            shutdown_pipe_rd: shutdown_pipe_rd.into_raw(),
            shutdown_pipe_wr: shutdown_pipe_wr.into_raw(),
            child_pid: pid,
            shared,
            write_lock: Mutex::new(()),
            kill_lock: Mutex::new(()),
            read_thread: Mutex::new(Some(read_thread)),
            wait_thread: Mutex::new(Some(wait_thread)),
        })
    }

    pub(crate) fn write_all(&self, data: &[u8]) -> io::Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        if self.shared.shutdown_requested.load(Ordering::Acquire) {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "pty handle is shutting down",
            ));
        }
        let _guard = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut offset = 0usize;
        while offset < data.len() {
            if self.shared.shutdown_requested.load(Ordering::Acquire) {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "pty handle is shutting down",
                ));
            }
            let rc = unsafe {
                libc::write(
                    self.master_fd,
                    data[offset..].as_ptr().cast(),
                    data.len() - offset,
                )
            };
            if rc > 0 {
                offset += rc as usize;
                continue;
            }
            if rc == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "pty master write returned 0 bytes",
                ));
            }
            let err = io::Error::last_os_error();
            match err.raw_os_error() {
                Some(libc::EINTR) => continue,
                Some(e) if e == libc::EAGAIN || e == libc::EWOULDBLOCK => {
                    let mut fds = [
                        libc::pollfd {
                            fd: self.master_fd,
                            events: libc::POLLOUT,
                            revents: 0,
                        },
                        libc::pollfd {
                            fd: self.shutdown_pipe_rd,
                            events: libc::POLLIN,
                            revents: 0,
                        },
                    ];
                    let pr = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, -1) };
                    if pr < 0 {
                        let poll_err = io::Error::last_os_error();
                        if poll_err.raw_os_error() == Some(libc::EINTR) {
                            continue;
                        }
                        return Err(poll_err);
                    }
                    if (fds[1].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR)) != 0 {
                        return Err(io::Error::new(
                            io::ErrorKind::BrokenPipe,
                            "pty handle is shutting down",
                        ));
                    }
                    if (fds[0].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL)) != 0 {
                        return Err(io::Error::new(
                            io::ErrorKind::BrokenPipe,
                            "pty master closed while writing",
                        ));
                    }
                }
                _ => return Err(err),
            }
        }
        Ok(())
    }

    pub(crate) fn resize(&self, size: PtySize) -> io::Result<()> {
        apply_winsize(self.master_fd, make_winsize(size))
    }

    pub(crate) fn kill(&self) -> io::Result<()> {
        let _guard = self.kill_lock.lock().unwrap_or_else(|e| e.into_inner());
        let pgid = -self.child_pid;
        if !self.shared.child_exited.load(Ordering::Acquire) {
            send_signal(pgid, libc::SIGHUP);
            let deadline = Instant::now() + KILL_GRACE_TIMEOUT;
            let mut status = self
                .shared
                .exit_status
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            while status.is_none() {
                let now = Instant::now();
                if now >= deadline {
                    break;
                }
                let (next, _) = self
                    .shared
                    .exit_cv
                    .wait_timeout(status, deadline.saturating_duration_since(now))
                    .unwrap_or_else(|e| e.into_inner());
                status = next;
            }
        }
        // Always escalate SIGKILL to the process group so orphaned grandchildren die too.
        tracing::debug!(pid = self.child_pid, "reaping pty process group with SIGKILL");
        send_signal(pgid, libc::SIGKILL);
        Ok(())
    }

    pub(crate) fn shutdown(&self) {
        if !self.shared.shutdown_requested.swap(true, Ordering::AcqRel) {
            let b = [1u8];
            unsafe {
                let _ = libc::write(self.shutdown_pipe_wr, b.as_ptr().cast(), 1);
            }
        }
    }

    pub(crate) fn is_conpty_fallback(&self) -> bool {
        false
    }

    pub(crate) fn child_pid(&self) -> u32 {
        self.child_pid as u32
    }

    pub(crate) fn try_wait(&self) -> Option<PtyExitStatus> {
        self.shared
            .exit_status
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

impl Drop for PosixPty {
    fn drop(&mut self) {
        self.shutdown();
        let _ = self.kill();
        if let Some(h) = self.read_thread.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = h.join();
        }
        if let Some(h) = self.wait_thread.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = h.join();
        }
        for fd in [
            self.master_fd,
            self.exit_pipe_rd,
            self.exit_pipe_wr,
            self.shutdown_pipe_rd,
            self.shutdown_pipe_wr,
        ] {
            if fd >= 0 {
                unsafe {
                    libc::close(fd);
                }
            }
        }
    }
}

fn read_loop<F>(
    master_fd: RawFd,
    exit_pipe_rd: RawFd,
    shutdown_pipe_rd: RawFd,
    shared: Arc<SharedState>,
    mut on_output: F,
) where
    F: FnMut(PtyOutputMsg) + Send + 'static,
{
    let mut buf = vec![0u8; READ_BUF_SIZE];
    let mut exit_deadline: Option<(Instant, Instant)> = None;
    let mut saw_master_eof = false;

    loop {
        if shared.shutdown_requested.load(Ordering::Acquire) {
            break;
        }
        if exit_deadline.is_none() && shared.child_exited.load(Ordering::Acquire) {
            let now = Instant::now();
            exit_deadline = Some((now + DRAIN_IDLE_TIMEOUT, now + DRAIN_MAX_TOTAL));
        }

        let timeout_ms = match exit_deadline {
            None => -1,
            Some((idle, hard)) => {
                let now = Instant::now();
                let target = idle.min(hard);
                if now >= target {
                    break;
                }
                target.duration_since(now).as_millis().min(i32::MAX as u128) as i32
            }
        };

        let mut fds = [
            libc::pollfd {
                fd: master_fd,
                events: if saw_master_eof { 0 } else { libc::POLLIN },
                revents: 0,
            },
            libc::pollfd {
                fd: exit_pipe_rd,
                events: if exit_deadline.is_some() { 0 } else { libc::POLLIN },
                revents: 0,
            },
            libc::pollfd {
                fd: shutdown_pipe_rd,
                events: libc::POLLIN,
                revents: 0,
            },
        ];

        let pr = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout_ms) };
        if pr < 0 {
            if io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            break;
        }
        if (fds[2].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR)) != 0 {
            break;
        }
        if (fds[1].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR)) != 0 {
            drain_pipe(exit_pipe_rd);
            if exit_deadline.is_none() {
                let now = Instant::now();
                exit_deadline = Some((now + DRAIN_IDLE_TIMEOUT, now + DRAIN_MAX_TOTAL));
            }
        }
        if !saw_master_eof && (fds[0].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR)) != 0
        {
            loop {
                let n = unsafe { libc::read(master_fd, buf.as_mut_ptr().cast(), buf.len()) };
                if n > 0 {
                    on_output(PtyOutputMsg::Data(buf[..n as usize].to_vec()));
                    if let Some((_, hard)) = exit_deadline {
                        exit_deadline = Some((Instant::now() + DRAIN_IDLE_TIMEOUT, hard));
                    }
                    continue;
                }
                if n == 0 {
                    saw_master_eof = true;
                    break;
                }
                let err = io::Error::last_os_error().raw_os_error();
                match err {
                    Some(libc::EINTR) => continue,
                    Some(e) if e == libc::EAGAIN || e == libc::EWOULDBLOCK => break,
                    Some(libc::EIO) | _ => {
                        saw_master_eof = true;
                        break;
                    }
                }
            }
        }
        if saw_master_eof && shared.child_exited.load(Ordering::Acquire) {
            break;
        }
    }

    let status = wait_for_exit_status(&shared);
    on_output(PtyOutputMsg::Exited(status));
}

fn wait_for_exit_status(shared: &SharedState) -> PtyExitStatus {
    let mut g = shared.exit_status.lock().unwrap_or_else(|e| e.into_inner());
    let deadline = Instant::now() + Duration::from_secs(2);
    while g.is_none() {
        let now = Instant::now();
        if now >= deadline {
            return PtyExitStatus {
                code: -1,
                signal: None,
            };
        }
        let (next, _) = shared
            .exit_cv
            .wait_timeout(g, deadline.saturating_duration_since(now))
            .unwrap_or_else(|e| e.into_inner());
        g = next;
    }
    g.clone().unwrap()
}

fn wait_loop(pid: libc::pid_t, exit_pipe_wr: RawFd, shared: Arc<SharedState>) {
    let status = reap_pid_blocking(pid);
    {
        let mut g = shared.exit_status.lock().unwrap_or_else(|e| e.into_inner());
        *g = Some(status);
        shared.child_exited.store(true, Ordering::Release);
        shared.exit_cv.notify_all();
    }
    let b = [1u8];
    unsafe {
        let _ = libc::write(exit_pipe_wr, b.as_ptr().cast(), 1);
    }
}

fn reap_pid_blocking(pid: libc::pid_t) -> PtyExitStatus {
    let mut raw: libc::c_int = 0;
    loop {
        let rc = unsafe { libc::waitpid(pid, &mut raw, 0) };
        if rc < 0 {
            if io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return PtyExitStatus {
                code: -1,
                signal: None,
            };
        }
        break;
    }
    if libc::WIFEXITED(raw) {
        PtyExitStatus {
            code: libc::WEXITSTATUS(raw),
            signal: None,
        }
    } else if libc::WIFSIGNALED(raw) {
        let sig = libc::WTERMSIG(raw);
        PtyExitStatus {
            code: 128 + sig,
            signal: Some(signal_name(sig)),
        }
    } else {
        PtyExitStatus {
            code: -1,
            signal: None,
        }
    }
}

fn signal_name(sig: libc::c_int) -> String {
    match sig {
        libc::SIGHUP => "SIGHUP".into(),
        libc::SIGINT => "SIGINT".into(),
        libc::SIGQUIT => "SIGQUIT".into(),
        libc::SIGKILL => "SIGKILL".into(),
        libc::SIGTERM => "SIGTERM".into(),
        other => format!("SIG{other}"),
    }
}

fn send_signal(pgid: libc::pid_t, sig: libc::c_int) {
    unsafe {
        let _ = libc::kill(pgid, sig);
    }
}

fn drain_pipe(fd: RawFd) {
    let mut tmp = [0u8; 64];
    loop {
        let n = unsafe { libc::read(fd, tmp.as_mut_ptr().cast(), tmp.len()) };
        if n <= 0 {
            break;
        }
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn child_exec(
    master_fd: RawFd,
    slave_fd: RawFd,
    exit_pipe_rd: RawFd,
    exit_pipe_wr: RawFd,
    shutdown_pipe_rd: RawFd,
    shutdown_pipe_wr: RawFd,
    exec_err_rd: RawFd,
    exec_err_wr: RawFd,
    exec_path: *const libc::c_char,
    argv: *const *const libc::c_char,
    envp: *const *const libc::c_char,
    cwd: *const libc::c_char,
) -> ! {
    unsafe {
        libc::close(master_fd);
        libc::close(exit_pipe_rd);
        libc::close(exit_pipe_wr);
        libc::close(shutdown_pipe_rd);
        libc::close(shutdown_pipe_wr);
        libc::close(exec_err_rd);

        if libc::setsid() < 0 {
            write_exec_errno_and_exit(exec_err_wr);
        }
        if libc::ioctl(slave_fd, libc::TIOCSCTTY as _, 0) < 0 {
            write_exec_errno_and_exit(exec_err_wr);
        }
        for target in [0, 1, 2] {
            if libc::dup2(slave_fd, target) < 0 {
                write_exec_errno_and_exit(exec_err_wr);
            }
        }
        if slave_fd > 2 {
            libc::close(slave_fd);
        }
        if !cwd.is_null() && libc::chdir(cwd) < 0 {
            write_exec_errno_and_exit(exec_err_wr);
        }
        libc::execve(exec_path, argv, envp);
        write_exec_errno_and_exit(exec_err_wr);
    }
}

unsafe fn write_exec_errno_and_exit(exec_err_wr: RawFd) -> ! {
    let err = unsafe { *errno_ptr() }.to_ne_bytes();
    unsafe {
        let _ = libc::write(exec_err_wr, err.as_ptr().cast(), err.len());
        libc::_exit(127);
    }
}

#[cfg(target_os = "linux")]
unsafe fn errno_ptr() -> *mut libc::c_int {
    unsafe { libc::__errno_location() }
}

#[cfg(any(target_os = "macos", target_os = "freebsd", target_os = "ios"))]
unsafe fn errno_ptr() -> *mut libc::c_int {
    unsafe { libc::__error() }
}

fn read_exec_errno(fd: RawFd) -> Option<i32> {
    let mut buf = [0u8; 4];
    let mut filled = 0usize;
    while filled < 4 {
        let n = unsafe { libc::read(fd, buf[filled..].as_mut_ptr().cast(), 4 - filled) };
        if n > 0 {
            filled += n as usize;
        } else if n == 0 {
            break;
        } else if io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
            break;
        }
    }
    if filled == 4 {
        Some(i32::from_ne_bytes(buf))
    } else {
        None
    }
}

fn open_pty_pair(mut ws: libc::winsize) -> io::Result<(OwnedFd, OwnedFd)> {
    let mut master: RawFd = -1;
    let mut slave: RawFd = -1;
    let rc = unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut ws,
        )
    };
    if rc < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((OwnedFd(master), OwnedFd(slave)))
}

fn open_cloexec_pipe(nonblock: bool) -> io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [-1 as RawFd; 2];
    if unsafe { libc::pipe(fds.as_mut_ptr()) } < 0 {
        return Err(io::Error::last_os_error());
    }
    let rd = OwnedFd(fds[0]);
    let wr = OwnedFd(fds[1]);
    set_cloexec(rd.raw())?;
    set_cloexec(wr.raw())?;
    if nonblock {
        set_nonblock(rd.raw())?;
        set_nonblock(wr.raw())?;
    }
    Ok((rd, wr))
}

fn set_cloexec(fd: RawFd) -> io::Result<()> {
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
    if flags < 0 {
        return Err(io::Error::last_os_error());
    }
    if unsafe { libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn set_nonblock(fd: RawFd) -> io::Result<()> {
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 {
        return Err(io::Error::last_os_error());
    }
    if unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn set_iutf8(slave_fd: RawFd) {
    let mut termios: libc::termios = unsafe { std::mem::zeroed() };
    if unsafe { libc::tcgetattr(slave_fd, &mut termios) } == 0 {
        termios.c_iflag |= libc::IUTF8;
        unsafe {
            let _ = libc::tcsetattr(slave_fd, libc::TCSANOW, &termios);
        }
    }
}

fn make_winsize(size: PtySize) -> libc::winsize {
    libc::winsize {
        ws_row: size.rows.max(1),
        ws_col: size.cols.max(1),
        ws_xpixel: size.cols.saturating_mul(size.cell_w_px.min(u16::MAX as u32) as u16),
        ws_ypixel: size.rows.saturating_mul(size.cell_h_px.min(u16::MAX as u32) as u16),
    }
}

fn apply_winsize(master_fd: RawFd, ws: libc::winsize) -> io::Result<()> {
    if unsafe { libc::ioctl(master_fd, libc::TIOCSWINSZ as _, &ws) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn prepare_exec_and_argv(opts: &PtySpawnOpts) -> io::Result<(CString, Vec<CString>)> {
    let shell = opts
        .shell
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| std::env::var("SHELL").ok().filter(|s| !s.is_empty()))
        .unwrap_or_else(|| "/bin/sh".into());
    let exec_path = resolve_executable(&shell, &opts.env)?;
    let mut argv = Vec::with_capacity(opts.args.len() + 1);
    if opts.shell.as_deref().is_some_and(|s| !s.is_empty()) {
        argv.push(to_cstring(&shell)?);
    } else {
        let base = Path::new(&shell)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("sh");
        argv.push(to_cstring(&format!("-{base}"))?);
    }
    for arg in &opts.args {
        argv.push(to_cstring(arg)?);
    }
    Ok((exec_path, argv))
}

fn resolve_executable(program: &str, env: &[(String, String)]) -> io::Result<CString> {
    if program.contains('/') {
        return to_cstring(program);
    }
    if let Some((_, custom_path)) = env.iter().rev().find(|(k, _)| k == "PATH") {
        for dir in std::env::split_paths(custom_path) {
            let candidate = dir.join(program);
            if candidate.is_file() {
                return path_to_cstring(&candidate);
            }
        }
    }
    let path_var = std::env::var_os("PATH").unwrap_or_default();
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(program);
        if candidate.is_file() {
            return path_to_cstring(&candidate);
        }
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        format!("executable not found in PATH: {program}"),
    ))
}

fn prepare_envp(opts: &PtySpawnOpts) -> io::Result<Vec<CString>> {
    let mut map: BTreeMap<OsString, OsString> = std::env::vars_os().collect();
    map.entry(OsString::from("TERM"))
        .or_insert_with(|| OsString::from("xterm-256color"));
    map.entry(OsString::from("COLORTERM"))
        .or_insert_with(|| OsString::from("truecolor"));
    map.insert(OsString::from("TERM_PROGRAM"), OsString::from("swarmoo"));
    for (k, v) in &opts.env {
        map.insert(OsString::from(k), OsString::from(v));
    }
    let mut out = Vec::with_capacity(map.len());
    for (k, v) in map {
        let mut bytes = Vec::with_capacity(k.len() + 1 + v.len());
        bytes.extend_from_slice(k.as_bytes());
        bytes.push(b'=');
        bytes.extend_from_slice(v.as_bytes());
        out.push(
            CString::new(bytes)
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL byte in env"))?,
        );
    }
    Ok(out)
}

fn to_cstring(s: &str) -> io::Result<CString> {
    CString::new(s).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL byte in string"))
}

fn path_to_cstring(p: &Path) -> io::Result<CString> {
    CString::new(p.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL byte in path"))
}
