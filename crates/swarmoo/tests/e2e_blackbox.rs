use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use swarmoo_core::{
    BotRole, BotSpawnSpec, BotState, EngineKind, InboxCategory, InboxStatus, IpcClient, IpcEvent,
    IpcRequest, IpcResponse, JrpgTheme, ModelSlot, ProjectSpec, SafetyMode,
    SwarmooPaths, TaskSpec, TaskStatus,
};
use swarmoo_worktree::{DEFAULT_SHIM_TOOLS, build_shim_env, generate_shims};

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_swarmoo")
}

fn swarmoo_cmd(home: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new(bin());
    cmd.current_dir("/").env("SWARMOO_HOME", home).args(args);
    cmd
}

#[cfg(unix)]
fn install_fake_cli_bin(dir: &Path) -> std::ffi::OsString {
    use std::os::unix::fs::PermissionsExt;
    fs::create_dir_all(dir).unwrap();
    let claude = dir.join("claude");
    fs::write(
        &claude,
        "#!/bin/sh\nsleep 60 &\necho GPID=$!\ntrap 'echo INT_OK; exit 130' INT\nwhile :; do sleep 0.05; done\n",
    )
    .unwrap();
    fs::set_permissions(&claude, fs::Permissions::from_mode(0o755)).unwrap();

    let mut entries = vec![dir.to_path_buf()];
    if let Some(existing) = std::env::var_os("PATH") {
        entries.extend(std::env::split_paths(&existing));
    }
    std::env::join_paths(entries).unwrap()
}

fn init_git_repo(dir: &Path) {
    fs::create_dir_all(dir.join("src")).unwrap();
    fs::write(dir.join("src/lib.rs"), "pub fn v() -> u32 { 1 }\n").unwrap();
    fs::write(
        dir.join("workspace.yaml"),
        "write_allowlist:\n  - \"src/**\"\n",
    )
    .unwrap();
    for args in [
        &["init", "-b", "main"][..],
        &["config", "user.name", "E2E"][..],
        &["config", "user.email", "e2e@example.com"][..],
        &["add", "."][..],
        &["commit", "-m", "init"][..],
    ] {
        let out = Command::new("git").args(args).current_dir(dir).output().unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

fn wait_for_socket(sock: &Path) {
    let deadline = Instant::now() + Duration::from_secs(8);
    while Instant::now() < deadline {
        if sock.exists() {
            return;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    panic!("daemon socket never appeared at {}", sock.display());
}

struct DaemonGuard {
    home: PathBuf,
    child: Option<Child>,
}

impl DaemonGuard {
    fn start(home: &Path, path_override: Option<&std::ffi::OsStr>) -> Self {
        let mut cmd = swarmoo_cmd(home, &["daemon", "run"]);
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if let Some(p) = path_override {
            cmd.env("PATH", p);
        }
        let child = cmd.spawn().unwrap();
        wait_for_socket(&SwarmooPaths::from_home(home).ipc_socket());
        Self {
            home: home.to_path_buf(),
            child: Some(child),
        }
    }
}

impl Drop for DaemonGuard {
    fn drop(&mut self) {
        let _ = swarmoo_cmd(&self.home, &["daemon", "stop"]).output();
        if let Some(mut c) = self.child.take() {
            let deadline = Instant::now() + Duration::from_secs(3);
            while Instant::now() < deadline {
                if let Ok(Some(_)) = c.try_wait() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

#[test]
fn cwd_root_cli_auto_spawn_bb_cas_chat_inbox_msg_and_status_hook() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let paths = SwarmooPaths::from_home(&home);

    let out = swarmoo_cmd(&home, &["status"]).output().unwrap();
    assert!(out.status.success(), "stderr={}", String::from_utf8_lossy(&out.stderr));
    let _guard = DaemonGuard {
        home: home.clone(),
        child: None,
    };

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(paths.ipc_socket()).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    let dst = swarmoo_cmd(&home, &["daemon", "status"]).output().unwrap();
    assert!(dst.status.success());
    assert!(String::from_utf8_lossy(&dst.stdout).contains("true"));

    let set1 = swarmoo_cmd(
        &home,
        &[
            "bb",
            "set",
            "--namespace",
            "project:p1",
            "--key",
            "k1",
            "--expected-version",
            "0",
            "--value",
            r#"{"step":1}"#,
            "--by",
            "bot-1",
        ],
    )
    .output()
    .unwrap();
    assert!(set1.status.success(), "set1 stderr={}", String::from_utf8_lossy(&set1.stderr));

    let conflict = swarmoo_cmd(
        &home,
        &[
            "bb",
            "set",
            "--namespace",
            "project:p1",
            "--key",
            "k1",
            "--expected-version",
            "0",
            "--value",
            r#"{"step":2}"#,
        ],
    )
    .output()
    .unwrap();
    assert!(!conflict.status.success(), "stale CAS must exit non-zero");
    assert!(String::from_utf8_lossy(&conflict.stdout).contains("CasConflict"));

    let get = swarmoo_cmd(&home, &["bb", "get", "--project", "p1", "--key", "k1"])
        .output()
        .unwrap();
    assert!(get.status.success());
    let get_out = String::from_utf8_lossy(&get.stdout);
    assert!(get_out.contains("step") && get_out.contains('1'), "get={get_out}");

    let plist = swarmoo_cmd(&home, &["project", "list"]).output().unwrap();
    assert!(plist.status.success(), "project list stderr={}", String::from_utf8_lossy(&plist.stderr));
    assert_eq!(String::from_utf8_lossy(&plist.stdout).trim(), "[]");

    assert!(
        swarmoo_cmd(&home, &["chat", "post", "--project", "p1", "--content", "hello"])
            .env("SWARMOO_BOT_ID", "human")
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(
        swarmoo_cmd(&home, &["msg", "quick ping"])
            .env("SWARMOO_PROJECT_ID", "p1")
            .env("SWARMOO_BOT_ID", "human")
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(
        swarmoo_cmd(
            &home,
            &[
                "inbox",
                "send",
                "--scope",
                "user",
                "--category",
                "decision",
                "--payload",
                r#"{"q":"ship?"}"#,
                "--project",
                "p1",
            ],
        )
        .output()
        .unwrap()
        .status
        .success()
    );
    assert!(
        swarmoo_cmd(&home, &["status", "--report", "waiting_human"])
            .env("SWARMOO_BOT_ID", "bot-1")
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(
        swarmoo_cmd(&home, &["daemon", "install-service"])
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(
        swarmoo_cmd(&home, &["daemon", "uninstall-service"])
            .output()
            .unwrap()
            .status
            .success()
    );
}

#[cfg(unix)]
#[test]
fn cwd_root_inbox_ack_accepts_positional_and_flag_id_and_approves_pending_item() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let repo = tmp.path().join("repo");
    init_git_repo(&repo);
    let fake_path = install_fake_cli_bin(&tmp.path().join("fake-bin"));
    let _daemon = DaemonGuard::start(&home, Some(&fake_path));

    let rt = tokio::runtime::Runtime::new().unwrap();
    let sock = SwarmooPaths::from_home(&home).ipc_socket();
    let (id_pos, id_flag) = rt.block_on(async {
        let resp = IpcClient::request(
            &sock,
            &IpcRequest::ProjectUpsert(ProjectSpec {
                id: Some("p1".into()),
                name: "demo".into(),
                primary_repo_path: repo.clone(),
                readonly_repos: vec![],
                safety_mode: SafetyMode::Tiered,
                jrpg_theme: JrpgTheme::Office,
                template_source: None,
                config_json: None,
                spawn_admin: true,
            }),
        )
        .await
        .unwrap();
        assert!(matches!(resp, IpcResponse::Project(_)), "ProjectUpsert={resp:?}");

        let send = |payload: &str| {
            let sock = sock.clone();
            let payload = payload.to_string();
            async move {
                match IpcClient::request(
                    &sock,
                    &IpcRequest::InboxSend(swarmoo_core::InboxNew {
                        scope: swarmoo_core::InboxScope::Bot,
                        target_bot_id: Some("admin-p1".into()),
                        project_id: Some("p1".into()),
                        sender_bot_id: None,
                        category: InboxCategory::Request,
                        payload_json: payload,
                        pow_evidence_json: None,
                        priority: swarmoo_core::PRIORITY_WORKER,
                    }),
                )
                .await
                .unwrap()
                {
                    IpcResponse::InboxItem(it) => it.id,
                    other => panic!("expected InboxItem, got {other:?}"),
                }
            }
        };
        (send(r#"{"k":"pos"}"#).await, send(r#"{"k":"flag"}"#).await)
    });

    let ack_pos = swarmoo_cmd(&home, &["inbox", "ack", &id_pos]).output().unwrap();
    assert!(
        ack_pos.status.success(),
        "positional ack failed: stdout={} stderr={}",
        String::from_utf8_lossy(&ack_pos.stdout),
        String::from_utf8_lossy(&ack_pos.stderr)
    );
    let ack_flag = swarmoo_cmd(&home, &["inbox", "ack", "--id", &id_flag])
        .output()
        .unwrap();
    assert!(
        ack_flag.status.success(),
        "flag ack failed: stdout={} stderr={}",
        String::from_utf8_lossy(&ack_flag.stdout),
        String::from_utf8_lossy(&ack_flag.stderr)
    );
    let plist = swarmoo_cmd(&home, &["project", "list"]).output().unwrap();
    assert!(plist.status.success(), "project list stderr={}", String::from_utf8_lossy(&plist.stderr));
    assert!(String::from_utf8_lossy(&plist.stdout).contains("\"id\":\"p1\"") || String::from_utf8_lossy(&plist.stdout).contains("\"id\": \"p1\""), "plist={}", String::from_utf8_lossy(&plist.stdout));

    rt.block_on(async {
        let items = match IpcClient::request(
            &sock,
            &IpcRequest::InboxList {
                scope: "bot".into(),
                project_id: Some("p1".into()),
                bot_id: Some("admin-p1".into()),
                status: None,
                limit: None,
            },
        )
        .await
        .unwrap()
        {
            IpcResponse::InboxItems(items) => items,
            other => panic!("expected InboxItems, got {other:?}"),
        };
        for id in [&id_pos, &id_flag] {
            let item = items.iter().find(|i| &i.id == id).expect("item present");
            assert_eq!(item.status, InboxStatus::Approved, "item {id} must be approved");
        }
    });
}

#[cfg(unix)]
#[test]
fn cwd_root_mcp_stdio_exposes_strictly_seven_tools_and_proxies_all_calls() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let repo = tmp.path().join("repo");
    init_git_repo(&repo);
    let fake_path = install_fake_cli_bin(&tmp.path().join("fake-bin"));
    let _daemon = DaemonGuard::start(&home, Some(&fake_path));

    let rt = tokio::runtime::Runtime::new().unwrap();
    let sock = SwarmooPaths::from_home(&home).ipc_socket();
    rt.block_on(async {
        let resp = IpcClient::request(
            &sock,
            &IpcRequest::ProjectUpsert(ProjectSpec {
                id: Some("p1".into()),
                name: "demo".into(),
                primary_repo_path: repo.clone(),
                readonly_repos: vec![],
                safety_mode: SafetyMode::Tiered,
                jrpg_theme: JrpgTheme::Office,
                template_source: None,
                config_json: None,
                spawn_admin: true,
            }),
        )
        .await
        .unwrap();
        assert!(matches!(resp, IpcResponse::Project(_)), "ProjectUpsert={resp:?}");
        let _ = IpcClient::request(
            &sock,
            &IpcRequest::TaskUpsert(TaskSpec {
                id: Some("t1".into()),
                project_id: "p1".into(),
                swarm_id: None,
                title: "mcp task".into(),
                description: String::new(),
                deps: vec![],
                lane: swarmoo_core::RiskLane::Standard,
                execution_mode: swarmoo_core::TaskExecutionMode::Single,
                scope: None,
                write_allowlist: vec![],
                scenarios: vec![],
                prompt_override: None,
                skill_ops: vec![],
                ratchets: vec![],
                spec_key: None,
                race_engines: vec![],
                assignee_bot_id: None,
                actor_id: None,
                branch: None,
                status: Some(TaskStatus::InProgress),
            }),
        )
        .await
        .unwrap();
    });

    let mut mcp = swarmoo_cmd(&home, &["mcp"])
        .env("SWARMOO_BOT_ID", "bot-mcp")
        .env("SWARMOO_PROJECT_ID", "p1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = mcp.stdin.take().unwrap();
    let mut stdout = BufReader::new(mcp.stdout.take().unwrap());

    let mut rpc = |msg: Value| -> Value {
        writeln!(stdin, "{msg}").unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        stdout.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    };

    let init = rpc(json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}));
    assert!(init["result"].is_object());

    let list = rpc(json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}));
    let names: Vec<&str> = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "bb_get",
            "bb_cas_set",
            "bb_search",
            "inbox_send",
            "inbox_list",
            "inbox_ack",
            "chat_post",
            "chat_list",
            "task_submit_pow",
            "bot_list",
            "bot_spawn",
            "task_create",
            "task_list",
            "task_review",
            "project_list",
            "skill_list",
            "skill_read",
            "orchestration_list",
            "orchestration_status",
            "orchestration_propose_plan",
            "orchestration_audit_submit",
            "orchestration_handoff_get",
            "swarm_bus_post",
            "swarm_bus_read",
            "swarm_bus_ack",
        ],
        "got tools: {names:?}"
    );

    assert_ne!(
        rpc(json!({
            "jsonrpc":"2.0","id":3,"method":"tools/call",
            "params":{"name":"bb_cas_set","arguments":{"namespace":"project:p1","key":"m1","expected_version":0,"value_json":"{\"ok\":true}","updated_by":"bot-mcp"}}
        }))["result"]["isError"],
        true
    );
    assert!(
        rpc(json!({
            "jsonrpc":"2.0","id":4,"method":"tools/call",
            "params":{"name":"bb_get","arguments":{"namespace":"project:p1","key":"m1"}}
        }))["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("ok")
    );
    assert!(
        rpc(json!({
            "jsonrpc":"2.0","id":5,"method":"tools/call",
            "params":{"name":"bb_search","arguments":{"project_id":"p1","query":"ok"}}
        }))["result"]
            .is_object()
    );
    let sent = rpc(json!({
        "jsonrpc":"2.0","id":6,"method":"tools/call",
        "params":{"name":"inbox_send","arguments":{"scope":"user","category":"decision","payload_json":"{}","priority":50}}
    }));
    let text = sent["result"]["content"][0]["text"].as_str().unwrap();
    let parsed: Value = serde_json::from_str(text).unwrap();
    let item_id = parsed["Ok"]["id"]
        .as_str()
        .or_else(|| parsed["id"].as_str())
        .unwrap_or("")
        .to_string();
    assert!(!item_id.is_empty(), "sent text={text}");
    assert_ne!(
        rpc(json!({
            "jsonrpc":"2.0","id":7,"method":"tools/call",
            "params":{"name":"inbox_ack","arguments":{"item_id":item_id,"approved":true}}
        }))["result"]["isError"],
        true
    );
    assert_ne!(
        rpc(json!({
            "jsonrpc":"2.0","id":8,"method":"tools/call",
            "params":{"name":"chat_post","arguments":{"project_id":"p1","channel_id":"main","sender_id":"bot-mcp","content":"hi from mcp"}}
        }))["result"]["isError"],
        true
    );
    assert_ne!(
        rpc(json!({
            "jsonrpc":"2.0","id":9,"method":"tools/call",
            "params":{"name":"task_submit_pow","arguments":{"task_id":"t1","pow":{"commands":[{"command":"cargo test","exit_code":0,"summary":"ok"}],"diff_stat":"1 file","notes":null}}}
        }))["result"]["isError"],
        true
    );

    drop(stdin);
    assert!(mcp.wait().unwrap().success());
}

#[cfg(unix)]
#[test]
fn cwd_root_shim_tiered_hold_reject_hooks_and_readonly() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let repo = tmp.path().join("repo");
    init_git_repo(&repo);
    let hook_marker = tmp.path().join("hook-ran");
    let hook_path = repo.join(".git/hooks/pre-commit");
    fs::write(
        &hook_path,
        format!("#!/bin/sh\ntouch {}\nexit 1\n", hook_marker.display()),
    )
    .unwrap();
    fs::set_permissions(&hook_path, fs::Permissions::from_mode(0o755)).unwrap();

    let fake_path = install_fake_cli_bin(&tmp.path().join("fake-bin"));
    let _daemon = DaemonGuard::start(&home, Some(&fake_path));
    let paths = SwarmooPaths::from_home(&home);
    let sock = paths.ipc_socket();
    let rt = tokio::runtime::Runtime::new().unwrap();

    rt.block_on(async {
        let resp = IpcClient::request(
            &sock,
            &IpcRequest::ProjectUpsert(ProjectSpec {
                id: Some("p1".into()),
                name: "demo".into(),
                primary_repo_path: repo.clone(),
                readonly_repos: vec![],
                safety_mode: SafetyMode::Tiered,
                jrpg_theme: JrpgTheme::HeroesDemonLord,
                template_source: None,
                config_json: None,
                spawn_admin: true,
            }),
        )
        .await
        .unwrap();
        assert!(matches!(resp, IpcResponse::Project(_)), "ProjectUpsert={resp:?}");
        let resp = IpcClient::request(
            &sock,
            &IpcRequest::BotSpawn(BotSpawnSpec {
                id: Some("rev-shim".into()),
                project_id: "p1".into(),
                nickname: None,
                avatar_id: None,
                engine: EngineKind::ClaudeCode,
                role: BotRole::Reviewer,
                model_slot: ModelSlot::Reviewer,
                safety_mode: None,
                account_profile: None,
                mcp_enabled: false,
                bare_profile: true,
                worktree_slug: None,
                branch: None,
            }),
        )
        .await
        .unwrap();
        assert!(matches!(resp, IpcResponse::Bot(_)), "BotSpawn={resp:?}");
    });

    let shim_dir = paths.shim_dir("admin-p1");
    generate_shims(&shim_dir, Path::new(bin()), &DEFAULT_SHIM_TOOLS).unwrap();
    let shim_env = build_shim_env(&shim_dir, &fake_path);

    // Tiered commit within allowlist succeeds and neutralizes hostile pre-commit hook.
    fs::write(repo.join("src/lib.rs"), "pub fn v() -> u32 { 2 }\n").unwrap();
    assert!(
        Command::new("git")
            .args(["add", "src/lib.rs"])
            .current_dir(&repo)
            .output()
            .unwrap()
            .status
            .success()
    );
    let commit_ok = Command::new(shim_dir.join("git"))
        .args(["commit", "-m", "safe"])
        .current_dir(&repo)
        .env("SWARMOO_HOME", &home)
        .env("SWARMOO_BOT_ID", "admin-p1")
        .env("PATH", &shim_env.child_path)
        .env("SWARMOO_REAL_PATH", &shim_env.real_path)
        .output()
        .unwrap();
    assert!(
        commit_ok.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&commit_ok.stderr)
    );
    assert!(!hook_marker.exists(), "hostile pre-commit hook must be neutralized");

    // Tiered `git push` suspends until InboxResolve(approved: false) rejects it non-zero.
    let home_bg = home.clone();
    let repo_bg = repo.clone();
    let shim_git = shim_dir.join("git");
    let child_path = shim_env.child_path.clone();
    let real_p = shim_env.real_path.clone();
    let push_handle = std::thread::spawn(move || {
        Command::new(shim_git)
            .args(["push", "origin", "main"])
            .current_dir(&repo_bg)
            .env("SWARMOO_HOME", &home_bg)
            .env("SWARMOO_BOT_ID", "admin-p1")
            .env("PATH", &child_path)
            .env("SWARMOO_REAL_PATH", &real_p)
            .output()
            .unwrap()
    });

    rt.block_on(async {
        let mut approval_id = None;
        for _ in 0..80 {
            if let IpcResponse::InboxItems(items) = IpcClient::request(
                &sock,
                &IpcRequest::InboxList {
                    scope: "user".into(),
                    project_id: Some("p1".into()),
                    bot_id: None,
                    status: None,
                    limit: None,
                },
            )
            .await
            .unwrap()
                && let Some(it) = items.iter().find(|i| {
                    i.category == InboxCategory::Approval && i.status == InboxStatus::Pending
                })
            {
                approval_id = Some(it.id.clone());
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let id = approval_id.expect("shim git push must file pending Inbox approval");
        let _ = IpcClient::request(
            &sock,
            &IpcRequest::InboxResolve {
                item_id: id,
                approved: false,
                note: Some("blocked in e2e".into()),
            },
        )
        .await
        .unwrap();
    });
    let push_out = push_handle.join().unwrap();
    assert!(!push_out.status.success(), "rejected git push must exit non-zero");

    // ReadOnly reviewer denies `git commit` immediately.
    let ro_out = swarmoo_cmd(&home, &["__shim", "git", "commit", "-m", "nope"])
        .env("SWARMOO_BOT_ID", "rev-shim")
        .env("SWARMOO_REAL_PATH", &shim_env.real_path)
        .output()
        .unwrap();
    assert!(!ro_out.status.success());
}

#[cfg(unix)]
#[test]
fn cwd_root_real_daemon_pty_ctrl_c_and_grandchild_reaping() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let repo = tmp.path().join("repo");
    init_git_repo(&repo);
    let fake_path = install_fake_cli_bin(&tmp.path().join("fake-bin"));
    let _daemon = DaemonGuard::start(&home, Some(&fake_path));
    let sock = SwarmooPaths::from_home(&home).ipc_socket();

    let rt = tokio::runtime::Runtime::new().unwrap();
    let gpid: i32 = rt.block_on(async {
        let resp = IpcClient::request(
            &sock,
            &IpcRequest::ProjectUpsert(ProjectSpec {
                id: Some("p1".into()),
                name: "demo".into(),
                primary_repo_path: repo.clone(),
                readonly_repos: vec![],
                safety_mode: SafetyMode::Tiered,
                jrpg_theme: JrpgTheme::Classroom,
                template_source: None,
                config_json: None,
                spawn_admin: true,
            }),
        )
        .await
        .unwrap();
        assert!(matches!(resp, IpcResponse::Project(_)), "ProjectUpsert={resp:?}");

        let mut session = swarmoo_core::IpcSession::connect(&sock).await.unwrap();
        let attach_resp = session
            .request(IpcRequest::PtyAttach {
                bot_id: "admin-p1".into(),
                cols: 80,
                rows: 24,
            })
            .await
            .unwrap();
        assert!(matches!(attach_resp, IpcResponse::Ack { .. }));

        let mut captured = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if let Ok(Some(ev)) =
                tokio::time::timeout(Duration::from_millis(200), session.recv_event()).await
            {
                match ev {
                    IpcEvent::PtySnapshot { vt_replay, .. } => {
                        captured.extend_from_slice(&vt_replay);
                    }
                    IpcEvent::PtyOutput { data, .. } => {
                        captured.extend_from_slice(&data);
                    }
                    _ => {}
                }
            }
            if String::from_utf8_lossy(&captured).contains("GPID=") {
                break;
            }
        }
        let captured_str = String::from_utf8_lossy(&captured);
        let gpid_start = captured_str
            .find("GPID=")
            .unwrap_or_else(|| panic!("expected GPID from fake claude in real PTY, captured={captured_str:?}"))
            + 5;
        let digits: String = captured_str[gpid_start..]
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect();
        let gpid: i32 = digits.parse().expect("valid GPID digits");

        // Send Ctrl+C (0x03) and tear down the bot -> grandchild must die.
        let _ = IpcClient::request(
            &sock,
            &IpcRequest::PtyInput {
                bot_id: "admin-p1".into(),
                bytes: vec![0x03],
            },
        )
        .await
        .unwrap();
        let _ = IpcClient::request(
            &sock,
            &IpcRequest::BotHookReport {
                bot_id: "admin-p1".into(),
                state_hint: BotState::WaitingHuman,
            },
        )
        .await
        .unwrap();
        let _ = IpcClient::request(
            &sock,
            &IpcRequest::BotTeardown {
                bot_id: "admin-p1".into(),
            },
        )
        .await
        .unwrap();
        gpid
    });

    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if unsafe { libc::kill(gpid, 0) } != 0 {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert_ne!(unsafe { libc::kill(gpid, 0) }, 0, "grandchild {gpid} must be reaped");
}

#[cfg(unix)]
#[test]
fn cli_skill_import_read_capability_preview_task_race_and_worker_logs() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let repo = tmp.path().join("repo");
    let skill_src = tmp.path().join("ext-skill");
    init_git_repo(&repo);
    fs::create_dir_all(skill_src.join("references")).unwrap();
    fs::write(
        skill_src.join("SKILL.md"),
        "---\nname: CLI Demo Skill\ndescription: Demonstrates CLI import and read\ndefault_mode: on_demand\n---\nCLI skill body\n",
    )
    .unwrap();
    fs::write(skill_src.join("references/guide.md"), "Guide details").unwrap();

    let fake_path = install_fake_cli_bin(&tmp.path().join("fake-bin"));
    let _daemon = DaemonGuard::start(&home, Some(&fake_path));
    let paths = SwarmooPaths::from_home(&home);
    let sock = paths.ipc_socket();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let resp = IpcClient::request(
            &sock,
            &IpcRequest::ProjectUpsert(ProjectSpec {
                id: Some("p-cli".into()),
                name: "clidemo".into(),
                primary_repo_path: repo.clone(),
                readonly_repos: vec![],
                safety_mode: SafetyMode::Tiered,
                jrpg_theme: JrpgTheme::Office,
                template_source: None,
                config_json: None,
                spawn_admin: false,
            }),
        )
        .await
        .unwrap();
        assert!(matches!(resp, IpcResponse::Project(_)));
        let _ = IpcClient::request(
            &sock,
            &IpcRequest::BbCasSet {
                namespace: "project:p-cli".into(),
                key: "spec/cli-race".into(),
                expected_version: 0,
                value_json: r#"{"goal":"test"}"#.into(),
                updated_by: "human".into(),
            },
        )
        .await
        .unwrap();
    });

    // 1. skill import
    let out = swarmoo_cmd(
        &home,
        &[
            "skill",
            "import",
            skill_src.to_str().unwrap(),
            "--layer",
            "project",
            "--project",
            "p-cli",
        ],
    )
    .output()
    .unwrap();
    assert!(out.status.success(), "skill import stderr={}", String::from_utf8_lossy(&out.stderr));
    let imported: Value = serde_json::from_slice(&out.stdout).unwrap();
    let skill_id = imported["asset"]["id"].as_str().unwrap().to_string();

    // 2. capability bind + preview
    let out = swarmoo_cmd(
        &home,
        &[
            "capability",
            "bind",
            "--scope",
            "project",
            "--project",
            "p-cli",
            "--add-skill",
            &format!("{skill_id}:always"),
        ],
    )
    .output()
    .unwrap();
    assert!(out.status.success(), "capability bind stderr={}", String::from_utf8_lossy(&out.stderr));

    let out = swarmoo_cmd(
        &home,
        &["capability", "preview", "--project", "p-cli", "--role", "worker"],
    )
    .output()
    .unwrap();
    assert!(out.status.success(), "capability preview stderr={}", String::from_utf8_lossy(&out.stderr));
    let preview_str = String::from_utf8_lossy(&out.stdout);
    assert!(preview_str.contains("CLI skill body"), "preview={preview_str}");

    // 3. skill list + skill read (with SWARMOO_RUN_ID attribution)
    let out = swarmoo_cmd(&home, &["skill", "list", "--project", "p-cli"])
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains(&skill_id));

    let out = swarmoo_cmd(
        &home,
        &["skill", "read", &skill_id, "--path", "references/guide.md", "--project", "p-cli"],
    )
    .env("SWARMOO_RUN_ID", "run-cli-1")
    .output()
    .unwrap();
    assert!(out.status.success(), "skill read stderr={}", String::from_utf8_lossy(&out.stderr));
    assert!(String::from_utf8_lossy(&out.stdout).contains("Guide details"));

    // 4. task create --lane full --race
    let out = swarmoo_cmd(
        &home,
        &[
            "task",
            "create",
            "--project",
            "p-cli",
            "--id",
            "t-cli-race",
            "--title",
            "CLI Race",
            "--lane",
            "full",
            "--race",
            "--spec-key",
            "spec/cli-race",
            "--allow",
            "src/**",
        ],
    )
    .output()
    .unwrap();
    assert!(out.status.success(), "task create stderr={}", String::from_utf8_lossy(&out.stderr));
    let created: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(created["lane"], "full");
    assert_eq!(created["execution_mode"], "race");

    // 5. worker list + worker logs
    let out = swarmoo_cmd(&home, &["worker", "list", "--project", "p-cli"])
        .output()
        .unwrap();
    assert!(out.status.success(), "worker list stderr={}", String::from_utf8_lossy(&out.stderr));

    fs::create_dir_all(paths.worker_logs_dir()).unwrap();
    fs::write(
        paths.worker_logs_dir().join("run-sample.jsonl"),
        "{\"type\":\"result\",\"result\":\"ok\"}\n",
    )
    .unwrap();
    let out = swarmoo_cmd(&home, &["worker", "logs", "run-sample"])
        .output()
        .unwrap();
    assert!(out.status.success(), "worker logs stderr={}", String::from_utf8_lossy(&out.stderr));
    assert!(String::from_utf8_lossy(&out.stdout).contains("\"result\":\"ok\""));
}
