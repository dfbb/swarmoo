#[cfg(unix)]
mod unix_tests {
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use swarmoo_pty::{PtyExitStatus, PtyOutputMsg, PtySize, PtySpawnOpts, spawn};

    #[derive(Default)]
    struct Capture {
        bytes: Vec<u8>,
        exit: Option<PtyExitStatus>,
    }

    fn wait_until<F: Fn() -> bool>(timeout: Duration, pred: F) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if pred() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        pred()
    }

    fn pid_alive(pid: i32) -> bool {
        // SAFETY: signal 0 only checks existence without sending a signal.
        let rc = unsafe { libc::kill(pid, 0) };
        rc == 0
    }

    #[test]
    fn streams_output_before_exit_status_and_reports_clean_zero() {
        let cap = Arc::new(Mutex::new(Capture::default()));
        let cap_cb = Arc::clone(&cap);
        let saw_data_before_exit = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag_cb = Arc::clone(&saw_data_before_exit);

        let _pty = spawn(
            PtySpawnOpts {
                shell: Some("/bin/sh".into()),
                args: vec!["-c".into(), "printf 'hello-pty-123\\n'; exit 0".into()],
                size: PtySize::default(),
                ..Default::default()
            },
            move |msg| {
                let mut g = cap_cb.lock().unwrap();
                match msg {
                    PtyOutputMsg::Data(chunk) => {
                        if g.exit.is_none() {
                            flag_cb.store(true, std::sync::atomic::Ordering::Release);
                        }
                        g.bytes.extend_from_slice(&chunk);
                    }
                    PtyOutputMsg::Exited(status) => {
                        g.exit = Some(status);
                    }
                }
            },
        )
        .unwrap();

        assert!(wait_until(Duration::from_secs(5), || {
            cap.lock().unwrap().exit.is_some()
        }));
        let g = cap.lock().unwrap();
        let text = String::from_utf8_lossy(&g.bytes);
        assert!(text.contains("hello-pty-123"), "got output: {text:?}");
        assert!(saw_data_before_exit.load(std::sync::atomic::Ordering::Acquire));
        assert!(g.exit.as_ref().unwrap().is_clean_zero());
    }

    #[test]
    fn resize_updates_pty_kernel_dimensions() {
        let cap = Arc::new(Mutex::new(Capture::default()));
        let cap_cb = Arc::clone(&cap);

        let pty = spawn(
            PtySpawnOpts {
                shell: Some("/bin/sh".into()),
                args: vec![
                    "-c".into(),
                    "echo READY; read _; stty size".into(),
                ],
                size: PtySize {
                    cols: 80,
                    rows: 24,
                    cell_w_px: 8,
                    cell_h_px: 16,
                },
                ..Default::default()
            },
            move |msg| {
                let mut g = cap_cb.lock().unwrap();
                match msg {
                    PtyOutputMsg::Data(d) => g.bytes.extend_from_slice(&d),
                    PtyOutputMsg::Exited(s) => g.exit = Some(s),
                }
            },
        )
        .unwrap();

        assert!(wait_until(Duration::from_secs(5), || {
            String::from_utf8_lossy(&cap.lock().unwrap().bytes).contains("READY")
        }));
        pty.resize(PtySize {
            cols: 103,
            rows: 37,
            cell_w_px: 8,
            cell_h_px: 16,
        })
        .unwrap();
        pty.write_all(b"\n").unwrap();

        assert!(wait_until(Duration::from_secs(5), || {
            cap.lock().unwrap().exit.is_some()
        }));
        let g = cap.lock().unwrap();
        let text = String::from_utf8_lossy(&g.bytes);
        assert!(text.contains("37 103"), "expected `37 103`, got: {text:?}");
    }

    #[test]
    fn ctrl_c_hard_interrupts_running_foreground_process() {
        let cap = Arc::new(Mutex::new(Capture::default()));
        let cap_cb = Arc::clone(&cap);

        let pty = spawn(
            PtySpawnOpts {
                shell: Some("/bin/sh".into()),
                args: vec![
                    "-c".into(),
                    "trap 'echo CAUGHT_SIGINT; exit 130' INT; echo READY; while :; do sleep 0.05; done".into(),
                ],
                size: PtySize::default(),
                ..Default::default()
            },
            move |msg| {
                let mut g = cap_cb.lock().unwrap();
                match msg {
                    PtyOutputMsg::Data(d) => g.bytes.extend_from_slice(&d),
                    PtyOutputMsg::Exited(s) => g.exit = Some(s),
                }
            },
        )
        .unwrap();

        assert!(wait_until(Duration::from_secs(5), || {
            String::from_utf8_lossy(&cap.lock().unwrap().bytes).contains("READY")
        }));
        pty.write_all(&[0x03]).unwrap();

        assert!(wait_until(Duration::from_secs(5), || {
            cap.lock().unwrap().exit.is_some()
        }));
        let g = cap.lock().unwrap();
        let text = String::from_utf8_lossy(&g.bytes);
        assert!(text.contains("CAUGHT_SIGINT"), "got: {text:?}");
        assert_eq!(g.exit.as_ref().unwrap().code, 130);
    }

    #[test]
    fn kill_reaps_child_and_background_grandchild_via_process_group() {
        let cap = Arc::new(Mutex::new(Capture::default()));
        let cap_cb = Arc::clone(&cap);

        let pty = spawn(
            PtySpawnOpts {
                shell: Some("/bin/sh".into()),
                args: vec![
                    "-c".into(),
                    "sleep 60 & GPID=$!; echo GPID=$GPID; wait".into(),
                ],
                size: PtySize::default(),
                ..Default::default()
            },
            move |msg| {
                let mut g = cap_cb.lock().unwrap();
                match msg {
                    PtyOutputMsg::Data(d) => g.bytes.extend_from_slice(&d),
                    PtyOutputMsg::Exited(s) => g.exit = Some(s),
                }
            },
        )
        .unwrap();

        assert!(wait_until(Duration::from_secs(5), || {
            let g = cap.lock().unwrap();
            let s = String::from_utf8_lossy(&g.bytes);
            s.contains("GPID=") && s.contains('\n')
        }));

        let gpid: i32 = {
            let g = cap.lock().unwrap();
            let text = String::from_utf8_lossy(&g.bytes);
            text.lines()
                .find_map(|l| l.trim().strip_prefix("GPID="))
                .unwrap()
                .parse()
                .unwrap()
        };
        let parent_pid = pty.child_pid() as i32;
        assert!(pid_alive(gpid), "grandchild {gpid} should be running");

        pty.kill().unwrap();
        assert!(wait_until(Duration::from_secs(5), || {
            cap.lock().unwrap().exit.is_some()
        }));
        assert!(wait_until(Duration::from_secs(2), || !pid_alive(parent_pid)));
        assert!(wait_until(Duration::from_secs(2), || !pid_alive(gpid)));
    }

    #[test]
    fn spawn_reports_exec_failure_for_missing_binary() {
        let res = spawn(
            PtySpawnOpts {
                shell: Some("/nonexistent/swarmoo-no-such-binary".into()),
                ..Default::default()
            },
            |_| {},
        );
        assert!(res.is_err());
    }
}
