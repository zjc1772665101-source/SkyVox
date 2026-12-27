//! Per-run background work. No path here activates a window or switches desktops.
//! A working directory is an output convention, not a filesystem sandbox.
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Component, Path, PathBuf},
    sync::{Arc, Mutex},
    time::Instant,
};
#[cfg(windows)]
mod native;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackgroundMode {
    Text,
    WindowlessUia,
    IsolatedBrowser,
    IsolatedDesktop,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobState {
    Starting,
    Running,
    WaitingTakeover,
    Completed,
    Cancelled,
    Failed,
}
impl JobState {
    pub fn active(self) -> bool {
        matches!(self, Self::Starting | Self::Running | Self::WaitingTakeover)
    }
}
#[derive(Debug, Clone)]
pub enum BackgroundJobSpec {
    /// Caller supplies already reviewed driver actions; foreground fallback is always disabled.
    WindowlessUia {
        pid: u32,
        window_id: u64,
        steps: Vec<Value>,
    },
    IsolatedDesktop {
        program: PathBuf,
        args: Vec<String>,
    },
    /// Reserve a workspace for a local producer without starting a process.
    Workspace,
}
#[derive(Debug, Clone)]
pub struct BackgroundJobHandle {
    pub id: String,
    pub work_dir: PathBuf,
}
#[derive(Debug, Clone)]
pub struct BackgroundJob {
    pub id: String,
    pub state: JobState,
    pub mode: BackgroundMode,
    pub steps: u32,
    pub elapsed_ms: u64,
    pub summary: &'static str,
    pub artifacts: Vec<String>,
}
impl BackgroundJob {
    pub fn json(&self) -> Value {
        json!({"id":self.id,"state":format!("{:?}",self.state),"mode":format!("{:?}",self.mode),
            "steps":self.steps,"elapsed_ms":self.elapsed_ms,"summary":self.summary,"artifacts":self.artifacts})
    }
}
struct Entry {
    cancel_model: Option<Box<dyn FnOnce(&str) + Send>>,
    answer: Option<String>,
    browser_stop: Option<Arc<std::sync::atomic::AtomicBool>>,
    browser_result: Option<Value>,
    browser_worker: Option<std::thread::JoinHandle<()>>,
    workspace: bool,
    status: BackgroundJob,
    dir: PathBuf,
    start: Instant,
    #[cfg(windows)]
    process: Option<native::Session>,
}
impl Entry {
    fn finish(&mut self, state: JobState, summary: &'static str) {
        if let Some(cancel) = self.cancel_model.take() {
            if state == JobState::Cancelled { cancel(&self.status.id); }
        }
        if let Some(stop) = self.browser_stop.take() {
            stop.store(true, std::sync::atomic::Ordering::Release);
        }
        #[cfg(windows)]
        drop(self.process.take());
        self.status.state = state;
        self.status.summary = summary;
        self.status.elapsed_ms = self.start.elapsed().as_millis() as u64;
    }
    fn snapshot(&self) -> BackgroundJob {
        let mut s = self.status.clone();
        if s.state.active() {
            s.elapsed_ms = self.start.elapsed().as_millis() as u64;
        }
        if !self.dir.as_os_str().is_empty() {
            s.artifacts = files(&self.dir).unwrap_or_default();
        }
        s
    }
}
type Slot = Arc<Mutex<Entry>>;
type BrowserWork =
    Box<dyn FnOnce(&str, Arc<std::sync::atomic::AtomicBool>) -> Result<Value, String> + Send>;
enum Work {
    Existing(BackgroundJobSpec),
    Browser(BrowserWork),
    Text {
        run: Box<dyn FnOnce(&str) -> Result<String,String> + Send>,
        cancel: Box<dyn FnOnce(&str) + Send>,
    },
}
pub struct BackgroundSessionManager {
    limit: usize,
    jobs: Mutex<BTreeMap<String, Slot>>,
}
impl Default for BackgroundSessionManager {
    fn default() -> Self {
        Self::new(4)
    }
}
impl Drop for BackgroundSessionManager {
    fn drop(&mut self) {
        self.cancel_all();
    }
}
fn unique() -> String {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    format!(
        "{}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    )
}
pub fn isolated_desktop_supported() -> Result<(), String> {
    #[cfg(windows)]
    {
        native::probe(&unique())
    }
    #[cfg(not(windows))]
    {
        Err("Windows required; select WindowlessUia".into())
    }
}
impl BackgroundSessionManager {
    pub fn new(limit: usize) -> Self {
        Self {
            limit,
            jobs: Mutex::default(),
        }
    }
    fn slot(&self, id: &str) -> Result<Slot, String> {
        self.jobs
            .lock()
            .unwrap()
            .get(id)
            .cloned()
            .ok_or("unknown job".into())
    }
    pub fn start_job(&self, spec: BackgroundJobSpec) -> Result<BackgroundJobHandle, String> {
        self.start(Work::Existing(spec))
    }

    /// The model sees only the supplied text. No desktop, file or tool handles are passed in.
    pub fn start_text(
        &self,
        run: impl FnOnce(&str) -> Result<String,String> + Send + 'static,
        cancel: impl FnOnce(&str) + Send + 'static,
    ) -> Result<BackgroundJobHandle, String> {
        self.start(Work::Text { run: Box::new(run), cancel: Box::new(cancel) })
    }

    pub fn take_answer(&self, id: &str) -> Option<String> {
        self.slot(id).ok()?.lock().unwrap().answer.take()
    }

    /// Lightweight polling for the live UI. Avoid scanning artifact directories on every tick.
    pub fn state(&self, id: &str) -> Option<JobState> {
        Some(self.slot(id).ok()?.lock().unwrap().status.state)
    }
    /// Called after the host's background-write gate. Keeps exhaustive legacy job matches intact.
    pub fn start_isolated_browser(
        &self,
        url: String,
        steps: Vec<Value>,
    ) -> Result<BackgroundJobHandle, String> {
        self.start(Work::Browser(Box::new(move |profile, stop| {
            crate::browser_scope::run_job(&url, profile, &steps, stop)
        })))
    }
    fn start(&self, spec: Work) -> Result<BackgroundJobHandle, String> {
        let mut jobs = self.jobs.lock().unwrap();
        if jobs
            .values()
            .filter(|e| e.lock().unwrap().status.state.active())
            .count()
            >= self.limit
        {
            return Err("background concurrency limit".into());
        }
        let id = unique();
        let dir = if matches!(spec, Work::Text { .. }) {
            PathBuf::new()
        } else {
            let root = kalino_base::places::data().join("bg-jobs");
            fs::create_dir_all(&root).map_err(|e| e.to_string())?;
            check_dir(&root)?;
            let dir = root.join(&id);
            fs::create_dir(&dir).map_err(|e| e.to_string())?;
            dir
        };
        let mut entry = Entry {
            cancel_model: None,
            answer: None,
            browser_stop: None,
            browser_result: None,
            browser_worker: None,
            workspace: matches!(&spec, Work::Existing(BackgroundJobSpec::Workspace)),
            status: BackgroundJob {
                id: id.clone(),
                mode: BackgroundMode::WindowlessUia,
                state: JobState::Starting,
                steps: 0,
                elapsed_ms: 0,
                summary: "starting",
                artifacts: vec![],
            },
            dir: dir.clone(),
            start: Instant::now(),
            #[cfg(windows)]
            process: None,
        };
        let mut driver = None;
        let mut browser = None;
        let mut text = None;
        match spec {
            Work::Text { run, cancel } => {
                entry.status.mode = BackgroundMode::Text;
                entry.cancel_model = Some(cancel);
                text = Some(run);
            }
            Work::Browser(work) => {
                let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
                entry.browser_stop = Some(stop.clone());
                entry.status.mode = BackgroundMode::IsolatedBrowser;
                browser = Some((work, stop, id.clone()));
            }
            Work::Existing(BackgroundJobSpec::Workspace) => {}
            Work::Existing(BackgroundJobSpec::WindowlessUia {
                pid,
                window_id,
                steps,
            }) => {
                let args = json!({"pid":pid,"window_id":window_id,"steps":steps});
                crate::cua::request("cua_act", &args)?;
                driver = Some(args);
            }
            Work::Existing(BackgroundJobSpec::IsolatedDesktop { program, args }) => {
                #[cfg(windows)]
                {
                    entry.process = Some(native::Session::launch(&id, &dir, &program, &args)?);
                    entry.status.mode = BackgroundMode::IsolatedDesktop;
                }
                #[cfg(not(windows))]
                {
                    let _ = (program, args);
                    return Err("Windows required; select WindowlessUia".into());
                }
            }
        }
        entry.status.state = JobState::Running;
        entry.status.summary = "running";
        let slot = Arc::new(Mutex::new(entry));
        if let Some(run) = text {
            let task = slot.clone();
            let request = id.clone();
            std::thread::Builder::new().name("skyvox-bg-text".into()).spawn(move || {
                if task.lock().unwrap().status.state != JobState::Running { return; }
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(&request)));
                let mut job = task.lock().unwrap();
                if job.status.state != JobState::Running { return; }
                match result {
                    Ok(Ok(answer)) if !answer.trim().is_empty() => {
                        job.answer = Some(answer);
                        job.status.steps = 1;
                        job.finish(JobState::Completed, "text_completed");
                    }
                    Ok(Err(error)) => job.finish(JobState::Failed, match error.as_str() {
                        "no verified web text" => "web_unverified",
                        "step limit" => "step_limit",
                        "model failed" => "model_failed",
                        _ => "text_failed",
                    }),
                    _ => job.finish(JobState::Failed, "text_failed"),
                }
            }).map_err(|e| e.to_string())?;
        }
        if let Some((work, stop, profile)) = browser {
            let task = slot.clone();
            let worker=std::thread::Builder::new().spawn(move || {
                let result = work(&profile, stop);
                let mut j = task.lock().unwrap();
                if j.status.state != JobState::Running {return}
                match result {
                    Ok(value) => {
                        j.status.steps = value["completed"].as_u64().unwrap_or(0) as u32;
                        let ok = value["ok"] == true;
                        j.browser_result = Some(value);
                        if ok {j.finish(JobState::Completed,"browser_completed")}
                        else {j.finish(JobState::Failed,"browser_partial")}
                    }
                    Err(e) if e.starts_with("unsupported_in_driver_version") =>
                        j.finish(JobState::Failed,"unsupported_in_driver_version: select WindowlessUia or IsolatedDesktop"),
                    Err(_) => j.finish(JobState::Failed,"browser_rejected_or_unverified"),
                }
            }).map_err(|e|e.to_string())?;
            slot.lock().unwrap().browser_worker = Some(worker);
        }
        if let Some(args) = driver {
            let task = slot.clone();
            std::thread::Builder::new()
                .spawn(move || {
                    if task.lock().unwrap().status.state != JobState::Running {
                        return;
                    }
                    let result = crate::cua::execute("cua_act", &args);
                    let mut j = task.lock().unwrap();
                    if j.status.state != JobState::Running {
                        return;
                    }
                    if result.is_ok() {
                        j.status.steps = args["steps"].as_array().unwrap().len() as u32;
                        j.finish(JobState::Completed, "driver_completed");
                    } else {
                        j.finish(JobState::WaitingTakeover, "driver_unverified")
                    }
                })
                .map_err(|e| e.to_string())?;
        }
        #[cfg(windows)]
        if slot.lock().unwrap().process.is_some() {
            let task = slot.clone();
            std::thread::Builder::new()
                .spawn(move || loop {
                    {
                        let mut j = task.lock().unwrap();
                        let Some(p) = &j.process else { return };
                        if let Some(ok) = p.finished() {
                            j.status.steps = 1;
                            if ok {
                                j.finish(JobState::Completed, "process_exited")
                            } else {
                                j.finish(JobState::Failed, "process_failed")
                            }
                            return;
                        }
                    }
                    std::thread::sleep(std::time::Duration::from_millis(20));
                })
                .map_err(|e| e.to_string())?;
        }
        jobs.insert(id.clone(), slot);
        Ok(BackgroundJobHandle { id, work_dir: dir })
    }
    pub fn browser_result(&self, id: &str) -> Result<Option<Value>, String> {
        Ok(self.slot(id)?.lock().unwrap().browser_result.clone())
    }
    pub fn status(&self, id: &str) -> Result<BackgroundJob, String> {
        Ok(self.slot(id)?.lock().unwrap().snapshot())
    }
    pub fn list_jobs(&self) -> Vec<BackgroundJob> {
        let slots: Vec<_> = self.jobs.lock().unwrap().values().cloned().collect();
        slots.iter().map(|s| s.lock().unwrap().snapshot()).collect()
    }
    pub fn cancel_job(&self, id: &str) -> Result<(), String> {
        let slot = self.slot(id)?;
        Self::cancel(&slot);
        Ok(())
    }
    fn cancel(slot: &Slot) {
        let mut j = slot.lock().unwrap();
        if j.status.state.active() {
            j.finish(JobState::Cancelled, "cancelled")
        }
        let worker = j.browser_worker.take();
        drop(j);
        if let Some(worker) = worker {
            let _ = worker.join();
        }
    }
    pub fn cancel_all(&self) {
        for s in self.jobs.lock().unwrap().values() {
            Self::cancel(s)
        }
    }
    pub fn complete_workspace(&self, id: &str, steps: u32, success: bool) -> Result<(), String> {
        let slot = self.slot(id)?;
        let mut j = slot.lock().unwrap();
        if j.status.state != JobState::Running || !j.workspace {
            return Err("inactive workspace".into());
        }
        j.status.steps = steps;
        if success {
            j.finish(JobState::Completed, "completed")
        } else {
            j.finish(JobState::Failed, "failed")
        }
        Ok(())
    }
    /// Flat output only. Never follow directory links or overwrite even in a concurrent handoff.
    pub fn handoff_artifacts(&self, id: &str, dest: &Path) -> Result<Vec<PathBuf>, String> {
        let dir = self.slot(id)?.lock().unwrap().dir.clone();
        if dir.as_os_str().is_empty() { return Err("no workspace".into()); }
        if dest.components().any(|c| matches!(c, Component::ParentDir)) {
            return Err("parent traversal".into());
        }
        for a in dest.ancestors().filter(|a| !a.as_os_str().is_empty()) {
            check_dir(a)?
        }
        if dest
            .canonicalize()
            .map_err(|e| e.to_string())?
            .starts_with(dir.canonicalize().map_err(|e| e.to_string())?)
        {
            return Err("destination inside workspace".into());
        }
        let names = files(&dir)?;
        let mut pending = vec![];
        for name in names {
            let to = dest.join(&name);
            if to.symlink_metadata().is_ok() {
                return Err("destination exists".into());
            }
            let mut options = fs::OpenOptions::new();
            options.read(true);
            #[cfg(windows)]
            {
                use std::os::windows::fs::OpenOptionsExt;
                options.custom_flags(0x00200000).share_mode(1);
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
            }
            let f = options.open(dir.join(name)).map_err(|e| e.to_string())?;
            let m = f.metadata().map_err(|e| e.to_string())?;
            if !m.is_file() || link(&m) {
                return Err("unsafe file".into());
            }
            #[cfg(windows)]
            native::single_link(&f)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if m.nlink() != 1 {
                    return Err("hard link".into());
                }
            }
            pending.push((f, to));
        }
        let mut paths = vec![];
        for (mut f, to) in pending {
            let mut out = fs::File::create_new(&to).map_err(|e| e.to_string())?;
            io::copy(&mut f, &mut out).map_err(|e| e.to_string())?;
            paths.push(to);
        }
        Ok(paths)
    }
}
fn link(m: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        m.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        m.is_symlink()
    }
}
fn check_dir(p: &Path) -> Result<(), String> {
    let m = p.symlink_metadata().map_err(|e| e.to_string())?;
    if m.is_dir() && !link(&m) {
        Ok(())
    } else {
        Err("unsafe directory".into())
    }
}
fn files(dir: &Path) -> Result<Vec<String>, String> {
    check_dir(dir)?;
    let mut names = vec![];
    for e in fs::read_dir(dir).map_err(|e| e.to_string())? {
        let e = e.map_err(|e| e.to_string())?;
        let m = e.path().symlink_metadata().map_err(|e| e.to_string())?;
        let n = e
            .file_name()
            .into_string()
            .map_err(|_| "invalid file name")?;
        if !m.is_file() || link(&m) || n.contains(['/', '\\', ':']) || n.ends_with([' ', '.']) {
            return Err("unsafe artifact".into());
        }
        names.push(n);
    }
    names.sort();
    Ok(names)
}
#[cfg(test)]
mod tests;
