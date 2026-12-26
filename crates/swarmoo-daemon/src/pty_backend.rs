use std::collections::HashMap;
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use parking_lot::Mutex;
use swarmoo_pty::{PtyHandle, PtyOutputMsg, PtySize, PtySpawnOpts};

pub trait PtySession: Send + Sync {
    fn write_all(&self, data: &[u8]) -> io::Result<()>;
    fn resize(&self, cols: u16, rows: u16) -> io::Result<()>;
    fn kill(&self) -> io::Result<()>;
}

pub trait PtyBackend: Send + Sync {
    fn requires_boot_readiness(&self) -> bool {
        false
    }

    fn spawn(
        &self,
        opts: PtySpawnOpts,
        on_output: Box<dyn FnMut(PtyOutputMsg) + Send>,
    ) -> io::Result<Box<dyn PtySession>>;
}

pub struct NativePtyBackend;

struct NativePtySession(PtyHandle);

impl PtySession for NativePtySession {
    fn write_all(&self, data: &[u8]) -> io::Result<()> {
        self.0.write_all(data)
    }

    fn resize(&self, cols: u16, rows: u16) -> io::Result<()> {
        self.0.resize(PtySize {
            cols,
            rows,
            cell_w_px: 8,
            cell_h_px: 16,
        })
    }

    fn kill(&self) -> io::Result<()> {
        self.0.kill()
    }
}

impl PtyBackend for NativePtyBackend {
    fn requires_boot_readiness(&self) -> bool {
        true
    }

    fn spawn(
        &self,
        opts: PtySpawnOpts,
        on_output: Box<dyn FnMut(PtyOutputMsg) + Send>,
    ) -> io::Result<Box<dyn PtySession>> {
        let mut cb = on_output;
        let handle = swarmoo_pty::spawn(opts, move |msg| cb(msg))?;
        Ok(Box::new(NativePtySession(handle)))
    }
}

#[derive(Default)]
struct BotScriptState {
    sent: Vec<u8>,
    kills: usize,
    last_size: Option<(u16, u16)>,
    on_output: Option<Box<dyn FnMut(PtyOutputMsg) + Send>>,
}

#[derive(Clone, Default)]
pub struct ScriptedPtyBackend {
    inner: Arc<Mutex<HashMap<String, BotScriptState>>>,
    cold_boot: Arc<AtomicBool>,
}

impl ScriptedPtyBackend {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_cold_boot(&self, enabled: bool) {
        self.cold_boot.store(enabled, Ordering::Relaxed);
    }

    pub fn sent_bytes(&self, bot_id: &str) -> Vec<u8> {
        self.inner
            .lock()
            .get(bot_id)
            .map(|s| s.sent.clone())
            .unwrap_or_default()
    }

    pub fn kills(&self, bot_id: &str) -> usize {
        self.inner.lock().get(bot_id).map(|s| s.kills).unwrap_or(0)
    }

    pub fn last_size(&self, bot_id: &str) -> Option<(u16, u16)> {
        self.inner.lock().get(bot_id).and_then(|s| s.last_size)
    }

    pub fn emit_output(&self, bot_id: &str, msg: PtyOutputMsg) {
        let mut cb = {
            let mut g = self.inner.lock();
            g.get_mut(bot_id).and_then(|s| s.on_output.take())
        };
        if let Some(ref mut f) = cb {
            f(msg);
        }
        if let Some(cb) = cb
            && let Some(s) = self.inner.lock().get_mut(bot_id)
        {
            s.on_output = Some(cb);
        }
    }
}

struct ScriptedPtySession {
    bot_id: String,
    inner: Arc<Mutex<HashMap<String, BotScriptState>>>,
}

impl PtySession for ScriptedPtySession {
    fn write_all(&self, data: &[u8]) -> io::Result<()> {
        let mut g = self.inner.lock();
        g.entry(self.bot_id.clone())
            .or_default()
            .sent
            .extend_from_slice(data);
        Ok(())
    }

    fn resize(&self, cols: u16, rows: u16) -> io::Result<()> {
        self.inner
            .lock()
            .entry(self.bot_id.clone())
            .or_default()
            .last_size = Some((cols, rows));
        Ok(())
    }

    fn kill(&self) -> io::Result<()> {
        self.inner.lock().entry(self.bot_id.clone()).or_default().kills += 1;
        Ok(())
    }
}

impl PtyBackend for ScriptedPtyBackend {
    fn requires_boot_readiness(&self) -> bool {
        self.cold_boot.load(Ordering::Relaxed)
    }

    fn spawn(
        &self,
        opts: PtySpawnOpts,
        on_output: Box<dyn FnMut(PtyOutputMsg) + Send>,
    ) -> io::Result<Box<dyn PtySession>> {
        let bot_id = opts
            .env
            .iter()
            .find(|(k, _)| k == "SWARMOO_BOT_ID")
            .map(|(_, v)| v.clone())
            .unwrap_or_else(|| "unknown".into());
        let mut g = self.inner.lock();
        let entry = g.entry(bot_id.clone()).or_default();
        entry.last_size = Some((opts.size.cols, opts.size.rows));
        entry.on_output = Some(on_output);
        Ok(Box::new(ScriptedPtySession {
            bot_id,
            inner: Arc::clone(&self.inner),
        }))
    }
}
