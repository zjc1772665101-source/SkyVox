//! Closed set of application actions. No executable or arguments come from the utterance.
#[derive(Clone, Copy, Debug)]
pub struct Pack {
    pub apps: &'static [&'static str],
    pub schema: &'static str,
    pub precondition: &'static str,
    pub postcondition: &'static str,
    pub idempotent: bool,
    pub combos: &'static [&'static str],
}
pub const PACKS: &[Pack] = &[
    Pack {
        apps: &["msedge", "chrome", "microsoft edge", "google chrome"],
        schema: r#"{"combo":{"type":"string"},"tab":{"minimum":1,"maximum":8}}"#,
        precondition: "focused_browser",
        postcondition: "active_tab_or_view_changed",
        idempotent: false,
        combos: &[
            "ctrl+t",
            "ctrl+shift+t",
            "ctrl+tab",
            "ctrl+shift+tab",
            "ctrl+1",
            "ctrl+2",
            "ctrl+3",
            "ctrl+4",
            "ctrl+5",
            "ctrl+6",
            "ctrl+7",
            "ctrl+8",
            "alt+right",
            "alt+left",
            "ctrl+f",
            "ctrl+=",
            "ctrl+-",
            "ctrl+0",
        ],
    },
    Pack {
        apps: &["explorer", "file explorer", "资源管理器"],
        schema: r#"{"combo":{"enum":["ctrl+l"]}}"#,
        precondition: "focused_explorer",
        postcondition: "address_selected",
        idempotent: true,
        combos: &["ctrl+l"],
    },
    Pack {
        apps: &["notepad", "code", "visual studio code", "记事本"],
        schema: r#"{"combo":{"enum":["ctrl+f"]}}"#,
        precondition: "focused_editor",
        postcondition: "find_field_visible",
        idempotent: true,
        combos: &["ctrl+f"],
    },
];
pub fn pack(app: &str) -> Option<&'static Pack> {
    let app = app.to_lowercase();
    PACKS
        .iter()
        .find(|p| p.apps.contains(&app.trim_end_matches(".exe")))
}
pub fn launch(name: &str) -> Result<(), String> {
    let (file, param) = match name {
        "calculator" => ("calc.exe", ""),
        "notepad" => ("notepad.exe", ""),
        "explorer" => ("explorer.exe", ""),
        "edge" | "browser" => ("msedge.exe", ""),
        "chrome" => ("chrome.exe", ""),
        "downloads" => ("explorer.exe", "shell:Downloads"),
        "desktop" => ("explorer.exe", "shell:Desktop"),
        "documents" => ("explorer.exe", "shell:Personal"),
        _ => return Err("unknown application".into()),
    };
    #[cfg(windows)]
    {
        #[link(name = "shell32")]
        extern "system" {
            fn ShellExecuteW(
                hwnd: isize,
                verb: *const u16,
                file: *const u16,
                params: *const u16,
                dir: *const u16,
                show: i32,
            ) -> isize;
        }
        let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
        let (file, param) = (wide(file), wide(param));
        let null = std::ptr::null();
        // SAFETY: both strings are static allowlisted values with live, terminated buffers.
        let result = unsafe { ShellExecuteW(0, null, file.as_ptr(), param.as_ptr(), null, 1) };
        if result > 32 {
            Ok(())
        } else {
            Err(format!("ShellExecuteW {result}"))
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (file, param);
        Err("Windows only".into())
    }
}
