use std::fs;
use std::io;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwarmooPaths {
    home: PathBuf,
}

impl SwarmooPaths {
    pub fn resolve() -> io::Result<Self> {
        let override_home = std::env::var_os("SWARMOO_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        Self::from_env_with_home(override_home, dirs::home_dir())
    }

    pub fn from_env_with_home(
        swarmoo_home: Option<PathBuf>,
        user_home: Option<PathBuf>,
    ) -> io::Result<Self> {
        let raw = match swarmoo_home {
            Some(p) => p,
            None => user_home
                .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "home directory not found"))?
                .join(".swarmoo"),
        };
        let base = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"));
        Ok(Self::from_home_with_base(&raw, &base))
    }

    pub fn from_home(home: impl Into<PathBuf>) -> Self {
        let raw = home.into();
        let base = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"));
        Self::from_home_with_base(&raw, &base)
    }

    pub fn from_home_with_base(home: &Path, base: &Path) -> Self {
        let abs = if home.is_absolute() {
            home.to_path_buf()
        } else {
            base.join(home)
        };
        Self { home: abs }
    }

    pub fn home(&self) -> &Path {
        &self.home
    }

    pub fn config_file(&self) -> PathBuf {
        self.home.join("config.toml")
    }

    pub fn db_file(&self) -> PathBuf {
        self.home.join("swarmoo.db")
    }

    pub fn ipc_socket(&self) -> PathBuf {
        #[cfg(unix)]
        {
            self.home.join("daemon.sock")
        }
        #[cfg(windows)]
        {
            let hash = fnv1a_64(self.home.to_string_lossy().as_bytes());
            PathBuf::from(format!(r"\\.\pipe\swarmoo-{hash:016x}"))
        }
    }

    pub fn pid_file(&self) -> PathBuf {
        self.home.join("daemon.pid")
    }

    pub fn prompts_dir(&self) -> PathBuf {
        self.home.join("prompts")
    }

    pub fn skills_dir(&self) -> PathBuf {
        self.home.join("skills")
    }

    pub fn scenarios_dir(&self) -> PathBuf {
        self.home.join("scenarios")
    }

    pub fn bundles_dir(&self) -> PathBuf {
        self.home.join("bundles")
    }

    pub fn versions_dir(&self) -> PathBuf {
        self.home.join(".versions")
    }

    pub fn templates_dir(&self) -> PathBuf {
        self.home.join("templates")
    }

    pub fn profile_dir(&self, bot_id: &str) -> PathBuf {
        self.home.join("profiles").join(bot_id)
    }

    pub fn shim_dir(&self, bot_id: &str) -> PathBuf {
        self.home.join("shims").join(bot_id)
    }

    pub fn worktree_dir(&self, project_id: &str, slug: &str) -> PathBuf {
        self.home.join("worktrees").join(project_id).join(slug)
    }

    /// External directory for human-readable orchestration plans, handoffs, and audit mirrors.
    /// Kept strictly outside project Git Worktrees.
    pub fn orchestration_dir(&self, project_id: &str, run_id: &str) -> PathBuf {
        self.home
            .join("projects")
            .join(project_id)
            .join("orchestrations")
            .join(run_id)
    }

    pub fn backups_dir(&self) -> PathBuf {
        self.home.join("backups")
    }

    pub fn logs_dir(&self) -> PathBuf {
        self.home.join("logs")
    }

    pub fn worker_logs_dir(&self) -> PathBuf {
        self.logs_dir().join("workers")
    }

    pub fn ensure_dirs(&self) -> io::Result<()> {
        fs::create_dir_all(&self.home)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&self.home, fs::Permissions::from_mode(0o700))?;
        }
        for dir in [
            self.prompts_dir(),
            self.skills_dir(),
            self.scenarios_dir(),
            self.bundles_dir(),
            self.versions_dir(),
            self.templates_dir(),
            self.home.join("profiles"),
            self.home.join("shims"),
            self.home.join("worktrees"),
            self.backups_dir(),
            self.logs_dir(),
            self.worker_logs_dir(),
        ] {
            fs::create_dir_all(dir)?;
        }
        Ok(())
    }
}

#[cfg(windows)]
fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}
