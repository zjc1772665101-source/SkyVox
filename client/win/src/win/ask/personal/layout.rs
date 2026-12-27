//! Pure-logic layout, hit-testing, and edit-slot placement for the 5-tab Memory Studio.
//! Implements merged controls, schedule presets, conditional fields, and progressive disclosure
//! for advanced parameters so common users see a calm, obvious UI while every capability stays intact.

use super::*;
use crate::island::RectF;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Page {
    Overview = 0,
    Schedule = 1,
    Library = 2,
    Privacy = 3,
    Records = 4,
}

impl Page {
    pub const ALL: [Page; 5] = [
        Page::Overview,
        Page::Schedule,
        Page::Library,
        Page::Privacy,
        Page::Records,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Page::Overview => "概览",
            Page::Schedule => "总结时机",
            Page::Library => "记忆库",
            Page::Privacy => "隐私与策略",
            Page::Records => "记录",
        }
    }
}

/// Identifies each native borderless `EDIT` control hosted inside a D2D input slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum EditId {
    Project = 901,
    Hours = 902,
    Interval = 903,
    Days = 904,
    Rounds = 905,
    Chars = 906,
    Tokens = 907,
    Idle = 908,
    Inject = 909,
    Calls = 910,
    Budget = 911,
    Prompt = 912,
    CompactDays = 913,
    Ttl = 914,
    Count = 915,
    Capacity = 916,
    History = 917,
    Search = 918,
    ItemText = 919,
    ItemProject = 920,
    ItemImportance = 921,
}

impl EditId {
    pub const ALL: [EditId; 21] = [
        EditId::Project,
        EditId::Hours,
        EditId::Interval,
        EditId::Days,
        EditId::Rounds,
        EditId::Chars,
        EditId::Tokens,
        EditId::Idle,
        EditId::Inject,
        EditId::Calls,
        EditId::Budget,
        EditId::Prompt,
        EditId::CompactDays,
        EditId::Ttl,
        EditId::Count,
        EditId::Capacity,
        EditId::History,
        EditId::Search,
        EditId::ItemText,
        EditId::ItemProject,
        EditId::ItemImportance,
    ];

    pub const fn is_multiline(self) -> bool {
        matches!(self, EditId::Prompt | EditId::ItemText)
    }

    pub const fn is_numeric(self) -> bool {
        matches!(
            self,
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
                | EditId::History
                | EditId::ItemImportance
        )
    }

    pub fn from_ctrl_id(id: i32) -> Option<Self> {
        Self::ALL.into_iter().find(|e| *e as i32 == id)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SchedulePreset {
    Default = 0,
    Manual = 1,
    Custom = 2,
}

impl SchedulePreset {
    pub const ALL: [SchedulePreset; 3] = [
        SchedulePreset::Default,
        SchedulePreset::Manual,
        SchedulePreset::Custom,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            SchedulePreset::Default => "默认",
            SchedulePreset::Manual => "手动",
            SchedulePreset::Custom => "自定义",
        }
    }

    pub fn active(d: &Value, force_custom: bool) -> Self {
        if force_custom {
            return SchedulePreset::Custom;
        }
        let task = d["task"] == true;
        let session = d["session"] == true;
        let hourly = d["hourly"] == true;
        let hours = d["hours"].as_u64().unwrap_or(0);
        let interval = d["interval"].as_u64().unwrap_or(0);
        let days = d["days"].as_u64().unwrap_or(0);
        let clock = d["clock"].as_str().unwrap_or("21:00");
        let smart = d["smart"] == true;
        let rounds = d["rounds"].as_u64().unwrap_or(0);
        let chars = d["chars"].as_u64().unwrap_or(0);
        let tokens = d["tokens"].as_u64().unwrap_or(0);
        let idle = d["idle"].as_u64().unwrap_or(0);
        let manual = d["manual"] == true;

        if !task
            && session
            && !hourly
            && hours == 0
            && interval == 0
            && days == 1
            && clock == "21:00"
            && smart
            && rounds == 20
            && chars == 0
            && tokens == 0
            && idle == 0
            && manual
        {
            SchedulePreset::Default
        } else if manual
            && !task
            && !session
            && !hourly
            && hours == 0
            && interval == 0
            && days == 0
            && !smart
        {
            SchedulePreset::Manual
        } else {
            SchedulePreset::Custom
        }
    }
}

/// Merged user-facing memory capture mode replacing separate `automatic` + `save`.
pub(super) const CAPTURE_MODES: [&str; 3] = ["自动保存", "提取后确认", "仅手动"];

pub(super) fn capture_mode_index(draft: &Value) -> usize {
    if draft["automatic"] != true || draft["save"] == "仅明确要求" {
        2
    } else if draft["save"] == "先确认" {
        1
    } else {
        0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Hit {
    Close,
    Tab(Page),
    Save,
    Cancel,
    RunSummarize,
    RunCompact,
    SetCaptureMode(usize),
    ToggleBool(&'static str),
    ToggleKind(usize),
    SetRecallMode(usize),
    ApplySchedulePreset(SchedulePreset),
    SaveCustomSchedule,
    ToggleTimed(&'static str),
    StepNumber(EditId, i32),
    FocusEdit(EditId),
    StepClockHour(i32),
    StepClockMinute(i32),
    ToggleSmartDetails,
    ToggleModelMenu,
    PickModel(usize),
    SetEffort(usize),
    SetCompactMode(usize),
    SetForgetMode(usize),
    ToggleAdvancedPrivacy,
    ResetDefaults,
    SetFilter(usize),
    NewMemory,
    SelectMemory(usize),
    SetEditorKind(usize),
    ToggleEditorPinned,
    SaveMemory,
    DeleteMemory,
    ImportMemory,
    ExportMemory,
    SetRecordMode(usize),
    SelectRecord(usize),
    RestoreRecord,
    GoToPrivacy,
    Scrollbar,
}

#[derive(Clone, Debug)]
pub(super) struct CardBox {
    pub rect: RectF,
    pub seed: u32,
}

#[derive(Clone, Debug)]
pub(super) struct SectionLabel {
    pub rect: RectF,
    pub title: String,
    pub subtitle: String,
}

#[derive(Clone, Debug)]
pub(super) struct ToggleRow {
    pub rect: RectF,
    pub hit: Hit,
    pub title: String,
    pub desc: String,
    pub on: bool,
    pub warn: bool,
    pub compact: bool,
}

#[derive(Clone, Debug)]
pub(super) struct SegGroup {
    pub rect: RectF,
    pub title: String,
    pub desc: String,
    pub items: Vec<(RectF, Hit, String, bool)>,
}

#[derive(Clone, Debug)]
pub(super) struct NumberRow {
    pub rect: RectF,
    pub toggle_hit: Option<Hit>,
    pub enabled: bool,
    pub show_input: bool,
    pub title: String,
    pub desc: String,
    pub edit_id: EditId,
    pub slot: RectF,
    pub minus: RectF,
    pub plus: RectF,
    pub unit: String,
}

#[derive(Clone, Debug)]
pub(super) struct TimeRow {
    pub rect: RectF,
    pub title: String,
    pub desc: String,
    pub hour_minus: RectF,
    pub hour_box: RectF,
    pub hour_plus: RectF,
    pub min_minus: RectF,
    pub min_box: RectF,
    pub min_plus: RectF,
    pub hour: u32,
    pub minute: u32,
}

#[derive(Clone, Debug)]
pub(super) struct TextSlot {
    pub rect: RectF,
    pub title: String,
    pub desc: String,
    pub edit_id: EditId,
    pub slot: RectF,
    pub placeholder: String,
    pub multiline: bool,
}

#[derive(Clone, Debug)]
pub(super) struct FoldRow {
    pub rect: RectF,
    pub hit: Hit,
    pub title: String,
    pub summary: String,
    pub open: bool,
}

#[derive(Clone, Debug)]
pub(super) struct ChipBtn {
    pub rect: RectF,
    pub hit: Hit,
    pub label: String,
    pub active: bool,
    pub primary: bool,
    pub danger: bool,
    pub disabled: bool,
}

#[derive(Clone, Debug)]
pub(super) struct MemoryRowView {
    pub rect: RectF,
    pub hit: Hit,
    pub id: u64,
    pub kind: usize,
    pub text: String,
    pub project: String,
    pub pending: bool,
    pub pinned: bool,
    pub selected: bool,
}

#[derive(Clone, Debug)]
pub(super) struct RecordRowView {
    pub rect: RectF,
    pub hit: Hit,
    pub time: String,
    pub badge: String,
    pub summary: String,
    pub selected: bool,
}

#[derive(Clone, Debug)]
pub(super) struct ModelSelector {
    pub rect: RectF,
    pub title: String,
    pub desc: String,
    pub button: RectF,
    pub current: String,
    pub effective: String,
    pub open: bool,
    pub popup: RectF,
    pub options: Vec<(RectF, Hit, String, bool)>,
}

#[derive(Clone, Debug)]
pub(super) struct StatusBanner {
    pub rect: RectF,
    pub headline: String,
    pub tone: StatusTone,
    pub confirmed_count: usize,
    pub pending_count: usize,
    pub queue_count: usize,
    pub scope: String,
    pub model: String,
    pub timing: String,
    pub summarize_btn: ChipBtn,
    pub compact_btn: ChipBtn,
}

#[derive(Clone, Debug)]
pub(super) struct PausedBanner {
    pub rect: RectF,
    pub message: String,
    pub action: ChipBtn,
}

#[derive(Clone, Debug)]
pub(super) struct LibraryPane {
    pub list_rect: RectF,
    pub detail_rect: RectF,
    pub list_viewport: RectF,
    pub list_max_scroll: f64,
    pub search_slot: RectF,
    pub new_btn: ChipBtn,
    pub filters: Vec<ChipBtn>,
    pub rows: Vec<MemoryRowView>,
    pub empty_note: String,
    pub text_slot: RectF,
    pub kind_chips: Vec<ChipBtn>,
    pub project_slot: RectF,
    pub importance_slot: RectF,
    pub pinned_btn: ChipBtn,
    pub meta_line1: String,
    pub meta_line2: String,
    pub save_btn: ChipBtn,
    pub delete_btn: ChipBtn,
    pub import_btn: ChipBtn,
    pub export_btn: ChipBtn,
}

#[derive(Clone, Debug)]
pub(super) struct RecordsPane {
    pub mode_tabs: Vec<ChipBtn>,
    pub restore_btn: ChipBtn,
    pub list_rect: RectF,
    pub list_viewport: RectF,
    pub list_max_scroll: f64,
    pub detail_rect: RectF,
    pub rows: Vec<RecordRowView>,
    pub detail_title: String,
    pub detail_body: String,
    pub empty_note: String,
}

/// Snapshot of view state needed by pure layout computation.
pub(super) struct ViewModel<'a> {
    pub page: Page,
    pub width: f64,
    pub height: f64,
    pub scroll: f64,
    pub list_scroll: f64,
    pub state: &'a State,
    pub draft: &'a Value,
    pub dirty: bool,
    pub model_menu_open: bool,
    pub smart_details_open: bool,
    pub advanced_privacy_open: bool,
    pub force_custom_schedule: bool,
    pub saved_custom_summary: Option<&'a str>,
    pub filter: usize,
    pub search_query: &'a str,
    pub filtered_indices: &'a [usize],
    pub selected_memory_id: Option<u64>,
    pub editor_kind: usize,
    pub editor_pinned: bool,
    pub record_mode: usize,
    pub selected_record: Option<usize>,
    pub compact_custom_override: bool,
}

pub(super) struct Layout {
    pub width: f64,
    pub height: f64,
    pub drag_bar: RectF,
    pub close_btn: RectF,
    pub tabs: [(Page, RectF); 5],
    pub viewport: RectF,
    pub footer: RectF,
    pub save_btn: ChipBtn,
    pub cancel_btn: ChipBtn,
    pub notice_rect: RectF,
    pub max_scroll: f64,
    pub scrollbar_track: Option<RectF>,
    pub scrollbar_thumb: Option<RectF>,
    pub status_banner: Option<StatusBanner>,
    pub paused_banner: Option<PausedBanner>,
    pub cards: Vec<CardBox>,
    pub sections: Vec<SectionLabel>,
    pub toggles: Vec<ToggleRow>,
    pub segs: Vec<SegGroup>,
    pub numbers: Vec<NumberRow>,
    pub time_row: Option<TimeRow>,
    pub texts: Vec<TextSlot>,
    pub folds: Vec<FoldRow>,
    pub kind_chips: Vec<ChipBtn>,
    pub extra_chips: Vec<ChipBtn>,
    pub model_selector: Option<ModelSelector>,
    pub library: Option<LibraryPane>,
    pub records: Option<RecordsPane>,
    pub edit_slots: Vec<(EditId, RectF, bool)>,
    pub hits: Vec<(RectF, Hit, bool)>,
}

fn smart_summary(d: &Value) -> String {
    let mut parts = Vec::new();
    let rounds = d["rounds"].as_u64().unwrap_or(0);
    let chars = d["chars"].as_u64().unwrap_or(0);
    let tokens = d["tokens"].as_u64().unwrap_or(0);
    let idle = d["idle"].as_u64().unwrap_or(0);
    if rounds > 0 {
        parts.push(format!("满 {rounds} 轮"));
    }
    if chars > 0 {
        parts.push(format!("满 {chars} 字"));
    }
    if tokens > 0 {
        parts.push(format!("满 {tokens} Token"));
    }
    if idle > 0 {
        parts.push(format!("空闲 {idle} 分钟"));
    }
    if parts.is_empty() {
        "未设置阈值（全部为 0）".into()
    } else {
        parts.join(" · ")
    }
}

fn advanced_summary(d: &Value) -> String {
    let inject = d["inject"].as_u64().unwrap_or(2000);
    let ttl = d["ttl"].as_u64().unwrap_or(90);
    let count = d["count"].as_u64().unwrap_or(500);
    format!("单次引用 {inject} Token · 保留 {ttl} 天 / {count} 条 · 提示词与限额")
}

impl Layout {
    pub fn compute(vm: &ViewModel<'_>) -> Self {
        let w = vm.width.max(660.0);
        let h = vm.height.max(500.0);
        let pad_x = 20.0;
        let header_h = 46.0;
        let nav_y = header_h + 2.0;
        let nav_h = 34.0;
        let footer_h = 54.0;

        let close_btn = RectF {
            x: w - pad_x - 32.0,
            y: 9.0,
            w: 32.0,
            h: 28.0,
        };
        let drag_bar = RectF {
            x: 0.0,
            y: 0.0,
            w: (close_btn.x - 8.0).max(120.0),
            h: header_h,
        };

        let nav_w = w - pad_x * 2.0;
        let tab_w = nav_w / 5.0;
        let tabs = std::array::from_fn(|i| {
            let page = Page::ALL[i];
            (
                page,
                RectF {
                    x: pad_x + i as f64 * tab_w,
                    y: nav_y,
                    w: tab_w,
                    h: nav_h,
                },
            )
        });

        let viewport = RectF {
            x: pad_x,
            y: nav_y + nav_h + 10.0,
            w: w - pad_x * 2.0,
            h: (h - (nav_y + nav_h + 10.0) - footer_h - 6.0).max(160.0),
        };
        let footer = RectF {
            x: 0.0,
            y: h - footer_h,
            w,
            h: footer_h,
        };

        let save_w = 112.0;
        let cancel_w = 84.0;
        let btn_h = 32.0;
        let btn_y = footer.y + (footer_h - btn_h) * 0.5;
        let save_btn = ChipBtn {
            rect: RectF {
                x: w - pad_x - save_w,
                y: btn_y,
                w: save_w,
                h: btn_h,
            },
            hit: Hit::Save,
            label: if vm.dirty { "保存设置" } else { "已保存" }.into(),
            active: vm.dirty,
            primary: true,
            danger: false,
            disabled: !vm.dirty,
        };
        let cancel_btn = ChipBtn {
            rect: RectF {
                x: save_btn.rect.x - 10.0 - cancel_w,
                y: btn_y,
                w: cancel_w,
                h: btn_h,
            },
            hit: Hit::Cancel,
            label: if vm.dirty { "放弃更改" } else { "关闭" }.into(),
            active: false,
            primary: false,
            danger: false,
            disabled: false,
        };
        let notice_rect = RectF {
            x: pad_x,
            y: footer.y + 8.0,
            w: (cancel_btn.rect.x - pad_x - 12.0).max(80.0),
            h: footer_h - 16.0,
        };

        let mut layout = Self {
            width: w,
            height: h,
            drag_bar,
            close_btn,
            tabs,
            viewport,
            footer,
            save_btn: save_btn.clone(),
            cancel_btn: cancel_btn.clone(),
            notice_rect,
            max_scroll: 0.0,
            scrollbar_track: None,
            scrollbar_thumb: None,
            status_banner: None,
            paused_banner: None,
            cards: Vec::new(),
            sections: Vec::new(),
            toggles: Vec::new(),
            segs: Vec::new(),
            numbers: Vec::new(),
            time_row: None,
            texts: Vec::new(),
            folds: Vec::new(),
            kind_chips: Vec::new(),
            extra_chips: Vec::new(),
            model_selector: None,
            library: None,
            records: None,
            edit_slots: Vec::new(),
            hits: Vec::new(),
        };

        layout.hits.push((close_btn, Hit::Close, false));
        for (p, r) in tabs {
            layout.hits.push((r, Hit::Tab(p), false));
        }
        layout.hits.push((save_btn.rect, Hit::Save, false));
        layout.hits.push((cancel_btn.rect, Hit::Cancel, false));

        match vm.page {
            Page::Overview => layout.build_overview(vm),
            Page::Schedule => layout.build_schedule(vm),
            Page::Library => layout.build_library(vm),
            Page::Privacy => layout.build_privacy(vm),
            Page::Records => layout.build_records(vm),
        }

        if layout.max_scroll > 0.5 && matches!(vm.page, Page::Overview | Page::Schedule | Page::Privacy) {
            let track = RectF {
                x: w - 10.0,
                y: viewport.y + 4.0,
                w: 4.0,
                h: (viewport.h - 8.0).max(24.0),
            };
            let total = viewport.h + layout.max_scroll;
            let thumb_h = (track.h * (viewport.h / total)).clamp(28.0, track.h);
            let ratio = (vm.scroll / layout.max_scroll).clamp(0.0, 1.0);
            let thumb_y = track.y + (track.h - thumb_h) * ratio;
            layout.scrollbar_track = Some(track);
            layout.scrollbar_thumb = Some(RectF {
                x: track.x,
                y: thumb_y,
                w: track.w,
                h: thumb_h,
            });
            layout.hits.push((
                RectF {
                    x: track.x - 6.0,
                    y: track.y,
                    w: 16.0,
                    h: track.h,
                },
                Hit::Scrollbar,
                false,
            ));
        }

        layout
    }

    fn content_width(&self) -> f64 {
        self.viewport.w - 10.0
    }

    fn push_toggle(
        &mut self,
        x: f64,
        y: &mut f64,
        w: f64,
        key: &'static str,
        title: &str,
        desc: &str,
        on: bool,
        warn: bool,
    ) {
        let h = 44.0;
        let rect = RectF { x, y: *y, w, h };
        let hit = Hit::ToggleBool(key);
        self.toggles.push(ToggleRow {
            rect,
            hit,
            title: title.into(),
            desc: desc.into(),
            on,
            warn,
            compact: false,
        });
        self.hits.push((rect, hit, true));
        *y += h + 5.0;
    }

    fn push_toggle_pair(
        &mut self,
        x: f64,
        y: &mut f64,
        w: f64,
        left: (&'static str, &str, &str, bool, bool),
        right: (&'static str, &str, &str, bool, bool),
    ) {
        let gap = 10.0;
        let col_w = (w - gap) * 0.5;
        let h = 42.0;
        for (idx, (key, title, desc, on, warn)) in [left, right].into_iter().enumerate() {
            let rect = RectF {
                x: x + idx as f64 * (col_w + gap),
                y: *y,
                w: col_w,
                h,
            };
            let hit = Hit::ToggleBool(key);
            self.toggles.push(ToggleRow {
                rect,
                hit,
                title: title.into(),
                desc: desc.into(),
                on,
                warn,
                compact: true,
            });
            self.hits.push((rect, hit, true));
        }
        *y += h + 5.0;
    }

    fn push_seg_group(
        &mut self,
        x: f64,
        y: &mut f64,
        w: f64,
        title: &str,
        desc: &str,
        labels: &[&str],
        active_idx: usize,
        make_hit: impl Fn(usize) -> Hit,
    ) {
        let top = *y;
        let label_h = 31.0;
        let seg_y = top + label_h + 2.0;
        let seg_h = 27.0;
        let count = labels.len().max(1);
        let seg_w = w / count as f64;
        let mut items = Vec::with_capacity(count);
        for (i, &lbl) in labels.iter().enumerate() {
            let r = RectF {
                x: x + i as f64 * seg_w,
                y: seg_y,
                w: seg_w,
                h: seg_h,
            };
            let hit = make_hit(i);
            items.push((r, hit, lbl.to_string(), i == active_idx));
            self.hits.push((r, hit, true));
        }
        self.segs.push(SegGroup {
            rect: RectF {
                x,
                y: top,
                w,
                h: label_h + 2.0 + seg_h,
            },
            title: title.into(),
            desc: desc.into(),
            items,
        });
        *y = seg_y + seg_h + 8.0;
    }

    fn push_number_row(
        &mut self,
        x: f64,
        y: &mut f64,
        w: f64,
        toggle_key: Option<&'static str>,
        enabled: bool,
        title: &str,
        desc: &str,
        edit_id: EditId,
        unit: &str,
    ) {
        let h = 40.0;
        let rect = RectF { x, y: *y, w, h };
        let show_input = toggle_key.is_none() || enabled;
        let unit_w = 44.0;
        let step_w = 24.0;
        let box_w = 62.0;
        let right = x + w;
        let plus = RectF {
            x: right - unit_w - step_w,
            y: *y + 6.0,
            w: step_w,
            h: 26.0,
        };
        let slot = RectF {
            x: plus.x - box_w - 4.0,
            y: *y + 6.0,
            w: box_w,
            h: 26.0,
        };
        let minus = RectF {
            x: slot.x - step_w - 4.0,
            y: *y + 6.0,
            w: step_w,
            h: 26.0,
        };
        let toggle_hit = toggle_key.map(Hit::ToggleTimed);
        if let Some(hit) = toggle_hit {
            let left_hit = if show_input {
                RectF {
                    x,
                    y: *y,
                    w: (minus.x - x - 8.0).max(120.0),
                    h,
                }
            } else {
                rect
            };
            self.hits.push((left_hit, hit, true));
        }
        if show_input {
            self.hits.push((minus, Hit::StepNumber(edit_id, -1), true));
            self.hits.push((plus, Hit::StepNumber(edit_id, 1), true));
            self.edit_slots.push((edit_id, slot, true));
        }
        self.numbers.push(NumberRow {
            rect,
            toggle_hit,
            enabled,
            show_input,
            title: title.into(),
            desc: desc.into(),
            edit_id,
            slot,
            minus,
            plus,
            unit: unit.into(),
        });
        *y += h + 5.0;
    }

    fn build_overview(&mut self, vm: &ViewModel<'_>) {
        let x0 = self.viewport.x;
        let cw = self.content_width();
        let mut y = self.viewport.y - vm.scroll;
        let start_y = y;

        // 1. Live Status + Quick Actions Banner
        let c = &vm.state.cfg;
        let (headline, tone) = status_headline(c);
        let confirmed = vm.state.items.iter().filter(|v| !v.pending).count();
        let pending = vm.state.items.iter().filter(|v| v.pending).count();
        let model = if vm.state.effective_model.is_empty() || vm.state.effective_model == c.model {
            c.model.clone()
        } else {
            format!("{} · {}", c.model, vm.state.effective_model)
        };

        let banner_h = 88.0;
        let banner_r = RectF {
            x: x0,
            y,
            w: cw,
            h: banner_h,
        };
        let btn_w = 90.0;
        let btn_h = 28.0;
        let compact_btn = ChipBtn {
            rect: RectF {
                x: x0 + cw - 14.0 - btn_w,
                y: y + 14.0,
                w: btn_w,
                h: btn_h,
            },
            hit: Hit::RunCompact,
            label: "立即精简".into(),
            active: false,
            primary: false,
            danger: false,
            disabled: !c.active(),
        };
        let summarize_btn = ChipBtn {
            rect: RectF {
                x: compact_btn.rect.x - 8.0 - btn_w,
                y: y + 14.0,
                w: btn_w,
                h: btn_h,
            },
            hit: Hit::RunSummarize,
            label: "立即总结".into(),
            active: false,
            primary: false,
            danger: false,
            disabled: !c.active(),
        };
        self.hits.push((summarize_btn.rect, Hit::RunSummarize, true));
        self.hits.push((compact_btn.rect, Hit::RunCompact, true));
        self.status_banner = Some(StatusBanner {
            rect: banner_r,
            headline: headline.into(),
            tone,
            confirmed_count: confirmed,
            pending_count: pending,
            queue_count: vm.state.queue.len(),
            scope: privacy_scope_label(c).into(),
            model,
            timing: timing_summary(c),
            summarize_btn,
            compact_btn,
        });
        y += banner_h + 12.0;

        // 2. Merged Core Settings Card (3 crisp controls instead of 6 redundant rows)
        let card1_top = y;
        let ix = x0 + 16.0;
        let iw = cw - 32.0;
        y += 12.0;
        self.sections.push(SectionLabel {
            rect: RectF { x: ix, y, w: iw, h: 20.0 },
            title: "日常偏好".into(),
            subtitle: "决定如何记住新信息、何时带入对话以及项目隔离范围".into(),
        });
        y += 26.0;

        let cap_idx = capture_mode_index(vm.draft);
        self.push_seg_group(
            ix,
            &mut y,
            iw,
            "记忆模式",
            "按「总结时机」提炼，热词和纠错仍需确认。仅手动会停止收集新请求",
            &CAPTURE_MODES,
            cap_idx,
            Hit::SetCaptureMode,
        );

        let recall_idx = RECALL_MODES
            .iter()
            .position(|&s| vm.draft["recall"] == s)
            .unwrap_or(0);
        self.push_seg_group(
            ix,
            &mut y,
            iw,
            "对话引用",
            "智能模式自动匹配当前话题；手动模式需在说话时加上「参考记忆」",
            &RECALL_MODES,
            recall_idx,
            Hit::SetRecallMode,
        );

        let proj_h = 44.0;
        let slot_w = 236.0;
        let proj_slot = RectF {
            x: ix + iw - slot_w,
            y: y + 7.0,
            w: slot_w,
            h: 28.0,
        };
        self.texts.push(TextSlot {
            rect: RectF { x: ix, y, w: iw, h: proj_h },
            title: "当前项目".into(),
            desc: "仅引用全局与同名项目，新记忆自动归入此项目；清空回到全局".into(),
            edit_id: EditId::Project,
            slot: proj_slot,
            placeholder: "留空表示全局".into(),
            multiline: false,
        });
        self.hits.push((proj_slot, Hit::FocusEdit(EditId::Project), true));
        self.edit_slots.push((EditId::Project, proj_slot, true));
        y += proj_h + 10.0;

        self.cards.push(CardBox {
            rect: RectF {
                x: x0,
                y: card1_top,
                w: cw,
                h: y - card1_top,
            },
            seed: 101,
        });
        y += 12.0;

        // 3. Allowed Memory Kinds Card
        let card2_top = y;
        y += 12.0;
        self.sections.push(SectionLabel {
            rect: RectF { x: ix, y, w: iw, h: 20.0 },
            title: "允许记住的内容".into(),
            subtitle: "点选切换分类，关闭的类别不会新收录也不参与对话引用".into(),
        });
        y += 26.0;

        let cols = 3;
        let gap_x = 10.0;
        let gap_y = 8.0;
        let chip_w = (iw - gap_x * (cols - 1) as f64) / cols as f64;
        let chip_h = 32.0;
        for (i, &kind) in KINDS.iter().enumerate() {
            let col = i % cols;
            let row = i / cols;
            let r = RectF {
                x: ix + col as f64 * (chip_w + gap_x),
                y: y + row as f64 * (chip_h + gap_y),
                w: chip_w,
                h: chip_h,
            };
            let on = vm.draft["kinds"][i] == true;
            let hit = Hit::ToggleKind(i);
            self.kind_chips.push(ChipBtn {
                rect: r,
                hit,
                label: kind.into(),
                active: on,
                primary: false,
                danger: false,
                disabled: false,
            });
            self.hits.push((r, hit, true));
        }
        y += 2.0 * chip_h + gap_y + 12.0;

        self.cards.push(CardBox {
            rect: RectF {
                x: x0,
                y: card2_top,
                w: cw,
                h: y - card2_top,
            },
            seed: 202,
        });

        let total_h = (y - start_y) + 6.0;
        self.max_scroll = (total_h - self.viewport.h).max(0.0);
    }

    fn build_schedule(&mut self, vm: &ViewModel<'_>) {
        let x0 = self.viewport.x;
        let cw = self.content_width();
        let ix = x0 + 16.0;
        let iw = cw - 32.0;
        let mut y = self.viewport.y - vm.scroll;
        let start_y = y;

        // Quick preset bar: Default / Manual / Custom + Save custom preset
        let active_preset = SchedulePreset::active(vm.draft, vm.force_custom_schedule);
        let preset_top = y;
        y += 10.0;
        let preset_sub = match active_preset {
            SchedulePreset::Default => "每次会话结束 · 每天 21:00 · 满 20 轮自动汇总".to_string(),
            SchedulePreset::Manual => "仅在你点「立即总结」或语音要求时汇总，不自动触发".to_string(),
            SchedulePreset::Custom => vm
                .saved_custom_summary
                .map(|s| format!("已存自定义：{s}"))
                .unwrap_or_else(|| "可叠加下方规则，点击右侧「自定义保存」记住组合".into()),
        };
        self.sections.push(SectionLabel {
            rect: RectF { x: ix, y, w: iw, h: 20.0 },
            title: "快捷方案".into(),
            subtitle: preset_sub,
        });
        y += 26.0;
        let p_gap = 8.0;
        let save_custom_w = 112.0;
        let seg_area_w = iw - save_custom_w - p_gap;
        let pw = (seg_area_w - p_gap * 2.0) / 3.0;
        for (i, preset) in SchedulePreset::ALL.into_iter().enumerate() {
            let r = RectF {
                x: ix + i as f64 * (pw + p_gap),
                y,
                w: pw,
                h: 30.0,
            };
            let hit = Hit::ApplySchedulePreset(preset);
            self.extra_chips.push(ChipBtn {
                rect: r,
                hit,
                label: preset.label().into(),
                active: active_preset == preset,
                primary: false,
                danger: false,
                disabled: false,
            });
            self.hits.push((r, hit, true));
        }
        let save_custom_r = RectF {
            x: ix + iw - save_custom_w,
            y,
            w: save_custom_w,
            h: 30.0,
        };
        self.extra_chips.push(ChipBtn {
            rect: save_custom_r,
            hit: Hit::SaveCustomSchedule,
            label: "自定义保存".into(),
            active: false,
            primary: false,
            danger: false,
            disabled: false,
        });
        self.hits.push((save_custom_r, Hit::SaveCustomSchedule, true));
        y += 40.0;
        self.cards.push(CardBox {
            rect: RectF {
                x: x0,
                y: preset_top,
                w: cw,
                h: y - preset_top,
            },
            seed: 101,
        });
        y += 12.0;

        // Manual preset stays ultra-calm: show only the manual toggle + option to customize
        if active_preset == SchedulePreset::Manual {
            let card1_top = y;
            y += 12.0;
            self.sections.push(SectionLabel {
                rect: RectF { x: ix, y, w: iw, h: 20.0 },
                title: "手动模式".into(),
                subtitle: "关闭所有自动与定时触发，点上方「自定义」随时展开并行规则".into(),
            });
            y += 26.0;
            self.push_toggle(
                ix,
                &mut y,
                iw,
                "manual",
                "允许手动总结",
                "可在概览页点击「立即总结」或语音说「立即总结」整理队列",
                vm.draft["manual"] == true,
                false,
            );
            y += 6.0;
            self.cards.push(CardBox {
                rect: RectF {
                    x: x0,
                    y: card1_top,
                    w: cw,
                    h: y - card1_top,
                },
                seed: 202,
            });
            let total_h = (y - start_y) + 6.0;
            self.max_scroll = (total_h - self.viewport.h).max(0.0);
            return;
        }

        // Card 1: Event triggers (task / session / manual)
        let card1_top = y;
        y += 12.0;
        self.sections.push(SectionLabel {
            rect: RectF { x: ix, y, w: iw, h: 20.0 },
            title: "任务与会话触发".into(),
            subtitle: "可同时开启，同批请求只提炼一次".into(),
        });
        y += 26.0;

        self.push_toggle_pair(
            ix,
            &mut y,
            iw,
            (
                "task",
                "每次任务结束",
                "前台、快捷输入与后台分身完成后总结",
                vm.draft["task"] == true,
                false,
            ),
            (
                "session",
                "每次会话结束",
                "退出应用时整理队列，未完下次续做",
                vm.draft["session"] == true,
                false,
            ),
        );
        self.push_toggle(
            ix,
            &mut y,
            iw,
            "manual",
            "允许手动总结",
            "可在概览点击「立即总结」或通过语音要求立刻总结",
            vm.draft["manual"] == true,
            false,
        );
        y += 6.0;
        self.cards.push(CardBox {
            rect: RectF {
                x: x0,
                y: card1_top,
                w: cw,
                h: y - card1_top,
            },
            seed: 202,
        });
        y += 12.0;

        // Card 2: Timed schedules (progressive reveal: inputs appear only when enabled)
        let card2_top = y;
        y += 12.0;
        self.sections.push(SectionLabel {
            rect: RectF { x: ix, y, w: iw, h: 20.0 },
            title: "定时总结".into(),
            subtitle: "支持多条并行叠加，休眠或重启后自动补做错过的批次".into(),
        });
        y += 26.0;

        self.push_toggle(
            ix,
            &mut y,
            iw,
            "hourly",
            "每小时总结",
            "每隔 60 分钟自动检查一次待处理队列",
            vm.draft["hourly"] == true,
            false,
        );
        self.push_number_row(
            ix,
            &mut y,
            iw,
            Some("hours"),
            vm.draft["hours"].as_u64().unwrap_or(0) > 0,
            "按小时间隔",
            "开启后每隔指定小时总结一次，例如每 3 小时",
            EditId::Hours,
            "小时",
        );
        self.push_number_row(
            ix,
            &mut y,
            iw,
            Some("interval"),
            vm.draft["interval"].as_u64().unwrap_or(0) > 0,
            "按分钟间隔",
            "适合高频整理，例如每 45 分钟总结一次",
            EditId::Interval,
            "分钟",
        );
        let days_on = vm.draft["days"].as_u64().unwrap_or(0) > 0;
        self.push_number_row(
            ix,
            &mut y,
            iw,
            Some("days"),
            days_on,
            "按天定时",
            "填 1 表示每天，填 2 表示隔天，在指定时间点执行",
            EditId::Days,
            "天",
        );

        // Show 24h execution time only when "按天定时" is active!
        if days_on {
            let (hour, minute) = parse_clock(vm.draft["clock"].as_str().unwrap_or("21:00"));
            let clock_h = 44.0;
            let right = ix + iw;
            let unit_w = 22.0;
            let step_w = 24.0;
            let num_w = 38.0;
            let min_plus = RectF {
                x: right - unit_w - step_w,
                y: y + 7.0,
                w: step_w,
                h: 28.0,
            };
            let min_box = RectF {
                x: min_plus.x - num_w - 3.0,
                y: y + 7.0,
                w: num_w,
                h: 28.0,
            };
            let min_minus = RectF {
                x: min_box.x - step_w - 3.0,
                y: y + 7.0,
                w: step_w,
                h: 28.0,
            };
            let hour_plus = RectF {
                x: min_minus.x - unit_w - 10.0 - step_w,
                y: y + 7.0,
                w: step_w,
                h: 28.0,
            };
            let hour_box = RectF {
                x: hour_plus.x - num_w - 3.0,
                y: y + 7.0,
                w: num_w,
                h: 28.0,
            };
            let hour_minus = RectF {
                x: hour_box.x - step_w - 3.0,
                y: y + 7.0,
                w: step_w,
                h: 28.0,
            };
            self.hits.push((hour_minus, Hit::StepClockHour(-1), true));
            self.hits.push((hour_plus, Hit::StepClockHour(1), true));
            self.hits.push((min_minus, Hit::StepClockMinute(-5), true));
            self.hits.push((min_plus, Hit::StepClockMinute(5), true));
            self.time_row = Some(TimeRow {
                rect: RectF { x: ix, y, w: iw, h: clock_h },
                title: "当天执行时间".into(),
                desc: "本机 24 小时制（± 按 1 小时 / 5 分钟微调）".into(),
                hour_minus,
                hour_box,
                hour_plus,
                min_minus,
                min_box,
                min_plus,
                hour,
                minute,
            });
            y += clock_h + 6.0;
        }
        y += 6.0;
        self.cards.push(CardBox {
            rect: RectF {
                x: x0,
                y: card2_top,
                w: cw,
                h: y - card2_top,
            },
            seed: 101,
        });
        y += 12.0;

        // Card 3: Smart batching (thresholds collapsed by default into a clean summary fold!)
        let card3_top = y;
        y += 12.0;
        let smart_on = vm.draft["smart"] == true;
        self.push_toggle(
            ix,
            &mut y,
            iw,
            "smart",
            "智能批处理",
            &format!("达到条件自动合并总结 · 当前：{}", smart_summary(vm.draft)),
            smart_on,
            false,
        );
        if smart_on {
            let fold_r = RectF { x: ix, y, w: iw, h: 32.0 };
            self.folds.push(FoldRow {
                rect: fold_r,
                hit: Hit::ToggleSmartDetails,
                title: "自定义批处理阈值".into(),
                summary: "轮数 / 字数 / Token / 空闲分钟".into(),
                open: vm.smart_details_open,
            });
            self.hits.push((fold_r, Hit::ToggleSmartDetails, true));
            y += 38.0;
            if vm.smart_details_open {
                self.push_number_row(
                    ix,
                    &mut y,
                    iw,
                    None,
                    true,
                    "累计轮数",
                    "未处理任务达到此轮数时触发，0 关闭",
                    EditId::Rounds,
                    "轮",
                );
                self.push_number_row(
                    ix,
                    &mut y,
                    iw,
                    None,
                    true,
                    "累计字数",
                    "未处理任务累计字符数达到此值时触发，0 关闭",
                    EditId::Chars,
                    "字",
                );
                self.push_number_row(
                    ix,
                    &mut y,
                    iw,
                    None,
                    true,
                    "累计 Token 数",
                    "按 UTF-8 字节估算达到此值时触发，0 关闭",
                    EditId::Tokens,
                    "Token",
                );
                self.push_number_row(
                    ix,
                    &mut y,
                    iw,
                    None,
                    true,
                    "空闲等待",
                    "距上次任务完成超过此时长且有队列时触发，0 关闭",
                    EditId::Idle,
                    "分钟",
                );
            }
        }
        y += 6.0;
        self.cards.push(CardBox {
            rect: RectF {
                x: x0,
                y: card3_top,
                w: cw,
                h: y - card3_top,
            },
            seed: 202,
        });

        let total_h = (y - start_y) + 6.0;
        self.max_scroll = (total_h - self.viewport.h).max(0.0);
    }

    fn build_privacy(&mut self, vm: &ViewModel<'_>) {
        let x0 = self.viewport.x;
        let cw = self.content_width();
        let ix = x0 + 16.0;
        let iw = cw - 32.0;
        let mut y = self.viewport.y - vm.scroll;
        let start_y = y;

        // Card 1: Privacy & Cloud Boundaries (compact 2×2 grid!)
        let card1_top = y;
        y += 9.0;
        self.sections.push(SectionLabel {
            rect: RectF { x: ix, y, w: iw, h: 19.0 },
            title: "隐私与云端边界".into(),
            subtitle: "两项默认开启。关闭两项可阻止记忆系统向远程模型发送数据".into(),
        });
        y += 22.0;

        self.push_toggle_pair(
            ix,
            &mut y,
            iw,
            (
                "paused",
                "暂停记忆",
                "暂停读写与总结，保留已有数据",
                vm.draft["paused"] == true,
                vm.draft["paused"] == true,
            ),
            (
                "private",
                "无痕会话",
                "本次运行停止读写，重启自动退出",
                vm.draft["private"] == true,
                vm.draft["private"] == true,
            ),
        );
        self.push_toggle_pair(
            ix,
            &mut y,
            iw,
            (
                "cloud",
                "允许云端总结",
                "允许把待总结请求发给远程模型",
                vm.draft["cloud"] == true,
                false,
            ),
            (
                "share",
                "允许云端引用",
                "远程助手可接收记忆，远程语音收热词",
                vm.draft["share"] == true,
                false,
            ),
        );
        y += 4.0;
        self.cards.push(CardBox {
            rect: RectF {
                x: x0,
                y: card1_top,
                w: cw,
                h: y - card1_top,
            },
            seed: 101,
        });
        y += 9.0;

        // Card 2: Summary Model & Retention Essentials (all common settings on 1 clean screen)
        let card2_top = y;
        y += 9.0;
        self.sections.push(SectionLabel {
            rect: RectF { x: ix, y, w: iw, h: 19.0 },
            title: "总结模型与清理策略".into(),
            subtitle: "选择提炼模型与自动精简节奏；固定项永不自动删除".into(),
        });
        y += 22.0;

        let m_h = 40.0;
        let btn_w = 236.0;
        let m_btn = RectF {
            x: ix + iw - btn_w,
            y: y + 6.0,
            w: btn_w,
            h: 26.0,
        };
        let models = model_options(vm.state, vm.draft);
        let cur_model = vm.draft["model"].as_str().unwrap_or("跟随后台").to_string();
        let eff_model = if vm.state.effective_model.is_empty() {
            "本地规则".to_string()
        } else {
            vm.state.effective_model.clone()
        };
        let mut popup_opts = Vec::new();
        let mut popup_rect = RectF { x: 0.0, y: 0.0, w: 0.0, h: 0.0 };
        if vm.model_menu_open {
            let opt_h = 28.0;
            let ph = (models.len().min(7) as f64) * opt_h + 10.0;
            popup_rect = RectF {
                x: m_btn.x,
                y: m_btn.y + m_btn.h + 4.0,
                w: m_btn.w,
                h: ph,
            };
            for (idx, name) in models.iter().take(7).enumerate() {
                let r = RectF {
                    x: popup_rect.x + 5.0,
                    y: popup_rect.y + 5.0 + idx as f64 * opt_h,
                    w: popup_rect.w - 10.0,
                    h: opt_h - 2.0,
                };
                popup_opts.push((r, Hit::PickModel(idx), name.clone(), *name == cur_model));
            }
        }
        self.hits.push((m_btn, Hit::ToggleModelMenu, true));
        self.model_selector = Some(ModelSelector {
            rect: RectF { x: ix, y, w: iw, h: m_h },
            title: "总结模型".into(),
            desc: "未开启「允许云端总结」时，远程模型自动回落为本地规则".into(),
            button: m_btn,
            current: cur_model.clone(),
            effective: eff_model,
            open: vm.model_menu_open,
            popup: popup_rect,
            options: popup_opts,
        });
        y += m_h + 8.0;

        // Only show reasoning effort bar when not using local rule-based summarizer
        if cur_model != "本地规则" {
            let effort_idx = EFFORT_KEYS
                .iter()
                .position(|&k| vm.draft["effort"] == k)
                .unwrap_or(2);
            self.push_seg_group(
                ix,
                &mut y,
                iw,
                "推理强度",
                "七档从关闭到最大，实际支持范围取决于提供商",
                &EFFORT_LABELS,
                effort_idx,
                Hit::SetEffort,
            );
        }

        let compact_idx = if vm.compact_custom_override {
            4
        } else {
            compact_mode_index(vm.draft)
        };
        self.push_seg_group(
            ix,
            &mut y,
            iw,
            "自动精简周期",
            "自动收集时定期合并重复项。关闭后仍会清理过期和超限的非固定项",
            &COMPACT_MODES,
            compact_idx,
            Hit::SetCompactMode,
        );
        if compact_idx == 4 {
            self.push_number_row(
                ix,
                &mut y,
                iw,
                None,
                true,
                "自定义精简间隔",
                "每隔指定天数自动执行一次精简（须大于 0）",
                EditId::CompactDays,
                "天",
            );
        }

        let forget_idx = FORGET_MODES
            .iter()
            .position(|&s| vm.draft["forget"] == s)
            .unwrap_or(2);
        self.push_seg_group(
            ix,
            &mut y,
            iw,
            "遗忘策略",
            "重要性模式按评分自动延长 1~5 倍保留期；永久仍受容量上限约束",
            &FORGET_MODES,
            forget_idx,
            Hit::SetForgetMode,
        );
        y += 2.0;
        self.cards.push(CardBox {
            rect: RectF {
                x: x0,
                y: card2_top,
                w: cw,
                h: y - card2_top,
            },
            seed: 202,
        });
        y += 9.0;

        // Card 3: Progressive-disclosure Advanced Settings Drawer (all remaining 9 power-user controls!)
        let card3_top = y;
        y += 6.0;
        let fold_r = RectF { x: ix, y, w: iw, h: 32.0 };
        self.folds.push(FoldRow {
            rect: fold_r,
            hit: Hit::ToggleAdvancedPrivacy,
            title: "进阶参数（容量、预算与提示词）".into(),
            summary: advanced_summary(vm.draft),
            open: vm.advanced_privacy_open,
        });
        self.hits.push((fold_r, Hit::ToggleAdvancedPrivacy, true));
        y += 36.0;

        if vm.advanced_privacy_open {
            self.push_toggle(
                ix,
                &mut y,
                iw,
                "idle_only",
                "只在空闲时开始总结",
                "等待当前前后台任务完成后再启动；关闭后随时在独立线程运行",
                vm.draft["idle_only"] == true,
                false,
            );
            self.push_number_row(
                ix,
                &mut y,
                iw,
                None,
                true,
                "单次引用上限",
                "每次请求的估算上限，0 不引用。固定项优先，也受此上限约束",
                EditId::Inject,
                "Token",
            );
            self.push_number_row(
                ix,
                &mut y,
                iw,
                None,
                true,
                "每日模型调用上限",
                "本地午夜重置，0 表示不限（失败调用也计入）",
                EditId::Calls,
                "次",
            );
            self.push_number_row(
                ix,
                &mut y,
                iw,
                None,
                true,
                "每日估算 Token 上限",
                "按输入与输出预算预留，0 表示不限",
                EditId::Budget,
                "Token",
            );
            self.push_number_row(
                ix,
                &mut y,
                iw,
                None,
                true,
                "基础保留天数",
                "从最近使用或更新时间起算，0 表示不按时间过期",
                EditId::Ttl,
                "天",
            );
            self.push_number_row(
                ix,
                &mut y,
                iw,
                None,
                true,
                "最多保留条数",
                "0 不限；超出时优先淘汰低重要性、长期未用的非固定项",
                EditId::Count,
                "条",
            );
            self.push_number_row(
                ix,
                &mut y,
                iw,
                None,
                true,
                "总 Token 容量",
                "0 不限；固定项可能超过此限制",
                EditId::Capacity,
                "Token",
            );
            self.push_number_row(
                ix,
                &mut y,
                iw,
                None,
                true,
                "历史记录保留",
                "修改历史、引用与总结日志及待处理队列的保留天数（至少 1 天）",
                EditId::History,
                "天",
            );

            let prompt_slot = RectF {
                x: ix,
                y: y + 38.0,
                w: iw,
                h: 82.0,
            };
            self.texts.push(TextSlot {
                rect: RectF { x: ix, y, w: iw, h: 124.0 },
                title: "总结提示词（Markdown）".into(),
                desc: "仅用于模型总结，请勿填写密码或密钥；按 Enter 换行".into(),
                edit_id: EditId::Prompt,
                slot: prompt_slot,
                placeholder: String::new(),
                multiline: true,
            });
            self.edit_slots.push((EditId::Prompt, prompt_slot, true));
            y += 130.0;

            let reset_r = RectF {
                x: ix + iw - 136.0,
                y,
                w: 136.0,
                h: 30.0,
            };
            self.extra_chips.push(ChipBtn {
                rect: reset_r,
                hit: Hit::ResetDefaults,
                label: "恢复推荐默认设置".into(),
                active: false,
                primary: false,
                danger: false,
                disabled: false,
            });
            self.hits.push((reset_r, Hit::ResetDefaults, true));
            y += 38.0;
        }
        y += 4.0;
        self.cards.push(CardBox {
            rect: RectF {
                x: x0,
                y: card3_top,
                w: cw,
                h: y - card3_top,
            },
            seed: 101,
        });

        let total_h = (y - start_y) + 6.0;
        self.max_scroll = (total_h - self.viewport.h).max(0.0);
    }

    fn build_library(&mut self, vm: &ViewModel<'_>) {
        let vp = self.viewport;
        if !vm.state.cfg.active() {
            let banner_r = RectF {
                x: vp.x,
                y: vp.y + 16.0,
                w: vp.w,
                h: 120.0,
            };
            let btn = ChipBtn {
                rect: RectF {
                    x: banner_r.x + 20.0,
                    y: banner_r.y + 72.0,
                    w: 148.0,
                    h: 32.0,
                },
                hit: Hit::GoToPrivacy,
                label: "前往隐私设置".into(),
                active: true,
                primary: false,
                danger: false,
                disabled: false,
            };
            self.hits.push((btn.rect, Hit::GoToPrivacy, false));
            self.paused_banner = Some(PausedBanner {
                rect: banner_r,
                message: if vm.state.cfg.private {
                    "当前处于无痕会话，已暂停读写记忆库。退出无痕并保存后即可查看和管理记忆。"
                } else {
                    "记忆功能当前已暂停。在「隐私与策略」中取消暂停并保存后即可恢复管理。"
                }
                .into(),
                action: btn,
            });
            return;
        }

        let top_y = vp.y;
        let new_w = 104.0;
        let search_slot = RectF {
            x: vp.x,
            y: top_y,
            w: (vp.w - new_w - 10.0).max(160.0),
            h: 30.0,
        };
        let new_btn = ChipBtn {
            rect: RectF {
                x: search_slot.x + search_slot.w + 10.0,
                y: top_y,
                w: new_w,
                h: 30.0,
            },
            hit: Hit::NewMemory,
            label: "+ 新增记忆".into(),
            active: vm.selected_memory_id.is_none(),
            primary: false,
            danger: false,
            disabled: false,
        };
        self.hits.push((search_slot, Hit::FocusEdit(EditId::Search), false));
        self.edit_slots.push((EditId::Search, search_slot, false));
        self.hits.push((new_btn.rect, Hit::NewMemory, false));

        let pending_count = vm.state.items.iter().filter(|x| x.pending).count();
        let mut filters = Vec::with_capacity(FILTER_LABELS.len());
        let mut fx = vp.x;
        let mut fy = top_y + 38.0;
        let fh = 24.0;
        for (i, &lbl) in FILTER_LABELS.iter().enumerate() {
            let display = if i == 1 && pending_count > 0 {
                format!("{lbl} ({pending_count})")
            } else {
                lbl.to_string()
            };
            let fw = (display.chars().count() as f64 * 12.0 + 20.0).clamp(48.0, 102.0);
            if fx + fw > vp.x + vp.w + 0.5 && fx > vp.x {
                fx = vp.x;
                fy += fh + 6.0;
            }
            let r = RectF { x: fx, y: fy, w: fw, h: fh };
            let hit = Hit::SetFilter(i);
            filters.push(ChipBtn {
                rect: r,
                hit,
                label: display,
                active: vm.filter == i,
                primary: false,
                danger: false,
                disabled: false,
            });
            self.hits.push((r, hit, false));
            fx += fw + 6.0;
        }

        let body_y = fy + fh + 10.0;
        let body_h = (vp.y + vp.h - body_y).max(200.0);
        let gap = 12.0;
        let left_w = ((vp.w - gap) * 0.44).clamp(240.0, 350.0);
        let right_w = (vp.w - gap - left_w).max(260.0);
        let list_rect = RectF {
            x: vp.x,
            y: body_y,
            w: left_w,
            h: body_h,
        };
        let detail_rect = RectF {
            x: vp.x + left_w + gap,
            y: body_y,
            w: right_w,
            h: body_h,
        };

        let list_vp = RectF {
            x: list_rect.x + 8.0,
            y: list_rect.y + 8.0,
            w: list_rect.w - 16.0,
            h: (list_rect.h - 16.0).max(60.0),
        };
        let row_h = 62.0;
        let row_gap = 6.0;
        let mut rows = Vec::with_capacity(vm.filtered_indices.len());
        let mut ly = list_vp.y - vm.list_scroll;
        for (pos, &item_idx) in vm.filtered_indices.iter().enumerate() {
            let item = &vm.state.items[item_idx];
            let r = RectF {
                x: list_vp.x,
                y: ly,
                w: list_vp.w,
                h: row_h,
            };
            let hit = Hit::SelectMemory(pos);
            if r.y + r.h > list_vp.y && r.y < list_vp.y + list_vp.h {
                let clipped = RectF {
                    x: r.x,
                    y: r.y.max(list_vp.y),
                    w: r.w,
                    h: (r.y + r.h).min(list_vp.y + list_vp.h) - r.y.max(list_vp.y),
                };
                if clipped.h > 1.0 {
                    self.hits.push((clipped, hit, false));
                }
            }
            rows.push(MemoryRowView {
                rect: r,
                hit,
                id: item.id,
                kind: item.kind,
                text: item.text.replace(['\r', '\n'], " "),
                project: item.project.clone(),
                pending: item.pending,
                pinned: item.pinned,
                selected: vm.selected_memory_id == Some(item.id),
            });
            ly += row_h + row_gap;
        }
        let total_list_h = if rows.is_empty() {
            0.0
        } else {
            rows.len() as f64 * (row_h + row_gap) - row_gap
        };
        let list_max_scroll = (total_list_h - list_vp.h).max(0.0);

        let dx = detail_rect.x + 14.0;
        let dw = detail_rect.w - 28.0;
        let mut dy = detail_rect.y + 12.0;

        let k_gap = 6.0;
        let kw = (dw - k_gap * 2.0) / 3.0;
        let kh = 24.0;
        let mut kind_chips = Vec::with_capacity(KINDS.len());
        for (i, &k) in KINDS.iter().enumerate() {
            let r = RectF {
                x: dx + (i % 3) as f64 * (kw + k_gap),
                y: dy + (i / 3) as f64 * (kh + 6.0),
                w: kw,
                h: kh,
            };
            let hit = Hit::SetEditorKind(i);
            kind_chips.push(ChipBtn {
                rect: r,
                hit,
                label: k.into(),
                active: vm.editor_kind == i,
                primary: false,
                danger: false,
                disabled: false,
            });
            self.hits.push((r, hit, false));
        }
        dy += 2.0 * kh + 14.0;

        let act_h = 30.0;
        let act_y = detail_rect.y + detail_rect.h - 12.0 - act_h;
        let io_w = 54.0;
        let del_w = 64.0;
        let export_btn = ChipBtn {
            rect: RectF {
                x: dx + dw - io_w,
                y: act_y,
                w: io_w,
                h: act_h,
            },
            hit: Hit::ExportMemory,
            label: "导出".into(),
            active: false,
            primary: false,
            danger: false,
            disabled: false,
        };
        let import_btn = ChipBtn {
            rect: RectF {
                x: export_btn.rect.x - 6.0 - io_w,
                y: act_y,
                w: io_w,
                h: act_h,
            },
            hit: Hit::ImportMemory,
            label: "导入".into(),
            active: false,
            primary: false,
            danger: false,
            disabled: false,
        };
        let delete_btn = ChipBtn {
            rect: RectF {
                x: import_btn.rect.x - 6.0 - del_w,
                y: act_y,
                w: del_w,
                h: act_h,
            },
            hit: Hit::DeleteMemory,
            label: "删除".into(),
            active: false,
            primary: false,
            danger: true,
            disabled: vm.selected_memory_id.is_none(),
        };
        let selected_item = vm
            .selected_memory_id
            .and_then(|id| vm.state.items.iter().find(|x| x.id == id));
        let save_btn = ChipBtn {
            rect: RectF {
                x: dx,
                y: act_y,
                w: (delete_btn.rect.x - 8.0 - dx).max(110.0),
                h: act_h,
            },
            hit: Hit::SaveMemory,
            label: match selected_item {
                Some(x) if x.pending => "确认并收录",
                Some(_) => "保存修改",
                None => "添加记忆",
            }
            .into(),
            active: true,
            primary: false,
            danger: false,
            disabled: false,
        };
        self.hits.push((save_btn.rect, Hit::SaveMemory, false));
        self.hits.push((delete_btn.rect, Hit::DeleteMemory, false));
        self.hits.push((import_btn.rect, Hit::ImportMemory, false));
        self.hits.push((export_btn.rect, Hit::ExportMemory, false));

        let meta_h = 34.0;
        let meta_y = act_y - meta_h - 6.0;

        let prop_h = 28.0;
        let prop_y = meta_y - prop_h - 8.0;
        let pin_w = 74.0;
        let imp_w = 48.0;
        let pinned_btn = ChipBtn {
            rect: RectF {
                x: dx + dw - pin_w,
                y: prop_y,
                w: pin_w,
                h: prop_h,
            },
            hit: Hit::ToggleEditorPinned,
            label: if vm.editor_pinned { "已固定" } else { "固定" }.into(),
            active: vm.editor_pinned,
            primary: false,
            danger: false,
            disabled: false,
        };
        self.hits.push((pinned_btn.rect, Hit::ToggleEditorPinned, false));

        let importance_slot = RectF {
            x: pinned_btn.rect.x - 8.0 - imp_w,
            y: prop_y,
            w: imp_w,
            h: prop_h,
        };
        let project_slot = RectF {
            x: dx + 34.0,
            y: prop_y,
            w: (importance_slot.x - 56.0 - (dx + 34.0)).max(76.0),
            h: prop_h,
        };
        self.edit_slots.push((EditId::ItemProject, project_slot, false));
        self.edit_slots.push((EditId::ItemImportance, importance_slot, false));

        let text_top = dy + 20.0;
        let text_h = (prop_y - 10.0 - text_top).max(58.0);
        let text_slot = RectF {
            x: dx,
            y: text_top,
            w: dw,
            h: text_h,
        };
        self.edit_slots.push((EditId::ItemText, text_slot, false));

        let (meta_line1, meta_line2) = if let Some(x) = selected_item {
            (
                format!(
                    "来源 {} · 置信度 {}% · 已引用 {} 次",
                    x.source, x.confidence, x.uses
                ),
                format!(
                    "创建 {} · 更新 {} · 最近使用 {}",
                    stamp(x.created),
                    stamp(x.updated),
                    stamp(x.used)
                ),
            )
        } else {
            (
                "新建记忆 · 语音纠错格式：误识别 => 正确写法".into(),
                "记忆增删改立即生效，不影响尚未保存的设置草稿".into(),
            )
        };

        let empty_note = if vm.search_query.trim().is_empty() && vm.filter == 0 {
            "还没有收录任何记忆，点右上角「+ 新增记忆」或继续对话自动提炼".into()
        } else {
            "当前筛选条件下没有匹配的记忆".into()
        };

        self.library = Some(LibraryPane {
            list_rect,
            detail_rect,
            list_viewport: list_vp,
            list_max_scroll,
            search_slot,
            new_btn,
            filters,
            rows,
            empty_note,
            text_slot,
            kind_chips,
            project_slot,
            importance_slot,
            pinned_btn,
            meta_line1,
            meta_line2,
            save_btn,
            delete_btn,
            import_btn,
            export_btn,
        });
    }

    fn build_records(&mut self, vm: &ViewModel<'_>) {
        let vp = self.viewport;
        if !vm.state.cfg.active() {
            let banner_r = RectF {
                x: vp.x,
                y: vp.y + 16.0,
                w: vp.w,
                h: 120.0,
            };
            let btn = ChipBtn {
                rect: RectF {
                    x: banner_r.x + 20.0,
                    y: banner_r.y + 72.0,
                    w: 148.0,
                    h: 32.0,
                },
                hit: Hit::GoToPrivacy,
                label: "前往隐私设置".into(),
                active: true,
                primary: false,
                danger: false,
                disabled: false,
            };
            self.hits.push((btn.rect, Hit::GoToPrivacy, false));
            self.paused_banner = Some(PausedBanner {
                rect: banner_r,
                message: "记忆处于暂停或无痕状态，无法查看或恢复历史记录。".into(),
                action: btn,
            });
            return;
        }

        let top_y = vp.y;
        let seg_w = 140.0;
        let mode_tabs = vec![
            ChipBtn {
                rect: RectF { x: vp.x, y: top_y, w: seg_w, h: 30.0 },
                hit: Hit::SetRecordMode(0),
                label: "总结与引用记录".into(),
                active: vm.record_mode == 0,
                primary: false,
                danger: false,
                disabled: false,
            },
            ChipBtn {
                rect: RectF { x: vp.x + seg_w + 8.0, y: top_y, w: seg_w, h: 30.0 },
                hit: Hit::SetRecordMode(1),
                label: "修改历史".into(),
                active: vm.record_mode == 1,
                primary: false,
                danger: false,
                disabled: false,
            },
        ];
        for b in &mode_tabs {
            self.hits.push((b.rect, b.hit, false));
        }

        let restore_w = 128.0;
        let restore_btn = ChipBtn {
            rect: RectF {
                x: vp.x + vp.w - restore_w,
                y: top_y,
                w: restore_w,
                h: 30.0,
            },
            hit: Hit::RestoreRecord,
            label: "恢复选中版本".into(),
            active: vm.record_mode == 1 && vm.selected_record.is_some(),
            primary: false,
            danger: false,
            disabled: vm.record_mode != 1 || vm.selected_record.is_none(),
        };
        self.hits.push((restore_btn.rect, Hit::RestoreRecord, false));

        let body_y = top_y + 42.0;
        let body_h = (vp.y + vp.h - body_y).max(180.0);
        let gap = 12.0;
        let left_w = ((vp.w - gap) * 0.54).clamp(280.0, 420.0);
        let right_w = (vp.w - gap - left_w).max(220.0);
        let list_rect = RectF {
            x: vp.x,
            y: body_y,
            w: left_w,
            h: body_h,
        };
        let detail_rect = RectF {
            x: vp.x + left_w + gap,
            y: body_y,
            w: right_w,
            h: body_h,
        };
        let list_vp = RectF {
            x: list_rect.x + 8.0,
            y: list_rect.y + 8.0,
            w: list_rect.w - 16.0,
            h: (list_rect.h - 16.0).max(60.0),
        };

        let row_h = 52.0;
        let row_gap = 6.0;
        let mut rows = Vec::new();
        let mut ly = list_vp.y - vm.list_scroll;
        if vm.record_mode == 0 {
            for (idx, (t, msg)) in vm.state.logs.iter().rev().enumerate() {
                let r = RectF { x: list_vp.x, y: ly, w: list_vp.w, h: row_h };
                let hit = Hit::SelectRecord(idx);
                if r.y + r.h > list_vp.y && r.y < list_vp.y + list_vp.h {
                    let clipped = RectF {
                        x: r.x,
                        y: r.y.max(list_vp.y),
                        w: r.w,
                        h: (r.y + r.h).min(list_vp.y + list_vp.h) - r.y.max(list_vp.y),
                    };
                    if clipped.h > 1.0 {
                        self.hits.push((clipped, hit, false));
                    }
                }
                rows.push(RecordRowView {
                    rect: r,
                    hit,
                    time: stamp(*t),
                    badge: "日志".into(),
                    summary: msg.clone(),
                    selected: vm.selected_record == Some(idx),
                });
                ly += row_h + row_gap;
            }
        } else {
            for (idx, (t, why, item)) in vm.state.history.iter().rev().enumerate() {
                let r = RectF { x: list_vp.x, y: ly, w: list_vp.w, h: row_h };
                let hit = Hit::SelectRecord(idx);
                if r.y + r.h > list_vp.y && r.y < list_vp.y + list_vp.h {
                    let clipped = RectF {
                        x: r.x,
                        y: r.y.max(list_vp.y),
                        w: r.w,
                        h: (r.y + r.h).min(list_vp.y + list_vp.h) - r.y.max(list_vp.y),
                    };
                    if clipped.h > 1.0 {
                        self.hits.push((clipped, hit, false));
                    }
                }
                rows.push(RecordRowView {
                    rect: r,
                    hit,
                    time: stamp(*t),
                    badge: why.clone(),
                    summary: format!("#{} {}", item.id, item.text.replace(['\r', '\n'], " ")),
                    selected: vm.selected_record == Some(idx),
                });
                ly += row_h + row_gap;
            }
        }

        let total_h = if rows.is_empty() {
            0.0
        } else {
            rows.len() as f64 * (row_h + row_gap) - row_gap
        };
        let list_max_scroll = (total_h - list_vp.h).max(0.0);

        let (detail_title, detail_body) = if let Some(idx) = vm.selected_record {
            if vm.record_mode == 0 {
                vm.state
                    .logs
                    .iter()
                    .rev()
                    .nth(idx)
                    .map(|(t, msg)| (format!("执行记录 · {}", stamp(*t)), msg.clone()))
                    .unwrap_or_else(|| ("详情".into(), String::new()))
            } else {
                vm.state
                    .history
                    .iter()
                    .rev()
                    .nth(idx)
                    .map(|(t, why, item)| {
                        let kind = KINDS.get(item.kind).copied().unwrap_or("记忆");
                        let proj = if item.project.is_empty() {
                            "全局"
                        } else {
                            item.project.as_str()
                        };
                        (
                            format!("{} · {} · #{}", stamp(*t), why, item.id),
                            format!(
                                "类别：{}\n项目：{}\n重要性：{}  ·  状态：{}\n\n{}",
                                kind,
                                proj,
                                item.importance,
                                if item.pinned { "已固定" } else { "普通" },
                                item.text
                            ),
                        )
                    })
                    .unwrap_or_else(|| ("历史版本详情".into(), String::new()))
            }
        } else {
            (
                "详情预览".into(),
                if vm.record_mode == 0 {
                    "点选左侧任意一条总结或引用记录，可在此查看完整内容。".into()
                } else {
                    "点选左侧任意一条修改历史，可查看旧版本全文并点击右上角「恢复选中版本」。".into()
                },
            )
        };

        let empty_note = if vm.record_mode == 0 {
            "暂无总结与引用记录".into()
        } else {
            "暂无修改历史记录".into()
        };

        self.records = Some(RecordsPane {
            mode_tabs,
            restore_btn,
            list_rect,
            list_viewport: list_vp,
            list_max_scroll,
            detail_rect,
            rows,
            detail_title,
            detail_body,
            empty_note,
        });
    }

    pub fn hit_test(&self, x: f64, y: f64) -> Option<Hit> {
        if let Some(ref ms) = self.model_selector {
            if ms.open {
                for (r, hit, ..) in &ms.options {
                    if contains(*r, x, y) {
                        return Some(*hit);
                    }
                }
            }
        }
        for (r, hit, in_vp) in self.hits.iter().rev() {
            if !*in_vp && contains(*r, x, y) {
                return Some(*hit);
            }
        }
        if contains(self.viewport, x, y) {
            for (r, hit, in_vp) in self.hits.iter().rev() {
                if *in_vp && contains(*r, x, y) {
                    return Some(*hit);
                }
            }
        }
        None
    }
}

pub(super) fn contains(r: RectF, x: f64, y: f64) -> bool {
    x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_five_pages_fit_footer_and_compact_window_cleanly() {
        let mut state = State::default();
        state.manage("记住请用中文回答");
        state.log("本地规则 · 完成 1 轮".into());
        let draft = serde_json::to_value(&state.cfg).unwrap();
        let filtered: Vec<usize> = (0..state.items.len()).collect();

        for (w, h) in [(780.0, 660.0), (680.0, 520.0)] {
            for page in Page::ALL {
                let vm = ViewModel {
                    page,
                    width: w,
                    height: h,
                    scroll: 0.0,
                    list_scroll: 0.0,
                    state: &state,
                    draft: &draft,
                    dirty: false,
                    model_menu_open: false,
                    smart_details_open: false,
                    advanced_privacy_open: false,
                    force_custom_schedule: false,
                    saved_custom_summary: None,
                    filter: 0,
                    search_query: "",
                    filtered_indices: &filtered,
                    selected_memory_id: state.items.first().map(|x| x.id),
                    editor_kind: 0,
                    editor_pinned: false,
                    record_mode: 0,
                    selected_record: Some(0),
                    compact_custom_override: false,
                };
                let layout = Layout::compute(&vm);
                assert!(layout.viewport.y + layout.viewport.h <= layout.footer.y);
                assert!(layout.save_btn.rect.x + layout.save_btn.rect.w <= w);
                assert!(layout.cancel_btn.rect.x + layout.cancel_btn.rect.w < layout.save_btn.rect.x);
                assert_eq!(
                    layout.hit_test(
                        layout.save_btn.rect.x + 10.0,
                        layout.save_btn.rect.y + 10.0
                    ),
                    Some(Hit::Save)
                );
                if let Some(ref lib) = layout.library {
                    assert!(lib.save_btn.rect.y + lib.save_btn.rect.h <= layout.viewport.y + layout.viewport.h);
                    assert!(lib.export_btn.rect.x + lib.export_btn.rect.w <= lib.detail_rect.x + lib.detail_rect.w);
                }
            }
        }
    }

    #[test]
    fn overview_and_default_privacy_fit_without_scrolling_at_standard_size() {
        let state = State::default();
        let draft = serde_json::to_value(&state.cfg).unwrap();
        for page in [Page::Overview, Page::Privacy] {
            let vm = ViewModel {
                page,
                width: 780.0,
                height: 660.0,
                scroll: 0.0,
                list_scroll: 0.0,
                state: &state,
                draft: &draft,
                dirty: false,
                model_menu_open: false,
                smart_details_open: false,
                advanced_privacy_open: false,
                force_custom_schedule: false,
                saved_custom_summary: None,
                filter: 0,
                search_query: "",
                filtered_indices: &[],
                selected_memory_id: None,
                editor_kind: 0,
                editor_pinned: false,
                record_mode: 0,
                selected_record: None,
                compact_custom_override: false,
            };
            let layout = Layout::compute(&vm);
            assert!(
                layout.max_scroll <= 1.0,
                "page {:?} should fit standard 780x660 without scroll, got max_scroll={}",
                page,
                layout.max_scroll
            );
        }
    }
}
