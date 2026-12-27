//! Borderless rounded Win11 Direct2D window for SkyVox Memory & Personalization.
//! Uses offscreen double-buffered D2D rendering paired with minimal borderless Win32 `EDIT`
//! children inside input wells for flawless Chinese IME composition, zero flicker, and clean
//! offscreen capture testing without stealing foreground focus.

use super::layout::*;
use super::renderer::*;
use super::*;
use crate::win::screen::Dib;
use std::collections::HashMap;
use std::time::Instant;
use windows::Win32::UI::Controls::Dialogs::*;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetFocus, ReleaseCapture, SetCapture, SetFocus,
};

const WM_SYNC_EDIT: u32 = WM_APP + 211;
const WM_HIT_ACTION: u32 = WM_APP + 212;
const TIMER_REFRESH: usize = 991;
const TIMER_OCEAN: usize = 992;
const OCEAN_TICK_MS: u32 = 66;

thread_local! {
    static ACTIVE_STUDIO: RefCell<Option<*mut Studio>> = const { RefCell::new(None) };
}

fn with_studio<R>(f: impl FnOnce(&mut Studio) -> R) -> Option<R> {
    ACTIVE_STUDIO.with(|cell| {
        let ptr = (*cell.borrow())?;
        if ptr.is_null() {
            None
        } else {
            Some(f(unsafe { &mut *ptr }))
        }
    })
}

fn loword_i16(v: usize) -> f64 {
    (v & 0xFFFF) as i16 as f64
}

fn hiword_i16(v: usize) -> f64 {
    ((v >> 16) & 0xFFFF) as i16 as f64
}

unsafe fn get_edit_text(h: HWND) -> String {
    let len = GetWindowTextLengthW(h).max(0) as usize;
    let mut buf = vec![0u16; len + 1];
    let n = GetWindowTextW(h, &mut buf).max(0) as usize;
    String::from_utf16_lossy(&buf[..n])
}

unsafe fn set_edit_text(h: HWND, s: &str) {
    let normalized = s.replace("\r\n", "\n").replace('\n', "\r\n");
    let _ = SetWindowTextW(h, &HSTRING::from(normalized));
}

struct Studio {
    root: HWND,
    scale: f64,
    width: f64,
    height: f64,
    d2d: MemoryD2d,
    edit_font: HFONT,
    edit_brush_ascii: HBRUSH,
    edit_brush_glass: HBRUSH,
    edits: HashMap<EditId, HWND>,
    suppress_edit_events: bool,
    page: Page,
    scroll: f64,
    list_scroll: f64,
    state: State,
    draft: Value,
    dirty: bool,
    model_menu_open: bool,
    smart_details_open: bool,
    advanced_privacy_open: bool,
    force_custom_schedule: bool,
    saved_custom: Option<SavedSchedule>,
    saved_custom_summary: Option<String>,
    compact_custom_override: bool,
    filter: usize,
    search_query: String,
    filtered_indices: Vec<usize>,
    selected_memory_id: Option<u64>,
    editor_kind: usize,
    editor_pinned: bool,
    record_mode: usize,
    selected_record: Option<usize>,
    hovered: Option<Hit>,
    pressed: Option<Hit>,
    dragging_scrollbar: bool,
    notice: String,
    notice_is_error: bool,
    should_close: bool,
    started_at: Instant,
    layout: Option<Layout>,
}

impl Studio {
    unsafe fn new(state: State, scale: f64, width: f64, height: f64) -> Result<Box<Self>> {
        let instance: HINSTANCE = GetModuleHandleW(None)?.into();
        let wc = WNDCLASSW {
            lpfnWndProc: Some(studio_proc),
            hInstance: instance,
            lpszClassName: w!("SkyVoxMemoryStudio"),
            hIcon: crate::win::ui::app_icon_big().unwrap_or_default(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        };
        RegisterClassW(&wc);

        let px_w = (width * scale).round() as i32;
        let px_h = (height * scale).round() as i32;
        let (sw, sh) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
        let root = CreateWindowExW(
            WS_EX_APPWINDOW,
            w!("SkyVoxMemoryStudio"),
            w!("SkyVox · 记忆与个性化"),
            WS_POPUP | WS_CLIPCHILDREN,
            (sw - px_w) / 2,
            (sh - px_h) / 2,
            px_w,
            px_h,
            None,
            None,
            Some(instance),
            None,
        )?;

        crate::win::ui::apply_window_icon(root);
        let dark = 1u32;
        let round = DWMWCP_ROUND.0 as u32;
        let _ = DwmSetWindowAttribute(
            root,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&dark as *const u32).cast(),
            4,
        );
        let _ = DwmSetWindowAttribute(
            root,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&round as *const u32).cast(),
            4,
        );
        let _ = SetWindowDisplayAffinity(root, WDA_EXCLUDEFROMCAPTURE);

        let d2d = MemoryD2d::new()?;
        let edit_font = font((14.0 * scale).round().max(11.0) as i32);
        let edit_brush_ascii = CreateSolidBrush(from_rgb(edit_bg_rgb(UiSkin::Ascii)));
        let edit_brush_glass = CreateSolidBrush(from_rgb(edit_bg_rgb(UiSkin::LiquidGlass)));

        let mut edits = HashMap::with_capacity(EditId::ALL.len());
        for eid in EditId::ALL {
            let mut style = WS_CHILD | WS_TABSTOP;
            if eid.is_multiline() {
                style |= WINDOW_STYLE((ES_MULTILINE | ES_AUTOVSCROLL | ES_WANTRETURN) as u32)
                    | WS_VSCROLL;
            } else {
                style |= WINDOW_STYLE(ES_AUTOHSCROLL as u32);
                if eid.is_numeric() {
                    style |= WINDOW_STYLE(ES_CENTER as u32);
                }
            }
            let h = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("EDIT"),
                w!(""),
                style,
                0,
                0,
                10,
                10,
                Some(root),
                Some(HMENU(eid as i32 as isize as *mut _)),
                Some(instance),
                None,
            )?;
            SendMessageW(h, WM_SETFONT, Some(WPARAM(edit_font.0 as usize)), None);
            let _ = SetWindowTheme(h, w!("DarkMode_Explorer"), None);
            edits.insert(eid, h);
        }

        let draft = serde_json::to_value(&state.cfg)?;
        let compact_custom_override = compact_mode_index(&draft) == 4;
        let saved_custom = load_custom_schedule();
        let saved_custom_summary = saved_custom.as_ref().map(SavedSchedule::summary);
        let mut studio = Box::new(Self {
            root,
            scale,
            width,
            height,
            d2d,
            edit_font,
            edit_brush_ascii,
            edit_brush_glass,
            edits,
            suppress_edit_events: false,
            page: Page::Overview,
            scroll: 0.0,
            list_scroll: 0.0,
            state,
            draft,
            dirty: false,
            model_menu_open: false,
            smart_details_open: false,
            advanced_privacy_open: false,
            force_custom_schedule: false,
            saved_custom,
            saved_custom_summary,
            compact_custom_override,
            filter: 0,
            search_query: String::new(),
            filtered_indices: Vec::new(),
            selected_memory_id: None,
            editor_kind: 0,
            editor_pinned: false,
            record_mode: 0,
            selected_record: None,
            hovered: None,
            pressed: None,
            dragging_scrollbar: false,
            notice: "已保存 · 记忆功能运行中".into(),
            notice_is_error: false,
            should_close: false,
            started_at: Instant::now(),
            layout: None,
        });

        studio.populate_edits_from_draft();
        studio.rebuild_filtered_memories();
        if let Some(&first_idx) = studio.filtered_indices.first() {
            studio.load_memory_into_editor(studio.state.items[first_idx].clone());
        } else {
            studio.clear_memory_editor();
        }
        if !studio.state.logs.is_empty() {
            studio.selected_record = Some(0);
        }
        studio.relayout();
        Ok(studio)
    }

    fn px(&self, dp: f64) -> i32 {
        (dp * self.scale).round() as i32
    }

    fn dp(&self, px: f64) -> f64 {
        px / self.scale.max(0.5)
    }

    unsafe fn populate_edits_from_draft(&mut self) {
        self.suppress_edit_events = true;
        let set_num = |edits: &HashMap<EditId, HWND>, id: EditId, key: &str, min_display: u64| {
            if let Some(&h) = edits.get(&id) {
                let v = self.draft[key].as_u64().unwrap_or(0);
                let show = if v == 0 { min_display } else { v };
                set_edit_text(h, &show.to_string());
            }
        };
        if let Some(&h) = self.edits.get(&EditId::Project) {
            set_edit_text(h, self.draft["project"].as_str().unwrap_or(""));
        }
        if let Some(&h) = self.edits.get(&EditId::Prompt) {
            set_edit_text(h, self.draft["prompt"].as_str().unwrap_or(""));
        }
        set_num(&self.edits, EditId::Hours, "hours", 1);
        set_num(&self.edits, EditId::Interval, "interval", 30);
        set_num(&self.edits, EditId::Days, "days", 1);
        set_num(&self.edits, EditId::Rounds, "rounds", 0);
        set_num(&self.edits, EditId::Chars, "chars", 0);
        set_num(&self.edits, EditId::Tokens, "tokens", 0);
        set_num(&self.edits, EditId::Idle, "idle", 0);
        set_num(&self.edits, EditId::Inject, "inject", 0);
        set_num(&self.edits, EditId::Calls, "calls", 0);
        set_num(&self.edits, EditId::Budget, "budget", 0);
        set_num(&self.edits, EditId::CompactDays, "compact", 3);
        set_num(&self.edits, EditId::Ttl, "ttl", 0);
        set_num(&self.edits, EditId::Count, "count", 0);
        set_num(&self.edits, EditId::Capacity, "capacity", 0);
        set_num(&self.edits, EditId::History, "history", 1);
        self.suppress_edit_events = false;
    }

    unsafe fn load_memory_into_editor(&mut self, item: Item) {
        self.suppress_edit_events = true;
        self.selected_memory_id = Some(item.id);
        self.editor_kind = item.kind.min(KINDS.len() - 1);
        self.editor_pinned = item.pinned;
        if let Some(&h) = self.edits.get(&EditId::ItemText) {
            set_edit_text(h, &item.text);
        }
        if let Some(&h) = self.edits.get(&EditId::ItemProject) {
            set_edit_text(h, &item.project);
        }
        if let Some(&h) = self.edits.get(&EditId::ItemImportance) {
            set_edit_text(h, &item.importance.to_string());
        }
        self.suppress_edit_events = false;
    }

    unsafe fn clear_memory_editor(&mut self) {
        self.suppress_edit_events = true;
        self.selected_memory_id = None;
        self.editor_kind = 0;
        self.editor_pinned = false;
        if let Some(&h) = self.edits.get(&EditId::ItemText) {
            set_edit_text(h, "");
        }
        if let Some(&h) = self.edits.get(&EditId::ItemProject) {
            set_edit_text(h, &self.state.cfg.project);
        }
        if let Some(&h) = self.edits.get(&EditId::ItemImportance) {
            set_edit_text(h, "70");
        }
        self.suppress_edit_events = false;
    }

    fn rebuild_filtered_memories(&mut self) {
        self.filtered_indices.clear();
        let q = self.search_query.trim().to_lowercase();
        let f = self.filter;
        for (idx, x) in self.state.items.iter().enumerate().rev() {
            let match_filter = match f {
                0 => true,
                1 => x.pending,
                2 => x.pinned,
                3 => x.project == self.state.cfg.project,
                _ => x.kind == f - 4,
            };
            if !match_filter {
                continue;
            }
            if !q.is_empty()
                && !format!("{} {} {}", x.text, x.project, x.source)
                    .to_lowercase()
                    .contains(&q)
            {
                continue;
            }
            self.filtered_indices.push(idx);
        }
    }

    fn set_notice(&mut self, msg: impl Into<String>, is_error: bool) {
        self.notice = msg.into();
        self.notice_is_error = is_error;
    }

    fn mark_dirty(&mut self) {
        self.dirty = true;
        self.set_notice("有未保存的设置更改 · 按 Ctrl+S 或点右下角「保存设置」生效", false);
    }

    unsafe fn relayout(&mut self) {
        let vm = ViewModel {
            page: self.page,
            width: self.width,
            height: self.height,
            scroll: self.scroll,
            list_scroll: self.list_scroll,
            state: &self.state,
            draft: &self.draft,
            dirty: self.dirty,
            model_menu_open: self.model_menu_open,
            smart_details_open: self.smart_details_open,
            advanced_privacy_open: self.advanced_privacy_open,
            force_custom_schedule: self.force_custom_schedule,
            saved_custom_summary: self.saved_custom_summary.as_deref(),
            filter: self.filter,
            search_query: &self.search_query,
            filtered_indices: &self.filtered_indices,
            selected_memory_id: self.selected_memory_id,
            editor_kind: self.editor_kind,
            editor_pinned: self.editor_pinned,
            record_mode: self.record_mode,
            selected_record: self.selected_record,
            compact_custom_override: self.compact_custom_override,
        };
        let mut layout = Layout::compute(&vm);
        let max_s = layout.max_scroll;
        let max_ls = layout
            .library
            .as_ref()
            .map(|l| l.list_max_scroll)
            .or_else(|| layout.records.as_ref().map(|r| r.list_max_scroll))
            .unwrap_or(0.0);
        if self.scroll > max_s || self.list_scroll > max_ls {
            self.scroll = self.scroll.clamp(0.0, max_s);
            self.list_scroll = self.list_scroll.clamp(0.0, max_ls);
            let vm2 = ViewModel {
                scroll: self.scroll,
                list_scroll: self.list_scroll,
                ..vm
            };
            layout = Layout::compute(&vm2);
        }
        self.sync_edit_positions(&layout);
        self.layout = Some(layout);
        self.request_repaint();
    }

    unsafe fn sync_edit_positions(&self, layout: &Layout) {
        let vp = layout.viewport;
        let mut active_map: HashMap<EditId, (crate::island::RectF, bool)> = HashMap::new();
        for &(eid, rect, in_vp) in &layout.edit_slots {
            active_map.insert(eid, (rect, in_vp));
        }
        let focused_hwnd = GetFocus();
        for (&eid, &hwnd) in &self.edits {
            let Some(&(slot, in_vp)) = active_map.get(&eid) else {
                let _ = ShowWindow(hwnd, SW_HIDE);
                continue;
            };
            // Strictly hide edits that scroll out of viewport so they never bleed over header or footer
            if in_vp && (slot.y < vp.y + 1.0 || slot.y + slot.h > vp.y + vp.h - 1.0) {
                let _ = ShowWindow(hwnd, SW_HIDE);
                continue;
            }
            // Hide empty unfocused placeholder inputs so D2D renders crisp themed placeholder text
            if matches!(eid, EditId::Search | EditId::Project)
                && hwnd != focused_hwnd
                && get_edit_text(hwnd).is_empty()
            {
                let _ = ShowWindow(hwnd, SW_HIDE);
                continue;
            }
            let pad_x = if eid.is_numeric() { 3.0 } else { 8.0 };
            let pad_y = if eid.is_multiline() { 5.0 } else { 4.0 };
            let x = self.px(slot.x + pad_x);
            let y = self.px(slot.y + pad_y);
            let w = self.px((slot.w - pad_x * 2.0).max(16.0));
            let h = self.px((slot.h - pad_y * 2.0).max(14.0));
            let _ = SetWindowPos(
                hwnd,
                None,
                x,
                y,
                w,
                h,
                SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }
    }

    unsafe fn request_repaint(&self) {
        let _ = InvalidateRect(Some(self.root), None, false);
    }

    unsafe fn paint_to_dc(&self, target_dc: HDC) {
        let Some(ref layout) = self.layout else { return };
        let px_w = self.px(self.width).max(1);
        let px_h = self.px(self.height).max(1);
        let Ok(dib) = Dib::new(px_w, px_h) else { return };

        let (skin, ocean_on) = skin_and_ocean();
        let focused_hwnd = GetFocus();
        let focused_edit = self
            .edits
            .iter()
            .find_map(|(&eid, &h)| (h == focused_hwnd).then_some(eid));
        let search_empty = self
            .edits
            .get(&EditId::Search)
            .map(|&h| get_edit_text(h).is_empty())
            .unwrap_or(true);
        let project_empty = self
            .edits
            .get(&EditId::Project)
            .map(|&h| get_edit_text(h).is_empty())
            .unwrap_or(true);

        let mut hidden_values = HashMap::new();
        for (&eid, &h) in &self.edits {
            if !IsWindowVisible(h).as_bool() {
                let txt = get_edit_text(h);
                if !txt.is_empty() {
                    hidden_values.insert(eid, txt);
                }
            }
        }

        let ps = PaintState {
            skin,
            ocean_on,
            phase: self.started_at.elapsed().as_secs_f64(),
            hovered: self.hovered,
            pressed: self.pressed,
            focused_edit,
            hidden_values: &hidden_values,
            notice: &self.notice,
            notice_is_error: self.notice_is_error,
            dirty: self.dirty,
            active_page: self.page,
            search_empty,
            project_empty,
        };
        self.d2d.render(dib.dc, px_w, px_h, self.scale, layout, &ps);
        let _ = BitBlt(target_dc, 0, 0, px_w, px_h, Some(dib.dc), 0, 0, SRCCOPY);
    }

    unsafe fn on_edit_change(&mut self, eid: EditId) {
        if self.suppress_edit_events {
            return;
        }
        let Some(&h) = self.edits.get(&eid) else { return };
        // Guard against stale async messages from hidden/disabled inputs overwriting turned-off schedules
        if !IsWindowVisible(h).as_bool() {
            return;
        }
        let val = get_edit_text(h).replace("\r\n", "\n");
        let mut changed = false;
        match eid {
            EditId::Search => {
                self.search_query = val;
                self.list_scroll = 0.0;
                self.rebuild_filtered_memories();
                self.relayout();
                return;
            }
            EditId::ItemText | EditId::ItemProject | EditId::ItemImportance => {
                return;
            }
            EditId::Project => {
                if self.draft["project"].as_str() != Some(val.as_str()) {
                    self.draft["project"] = json!(val);
                    changed = true;
                }
            }
            EditId::Prompt => {
                if self.draft["prompt"].as_str() != Some(val.as_str()) {
                    self.draft["prompt"] = json!(val);
                    changed = true;
                }
            }
            EditId::Hours
            | EditId::Interval
            | EditId::Days
            | EditId::Rounds
            | EditId::Chars
            | EditId::Tokens
            | EditId::Idle
            | EditId::Inject
            | EditId::Calls
            | EditId::Budget
            | EditId::CompactDays
            | EditId::Ttl
            | EditId::Count
            | EditId::Capacity
            | EditId::History => {
                let key = edit_id_to_draft_key(eid);
                if matches!(eid, EditId::Hours | EditId::Interval | EditId::Days)
                    && self.draft[key].as_u64().unwrap_or(0) == 0
                {
                    return;
                }
                if let Ok(n) = val.trim().parse::<usize>() {
                    if n <= 100_000_000 && self.draft[key].as_u64() != Some(n as u64) {
                        self.draft[key] = json!(n);
                        changed = true;
                        if eid == EditId::CompactDays {
                            self.draft["monthly"] = json!(false);
                            self.compact_custom_override = true;
                        }
                    }
                }
            }
        }
        if changed {
            self.mark_dirty();
            self.request_repaint();
        }
    }

    unsafe fn collect_and_validate(&mut self) -> std::result::Result<(), String> {
        // Re-read all settings edits so even invalid/empty strings are validated cleanly
        if let Some(&h) = self.edits.get(&EditId::Project) {
            let t = get_edit_text(h).replace("\r\n", "\n");
            if !t.is_empty() && !mem::safe(&t) {
                return Err("项目名过长或疑似包含敏感信息".into());
            }
            self.draft["project"] = json!(t);
        }
        if let Some(&h) = self.edits.get(&EditId::Prompt) {
            let t = get_edit_text(h).replace("\r\n", "\n");
            if !t.is_empty() && !mem::safe(&t) {
                return Err("提示词过长或疑似包含敏感信息".into());
            }
            self.draft["prompt"] = json!(t);
        }
        for (eid, key, must_positive_when_enabled, timed) in [
            (EditId::Hours, "hours", true, true),
            (EditId::Interval, "interval", true, true),
            (EditId::Days, "days", true, true),
            (EditId::Rounds, "rounds", false, false),
            (EditId::Chars, "chars", false, false),
            (EditId::Tokens, "tokens", false, false),
            (EditId::Idle, "idle", false, false),
            (EditId::Inject, "inject", false, false),
            (EditId::Calls, "calls", false, false),
            (EditId::Budget, "budget", false, false),
            (EditId::CompactDays, "compact", false, false),
            (EditId::Ttl, "ttl", false, false),
            (EditId::Count, "count", false, false),
            (EditId::Capacity, "capacity", false, false),
            (EditId::History, "history", true, false),
        ] {
            if timed && self.draft[key].as_u64().unwrap_or(0) == 0 {
                continue;
            }
            if eid == EditId::CompactDays && !self.compact_custom_override {
                continue;
            }
            if let Some(&h) = self.edits.get(&eid) {
                let raw = get_edit_text(h);
                let n = raw
                    .trim()
                    .parse::<usize>()
                    .ok()
                    .filter(|n| *n <= 100_000_000)
                    .ok_or_else(|| format!("「{key}」请输入有效整数"))?;
                if (must_positive_when_enabled || eid == EditId::CompactDays) && n == 0 {
                    return Err("已启用的时间间隔、自定义精简和历史天数须大于 0".into());
                }
                self.draft[key] = json!(n);
            }
        }
        Ok(())
    }

    unsafe fn save_settings(&mut self) -> Result<()> {
        if let Err(msg) = self.collect_and_validate() {
            self.set_notice(msg, true);
            self.request_repaint();
            return Ok(());
        }
        let config: Settings = serde_json::from_value(self.draft.clone())?;
        let saved = mem::update(|s| {
            if s.cfg != self.state.cfg {
                return None;
            }
            if config.model != s.cfg.model || config.cloud != s.cfg.cloud {
                s.effective_model.clear();
            }
            s.settings(config);
            Some(s.clone())
        })?;
        let Some(s) = saved else {
            self.set_notice("设置已在别处更改，请关闭后重新打开", true);
            self.request_repaint();
            return Ok(());
        };
        self.state = s;
        self.draft = serde_json::to_value(&self.state.cfg)?;
        self.dirty = false;
        self.compact_custom_override = compact_mode_index(&self.draft) == 4;
        if SchedulePreset::active(&self.draft, self.force_custom_schedule) == SchedulePreset::Custom {
            let preset = SavedSchedule::from_draft(&self.draft);
            if save_custom_schedule(&preset).is_err() {
                self.dirty = true;
                self.set_notice("设置已生效，但自定义方案未能写入。请检查磁盘空间和目录权限后重试", true);
                self.relayout();
                return Ok(());
            }
            self.saved_custom_summary = Some(preset.summary());
            self.saved_custom = Some(preset);
        }
        self.set_notice("已保存 · 设置已生效", false);
        self.rebuild_filtered_memories();
        self.relayout();
        Ok(())
    }

    unsafe fn handle_hit(&mut self, hit: Hit) -> Result<()> {
        if self.model_menu_open && !matches!(hit, Hit::ToggleModelMenu | Hit::PickModel(_)) {
            self.model_menu_open = false;
        }
        match hit {
            Hit::Close => {
                if self.dirty {
                    if !confirm(
                        "放弃未保存的设置更改？",
                        "你修改了记忆设置但尚未保存。关闭将放弃这些修改。",
                        "放弃并关闭",
                    ) {
                        return Ok(());
                    }
                }
                self.should_close = true;
                return Ok(());
            }
            Hit::Cancel => {
                self.should_close = true;
                return Ok(());
            }
            Hit::Save => {
                if self.dirty {
                    self.save_settings()?;
                }
                return Ok(());
            }
            Hit::Tab(p) => {
                if self.page != p {
                    self.page = p;
                    self.scroll = 0.0;
                    self.list_scroll = 0.0;
                    self.model_menu_open = false;
                    if let Ok(mut fresh) = mem::snapshot() {
                        fresh.cfg = self.state.cfg.clone();
                        self.state = fresh;
                    }
                    self.rebuild_filtered_memories();
                    if p == Page::Library && self.selected_memory_id.is_none() {
                        if let Some(&first_idx) = self.filtered_indices.first() {
                            self.load_memory_into_editor(self.state.items[first_idx].clone());
                        }
                    }
                    if p == Page::Records && self.selected_record.is_none() {
                        let has_any = if self.record_mode == 0 {
                            !self.state.logs.is_empty()
                        } else {
                            !self.state.history.is_empty()
                        };
                        if has_any {
                            self.selected_record = Some(0);
                        }
                    }
                    self.relayout();
                }
                return Ok(());
            }
            Hit::GoToPrivacy => {
                self.page = Page::Privacy;
                self.scroll = 0.0;
                self.relayout();
                return Ok(());
            }
            Hit::RunSummarize | Hit::RunCompact => {
                if self.dirty {
                    self.save_settings()?;
                    if self.dirty {
                        return Ok(());
                    }
                }
                if !self.state.cfg.active() {
                    self.set_notice("记忆已暂停或处于无痕会话，请先在「隐私与策略」中恢复", true);
                    self.request_repaint();
                    return Ok(());
                }
                let cmd = if hit == Hit::RunSummarize {
                    "立即总结"
                } else {
                    "立即精简"
                };
                let msg = mem::update(|s| s.manage(cmd))?;
                if let Ok(mut fresh) = mem::snapshot() {
                    fresh.cfg = self.state.cfg.clone();
                    self.state = fresh;
                }
                let tip = msg.unwrap_or_else(|| "操作已触发".into());
                self.set_notice(tip, false);
                self.rebuild_filtered_memories();
                self.relayout();
                return Ok(());
            }
            Hit::SetCaptureMode(idx) => {
                match idx {
                    0 => {
                        self.draft["automatic"] = json!(true);
                        self.draft["save"] = json!("自动保存");
                    }
                    1 => {
                        self.draft["automatic"] = json!(true);
                        self.draft["save"] = json!("先确认");
                    }
                    _ => {
                        self.draft["automatic"] = json!(false);
                        self.draft["save"] = json!("仅明确要求");
                    }
                }
                self.mark_dirty();
                self.relayout();
            }
            Hit::SetRecallMode(idx) => {
                if let Some(&v) = RECALL_MODES.get(idx) {
                    self.draft["recall"] = json!(v);
                    self.mark_dirty();
                    self.relayout();
                }
            }
            Hit::ToggleBool(key) => {
                let next = !(self.draft[key] == true);
                self.draft[key] = json!(next);
                self.mark_dirty();
                self.relayout();
            }
            Hit::ToggleKind(i) => {
                if i < KINDS.len() {
                    let next = !(self.draft["kinds"][i] == true);
                    self.draft["kinds"][i] = json!(next);
                    self.mark_dirty();
                    self.relayout();
                }
            }
            Hit::ApplySchedulePreset(preset) => {
                match preset {
                    SchedulePreset::Default => {
                        self.force_custom_schedule = false;
                        self.draft["task"] = json!(false);
                        self.draft["session"] = json!(true);
                        self.draft["hourly"] = json!(false);
                        self.draft["hours"] = json!(0);
                        self.draft["interval"] = json!(0);
                        self.draft["days"] = json!(1);
                        self.draft["clock"] = json!("21:00");
                        self.draft["smart"] = json!(true);
                        self.draft["rounds"] = json!(20);
                        self.draft["chars"] = json!(0);
                        self.draft["tokens"] = json!(0);
                        self.draft["idle"] = json!(0);
                        self.draft["manual"] = json!(true);
                        self.populate_edits_from_draft();
                        self.mark_dirty();
                        self.set_notice("已切换为默认方案（每天 21:00 + 会话结束 + 满 20 轮）", false);
                    }
                    SchedulePreset::Manual => {
                        self.force_custom_schedule = false;
                        self.draft["task"] = json!(false);
                        self.draft["session"] = json!(false);
                        self.draft["hourly"] = json!(false);
                        self.draft["hours"] = json!(0);
                        self.draft["interval"] = json!(0);
                        self.draft["days"] = json!(0);
                        self.draft["smart"] = json!(false);
                        self.draft["manual"] = json!(true);
                        self.populate_edits_from_draft();
                        self.mark_dirty();
                        self.set_notice("已切换为手动模式 · 仅在你主动触发时总结", false);
                    }
                    SchedulePreset::Custom => {
                        self.force_custom_schedule = true;
                        if let Some(saved) = self.saved_custom.clone() {
                            saved.apply_to_draft(&mut self.draft);
                            self.populate_edits_from_draft();
                            self.mark_dirty();
                            self.set_notice(format!("已载入已存自定义方案：{}", saved.summary()), false);
                        } else {
                            self.set_notice("已进入自定义模式 · 调整下方规则后可点「自定义保存」", false);
                        }
                    }
                }
                self.relayout();
            }
            Hit::SaveCustomSchedule => {
                self.force_custom_schedule = true;
                self.mark_dirty();
                self.save_settings()?;
                if !self.dirty {
                    self.set_notice("自定义总结方案已保存并生效", false);
                    self.request_repaint();
                }
            }
            Hit::ToggleTimed(key) => {
                let on = self.draft[key].as_u64().unwrap_or(0) > 0;
                if on {
                    self.draft[key] = json!(0);
                } else {
                    let (eid, fallback) = match key {
                        "hours" => (EditId::Hours, 3u64),
                        "interval" => (EditId::Interval, 45u64),
                        _ => (EditId::Days, 1u64),
                    };
                    let val = self
                        .edits
                        .get(&eid)
                        .and_then(|&h| get_edit_text(h).trim().parse::<u64>().ok())
                        .filter(|&v| v > 0)
                        .unwrap_or(fallback);
                    self.draft[key] = json!(val);
                    if let Some(&h) = self.edits.get(&eid) {
                        self.suppress_edit_events = true;
                        set_edit_text(h, &val.to_string());
                        self.suppress_edit_events = false;
                    }
                }
                self.mark_dirty();
                self.relayout();
            }
            Hit::FocusEdit(eid) => {
                if let Some(&h) = self.edits.get(&eid) {
                    if let Some(ref layout) = self.layout {
                        if let Some(&(_, slot, _)) = layout.edit_slots.iter().find(|(id, ..)| *id == eid) {
                            let pad_x = if eid.is_numeric() { 3.0 } else { 8.0 };
                            let pad_y = if eid.is_multiline() { 5.0 } else { 4.0 };
                            let _ = SetWindowPos(
                                h,
                                None,
                                self.px(slot.x + pad_x),
                                self.px(slot.y + pad_y),
                                self.px((slot.w - pad_x * 2.0).max(16.0)),
                                self.px((slot.h - pad_y * 2.0).max(14.0)),
                                SWP_NOZORDER | SWP_SHOWWINDOW,
                            );
                        }
                    }
                    let _ = SetFocus(Some(h));
                    self.request_repaint();
                }
            }
            Hit::StepNumber(eid, delta) => {
                let key = edit_id_to_draft_key(eid);
                let step = match eid {
                    EditId::Interval | EditId::Idle => 5i64,
                    EditId::Chars | EditId::Tokens | EditId::Inject => 200i64,
                    EditId::Budget | EditId::Capacity => 2000i64,
                    EditId::Count => 50i64,
                    EditId::Ttl => 15i64,
                    _ => 1i64,
                };
                let min_v = if matches!(
                    eid,
                    EditId::Hours | EditId::Interval | EditId::Days | EditId::History | EditId::CompactDays
                ) {
                    1i64
                } else {
                    0i64
                };
                let cur = self.draft[key].as_u64().unwrap_or(0) as i64;
                let next = (cur + delta as i64 * step).max(min_v) as u64;
                self.draft[key] = json!(next);
                if let Some(&h) = self.edits.get(&eid) {
                    self.suppress_edit_events = true;
                    set_edit_text(h, &next.to_string());
                    self.suppress_edit_events = false;
                }
                self.mark_dirty();
                self.relayout();
            }
            Hit::StepClockHour(delta) => {
                let (h, m) = parse_clock(self.draft["clock"].as_str().unwrap_or("21:00"));
                let nh = ((h as i32 + delta).rem_euclid(24)) as u32;
                self.draft["clock"] = json!(format!("{nh:02}:{m:02}"));
                self.mark_dirty();
                self.relayout();
            }
            Hit::StepClockMinute(delta) => {
                let (h, m) = parse_clock(self.draft["clock"].as_str().unwrap_or("21:00"));
                let nm = ((m as i32 + delta).rem_euclid(60)) as u32;
                self.draft["clock"] = json!(format!("{h:02}:{nm:02}"));
                self.mark_dirty();
                self.relayout();
            }
            Hit::ToggleSmartDetails => {
                self.smart_details_open = !self.smart_details_open;
                self.relayout();
            }
            Hit::ToggleAdvancedPrivacy => {
                self.advanced_privacy_open = !self.advanced_privacy_open;
                self.relayout();
            }
            Hit::ToggleModelMenu => {
                self.model_menu_open = !self.model_menu_open;
                self.relayout();
            }
            Hit::PickModel(idx) => {
                let opts = model_options(&self.state, &self.draft);
                if let Some(chosen) = opts.get(idx) {
                    self.draft["model"] = json!(chosen);
                    self.model_menu_open = false;
                    self.mark_dirty();
                    self.relayout();
                }
            }
            Hit::SetEffort(idx) => {
                if let Some(&k) = EFFORT_KEYS.get(idx) {
                    self.draft["effort"] = json!(k);
                    self.mark_dirty();
                    self.relayout();
                }
            }
            Hit::SetCompactMode(idx) => {
                match idx {
                    0 => {
                        self.draft["monthly"] = json!(false);
                        self.draft["compact"] = json!(0);
                        self.compact_custom_override = false;
                    }
                    1 => {
                        self.draft["monthly"] = json!(false);
                        self.draft["compact"] = json!(2);
                        self.compact_custom_override = false;
                    }
                    2 => {
                        self.draft["monthly"] = json!(false);
                        self.draft["compact"] = json!(7);
                        self.compact_custom_override = false;
                    }
                    3 => {
                        self.draft["monthly"] = json!(true);
                        self.draft["compact"] = json!(0);
                        self.compact_custom_override = false;
                    }
                    _ => {
                        self.draft["monthly"] = json!(false);
                        let cur = self.draft["compact"].as_u64().unwrap_or(0);
                        if matches!(cur, 0 | 2 | 7) {
                            self.draft["compact"] = json!(3);
                        }
                        self.compact_custom_override = true;
                        self.populate_edits_from_draft();
                    }
                }
                self.mark_dirty();
                self.relayout();
            }
            Hit::SetForgetMode(idx) => {
                if let Some(&v) = FORGET_MODES.get(idx) {
                    self.draft["forget"] = json!(v);
                    self.mark_dirty();
                    self.relayout();
                }
            }
            Hit::ResetDefaults => {
                self.draft = serde_json::to_value(Settings::default())?;
                self.force_custom_schedule = false;
                self.compact_custom_override = false;
                self.populate_edits_from_draft();
                self.mark_dirty();
                self.set_notice("已恢复默认配置 · 点击「保存设置」生效", false);
                self.relayout();
            }
            Hit::SetFilter(f) => {
                self.filter = f;
                self.list_scroll = 0.0;
                self.rebuild_filtered_memories();
                if let Some(&first_idx) = self.filtered_indices.first() {
                    self.load_memory_into_editor(self.state.items[first_idx].clone());
                } else {
                    self.clear_memory_editor();
                }
                self.set_notice(format!("当前筛选匹配 {} 条记忆", self.filtered_indices.len()), false);
                self.relayout();
            }
            Hit::NewMemory => {
                self.clear_memory_editor();
                self.set_notice("正在新建记忆 · 编辑完成后点「添加并收录记忆」", false);
                self.relayout();
                if let Some(&h) = self.edits.get(&EditId::ItemText) {
                    let _ = SetFocus(Some(h));
                }
            }
            Hit::SelectMemory(pos) => {
                if let Some(&item_idx) = self.filtered_indices.get(pos) {
                    let item = self.state.items[item_idx].clone();
                    self.load_memory_into_editor(item);
                    self.relayout();
                }
            }
            Hit::SetEditorKind(k) => {
                self.editor_kind = k.min(KINDS.len() - 1);
                self.relayout();
            }
            Hit::ToggleEditorPinned => {
                self.editor_pinned = !self.editor_pinned;
                self.relayout();
            }
            Hit::SaveMemory => {
                if self.dirty {
                    self.set_notice("请先保存上方的设置更改，再操作记忆库", true);
                    self.request_repaint();
                    return Ok(());
                }
                if !mem::read(|s| s.cfg.active())? {
                    self.set_notice("请先恢复记忆或退出无痕会话", true);
                    self.request_repaint();
                    return Ok(());
                }
                let existing = self
                    .selected_memory_id
                    .and_then(|id| self.state.items.iter().find(|x| x.id == id))
                    .cloned();
                let mut x = existing.clone().unwrap_or_default();
                x.kind = self.editor_kind;
                x.text = self
                    .edits
                    .get(&EditId::ItemText)
                    .map(|&h| get_edit_text(h).replace("\r\n", "\n"))
                    .unwrap_or_default();
                x.project = self
                    .edits
                    .get(&EditId::ItemProject)
                    .map(|&h| get_edit_text(h).trim().to_string())
                    .unwrap_or_default();
                let imp_raw = self
                    .edits
                    .get(&EditId::ItemImportance)
                    .map(|&h| get_edit_text(h))
                    .unwrap_or_else(|| "70".into());
                let Some(imp) = imp_raw.trim().parse::<u8>().ok().filter(|n| *n <= 100) else {
                    self.set_notice("重要性应为 0 到 100 的整数", true);
                    self.request_repaint();
                    return Ok(());
                };
                x.importance = imp;
                x.pinned = self.editor_pinned;
                if existing.as_ref().is_none_or(|old| old.text != x.text) {
                    x.confidence = 100;
                    x.source = "手动".into();
                }
                if !mem::update(|s| s.save(x, true))? {
                    self.set_notice("未保存：请检查类别开关、敏感内容、重复项或纠错格式（误识别 => 正确写法）", true);
                    self.request_repaint();
                    return Ok(());
                }
                self.state = mem::snapshot()?;
                self.rebuild_filtered_memories();
                if let Some(&first_idx) = self.filtered_indices.first() {
                    self.load_memory_into_editor(self.state.items[first_idx].clone());
                }
                self.set_notice("记忆已保存并确认收录", false);
                self.relayout();
            }
            Hit::DeleteMemory => {
                if self.dirty {
                    self.set_notice("请先保存设置更改，再删除记忆", true);
                    self.request_repaint();
                    return Ok(());
                }
                let Some(item) = self
                    .selected_memory_id
                    .and_then(|id| self.state.items.iter().find(|x| x.id == id))
                    .cloned()
                else {
                    self.set_notice("请先在左侧选择要删除的记忆", true);
                    self.request_repaint();
                    return Ok(());
                };
                if !confirm("删除选中记忆？", &item.text, "删除") {
                    return Ok(());
                }
                mem::update(|s| s.remove(item.id, "手动删除"))?;
                self.state = mem::snapshot()?;
                self.rebuild_filtered_memories();
                if let Some(&first_idx) = self.filtered_indices.first() {
                    self.load_memory_into_editor(self.state.items[first_idx].clone());
                } else {
                    self.clear_memory_editor();
                }
                self.set_notice("已删除所选记忆（可在「记录 → 修改历史」恢复）", false);
                self.relayout();
            }
            Hit::ImportMemory | Hit::ExportMemory => {
                if self.dirty {
                    self.set_notice("请先保存设置更改，再导入或导出", true);
                    self.request_repaint();
                    return Ok(());
                }
                if !exchange(self.root, hit == Hit::ExportMemory)? {
                    return Ok(());
                }
                self.state = mem::snapshot()?;
                self.rebuild_filtered_memories();
                self.set_notice(
                    if hit == Hit::ExportMemory {
                        "记忆已导出"
                    } else {
                        "记忆已导入"
                    },
                    false,
                );
                self.relayout();
            }
            Hit::SetRecordMode(mode) => {
                self.record_mode = mode;
                self.list_scroll = 0.0;
                let has_any = if mode == 0 {
                    !self.state.logs.is_empty()
                } else {
                    !self.state.history.is_empty()
                };
                self.selected_record = has_any.then_some(0);
                self.relayout();
            }
            Hit::SelectRecord(idx) => {
                self.selected_record = Some(idx);
                self.relayout();
            }
            Hit::RestoreRecord => {
                if self.dirty {
                    self.set_notice("请先保存设置更改，再恢复历史版本", true);
                    self.request_repaint();
                    return Ok(());
                }
                if self.record_mode != 1 {
                    self.set_notice("请切换到「修改历史」并选中要恢复的条目", true);
                    self.request_repaint();
                    return Ok(());
                }
                let Some(idx) = self.selected_record else {
                    self.set_notice("请先选中一条修改历史", true);
                    self.request_repaint();
                    return Ok(());
                };
                let Some(x) = self.state.history.iter().rev().nth(idx).map(|v| v.2.clone()) else {
                    return Ok(());
                };
                if !confirm("恢复旧版本记忆？", &x.text, "恢复") {
                    return Ok(());
                }
                if !mem::update(|s| s.save(x, true))? {
                    self.set_notice("恢复失败，请检查对应类别是否启用或与固定项冲突", true);
                    self.request_repaint();
                    return Ok(());
                }
                self.state = mem::snapshot()?;
                self.rebuild_filtered_memories();
                self.set_notice("已恢复选中历史版本", false);
                self.relayout();
            }
            Hit::Scrollbar => {}
        }
        Ok(())
    }

    unsafe fn scroll_by(&mut self, notches: f64, cursor_dp: Option<(f64, f64)>) {
        // Convenient wheel-step when hovering directly over the 24h clock hour/minute boxes
        if let (Some((cx, cy)), Some(ref layout)) = (cursor_dp, &self.layout) {
            if let Some(ref tr) = layout.time_row {
                let step = if notches > 0.0 { 1 } else { -1 };
                if contains(tr.hour_box, cx, cy) {
                    let _ = self.handle_hit(Hit::StepClockHour(step));
                    return;
                }
                if contains(tr.min_box, cx, cy) {
                    let _ = self.handle_hit(Hit::StepClockMinute(step * 5));
                    return;
                }
            }
        }
        let delta = -notches * 46.0;
        let Some(ref layout) = self.layout else { return };
        if let Some(ref lib) = layout.library {
            let over_list = cursor_dp.is_none_or(|(x, y)| contains(lib.list_rect, x, y));
            if over_list && lib.list_max_scroll > 0.0 {
                let next = (self.list_scroll + delta).clamp(0.0, lib.list_max_scroll);
                if (next - self.list_scroll).abs() > 0.1 {
                    self.list_scroll = next;
                    self.relayout();
                }
            }
            return;
        }
        if let Some(ref rec) = layout.records {
            let over_list = cursor_dp.is_none_or(|(x, y)| contains(rec.list_rect, x, y));
            if over_list && rec.list_max_scroll > 0.0 {
                let next = (self.list_scroll + delta).clamp(0.0, rec.list_max_scroll);
                if (next - self.list_scroll).abs() > 0.1 {
                    self.list_scroll = next;
                    self.relayout();
                }
            }
            return;
        }
        if layout.max_scroll > 0.0 {
            let next = (self.scroll + delta).clamp(0.0, layout.max_scroll);
            if (next - self.scroll).abs() > 0.1 {
                self.scroll = next;
                self.relayout();
            }
        }
    }

    unsafe fn drag_scrollbar_to(&mut self, y_dp: f64) {
        let Some(ref layout) = self.layout else { return };
        let Some(track) = layout.scrollbar_track else { return };
        if layout.max_scroll <= 0.0 || track.h <= 1.0 {
            return;
        }
        let ratio = ((y_dp - track.y) / track.h).clamp(0.0, 1.0);
        let next = ratio * layout.max_scroll;
        if (next - self.scroll).abs() > 0.2 {
            self.scroll = next;
            self.relayout();
        }
    }

    unsafe fn refresh_from_disk(&mut self) {
        let Ok(new) = mem::read(|s| s.clone()) else { return };
        if new.cfg != self.state.cfg {
            if self.dirty {
                self.set_notice("设置已在别处更改，请关闭后重新打开", true);
                if !new.cfg.active() {
                    self.should_close = true;
                }
                self.request_repaint();
            } else {
                self.state = new;
                if let Ok(d) = serde_json::to_value(&self.state.cfg) {
                    self.draft = d;
                    self.compact_custom_override = compact_mode_index(&self.draft) == 4;
                    self.populate_edits_from_draft();
                }
                self.rebuild_filtered_memories();
                self.relayout();
            }
        } else if matches!(self.page, Page::Overview | Page::Schedule | Page::Privacy) {
            self.state = new;
            self.relayout();
        }
    }
}

fn edit_id_to_draft_key(eid: EditId) -> &'static str {
    match eid {
        EditId::Hours => "hours",
        EditId::Interval => "interval",
        EditId::Days => "days",
        EditId::Rounds => "rounds",
        EditId::Chars => "chars",
        EditId::Tokens => "tokens",
        EditId::Idle => "idle",
        EditId::Inject => "inject",
        EditId::Calls => "calls",
        EditId::Budget => "budget",
        EditId::CompactDays => "compact",
        EditId::Ttl => "ttl",
        EditId::Count => "count",
        EditId::Capacity => "capacity",
        EditId::History => "history",
        EditId::Project => "project",
        EditId::Prompt => "prompt",
        _ => "",
    }
}

impl Drop for Studio {
    fn drop(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.root), TIMER_REFRESH);
            let _ = KillTimer(Some(self.root), TIMER_OCEAN);
            let _ = DestroyWindow(self.root);
            let _ = DeleteObject(self.edit_font.into());
            let _ = DeleteObject(self.edit_brush_ascii.into());
            let _ = DeleteObject(self.edit_brush_glass.into());
        }
    }
}

unsafe extern "system" fn studio_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            with_studio(|s| s.paint_to_dc(dc));
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_PRINTCLIENT => {
            let dc = HDC(w.0 as *mut _);
            with_studio(|s| s.paint_to_dc(dc));
            LRESULT(0)
        }
        WM_CTLCOLOREDIT => {
            let dc = HDC(w.0 as *mut _);
            let skin = active_skin();
            SetTextColor(dc, from_rgb(edit_fg_rgb(skin)));
            SetBkColor(dc, from_rgb(edit_bg_rgb(skin)));
            let brush = with_studio(|s| {
                if skin == UiSkin::LiquidGlass {
                    s.edit_brush_glass
                } else {
                    s.edit_brush_ascii
                }
            })
            .unwrap_or_else(|| HBRUSH(GetStockObject(DC_BRUSH).0));
            LRESULT(brush.0 as isize)
        }
        WM_COMMAND => {
            let id = (w.0 & 0xFFFF) as i32;
            let code = ((w.0 >> 16) & 0xFFFF) as u32;
            if code == EN_CHANGE {
                let suppressed = with_studio(|s| s.suppress_edit_events).unwrap_or(true);
                if !suppressed {
                    if let Some(eid) = EditId::from_ctrl_id(id) {
                        let _ = PostMessageW(Some(hwnd), WM_SYNC_EDIT, WPARAM(eid as usize), LPARAM(0));
                    }
                }
            } else if code == EN_SETFOCUS || code == EN_KILLFOCUS {
                with_studio(|s| {
                    if let Some(ref layout) = s.layout {
                        s.sync_edit_positions(layout);
                    }
                    s.request_repaint();
                });
            }
            LRESULT(0)
        }
        WM_NCHITTEST => {
            let hit = with_studio(|s| {
                let mut pt = POINT {
                    x: loword_i16(l.0 as usize) as i32,
                    y: hiword_i16(l.0 as usize) as i32,
                };
                let _ = ScreenToClient(hwnd, &mut pt);
                let x = s.dp(pt.x as f64);
                let y = s.dp(pt.y as f64);
                if let Some(ref layout) = s.layout {
                    if contains(layout.drag_bar, x, y) && layout.hit_test(x, y).is_none() {
                        return HTCAPTION;
                    }
                }
                HTCLIENT
            })
            .unwrap_or(HTCLIENT);
            LRESULT(hit as isize)
        }
        WM_MOUSEMOVE => {
            with_studio(|s| {
                let x = s.dp(loword_i16(l.0 as usize));
                let y = s.dp(hiword_i16(l.0 as usize));
                if s.dragging_scrollbar {
                    s.drag_scrollbar_to(y);
                    return;
                }
                let next = s.layout.as_ref().and_then(|lay| lay.hit_test(x, y));
                if next != s.hovered {
                    s.hovered = next;
                    s.request_repaint();
                }
            });
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            with_studio(|s| {
                let x = s.dp(loword_i16(l.0 as usize));
                let y = s.dp(hiword_i16(l.0 as usize));
                let hit = s.layout.as_ref().and_then(|lay| lay.hit_test(x, y));
                if hit == Some(Hit::Scrollbar) {
                    s.dragging_scrollbar = true;
                    SetCapture(hwnd);
                    s.drag_scrollbar_to(y);
                    return;
                }
                // Clicking empty chrome clears edit focus nicely
                if hit.is_none() && s.model_menu_open {
                    s.model_menu_open = false;
                    s.relayout();
                }
                s.pressed = hit;
                if hit.is_some() {
                    SetCapture(hwnd);
                    s.request_repaint();
                }
            });
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            with_studio(|s| {
                let was_drag = s.dragging_scrollbar;
                let pressed = s.pressed.take();
                s.dragging_scrollbar = false;
                let _ = ReleaseCapture();
                if was_drag {
                    return;
                }
                let x = s.dp(loword_i16(l.0 as usize));
                let y = s.dp(hiword_i16(l.0 as usize));
                let released = s.layout.as_ref().and_then(|lay| lay.hit_test(x, y));
                if pressed.is_some() && pressed == released {
                    let _ = PostMessageW(Some(hwnd), WM_HIT_ACTION, WPARAM(0), LPARAM(0));
                    // Store pending hit in hovered so message loop executes outside WndProc reentrancy
                    s.hovered = released;
                } else {
                    s.request_repaint();
                }
            });
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            with_studio(|s| {
                let notches = hiword_i16(w.0) / 120.0;
                let mut pt = POINT {
                    x: loword_i16(l.0 as usize) as i32,
                    y: hiword_i16(l.0 as usize) as i32,
                };
                let _ = ScreenToClient(hwnd, &mut pt);
                s.scroll_by(notches, Some((s.dp(pt.x as f64), s.dp(pt.y as f64))));
            });
            LRESULT(0)
        }
        WM_CLOSE => {
            with_studio(|s| s.should_close = true);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, w, l),
    }
}

unsafe fn exchange(root: HWND, export: bool) -> Result<bool> {
    let mut path = [0u16; 4096];
    let mut file = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: root,
        lpstrFile: windows::core::PWSTR(path.as_mut_ptr()),
        nMaxFile: path.len() as u32,
        lpstrFilter: w!("JSON\0*.json\0Markdown\0*.md\0\0"),
        nFilterIndex: 1,
        Flags: OFN_NOCHANGEDIR
            | OFN_PATHMUSTEXIST
            | if export {
                OFN_EXPLORER
            } else {
                OFN_FILEMUSTEXIST
            },
        ..Default::default()
    };
    if !(if export {
        GetSaveFileNameW(&mut file)
    } else {
        GetOpenFileNameW(&mut file)
    })
    .as_bool()
    {
        return Ok(false);
    }
    let name = String::from_utf16_lossy(&path[..path.iter().position(|c| *c == 0).unwrap()]);
    if name.starts_with(r"\\") {
        return Err("请使用本机路径".into());
    }
    let mut p = std::path::PathBuf::from(name);
    if p.extension().is_none() {
        p.set_extension(if file.nFilterIndex == 2 { "md" } else { "json" });
    }
    let md = p.extension().is_some_and(|s| s.eq_ignore_ascii_case("md"));
    if export {
        use std::io::Write;
        if !confirm(
            "导出明文记忆？",
            "包含所有项目已确认的记忆，请妥善保管。仅新建文件。",
            "导出",
        ) {
            return Ok(false);
        }
        let data = mem::export(&mem::snapshot()?.items, md)?;
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(p)?
            .write_all(data.as_bytes())?;
    } else {
        if p.metadata()?.len() > 4_000_000 {
            return Err("文件超过 4 MB".into());
        }
        let items = mem::import(&std::fs::read_to_string(p)?, md)?;
        if !confirm(
            "导入记忆？",
            &format!("共 {} 条，将过滤敏感内容和固定冲突项。", items.len()),
            "导入",
        ) {
            return Ok(false);
        }
        mem::update(|s| {
            for x in items {
                s.import_item(x);
            }
        })?;
    }
    Ok(true)
}

pub fn open() {
    unsafe {
        let Ok(state) = mem::snapshot() else {
            alert("无法打开本地记忆库");
            return;
        };
        let s = scale()
            .min((GetSystemMetrics(SM_CXSCREEN) - 48) as f64 / 680.0)
            .min((GetSystemMetrics(SM_CYSCREEN) - 80) as f64 / 520.0)
            .max(0.75);
        let width = (((GetSystemMetrics(SM_CXSCREEN) - 48) as f64 / s).floor()).min(780.0).max(680.0);
        let height = (((GetSystemMetrics(SM_CYSCREEN) - 80) as f64 / s).floor()).min(660.0).max(520.0);

        let Ok(mut studio) = Studio::new(state, s, width, height) else {
            alert("无法创建记忆与个性化窗口");
            return;
        };
        ACTIVE_STUDIO.with(|cell| *cell.borrow_mut() = Some(&mut *studio as *mut Studio));

        let _ = SetTimer(Some(studio.root), TIMER_REFRESH, 3000, None);
        if skin_and_ocean().1 {
            let _ = SetTimer(Some(studio.root), TIMER_OCEAN, OCEAN_TICK_MS, None);
        }
        let _ = ShowWindow(studio.root, SW_SHOW);
        let _ = SetForegroundWindow(studio.root);

        let mut msg = MSG::default();
        while !studio.should_close && GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if msg.hwnd == studio.root && msg.message == WM_TIMER {
                if msg.wParam.0 == TIMER_REFRESH {
                    studio.refresh_from_disk();
                } else if msg.wParam.0 == TIMER_OCEAN && skin_and_ocean().1 {
                    studio.request_repaint();
                }
                continue;
            }
            if msg.hwnd == studio.root && msg.message == WM_SYNC_EDIT {
                if let Some(eid) = EditId::from_ctrl_id(msg.wParam.0 as i32) {
                    studio.on_edit_change(eid);
                }
                continue;
            }
            if msg.hwnd == studio.root && msg.message == WM_HIT_ACTION {
                if let Some(hit) = studio.hovered {
                    if let Err(e) = studio.handle_hit(hit) {
                        studio.set_notice(e.to_string(), true);
                        studio.request_repaint();
                    }
                }
                continue;
            }
            if msg.message == WM_MOUSEWHEEL && GetAncestor(msg.hwnd, GA_ROOT) == studio.root {
                let ctrl_id = GetDlgCtrlID(msg.hwnd);
                let over_multiline = matches!(
                    EditId::from_ctrl_id(ctrl_id),
                    Some(EditId::Prompt | EditId::ItemText)
                );
                if !over_multiline {
                    let notches = hiword_i16(msg.wParam.0) / 120.0;
                    let mut pt = POINT {
                        x: loword_i16(msg.lParam.0 as usize) as i32,
                        y: hiword_i16(msg.lParam.0 as usize) as i32,
                    };
                    let _ = ScreenToClient(studio.root, &mut pt);
                    studio.scroll_by(notches, Some((studio.dp(pt.x as f64), studio.dp(pt.y as f64))));
                    continue;
                }
            }
            if msg.message == WM_KEYDOWN
                && msg.wParam.0 == 27
                && GetAncestor(msg.hwnd, GA_ROOT) == studio.root
            {
                if studio.model_menu_open {
                    studio.model_menu_open = false;
                    studio.relayout();
                } else {
                    let _ = studio.handle_hit(Hit::Close);
                }
                continue;
            }
            // Ctrl+S saves pending settings from anywhere inside the studio
            if msg.message == WM_CHAR
                && msg.wParam.0 == 19
                && GetAncestor(msg.hwnd, GA_ROOT) == studio.root
            {
                if studio.dirty {
                    if let Err(e) = studio.save_settings() {
                        studio.set_notice(e.to_string(), true);
                        studio.request_repaint();
                    }
                }
                continue;
            }
            // Ctrl+A inside any hosted EDIT selects all text smoothly
            if msg.message == WM_CHAR
                && msg.wParam.0 == 1
                && GetAncestor(msg.hwnd, GA_ROOT) == studio.root
                && EditId::from_ctrl_id(GetDlgCtrlID(msg.hwnd)).is_some()
            {
                SendMessageW(
                    msg.hwnd,
                    windows::Win32::UI::Controls::EM_SETSEL,
                    Some(WPARAM(0)),
                    Some(LPARAM(-1)),
                );
                continue;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        ACTIVE_STUDIO.with(|cell| *cell.borrow_mut() = None);
    }
}

#[cfg(test)]
unsafe fn capture_studio(studio: &Studio, name: &str) {
    let Some(dir) = std::env::var_os("SKYVOX_UI_CAPTURE") else { return };
    let px_w = studio.px(studio.width).max(1);
    let px_h = studio.px(studio.height).max(1);
    let Ok(dib) = Dib::new(px_w, px_h) else { return };
    // 1. Render Direct2D frame directly into the DIB
    studio.paint_to_dc(dib.dc);
    // 2. Composite visible child EDIT controls on top at their exact client positions
    for &h in studio.edits.values() {
        if !IsWindowVisible(h).as_bool() {
            continue;
        }
        let mut r = RECT::default();
        let _ = GetWindowRect(h, &mut r);
        let mut pt = POINT { x: r.left, y: r.top };
        let _ = ScreenToClient(studio.root, &mut pt);
        let saved = SaveDC(dib.dc);
        let _ = SetViewportOrgEx(dib.dc, pt.x, pt.y, None);
        SendMessageW(
            h,
            WM_PRINT,
            Some(WPARAM(dib.dc.0 as usize)),
            Some(LPARAM((4 | 8 | 16 | 2) as isize)),
        );
        let _ = RestoreDC(dib.dc, saved);
    }
    let _ = GdiFlush();
    let mut pixels = dib.pixels().to_vec();
    for p in pixels.chunks_exact_mut(4) {
        p[3] = 255;
    }
    let data = kalino_base::frames::png_bytes(&kalino_agent_core::frame::Frame {
        width: px_w as usize,
        height: px_h as usize,
        pixels,
    })
    .unwrap();
    std::fs::write(std::path::PathBuf::from(dir).join(format!("{name}.png")), data).unwrap();
}

#[test]
fn memory_window_isolated() {
    if std::env::var_os("SKYVOX_UI_CAPTURE").is_none() {
        let dir =
            std::env::temp_dir().join(format!("skyvox-ui-{}-{}", std::process::id(), mem::now()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(std::process::Command::new(std::env::current_exe().unwrap())
            .env("SKYVOX_UI_CAPTURE", &dir)
            .env("XDG_DATA_HOME", dir.join("synthetic-ui"))
            .args(["memory_window_isolated", "--nocapture"])
            .status()
            .unwrap()
            .success());
        return;
    }
    assert!(kalino_base::places::data().ends_with("synthetic-ui/skyvox"));

    unsafe {
        for (skin, s, width, height) in [
            (UiSkin::Ascii, 1.25, 780.0, 660.0),
            (UiSkin::LiquidGlass, 1.25, 780.0, 660.0),
        ] {
            crate::settings::set_active_skin(skin);
            crate::settings::set_glass_ocean_enabled(true);

            let mut state = State::default();
            state.effective_model = "本地规则".into();
            state.models = vec!["gpt-5.4".into(), "claude-sonnet".into()];
            state.manage("记住请用中文回答，先给结论再列依据");
            state.save(
                Item {
                    kind: 1,
                    text: "SkyVox".into(),
                    project: "kalino".into(),
                    source: "自动提取".into(),
                    importance: 85,
                    confidence: 92,
                    ..Default::default()
                },
                false,
            );
            state.save(
                Item {
                    kind: 2,
                    text: "开灵诺 => SkyVox".into(),
                    source: "手动".into(),
                    importance: 90,
                    confidence: 100,
                    pinned: true,
                    ..Default::default()
                },
                true,
            );
            state.log("本地规则 · 完成 1 轮 · 提取 1 条偏好".into());
            state.log("主助手 引用 #[1, 3]".into());
            mem::update(|db| *db = state.clone()).unwrap();

            let mut studio = Studio::new(state, s, width, height).unwrap();
            ACTIVE_STUDIO.with(|cell| *cell.borrow_mut() = Some(&mut *studio as *mut Studio));
            assert!(!IsWindowVisible(studio.root).as_bool());
            let _ = SetWindowPos(
                studio.root,
                None,
                -28000,
                -28000,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );

            let pump = |studio: &mut Studio| {
                let mut msg = MSG::default();
                while PeekMessageW(&mut msg, Some(studio.root), WM_SYNC_EDIT, WM_SYNC_EDIT, PM_REMOVE).as_bool() {
                    if let Some(eid) = EditId::from_ctrl_id(msg.wParam.0 as i32) {
                        studio.on_edit_change(eid);
                    }
                }
            };
            pump(&mut studio);
            assert!(!studio.dirty, "initial population must never emit dirty WM_SYNC_EDIT");

            let prefix = skin.as_str();
            // 1. Overview page + merged capture mode transitions
            capture_studio(&studio, &format!("v2-{prefix}-overview"));
            studio.handle_hit(Hit::SetCaptureMode(1)).unwrap();
            assert_eq!(studio.draft["automatic"], true);
            assert_eq!(studio.draft["save"], "先确认");
            studio.handle_hit(Hit::SetCaptureMode(2)).unwrap();
            assert_eq!(studio.draft["automatic"], false);
            assert_eq!(studio.draft["save"], "仅明确要求");
            studio.handle_hit(Hit::SetCaptureMode(0)).unwrap();
            assert_eq!(studio.draft["automatic"], true);
            assert_eq!(studio.draft["save"], "自动保存");
            studio.handle_hit(Hit::Save).unwrap();
            assert!(!studio.dirty);

            // 2. Schedule page: capture clean Default view first, test Manual + Default + Custom save/restore with real message pumping
            studio.handle_hit(Hit::Tab(Page::Schedule)).unwrap();
            pump(&mut studio);
            assert!(!studio.dirty);
            assert_eq!(
                SchedulePreset::active(&studio.draft, studio.force_custom_schedule),
                SchedulePreset::Default
            );
            capture_studio(&studio, &format!("v2-{prefix}-schedule-default"));

            // Switch to Manual -> pump messages -> must remain Manual without bouncing to Custom
            studio.handle_hit(Hit::ApplySchedulePreset(SchedulePreset::Manual)).unwrap();
            pump(&mut studio);
            assert_eq!(
                SchedulePreset::active(&studio.draft, studio.force_custom_schedule),
                SchedulePreset::Manual
            );
            assert_eq!(studio.draft["task"], false);
            assert_eq!(studio.draft["session"], false);
            assert_eq!(studio.draft["hours"], 0);
            assert_eq!(studio.draft["interval"], 0);
            assert_eq!(studio.draft["days"], 0);
            assert_eq!(studio.draft["smart"], false);
            assert_eq!(studio.draft["manual"], true);

            // Switch back to Default -> pump messages -> must remain Default without bouncing to Custom!
            studio.handle_hit(Hit::ApplySchedulePreset(SchedulePreset::Default)).unwrap();
            pump(&mut studio);
            assert_eq!(
                SchedulePreset::active(&studio.draft, studio.force_custom_schedule),
                SchedulePreset::Default
            );
            assert_eq!(studio.draft["task"], false);
            assert_eq!(studio.draft["session"], true);
            assert_eq!(studio.draft["hourly"], false);
            assert_eq!(studio.draft["hours"], 0);
            assert_eq!(studio.draft["interval"], 0);
            assert_eq!(studio.draft["days"], 1);
            assert_eq!(studio.draft["clock"], "21:00");
            assert_eq!(studio.draft["smart"], true);
            assert_eq!(studio.draft["rounds"], 20);
            assert_eq!(studio.draft["chars"], 0);
            assert_eq!(studio.draft["tokens"], 0);
            assert_eq!(studio.draft["idle"], 0);

            // Customize with parallel task + session + hourly + hours(3) + interval(45) + days(1) + 18:35, and save as Custom preset
            studio.handle_hit(Hit::ToggleBool("task")).unwrap();
            studio.handle_hit(Hit::ToggleBool("hourly")).unwrap();
            studio.handle_hit(Hit::ToggleTimed("hours")).unwrap();
            set_edit_text(studio.edits[&EditId::Hours], "3");
            studio.on_edit_change(EditId::Hours);
            studio.handle_hit(Hit::ToggleTimed("interval")).unwrap();
            set_edit_text(studio.edits[&EditId::Interval], "45");
            studio.on_edit_change(EditId::Interval);
            // Adjust clock from 21:00 to 18:35
            for _ in 0..3 {
                studio.handle_hit(Hit::StepClockHour(-1)).unwrap();
            }
            for _ in 0..7 {
                studio.handle_hit(Hit::StepClockMinute(5)).unwrap();
            }
            studio.handle_hit(Hit::SaveCustomSchedule).unwrap();
            pump(&mut studio);
            assert!(!studio.dirty);

            let saved_cfg = mem::snapshot().unwrap().cfg;
            assert!(saved_cfg.task && saved_cfg.session && saved_cfg.hourly && saved_cfg.smart && saved_cfg.manual);
            assert_eq!((saved_cfg.days, saved_cfg.hours, saved_cfg.interval), (1, 3, 45));
            assert_eq!(saved_cfg.clock, "18:35");
            assert_eq!(saved_cfg.compact, 2);
            capture_studio(&studio, &format!("v2-{prefix}-schedule"));

            // Verify switching away to Default (and pumping messages!) stays Default, and back to Custom restores saved preset
            studio.handle_hit(Hit::ApplySchedulePreset(SchedulePreset::Default)).unwrap();
            pump(&mut studio);
            assert_eq!(
                SchedulePreset::active(&studio.draft, studio.force_custom_schedule),
                SchedulePreset::Default
            );
            assert_eq!(studio.draft["hours"], 0);
            assert_eq!(studio.draft["interval"], 0);
            studio.handle_hit(Hit::ApplySchedulePreset(SchedulePreset::Custom)).unwrap();
            pump(&mut studio);
            assert_eq!(studio.draft["hours"], 3);
            assert_eq!(studio.draft["interval"], 45);
            assert_eq!(studio.draft["clock"], "18:35");
            studio.handle_hit(Hit::Save).unwrap();
            assert!(!studio.dirty);

            // Expand smart batch details and scroll to inspect
            studio.handle_hit(Hit::ToggleSmartDetails).unwrap();
            studio.scroll = studio.layout.as_ref().unwrap().max_scroll;
            studio.relayout();
            capture_studio(&studio, &format!("v2-{prefix}-schedule-smart"));

            // 3. Library page: select item, pin & confirm, verify persistence
            studio.handle_hit(Hit::Tab(Page::Library)).unwrap();
            assert!(!studio.dirty);
            assert!(!studio.filtered_indices.is_empty());
            studio.handle_hit(Hit::SelectMemory(0)).unwrap();
            if !studio.editor_pinned {
                studio.handle_hit(Hit::ToggleEditorPinned).unwrap();
            }
            studio.handle_hit(Hit::SaveMemory).unwrap();
            capture_studio(&studio, &format!("v2-{prefix}-library"));

            // 4. Privacy & Policy page (default clean view + expanded advanced drawer)
            studio.handle_hit(Hit::Tab(Page::Privacy)).unwrap();
            assert!(!studio.dirty);
            capture_studio(&studio, &format!("v2-{prefix}-privacy"));

            studio.handle_hit(Hit::ToggleAdvancedPrivacy).unwrap();
            studio.scroll = studio.layout.as_ref().unwrap().max_scroll;
            studio.relayout();
            capture_studio(&studio, &format!("v2-{prefix}-privacy-advanced"));

            // 5. Records page
            studio.handle_hit(Hit::Tab(Page::Records)).unwrap();
            assert!(!studio.dirty);
            capture_studio(&studio, &format!("v2-{prefix}-records"));

            // Verify cancelling unsaved cloud toggle and ResetDefaults does not modify saved config
            studio.handle_hit(Hit::Tab(Page::Privacy)).unwrap();
            studio.handle_hit(Hit::ToggleBool("cloud")).unwrap();
            assert!(studio.dirty);
            assert_eq!(studio.draft["cloud"], false);
            studio.handle_hit(Hit::ResetDefaults).unwrap();
            assert_eq!(studio.draft["cloud"], true);
            assert_eq!(studio.draft["share"], true);
            assert_eq!(studio.draft["task"], false);
            assert_eq!(studio.draft["session"], true);
            assert_eq!(studio.draft["days"], 1);
            assert_eq!(studio.draft["clock"], "21:00");
            assert_eq!(studio.draft["rounds"], 20);
            assert_eq!(studio.draft["chars"], 0);
            assert_eq!(studio.draft["tokens"], 0);
            assert_eq!(studio.draft["idle"], 0);
            assert_eq!(studio.draft["compact"], 2);
            studio.handle_hit(Hit::Cancel).unwrap();
            assert!(studio.should_close);
            assert_eq!(mem::snapshot().unwrap().cfg, saved_cfg);

            ACTIVE_STUDIO.with(|cell| *cell.borrow_mut() = None);
        }
    }
}
