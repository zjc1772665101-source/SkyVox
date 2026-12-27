//! Small Win32 ABI surface. Job membership is atomic with CreateProcessW, so
//! even a crash during startup cannot leave an unassigned suspended child.
use std::{
    ffi::OsStr,
    fs::File,
    io,
    mem::{size_of, size_of_val},
    os::windows::{ffi::OsStrExt, io::AsRawHandle},
    path::Path,
    ptr::{null, null_mut},
};
type Handle = isize;
#[repr(C)]
#[derive(Default)]
struct BasicLimits {
    times: [i64; 2],
    flags: u32,
    min: usize,
    max: usize,
    active: u32,
    affinity: usize,
    priority: u32,
    scheduling: u32,
}
#[repr(C)]
#[derive(Default)]
struct ExtendedLimits {
    basic: BasicLimits,
    io: [u64; 6],
    memory: [usize; 4],
}
#[repr(C)]
struct StartupInfoEx {
    size: u32,
    reserved: *mut u16,
    desktop: *mut u16,
    title: *mut u16,
    position_size_chars_fill_flags: [u32; 8],
    show: u16,
    reserved_size: u16,
    reserved_bytes: *mut u8,
    std_handles: [Handle; 3],
    attributes: *mut usize,
}
#[repr(C)]
#[derive(Default)]
struct ProcessInfo {
    process: Handle,
    thread: Handle,
    pid: u32,
    tid: u32,
}
#[link(name = "user32")]
extern "system" {
    fn CreateDesktopW(
        name: *const u16,
        device: *const u16,
        mode: *mut u8,
        flags: u32,
        access: u32,
        security: *const u8,
    ) -> Handle;
    fn CloseDesktop(desktop: Handle) -> i32;
}
#[link(name = "kernel32")]
extern "system" {
    fn ProcessIdToSessionId(pid: u32, session: *mut u32) -> i32;
    fn CreateJobObjectW(security: *const u8, name: *const u16) -> Handle;
    fn SetInformationJobObject(job: Handle, class: i32, data: *const u8, len: u32) -> i32;
    fn CloseHandle(h: *mut std::ffi::c_void) -> i32;
    fn InitializeProcThreadAttributeList(
        list: *mut usize,
        count: u32,
        flags: u32,
        size: *mut usize,
    ) -> i32;
    fn UpdateProcThreadAttribute(
        list: *mut usize,
        flags: u32,
        attr: usize,
        value: *const Handle,
        len: usize,
        old: *mut u8,
        ret: *mut usize,
    ) -> i32;
    fn DeleteProcThreadAttributeList(list: *mut usize);
    fn CreateProcessW(
        app: *const u16,
        cmd: *mut u16,
        ps: *const u8,
        ts: *const u8,
        inherit: i32,
        flags: u32,
        env: *const u8,
        dir: *const u16,
        start: *mut StartupInfoEx,
        info: *mut ProcessInfo,
    ) -> i32;
    fn WaitForSingleObject(h: *mut std::ffi::c_void, ms: u32) -> u32;
    fn GetExitCodeProcess(h: Handle, code: *mut u32) -> i32;
    fn GetFileInformationByHandle(h: Handle, info: *mut FileInfo) -> i32;
}
#[repr(C)]
#[derive(Default)]
struct FileInfo {
    attributes_times_volume_size: [u32; 10],
    links: u32,
    index: [u32; 2],
}
pub(super) fn single_link(file: &File) -> Result<(), String> {
    let mut info = FileInfo::default();
    if unsafe { GetFileInformationByHandle(file.as_raw_handle() as Handle, &mut info) } == 0
        || info.links != 1
    {
        return Err("unsafe file link count".into());
    }
    Ok(())
}
fn error(stage: &str) -> String {
    format!(
        "{stage}: {}; select WindowlessUia",
        io::Error::last_os_error()
    )
}
struct Desktop(Handle);
impl Drop for Desktop {
    fn drop(&mut self) {
        unsafe {
            CloseDesktop(self.0);
        }
    }
}
struct Owned(Handle);
impl Drop for Owned {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0 as _);
        }
    }
}
fn wide(s: &OsStr) -> Result<Vec<u16>, String> {
    let mut v: Vec<_> = s.encode_wide().collect();
    if v.contains(&0) {
        return Err("embedded NUL".into());
    }
    v.push(0);
    Ok(v)
}
fn desktop(id: &str) -> Result<(Desktop, Vec<u16>), String> {
    let mut session = 0;
    if unsafe { ProcessIdToSessionId(std::process::id(), &mut session) } == 0 {
        return Err(error("session"));
    }
    if session == 0 {
        return Err("Session 0; select WindowlessUia".into());
    }
    let name = wide(OsStr::new(&format!("SkyVox_Bg_{id}")))?;
    let h = unsafe { CreateDesktopW(name.as_ptr(), null(), null_mut(), 0, 0x01ff, null()) };
    if h == 0 {
        return Err(error("CreateDesktopW"));
    }
    Ok((Desktop(h), name))
}
fn job() -> Result<Owned, String> {
    let h = unsafe { CreateJobObjectW(null(), null()) };
    if h == 0 {
        return Err(error("CreateJobObjectW"));
    }
    let job = Owned(h);
    let mut limits = ExtendedLimits::default();
    limits.basic.flags = 0x2000; // JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
                                 // Block cross-job USER handles, clipboard reads/writes, desktop switches,
                                 // system settings changes and logoff. Never silently relax restrictions.
    let ui = 0xffu32;
    unsafe {
        if SetInformationJobObject(
            h,
            9,
            (&limits as *const ExtendedLimits).cast(),
            size_of_val(&limits) as u32,
        ) == 0
            || SetInformationJobObject(h, 4, (&ui as *const u32).cast(), 4) == 0
        {
            return Err(error("SetInformationJobObject"));
        }
    }
    Ok(job)
}
pub(super) fn probe(id: &str) -> Result<(), String> {
    drop(job()?);
    drop(desktop(id)?);
    Ok(())
}
fn quote(s: &str) -> String {
    let mut out = String::from("\"");
    let mut slashes = 0;
    for c in s.chars() {
        if c == '\\' {
            slashes += 1;
            continue;
        }
        out.push_str(&"\\".repeat(if c == '"' { 2 * slashes + 1 } else { slashes }));
        slashes = 0;
        out.push(c);
    }
    out.push_str(&"\\".repeat(2 * slashes));
    out.push('"');
    out
}
pub(super) struct Session {
    // Rust drops fields in declaration order. Close the only job handle first.
    _job: Owned,
    process: Owned,
    _desktop: Desktop,
}
impl Session {
    pub(super) fn launch(
        id: &str,
        dir: &Path,
        program: &Path,
        args: &[String],
    ) -> Result<Self, String> {
        if !program.is_absolute()
            || !program
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
        {
            return Err("absolute .exe required".into());
        }
        let app = wide(program.as_os_str())?;
        let cwd = wide(dir.as_os_str())?;
        let command = std::iter::once(program.to_str().ok_or("invalid executable")?)
            .chain(args.iter().map(String::as_str))
            .map(quote)
            .collect::<Vec<_>>()
            .join(" ");
        let mut cmd = wide(OsStr::new(&command))?;
        let (desktop, mut name) = desktop(id)?;
        let job = job()?;
        let mut info = ProcessInfo::default();
        // STARTUPINFOEXW is zero-initializable. The backing arrays, strings and
        // job handle all outlive CreateProcessW and attribute-list destruction.
        unsafe {
            let mut size = 0;
            InitializeProcThreadAttributeList(null_mut(), 1, 0, &mut size);
            if size == 0 {
                return Err(error("attribute size"));
            }
            let mut buf = vec![0usize; size.div_ceil(size_of::<usize>())];
            let list = buf.as_mut_ptr();
            if InitializeProcThreadAttributeList(list, 1, 0, &mut size) == 0 {
                return Err(error("attribute list"));
            }
            let mut start: StartupInfoEx = std::mem::zeroed();
            start.size = size_of_val(&start) as u32;
            start.attributes = list;
            start.desktop = name.as_mut_ptr();
            let result = if UpdateProcThreadAttribute(
                list,
                0,
                0x2000d,
                &job.0,
                size_of::<Handle>(),
                null_mut(),
                null_mut(),
            ) == 0
            {
                Err(error("job list"))
            } else if CreateProcessW(
                app.as_ptr(),
                cmd.as_mut_ptr(),
                null(),
                null(),
                0,
                0x08080000,
                null(),
                cwd.as_ptr(),
                &mut start,
                &mut info,
            ) == 0
            {
                Err(error("CreateProcessW"))
            } else {
                Ok(())
            };
            DeleteProcThreadAttributeList(list);
            result?;
            drop(Owned(info.thread));
        }
        Ok(Self {
            _job: job,
            process: Owned(info.process),
            _desktop: desktop,
        })
    }
    pub(super) fn finished(&self) -> Option<bool> {
        let mut code = 0;
        match unsafe { WaitForSingleObject(self.process.0 as _, 0) } {
            258 => None,
            0 => Some(unsafe { GetExitCodeProcess(self.process.0, &mut code) } != 0 && code == 0),
            _ => Some(false),
        }
    }
}
