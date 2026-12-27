use super::*;

#[test]
fn browser_cancel_waits_for_cleanup_and_discards_late_receipts() {
    let manager = BackgroundSessionManager::new(1);
    let (tx, rx) = std::sync::mpsc::channel();
    let job = manager
        .start(Work::Browser(Box::new(move |profile, stop| {
            tx.send(profile.to_owned()).unwrap();
            while !stop.load(std::sync::atomic::Ordering::Acquire) {
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            tx.send("closed".into()).unwrap();
            Ok(json!({"ok":true,"completed":3}))
        })))
        .unwrap();
    assert_eq!(
        rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap(),
        job.id
    );
    assert_eq!(
        manager.status(&job.id).unwrap().mode,
        BackgroundMode::IsolatedBrowser
    );
    assert!(manager.start_job(BackgroundJobSpec::Workspace).is_err());
    manager.cancel_job(&job.id).unwrap();
    assert_eq!(rx.try_recv().unwrap(), "closed");
    assert_eq!(manager.status(&job.id).unwrap().state, JobState::Cancelled);
    assert_eq!(manager.browser_result(&job.id).unwrap(), None);
}

#[test]
fn browser_reports_partial_progress_and_explicit_downgrade() {
    let manager = BackgroundSessionManager::new(1);
    for (reply, steps) in [
        (Ok(json!({"ok":false,"completed":2})), 2),
        (Err("unsupported_in_driver_version".to_owned()), 0),
    ] {
        let job = manager
            .start(Work::Browser(Box::new(move |_, _| reply)))
            .unwrap();
        let start = Instant::now();
        while manager.status(&job.id).unwrap().state == JobState::Running {
            assert!(start.elapsed().as_secs() < 3);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        let status = manager.status(&job.id).unwrap();
        assert_eq!(status.steps, steps);
        assert_eq!(status.state, JobState::Failed);
        if steps == 0 {
            assert!(status.summary.contains("WindowlessUia"))
        }
    }
}

#[test]
fn stale_driver_target_waits_for_takeover_without_fallback() {
    let m = BackgroundSessionManager::new(1);
    let h = m
        .start_job(BackgroundJobSpec::WindowlessUia {
            pid: 1,
            window_id: 1,
            steps: vec![json!({"op":"click","element_token":"expired:42"})],
        })
        .unwrap();
    let start = Instant::now();
    while m.status(&h.id).unwrap().state == JobState::Running {
        assert!(start.elapsed().as_secs() < 3);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(m.status(&h.id).unwrap().state, JobState::WaitingTakeover);
    assert!(m.complete_workspace(&h.id, 1, true).is_err());
    m.cancel_job(&h.id).unwrap();
    assert_eq!(m.status(&h.id).unwrap().state, JobState::Cancelled);
}

#[test]
fn quotas_handoff_and_cleanup() {
    let m = BackgroundSessionManager::new(1);
    let h = m.start_job(BackgroundJobSpec::Workspace).unwrap();
    assert!(m.start_job(BackgroundJobSpec::Workspace).is_err());
    let dest = std::env::temp_dir().join(unique());
    fs::create_dir(&dest).unwrap();
    fs::write(h.work_dir.join("report.txt"), "ok").unwrap();
    assert!(m.handoff_artifacts(&h.id, &dest.join("..")).is_err());
    assert!(m.handoff_artifacts("../bad", &dest).is_err());
    let out = m.handoff_artifacts(&h.id, &dest).unwrap();
    assert_eq!(fs::read(&out[0]).unwrap(), b"ok");
    assert!(m.handoff_artifacts(&h.id, &dest).is_err());
    fs::hard_link(&out[0], h.work_dir.join("linked")).unwrap();
    let other = std::env::temp_dir().join(unique());
    fs::create_dir(&other).unwrap();
    assert!(m.handoff_artifacts(&h.id, &other).is_err());
    assert_eq!(fs::read_dir(other).unwrap().count(), 0);
    m.cancel_all();
    assert_eq!(m.status(&h.id).unwrap().state, JobState::Cancelled);
    let next = m.start_job(BackgroundJobSpec::Workspace).unwrap();
    assert_ne!(h.work_dir, next.work_dir);
    m.complete_workspace(&next.id, 3, true).unwrap();
    m.cancel_all();
    assert_eq!(m.status(&next.id).unwrap().state, JobState::Completed);
    assert_eq!(m.list_jobs().len(), 2);
}
#[cfg(windows)]
#[test]
fn hidden_desktop_probe() {
    if let Err(e) = isolated_desktop_supported() {
        assert!(e.contains("WindowlessUia"), "{e}");
        assert!(
            e.contains("Session 0") || e.contains("os error 5") || e.contains("os error 1314"),
            "{e}"
        );
    }
}
#[cfg(windows)]
#[test]
fn worker_fixture() {
    // Only the explicitly filtered child test runs this branch.
    let cwd = std::env::current_dir().unwrap();
    if !std::env::args().any(|a| a == "--exact")
        || !cwd.parent().is_some_and(|p| p.ends_with("bg-jobs"))
    {
        return;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentThreadId() -> u32;
    }
    #[link(name = "user32")]
    extern "system" {
        fn GetThreadDesktop(id: u32) -> isize;
        fn GetUserObjectInformationW(
            h: isize,
            index: i32,
            data: *mut u16,
            len: u32,
            needed: *mut u32,
        ) -> i32;
    }
    let mut name = [0u16; 256];
    let mut needed = 0;
    unsafe {
        let h = GetThreadDesktop(GetCurrentThreadId());
        assert_ne!(
            GetUserObjectInformationW(h, 2, name.as_mut_ptr(), 512, &mut needed),
            0
        );
    }
    let name = String::from_utf16_lossy(&name[..needed as usize / 2 - 1]);
    assert_eq!(
        name,
        format!("SkyVox_Bg_{}", cwd.file_name().unwrap().to_str().unwrap())
    );
    fs::write("spawn.fixture", name).unwrap();
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "background_session::tests::sleeper_fixture"])
        .spawn()
        .unwrap();
    fs::write("child.pid", child.id().to_string()).unwrap();
    std::thread::sleep(std::time::Duration::from_secs(30));
}
#[cfg(windows)]
#[test]
fn sleeper_fixture() {
    if std::env::args().any(|a| a == "--exact")
        && std::env::current_dir()
            .unwrap()
            .join("spawn.fixture")
            .exists()
    {
        std::thread::sleep(std::time::Duration::from_secs(30));
    }
}
#[cfg(windows)]
#[test]
fn kill_on_close_includes_descendants() {
    use std::{ffi::c_void, time::Duration};
    #[link(name = "kernel32")]
    extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut c_void;
        fn WaitForSingleObject(handle: *mut c_void, ms: u32) -> u32;
        fn CloseHandle(handle: *mut c_void) -> i32;
    }
    if isolated_desktop_supported().is_err() {
        return;
    }
    let manager = BackgroundSessionManager::new(1);
    let job = manager
        .start_job(BackgroundJobSpec::IsolatedDesktop {
            program: std::env::current_exe().unwrap(),
            args: vec![
                "--exact".into(),
                "background_session::tests::worker_fixture".into(),
            ],
        })
        .unwrap();
    let dir = &job.work_dir;
    let start = Instant::now();
    let pid = loop {
        if let Some(pid) = fs::read_to_string(dir.join("child.pid"))
            .ok()
            .and_then(|v| v.parse::<u32>().ok())
        {
            break pid;
        }
        assert!(
            start.elapsed() < Duration::from_secs(8)
                && manager.status(&job.id).unwrap().state == JobState::Running,
            "worker exit {:?}",
            manager.status(&job.id)
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    unsafe {
        let child = OpenProcess(0x100000, 0, pid);
        assert!(!child.is_null());
        assert_eq!(WaitForSingleObject(child, 0), 258);
        manager.cancel_job(&job.id).unwrap();
        assert_eq!(manager.status(&job.id).unwrap().state, JobState::Cancelled);
        let result = WaitForSingleObject(child, 3000);
        CloseHandle(child);
        assert_eq!(result, 0);
    }
}
#[cfg(windows)]
#[test]
fn isolated_process_completes() {
    if isolated_desktop_supported().is_err() {
        return;
    }
    let m = BackgroundSessionManager::new(1);
    let h = m
        .start_job(BackgroundJobSpec::IsolatedDesktop {
            program: std::env::current_exe().unwrap(),
            args: vec![
                "--exact".into(),
                "background_session::tests::sleeper_fixture".into(),
            ],
        })
        .unwrap();
    let start = Instant::now();
    while m.status(&h.id).unwrap().state == JobState::Running {
        assert!(start.elapsed().as_secs() < 8);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(m.status(&h.id).unwrap().state, JobState::Completed);
}
