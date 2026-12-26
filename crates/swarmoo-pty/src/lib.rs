use std::io;
use std::path::PathBuf;

#[cfg(unix)]
mod posix;
#[cfg(windows)]
mod windows;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PtySize {
    pub cols: u16,
    pub rows: u16,
    pub cell_w_px: u32,
    pub cell_h_px: u32,
}

impl Default for PtySize {
    fn default() -> Self {
        Self {
            cols: 80,
            rows: 24,
            cell_w_px: 8,
            cell_h_px: 16,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PtySpawnOpts {
    pub shell: Option<String>,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    pub env: Vec<(String, String)>,
    pub size: PtySize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PtyExitStatus {
    pub code: i32,
    pub signal: Option<String>,
}

impl PtyExitStatus {
    pub fn is_clean_zero(&self) -> bool {
        self.code == 0 && self.signal.is_none()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PtyOutputMsg {
    Data(Vec<u8>),
    Exited(PtyExitStatus),
}

pub struct PtyHandle {
    #[cfg(unix)]
    inner: posix::PosixPty,
    #[cfg(windows)]
    inner: windows::WindowsPty,
}

const _: fn() = || {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<PtyHandle>();
};

pub fn spawn<F>(opts: PtySpawnOpts, on_output: F) -> io::Result<PtyHandle>
where
    F: FnMut(PtyOutputMsg) + Send + 'static,
{
    #[cfg(unix)]
    {
        Ok(PtyHandle {
            inner: posix::PosixPty::spawn(opts, on_output)?,
        })
    }
    #[cfg(windows)]
    {
        Ok(PtyHandle {
            inner: windows::WindowsPty::spawn(opts, on_output)?,
        })
    }
}

impl PtyHandle {
    pub fn write_all(&self, data: &[u8]) -> io::Result<()> {
        self.inner.write_all(data)
    }

    pub fn resize(&self, size: PtySize) -> io::Result<()> {
        self.inner.resize(size)
    }

    pub fn kill(&self) -> io::Result<()> {
        self.inner.kill()
    }

    pub fn shutdown(&self) {
        self.inner.shutdown();
    }

    pub fn child_pid(&self) -> u32 {
        self.inner.child_pid()
    }

    pub fn is_conpty_fallback(&self) -> bool {
        self.inner.is_conpty_fallback()
    }

    pub fn try_wait(&self) -> Option<PtyExitStatus> {
        self.inner.try_wait()
    }
}
