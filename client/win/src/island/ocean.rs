//! Zero-allocation ASCII/dot-matrix ocean backdrop for the Liquid Glass skin.
//!
//! Faithfully ports the 20-node articulated shark kinematics, multi-species Boids schooling,
//! wake diffusion field, seabed shadow, and character-rasterized skin (`:;t%SX8#@`, `%;tS:`,
//! `@8%`, `.',\``, `-`, `o`, `*`, `·`) tuned with airy translucent glass tinting so foreground
//! UI typography stays effortlessly legible across white, wallpaper, and dark desktops.
//!
//! All simulation and rasterization buffers live inside one fixed-capacity `Box<OceanBuffers>`
//! allocated once at construction time; every subsequent `configure`, `advance`, and `visit`
//! call performs strictly 0 Rust heap allocations.

use crate::canvas::Rgb;
use crate::island::tokens::glass;
use crate::island::RectF;
use std::f64::consts::{PI, TAU};

pub const SHARK_NODES: usize = 20;
const MAX_SHARKS: usize = 2;
const MAX_FISH: usize = 72;
const MAX_EVENTS: usize = 32;
const MAX_COLS: usize = 96;
const MAX_ROWS: usize = 96;
const MAX_CELLS: usize = MAX_COLS * MAX_ROWS;
const MAX_BUCKETS: usize = 512;

const FISH_SEPARATION_K: f64 = 420.0;
const FISH_ALIGN_K: f64 = 1.4;
const FISH_COHESION_K: f64 = 1.0;
const FISH_FLEE_K: f64 = 1100.0;
const BLIND_COS: f64 = -0.6;

const K1: f64 = 1.0 / 260.0;
const K2: f64 = 1.0 / 310.0;
const K3: f64 = 1.0 / 190.0;
const CURRENT_SCALE: f64 = 3400.0;

const SKIN_RAMP: &[u8] = b":;t%SX8#@";
const FIN_GLYPHS: &[u8] = b"%;tS:";
const RIDGE_GLYPHS: &[u8] = b"@8%";
const MARK_GLYPHS: &[u8] = b"#%@";
const EDGE_HEAVY: &[u8] = b":;";
const EDGE_LIGHT: &[u8] = b".',`";

const FLAG_BODY: u8 = 1;
const FLAG_EDGE: u8 = 2;
const FLAG_FIN: u8 = 3;
const FLAG_RIDGE: u8 = 4;
const FLAG_EYE: u8 = 5;
const FLAG_MARK: u8 = 6;

const FISH_ALPHAS: [f64; 5] = [0.34, 0.48, 0.64, 0.80, 0.96];
const SUBSAMPLES: [(f64, f64); 4] = [(0.25, 0.30), (0.75, 0.30), (0.25, 0.72), (0.75, 0.72)];

/// Subtle refractive glint palette used on occasional shark skin cells.
const GLASS_ACCENTS: [Rgb; 5] = [
    (112, 232, 255),
    (128, 214, 255),
    (110, 238, 198),
    (186, 224, 255),
    (255, 210, 132),
];

#[derive(Clone, Copy)]
struct Species {
    cruise: f64,
    max_speed: f64,
    min_speed: f64,
    weight: u32,
    school_min: usize,
    school_max: usize,
    spacing: (f64, f64),
    align: f64,
    cohesion: f64,
    jitter: f64,
    mill: f64,
    vertical_drag: f64,
}

const SPECIES: [Species; 5] = [
    // sardine
    Species {
        cruise: 34.0,
        max_speed: 62.0,
        min_speed: 17.0,
        weight: 3,
        school_min: 10,
        school_max: 16,
        spacing: (1.8, 1.1),
        align: 1.6,
        cohesion: 1.6,
        jitter: 36.0,
        mill: 68.0,
        vertical_drag: 0.5,
    },
    // anchovy
    Species {
        cruise: 44.0,
        max_speed: 74.0,
        min_speed: 20.0,
        weight: 3,
        school_min: 12,
        school_max: 18,
        spacing: (1.5, 1.0),
        align: 3.2,
        cohesion: 0.45,
        jitter: 28.0,
        mill: 0.0,
        vertical_drag: 1.4,
    },
    // silverside
    Species {
        cruise: 38.0,
        max_speed: 66.0,
        min_speed: 18.0,
        weight: 3,
        school_min: 8,
        school_max: 14,
        spacing: (2.0, 1.1),
        align: 2.4,
        cohesion: 1.1,
        jitter: 32.0,
        mill: 0.0,
        vertical_drag: 1.6,
    },
    // mackerel
    Species {
        cruise: 30.0,
        max_speed: 58.0,
        min_speed: 15.0,
        weight: 2,
        school_min: 5,
        school_max: 8,
        spacing: (2.5, 1.3),
        align: 2.0,
        cohesion: 0.9,
        jitter: 24.0,
        mill: 0.0,
        vertical_drag: 2.0,
    },
    // goby
    Species {
        cruise: 24.0,
        max_speed: 52.0,
        min_speed: 10.0,
        weight: 1,
        school_min: 6,
        school_max: 10,
        spacing: (1.4, 1.1),
        align: 0.35,
        cohesion: 1.4,
        jitter: 96.0,
        mill: 0.0,
        vertical_drag: 0.3,
    },
];

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum SharkKind {
    Classic = 0,
    Hammerhead = 1,
    Mako = 2,
    Tiger = 3,
}

impl SharkKind {
    fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Hammerhead,
            2 => Self::Mako,
            3 => Self::Tiger,
            _ => Self::Classic,
        }
    }

    fn half_width(self, s: f64) -> f64 {
        match self {
            Self::Classic => classic_half_width(s),
            Self::Hammerhead => {
                if s < 0.06 {
                    0.045
                } else if s < 0.30 {
                    0.045 + 0.061 * smoothstep(0.06, 0.30, s)
                } else {
                    classic_half_width(s) * 0.92
                }
            }
            Self::Mako => {
                if s < 0.17 {
                    0.088 * ((s / 0.17) * PI * 0.5).sin().powf(1.5)
                } else if s < 0.32 {
                    0.088 + 0.012 * smoothstep(0.17, 0.32, s)
                } else if s < 0.86 {
                    0.014 + 0.086 * (1.0 - (s - 0.32) / 0.54).max(0.0).powf(1.45)
                } else {
                    let k = (s - 0.86) / 0.14;
                    0.014 * (1.0 - k) + 0.01 * (k * PI).sin()
                }
            }
            Self::Tiger => {
                if s < 0.13 {
                    0.10 * ((s / 0.13) * PI * 0.5).sin().powf(0.45)
                } else if s < 0.30 {
                    0.10 + 0.014 * smoothstep(0.13, 0.30, s)
                } else if s < 0.84 {
                    0.019 + 0.095 * (1.0 - (s - 0.30) / 0.54).max(0.0).powf(1.2)
                } else {
                    let k = (s - 0.84) / 0.16;
                    0.019 * (1.0 - k) + 0.012 * (k * PI).sin()
                }
            }
        }
    }

    /// `(span, sweep, depth, notch)` for hammerhead cephalofoil.
    fn head(self) -> Option<(f64, f64, f64, f64)> {
        match self {
            Self::Hammerhead => Some((0.17, 0.035, 0.09, 0.0)),
            _ => None,
        }
    }

    fn pectoral(self) -> [f64; 4] {
        match self {
            Self::Classic => [0.15, 0.43, 0.55, 0.26],
            Self::Hammerhead => [0.17, 0.40, 0.50, 0.22],
            Self::Mako => [0.18, 0.40, 0.50, 0.21],
            Self::Tiger => [0.15, 0.42, 0.53, 0.25],
        }
    }

    fn pelvic(self) -> [f64; 4] {
        match self {
            Self::Classic => [0.57, 0.65, 0.69, 0.085],
            Self::Hammerhead => [0.56, 0.63, 0.67, 0.075],
            Self::Mako => [0.58, 0.64, 0.68, 0.06],
            Self::Tiger => [0.57, 0.65, 0.69, 0.085],
        }
    }

    fn caudal(self) -> f64 {
        match self {
            Self::Classic => 0.085,
            Self::Hammerhead => 0.11,
            Self::Mako => 0.13,
            Self::Tiger => 0.095,
        }
    }

    fn dorsal(self) -> (f64, f64) {
        match self {
            Self::Classic => (0.33, 0.47),
            Self::Hammerhead => (0.28, 0.44),
            Self::Mako => (0.34, 0.45),
            Self::Tiger => (0.33, 0.46),
        }
    }

    fn second_dorsal(self) -> (f64, f64) {
        match self {
            Self::Classic => (0.71, 0.76),
            Self::Hammerhead => (0.70, 0.74),
            Self::Mako => (0.76, 0.79),
            Self::Tiger => (0.71, 0.75),
        }
    }

    fn eye(self) -> Option<(f64, f64)> {
        match self {
            Self::Classic => Some((0.10, 0.14)),
            Self::Hammerhead => None,
            Self::Mako => Some((0.11, 0.15)),
            Self::Tiger => Some((0.08, 0.12)),
        }
    }

    fn gills(self) -> (f64, f64) {
        match self {
            Self::Classic => (0.19, 0.29),
            Self::Hammerhead => (0.16, 0.26),
            Self::Mako => (0.20, 0.30),
            Self::Tiger => (0.19, 0.28),
        }
    }

    fn tint(self) -> [f64; 3] {
        match self {
            Self::Classic => [0.84, 0.96, 1.08],
            Self::Hammerhead => [0.86, 0.98, 1.02],
            Self::Mako => [0.78, 0.93, 1.15],
            Self::Tiger => [0.94, 0.96, 0.94],
        }
    }
}

#[derive(Clone, Copy)]
struct Fish {
    x: f64,
    y: f64,
    vx: f64,
    vy: f64,
    species: u8,
    alarm: f64,
    alive: bool,
    respawn_at: f64,
    phase: f64,
    turn: f64,
    depth: f64,
    mill_dir: f64,
}

impl Default for Fish {
    fn default() -> Self {
        Self {
            x: 0.0,
            y: 0.0,
            vx: 20.0,
            vy: 0.0,
            species: 0,
            alarm: 0.0,
            alive: false,
            respawn_at: 0.0,
            phase: 0.0,
            turn: 0.0,
            depth: 0.8,
            mill_dir: 1.0,
        }
    }
}

#[derive(Clone, Copy)]
struct Shark {
    id: u32,
    kind: SharkKind,
    length: f64,
    nodes_x: [f64; SHARK_NODES],
    nodes_y: [f64; SHARK_NODES],
    heading: f64,
    speed: f64,
    phase: f64,
    turn: f64,
    hunger: f64,
    wander: f64,
    orbit_dir: f64,
    orbit_radius: f64,
    target: Option<usize>,
    retarget_at: f64,
    depth: f64,
}

impl Default for Shark {
    fn default() -> Self {
        Self {
            id: 1,
            kind: SharkKind::Classic,
            length: 120.0,
            nodes_x: [0.0; SHARK_NODES],
            nodes_y: [0.0; SHARK_NODES],
            heading: 0.0,
            speed: 30.0,
            phase: 0.0,
            turn: 0.0,
            hunger: 0.4,
            wander: 0.0,
            orbit_dir: 1.0,
            orbit_radius: 80.0,
            target: None,
            retarget_at: 0.0,
            depth: 1.0,
        }
    }
}

#[derive(Clone, Copy, Default)]
struct SimEvent {
    eat: bool,
    x: f64,
    y: f64,
}

#[derive(Clone, Copy, Default)]
struct SampleHit {
    flag: u8,
    shade: f64,
    s: f64,
    v: f64,
}

/// All fixed-capacity simulation & raster buffers, boxed once at creation.
struct OceanBuffers {
    fish: [Fish; MAX_FISH],
    sharks: [Shark; MAX_SHARKS],
    events: [SimEvent; MAX_EVENTS],
    bucket_head: [i32; MAX_BUCKETS],
    bucket_count: [u16; MAX_BUCKETS],
    bucket_next: [i32; MAX_FISH],
    dot_kind: [u8; MAX_CELLS],
    dot_phase: [f32; MAX_CELLS],
    dot_freq: [f32; MAX_CELLS],
    energy: [f32; MAX_CELLS],
    energy_tmp: [f32; MAX_CELLS],
    heat: [f32; MAX_CELLS],
    shark_flag: [u8; MAX_CELLS],
    shark_shade: [f32; MAX_CELLS],
    shark_key: [u32; MAX_CELLS],
    shark_depth: [f32; MAX_CELLS],
    shark_kind: [u8; MAX_CELLS],
    shark_shadow: [u8; MAX_CELLS],
    fish_bucket: [u8; MAX_CELLS],
    fish_stamp: [u32; MAX_CELLS],
    spine_x: [f64; SHARK_NODES],
    spine_y: [f64; SHARK_NODES],
    arc: [f64; SHARK_NODES],
    seg_ax: [f64; SHARK_NODES - 1],
    seg_ay: [f64; SHARK_NODES - 1],
    seg_sx: [f64; SHARK_NODES - 1],
    seg_sy: [f64; SHARK_NODES - 1],
    seg_len2: [f64; SHARK_NODES - 1],
    seg_len: [f64; SHARK_NODES - 1],
    seg_min_x: [f64; SHARK_NODES - 1],
    seg_max_x: [f64; SHARK_NODES - 1],
    seg_min_y: [f64; SHARK_NODES - 1],
    seg_max_y: [f64; SHARK_NODES - 1],
    group_bounds: [[f64; 4]; 5],
}

impl OceanBuffers {
    fn boxed() -> Box<Self> {
        Box::new(Self {
            fish: [Fish::default(); MAX_FISH],
            sharks: [Shark::default(); MAX_SHARKS],
            events: [SimEvent::default(); MAX_EVENTS],
            bucket_head: [-1; MAX_BUCKETS],
            bucket_count: [0; MAX_BUCKETS],
            bucket_next: [-1; MAX_FISH],
            dot_kind: [0; MAX_CELLS],
            dot_phase: [0.0; MAX_CELLS],
            dot_freq: [0.6; MAX_CELLS],
            energy: [0.0; MAX_CELLS],
            energy_tmp: [0.0; MAX_CELLS],
            heat: [0.0; MAX_CELLS],
            shark_flag: [0; MAX_CELLS],
            shark_shade: [0.0; MAX_CELLS],
            shark_key: [0; MAX_CELLS],
            shark_depth: [1.0; MAX_CELLS],
            shark_kind: [0; MAX_CELLS],
            shark_shadow: [0; MAX_CELLS],
            fish_bucket: [0; MAX_CELLS],
            fish_stamp: [0; MAX_CELLS],
            spine_x: [0.0; SHARK_NODES],
            spine_y: [0.0; SHARK_NODES],
            arc: [0.0; SHARK_NODES],
            seg_ax: [0.0; SHARK_NODES - 1],
            seg_ay: [0.0; SHARK_NODES - 1],
            seg_sx: [0.0; SHARK_NODES - 1],
            seg_sy: [0.0; SHARK_NODES - 1],
            seg_len2: [1.0; SHARK_NODES - 1],
            seg_len: [1.0; SHARK_NODES - 1],
            seg_min_x: [0.0; SHARK_NODES - 1],
            seg_max_x: [0.0; SHARK_NODES - 1],
            seg_min_y: [0.0; SHARK_NODES - 1],
            seg_max_y: [0.0; SHARK_NODES - 1],
            group_bounds: [[0.0; 4]; 5],
        })
    }
}

/// Visual profile matched to the current capsule/panel size class.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SizeClass {
    None,
    Pill,
    Card,
    Panel,
}

#[derive(Clone, Copy)]
pub enum OceanDraw {
    Rect { rect: RectF, rgb: Rgb, alpha: f64 },
    Glyph { ch: char, rect: RectF, rgb: Rgb, alpha: f64 },
}

/// Self-contained zero-allocation ASCII ocean simulation and rasterizer.
pub struct OceanEngine {
    buf: Box<OceanBuffers>,
    rng: u64,
    width: f64,
    height: f64,
    cw: f64,
    ch: f64,
    cols: usize,
    rows: usize,
    class: SizeClass,
    shark_count: usize,
    fish_count: usize,
    event_count: usize,
    time: f64,
    last_phase: Option<f64>,
    last_spawn: f64,
    perception: f64,
    sep_x: [f64; 5],
    sep_y: [f64; 5],
    foreign_sep: f64,
    bucket_cols: usize,
    bucket_rows: usize,
    frame_id: u32,
    arc_total: f64,
    nearest_seg: usize,
    fin_tip_left: f64,
    fin_tip_right: f64,
}

impl OceanEngine {
    pub fn new(seed: u64) -> Self {
        Self {
            buf: OceanBuffers::boxed(),
            rng: seed.max(0x9E37_79B9_7F4A_7C15),
            width: 0.0,
            height: 0.0,
            cw: 6.5,
            ch: 9.5,
            cols: 0,
            rows: 0,
            class: SizeClass::None,
            shark_count: 0,
            fish_count: 0,
            event_count: 0,
            time: 0.0,
            last_phase: None,
            last_spawn: 0.0,
            perception: 46.0,
            sep_x: [12.0; 5],
            sep_y: [10.0; 5],
            foreign_sep: 20.0,
            bucket_cols: 1,
            bucket_rows: 1,
            frame_id: 0,
            arc_total: 1.0,
            nearest_seg: 0,
            fin_tip_left: 0.0,
            fin_tip_right: 0.0,
        }
    }

    pub fn cell_size(&self) -> (f64, f64) {
        (self.cw, self.ch)
    }

    #[inline]
    fn next_f64(&mut self) -> f64 {
        // SplitMix64 deterministic PRNG (zero allocations, fast, high quality)
        self.rng = self.rng.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.rng;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^= z >> 31;
        (z >> 11) as f64 * (1.0 / ((1u64 << 53) as f64))
    }

    #[inline]
    fn rand(&mut self, lo: f64, hi: f64) -> f64 {
        lo + self.next_f64() * (hi - lo)
    }

    #[inline]
    fn rand_usize(&mut self, lo: usize, hi: usize) -> usize {
        if hi <= lo {
            return lo;
        }
        lo + ((self.next_f64() * ((hi - lo + 1) as f64)) as usize).min(hi - lo)
    }

    fn pick_species(&mut self) -> usize {
        let total: u32 = SPECIES.iter().map(|s| s.weight).sum();
        let mut r = self.next_f64() * total as f64;
        for (i, sp) in SPECIES.iter().enumerate() {
            r -= sp.weight as f64;
            if r <= 0.0 {
                return i;
            }
        }
        0
    }

    /// Configures the simulation for a capsule/panel of logical dimensions `(w, h)` and advances it
    /// to `phase` (`reduced_motion = true` freezes kinematics at the initial scenic frame).
    pub fn prepare(&mut self, w: f64, h: f64, phase: f64, reduced_motion: bool) -> bool {
        if w < 64.0 || h < 22.0 {
            self.class = SizeClass::None;
            return false;
        }
        let next_class = if h >= 190.0 {
            SizeClass::Panel
        } else if h >= 72.0 {
            SizeClass::Card
        } else {
            SizeClass::Pill
        };

        let major_change = next_class != self.class
            || (self.width - w).abs() > 36.0
            || (self.height - h).abs() > 36.0;

        if major_change {
            self.configure(w, h, next_class);
            self.last_phase = Some(phase);
            return true;
        }

        // Smooth minor resize during spring transitions without reseeding.
        self.width = w;
        self.height = h;
        self.cols = ((w / self.cw).ceil() as usize).clamp(1, MAX_COLS);
        self.rows = ((h / self.ch).ceil() as usize).clamp(1, MAX_ROWS);

        let dt = match self.last_phase {
            Some(prev) if !reduced_motion => {
                let mut d = phase - prev;
                if d < -1.0 {
                    // Wrapped around TAU * 64.0
                    d += TAU * 64.0;
                }
                if d.is_finite() && d > 0.0005 {
                    d.clamp(0.0, 0.065)
                } else {
                    0.0
                }
            }
            _ => 0.0,
        };
        self.last_phase = Some(phase);

        if dt > 0.0 {
            self.step(dt);
        }
        self.rasterize_frame();
        true
    }

    /// Steps directly by `dt` seconds (used by secondary surfaces such as the chat log panel).
    pub fn prepare_dt(&mut self, w: f64, h: f64, dt: f64) -> bool {
        if w < 64.0 || h < 22.0 {
            self.class = SizeClass::None;
            return false;
        }
        let next_class = if h >= 190.0 {
            SizeClass::Panel
        } else if h >= 72.0 {
            SizeClass::Card
        } else {
            SizeClass::Pill
        };
        if next_class != self.class
            || (self.width - w).abs() > 36.0
            || (self.height - h).abs() > 36.0
        {
            self.configure(w, h, next_class);
            return true;
        }
        self.width = w;
        self.height = h;
        self.cols = ((w / self.cw).ceil() as usize).clamp(1, MAX_COLS);
        self.rows = ((h / self.ch).ceil() as usize).clamp(1, MAX_ROWS);
        if dt > 0.0005 {
            self.step(dt.clamp(0.0, 0.065));
        }
        self.rasterize_frame();
        true
    }

    fn configure(&mut self, w: f64, h: f64, class: SizeClass) {
        self.class = class;
        self.width = w;
        self.height = h;
        let (cw, ch, sharks, fish) = match class {
            SizeClass::Panel => (6.6, 9.6, 2usize, 68usize),
            SizeClass::Card => (5.6, 8.2, 1usize, 34usize),
            SizeClass::Pill => (5.2, 7.2, 0usize, 22usize),
            SizeClass::None => (6.6, 9.6, 0usize, 0usize),
        };
        self.cw = cw;
        self.ch = ch;
        self.cols = ((w / cw).ceil() as usize).clamp(1, MAX_COLS);
        self.rows = ((h / ch).ceil() as usize).clamp(1, MAX_ROWS);
        self.shark_count = sharks.min(MAX_SHARKS);
        self.fish_count = fish.min(MAX_FISH);
        self.event_count = 0;
        self.time = 0.0;
        self.last_spawn = 0.0;
        // Reset deterministic seed per size class so contact sheets & first open have a composed silhouette.
        self.rng = match class {
            SizeClass::Panel => 0x51A4_2B90_7C3E_1D45,
            SizeClass::Card => 0x7D91_4A20_B3C8_2E19,
            SizeClass::Pill => 0x3F82_C601_91A4_6B73,
            SizeClass::None => 0x1,
        };
        for i in 0..5 {
            self.sep_x[i] = SPECIES[i].spacing.0 * cw;
            self.sep_y[i] = SPECIES[i].spacing.1 * ch;
        }
        self.perception = (ch * 3.0).max(cw * 5.2);
        self.foreign_sep = cw * 3.0;

        let n = self.cols * self.rows;
        for i in 0..n {
            let col = (i % self.cols) as i32;
            let row = (i / self.cols) as i32;
            let r = hash3(col, row, 11);
            // Sparse ocean floor / caustic micro-dots (~22% of cells) keep the glass airy.
            self.buf.dot_kind[i] = if r < 0.14 {
                4 // pale cyan-ice
            } else if r < 0.21 {
                1 // cool blue
            } else {
                0
            };
            self.buf.dot_phase[i] = (hash3(col, row, 23) * TAU) as f32;
            self.buf.dot_freq[i] = (0.35 + hash3(col, row, 37) * 1.05) as f32;
            self.buf.energy[i] = 0.0;
            self.buf.energy_tmp[i] = 0.0;
            self.buf.heat[i] = 0.0;
            self.buf.shark_flag[i] = 0;
            self.buf.shark_shadow[i] = 0;
            self.buf.fish_stamp[i] = 0;
        }

        self.seed_entities();

        // Warm-up ~4.2s of real simulation so sharks have natural S-curves, schools are in motion,
        // and trailing cyan wake ripples are already visible on the very first frame.
        let warm_steps = match class {
            SizeClass::Panel => 84,
            SizeClass::Card => 64,
            SizeClass::Pill => 48,
            SizeClass::None => 0,
        };
        for _ in 0..warm_steps {
            self.step(0.05);
        }
        self.rasterize_frame();
    }

    fn seed_entities(&mut self) {
        let w = self.width;
        let h = self.height;
        let min_side = w.min(h);
        let base_len = match self.class {
            SizeClass::Panel => (min_side * 0.44).clamp(145.0, 210.0),
            SizeClass::Card => (h * 1.08).clamp(86.0, 145.0),
            SizeClass::Pill => (h * 1.95).clamp(62.0, 82.0),
            SizeClass::None => 100.0,
        };

        // Place sharks with balanced initial orbits so they cruise cleanly across the translucent lower-middle glass.
        let specs: [(SharkKind, f64, f64, f64, f64); MAX_SHARKS] = match self.class {
            SizeClass::Panel => [
                (SharkKind::Classic, 1.0, 0.30, 0.72, -0.18),
                (SharkKind::Hammerhead, 0.68, 0.74, 0.38, 2.90),
            ],
            SizeClass::Card => [
                (SharkKind::Classic, 1.0, 0.28, 0.64, -0.12),
                (SharkKind::Mako, 0.74, 0.78, 0.44, 3.0),
            ],
            SizeClass::Pill => [
                (SharkKind::Mako, 1.0, 0.32, 0.54, 0.04),
                (SharkKind::Classic, 0.7, 0.7, 0.5, PI),
            ],
            SizeClass::None => [
                (SharkKind::Classic, 1.0, 0.5, 0.5, 0.0),
                (SharkKind::Mako, 0.7, 0.5, 0.5, PI),
            ],
        };

        for i in 0..self.shark_count {
            let (kind, scale_sz, fx, fy, heading) = specs[i];
            let length = base_len * scale_sz;
            let sx = w * fx;
            let sy = h * fy;
            let seg = length / (SHARK_NODES - 1) as f64;
            let mut nx = [0.0; SHARK_NODES];
            let mut ny = [0.0; SHARK_NODES];
            for n in 0..SHARK_NODES {
                nx[n] = sx - heading.cos() * seg * n as f64;
                ny[n] = sy - heading.sin() * seg * n as f64;
            }
            let phase = self.rand(0.0, TAU);
            let hunger = self.rand(0.30, 0.65);
            let orbit_radius = min_side * self.rand(0.28, 0.38);
            self.buf.sharks[i] = Shark {
                id: (i + 1) as u32,
                kind,
                length,
                nodes_x: nx,
                nodes_y: ny,
                heading,
                speed: 28.0,
                phase,
                turn: 0.0,
                hunger,
                wander: 0.0,
                orbit_dir: if i % 2 == 0 { 1.0 } else { -1.0 },
                orbit_radius,
                target: None,
                retarget_at: 0.0,
                depth: scale_sz,
            };
        }

        // Seed multi-species schools of fish.
        let mut placed = 0usize;
        while placed < self.fish_count {
            let sp_idx = self.pick_species();
            let sp = SPECIES[sp_idx];
            let group = self
                .rand_usize(sp.school_min, sp.school_max)
                .min(self.fish_count - placed);
            let mill_dir = if self.next_f64() < 0.5 { 1.0 } else { -1.0 };
            let cx = self.rand(w * 0.10, w * 0.90);
            let cy = self.rand(h * 0.16, h * 0.88);
            let dir = (if self.next_f64() < 0.5 { 0.0 } else { PI }) + self.rand(-0.45, 0.45);
            let spread_x = self.sep_x[sp_idx] * (group as f64).sqrt();
            let spread_y = self.sep_y[sp_idx] * (group as f64).sqrt() * 0.6;
            for _ in 0..group {
                let x = (cx + self.rand(-1.0, 1.0) * spread_x).clamp(6.0, (w - 6.0).max(6.0));
                let y = (cy + self.rand(-1.0, 1.0) * spread_y).clamp(6.0, (h - 6.0).max(6.0));
                let phase = self.rand(0.0, TAU);
                let depth = self.rand(0.55, 1.0);
                self.buf.fish[placed] = Fish {
                    x,
                    y,
                    vx: dir.cos() * sp.cruise,
                    vy: dir.sin() * sp.cruise,
                    species: sp_idx as u8,
                    alarm: 0.0,
                    alive: true,
                    respawn_at: 0.0,
                    phase,
                    turn: 0.0,
                    depth,
                    mill_dir,
                };
                placed += 1;
            }
        }
        for i in self.fish_count..MAX_FISH {
            self.buf.fish[i].alive = false;
        }
    }

    fn step(&mut self, dt: f64) {
        self.time += dt;
        self.rebuild_hash();
        self.step_fish(dt);
        self.step_sharks(dt);
        self.respawn_fish();
        self.consume_events();
        self.deposit_wake(dt);
        self.diffuse(dt);
    }

    #[inline]
    fn bucket_of(&self, x: f64, y: f64) -> usize {
        let c = ((x / self.perception).floor() as isize + 2)
            .clamp(0, (self.bucket_cols - 1) as isize) as usize;
        let r = ((y / self.perception).floor() as isize + 2)
            .clamp(0, (self.bucket_rows - 1) as isize) as usize;
        (r * self.bucket_cols + c).min(MAX_BUCKETS - 1)
    }

    fn rebuild_hash(&mut self) {
        let mut cols = (self.width / self.perception).ceil() as usize + 4;
        let mut rows = (self.height / self.perception).ceil() as usize + 4;
        cols = cols.clamp(1, 24);
        rows = rows.clamp(1, (MAX_BUCKETS / cols).max(1));
        self.bucket_cols = cols;
        self.bucket_rows = rows;
        let n = (cols * rows).min(MAX_BUCKETS);
        self.buf.bucket_head[..n].fill(-1);
        self.buf.bucket_count[..n].fill(0);
        for i in 0..self.fish_count {
            let f = self.buf.fish[i];
            if !f.alive {
                continue;
            }
            let b = self.bucket_of(f.x, f.y);
            self.buf.bucket_next[i] = self.buf.bucket_head[b];
            self.buf.bucket_head[b] = i as i32;
            self.buf.bucket_count[b] = self.buf.bucket_count[b].saturating_add(1);
        }
    }

    fn step_fish(&mut self, dt: f64) {
        let w = self.width;
        let h = self.height;
        let r_perc = self.perception;
        let r2 = r_perc * r_perc;
        let foreign_sep = self.foreign_sep;
        let cols = self.bucket_cols;
        let rows = self.bucket_rows;
        let calm_decay = (-dt * 0.7).exp();
        let contagion = (dt * 6.0).min(1.0);
        let time = self.time;

        // Precompute predator heading vectors and fear radii on stack.
        let mut pred_hx = [0.0; MAX_SHARKS];
        let mut pred_hy = [0.0; MAX_SHARKS];
        let mut pred_r = [0.0; MAX_SHARKS];
        for k in 0..self.shark_count {
            let sh = self.buf.sharks[k];
            pred_hx[k] = sh.heading.cos();
            pred_hy[k] = sh.heading.sin();
            pred_r[k] = sh.length * 0.56 + 42.0;
        }

        let fish_count = self.fish_count;
        for i in 0..fish_count {
            let f = self.buf.fish[i];
            if !f.alive {
                continue;
            }
            let sp_idx = f.species as usize;
            let sp = SPECIES[sp_idx];
            let spread = 1.0 + 1.8 * f.alarm;
            let sep_x = self.sep_x[sp_idx] * spread;
            let sep_y = self.sep_y[sp_idx] * spread;
            let speed = f.vx.hypot(f.vy).max(1.0);
            let hx = f.vx / speed;
            let hy = f.vy / speed;

            let mut ax = 0.0;
            let mut ay = 0.0;
            let mut sx = 0.0;
            let mut sy = 0.0;
            let mut avx = 0.0;
            let mut avy = 0.0;
            let mut cx = 0.0;
            let mut cy = 0.0;
            let mut n = 0usize;
            let mut neighbour_alarm = 0.0f64;

            let bc = ((f.x / r_perc).floor() as isize + 2).clamp(0, (cols - 1) as isize) as usize;
            let br = ((f.y / r_perc).floor() as isize + 2).clamp(0, (rows - 1) as isize) as usize;
            let r0 = br.saturating_sub(1);
            let r1 = (br + 1).min(rows - 1);
            let c0 = bc.saturating_sub(1);
            let c1 = (bc + 1).min(cols - 1);

            for rr in r0..=r1 {
                for cc in c0..=c1 {
                    let mut j = self.buf.bucket_head[rr * cols + cc];
                    while j >= 0 {
                        let ju = j as usize;
                        if ju != i {
                            let o = self.buf.fish[ju];
                            let dx = o.x - f.x;
                            let dy = o.y - f.y;
                            let d2 = dx * dx + dy * dy;
                            if d2 < r2 && d2 > 1e-6 {
                                let d = d2.sqrt();
                                if (dx * hx + dy * hy) / d > BLIND_COS {
                                    let qx = dx / sep_x;
                                    let qy = dy / sep_y;
                                    let q2 = qx * qx + qy * qy;
                                    if q2 < 1.0 {
                                        let q = q2.sqrt().max(1e-3);
                                        let k = (1.0 - q) / q;
                                        sx -= qx * k;
                                        sy -= qy * k;
                                    }
                                    if o.species == f.species {
                                        avx += o.vx;
                                        avy += o.vy;
                                        cx += dx;
                                        cy += dy;
                                        n += 1;
                                    } else if d < foreign_sep {
                                        let k = (1.0 - d / foreign_sep) / d * 0.6;
                                        sx -= dx * k;
                                        sy -= dy * k;
                                    }
                                    if o.alarm > neighbour_alarm {
                                        neighbour_alarm = o.alarm;
                                    }
                                }
                            }
                        }
                        j = self.buf.bucket_next[ju];
                    }
                }
            }

            ax += sx * FISH_SEPARATION_K;
            ay += sy * FISH_SEPARATION_K;
            if n > 0 {
                let nf = n as f64;
                let align_k = FISH_ALIGN_K * sp.align;
                let cohesion_k = FISH_COHESION_K * sp.cohesion * (1.0 - 0.8 * f.alarm);
                ax += (avx / nf - f.vx) * align_k + (cx / nf) * cohesion_k;
                ay += (avy / nf - f.vy) * align_k + (cy / nf) * cohesion_k;
                if sp.mill > 0.0 {
                    let cl = cx.hypot(cy).max(1.0);
                    ax += -cy / cl * f.mill_dir * sp.mill * (1.0 - f.alarm);
                    ay += cx / cl * f.mill_dir * sp.mill * (1.0 - f.alarm);
                }
            }

            let mut fear = 0.0f64;
            for k in 0..self.shark_count {
                let sh = &self.buf.sharks[k];
                let fear_r = pred_r[k];
                let mut best = f64::INFINITY;
                let mut bx = 0.0;
                let mut by = 0.0;
                for node in (0..=12).step_by(3) {
                    let nx = sh.nodes_x[node];
                    let ny = sh.nodes_y[node];
                    let d2 = (f.x - nx).powi(2) + (f.y - ny).powi(2);
                    if d2 < best {
                        best = d2;
                        bx = nx;
                        by = ny;
                    }
                }
                let d = best.sqrt();
                if d >= fear_r || d < 1e-3 {
                    continue;
                }
                let mut wt = 1.0 - d / fear_r;
                wt *= wt;
                let away_x = (f.x - bx) / d;
                let away_y = (f.y - by) / d;
                let shx = pred_hx[k];
                let shy = pred_hy[k];
                let side = if shx * (f.y - sh.nodes_y[0]) - shy * (f.x - sh.nodes_x[0]) >= 0.0 {
                    1.0
                } else {
                    -1.0
                };
                ax += (away_x * 0.7 - shy * side * 0.9) * FISH_FLEE_K * wt;
                ay += (away_y * 0.7 + shx * side * 0.9) * FISH_FLEE_K * wt;
                fear = fear.max(wt.sqrt());
            }

            let mut alarm = (f.alarm * calm_decay).max(fear);
            let relayed = neighbour_alarm * 0.86;
            if relayed > alarm {
                alarm += (relayed - alarm) * contagion;
            }

            let margin = if self.class == SizeClass::Pill { 10.0 } else { 26.0 };
            if f.x < margin {
                ax += (margin - f.x) * 7.5;
            } else if f.x > w - margin {
                ax -= (f.x - (w - margin)) * 7.5;
            }
            if f.y < margin {
                ay += (margin - f.y) * 7.5;
            } else if f.y > h - margin {
                ay -= (f.y - (h - margin)) * 7.5;
            }

            let (cur_x, cur_y) = ocean_current(f.x, f.y, time);
            let jx = (self.next_f64() - 0.5) * sp.jitter;
            let jy = (self.next_f64() - 0.5) * sp.jitter;
            ax += cur_x * 0.45 + jx;
            ay += cur_y * 0.45 + jy;
            ay -= f.vy * sp.vertical_drag * (1.0 - 0.7 * alarm);

            let preferred = sp.cruise * (1.0 + 1.25 * alarm);
            ax += (preferred - speed) * hx * 1.6;
            ay += (preferred - speed) * hy * 1.6;

            let before = f.vy.atan2(f.vx);
            let mut vx = f.vx + ax * dt;
            let mut vy = f.vy + ay * dt;
            let max_speed = sp.max_speed * (1.0 + 1.6 * alarm);
            let mut s = vx.hypot(vy);
            if s > max_speed {
                vx *= max_speed / s;
                vy *= max_speed / s;
                s = max_speed;
            } else if s < sp.min_speed && s > 1e-3 {
                vx *= sp.min_speed / s;
                vy *= sp.min_speed / s;
                s = sp.min_speed;
            }
            let after = vy.atan2(vx);
            let turn = f.turn + (angle_diff(before, after) / dt - f.turn) * (dt * 8.0).min(1.0);
            let phase = f.phase + dt * (7.0 + s * 0.12);
            let x = (f.x + vx * dt).clamp(-20.0, w + 20.0);
            let y = (f.y + vy * dt).clamp(-20.0, h + 20.0);

            let dst = &mut self.buf.fish[i];
            dst.x = x;
            dst.y = y;
            dst.vx = vx;
            dst.vy = vy;
            dst.alarm = alarm;
            dst.turn = turn;
            dst.phase = phase;
        }
    }

    fn find_prey(&self, sh: &Shark) -> Option<usize> {
        let range = sh.length * 0.9 + 120.0;
        let hx = sh.nodes_x[0];
        let hy = sh.nodes_y[0];
        let fx = sh.heading.cos();
        let fy = sh.heading.sin();
        let mut best: Option<usize> = None;
        let mut best_score = f64::INFINITY;
        let mut cur_score = f64::INFINITY;

        for i in 0..self.fish_count {
            let f = self.buf.fish[i];
            if !f.alive {
                continue;
            }
            let dx = f.x - hx;
            let dy = f.y - hy;
            let d = dx.hypot(dy);
            if d > range || d < 1e-3 {
                continue;
            }
            let cos = (dx * fx + dy * fy) / d;
            if cos < 0.2 {
                continue;
            }
            let crowd = self.buf.bucket_count[self.bucket_of(f.x, f.y)] as f64;
            let score = d * (1.0 + (1.0 - cos) * 0.8) * (1.0 + crowd * 0.07);
            if score < best_score {
                best_score = score;
                best = Some(i);
            }
            if sh.target == Some(i) {
                cur_score = score;
            }
        }
        if sh.target.is_some() && cur_score < best_score * 1.3 {
            return sh.target;
        }
        best
    }

    fn step_sharks(&mut self, dt: f64) {
        let w = self.width;
        let h = self.height;
        let min_side = w.min(h).max(1.0);
        let cx_w = w * 0.5;
        let cy_w = h * 0.56;
        let time = self.time;
        let shark_count = self.shark_count;

        // Snapshot other shark spines for inter-shark separation without borrow conflict.
        let mut other_x = [[0.0; SHARK_NODES]; MAX_SHARKS];
        let mut other_y = [[0.0; SHARK_NODES]; MAX_SHARKS];
        let mut other_len = [0.0; MAX_SHARKS];
        for i in 0..shark_count {
            other_x[i] = self.buf.sharks[i].nodes_x;
            other_y[i] = self.buf.sharks[i].nodes_y;
            other_len[i] = self.buf.sharks[i].length;
        }

        for idx in 0..shark_count {
            let mut sh = self.buf.sharks[idx];
            let l = sh.length;
            let hx = sh.nodes_x[0];
            let hy = sh.nodes_y[0];
            sh.hunger = (sh.hunger + dt * 0.025).min(1.0);

            let mut dx = sh.heading.cos();
            let mut dy = sh.heading.sin();
            sh.wander = (sh.wander + (self.next_f64() - 0.5) * dt * 2.8).clamp(-1.0, 1.0);
            dx += (sh.heading + sh.wander).cos() * 0.42;
            dy += (sh.heading + sh.wander).sin() * 0.42;

            if time >= sh.retarget_at {
                sh.target = self.find_prey(&sh);
                sh.retarget_at = time + 0.5;
            }

            let mut hunting = false;
            let mut closing = 0.0;
            if let Some(ti) = sh.target {
                let t = self.buf.fish[ti];
                if t.alive && sh.hunger > 0.32 {
                    let tx = t.x + t.vx * 0.35 - hx;
                    let ty = t.y + t.vy * 0.35 - hy;
                    let d = tx.hypot(ty).max(1.0);
                    let wt = 1.3 + 2.4 * sh.hunger;
                    dx += tx / d * wt;
                    dy += ty / d * wt;
                    hunting = true;
                    closing = (1.0 - d / (l * 0.9)).clamp(0.0, 1.0);
                }
            }
            if !hunting {
                let rx = (hx - cx_w) / (w / min_side).max(0.5);
                let ry = hy - cy_w;
                let r = rx.hypot(ry).max(1.0);
                let radius = sh.orbit_radius * (1.0 + 0.14 * (time * 0.08 + sh.id as f64).sin());
                let radial = ((radius - r) / radius.max(1.0)).clamp(-1.0, 1.0);
                dx += (-ry / r * sh.orbit_dir + rx / r * radial * 0.9) * 0.58;
                dy += (rx / r * sh.orbit_dir + ry / r * radial * 0.9) * 0.58;
            }

            for j in 0..shark_count {
                if j == idx {
                    continue;
                }
                for k in (0..SHARK_NODES).step_by(4) {
                    let ox = hx - other_x[j][k];
                    let oy = hy - other_y[j][k];
                    let d = ox.hypot(oy);
                    let range = (l + other_len[j]) * 0.45;
                    if d < range && d > 1e-3 {
                        let wt = (1.0 - d / range) * 3.0;
                        dx += ox / d * wt;
                        dy += oy / d * wt;
                    }
                }
            }

            // Gentle boundary turn-in so sharks glide across the glass instead of escaping off-screen.
            let pad_x = if self.class == SizeClass::Pill { l * 0.12 } else { l * 0.10 };
            let pad_y = if self.class == SizeClass::Pill { h * 0.18 } else { l * 0.10 };
            let over = (-hx + pad_x)
                .max(hx - (w - pad_x))
                .max(-hy + pad_y)
                .max(hy - (h - pad_y));
            if over > 0.0 {
                let wt = (over / (l * 0.35).max(12.0)).clamp(0.0, 1.0) * 3.6;
                let to_x = cx_w - hx;
                let to_y = cy_w - hy;
                let d = to_x.hypot(to_y).max(1.0);
                dx += to_x / d * wt;
                dy += to_y / d * wt;
            }

            if self.class == SizeClass::Pill {
                // Keep compact-pill sharks predominantly horizontal so they sweep cleanly along the capsule.
                dy *= 0.35;
            }

            let desired = dy.atan2(dx);
            let agility = (if hunting { 1.6 + closing } else { 0.85 }).min(sh.speed / (l * 0.22).max(10.0));
            let max_turn = agility * dt;
            let turned = angle_diff(sh.heading, desired).clamp(-max_turn, max_turn);
            sh.heading += turned;
            sh.turn += (turned / dt - sh.turn) * (dt * 3.0).min(1.0);

            let cruise = 26.0 + l * 0.04;
            let target_speed = if hunting {
                cruise * (1.4 + closing * 1.3)
            } else {
                cruise
            };
            sh.speed += (target_speed - sh.speed) * (dt * 1.1).min(1.0);
            sh.phase += dt * (2.2 + sh.speed / 24.0);

            sh.nodes_x[0] += sh.heading.cos() * sh.speed * dt;
            sh.nodes_y[0] += sh.heading.sin() * sh.speed * dt;

            let seg = l / (SHARK_NODES - 1) as f64;
            let max_bend = 0.16;
            let mut prev_angle = sh.heading + PI;
            for k in 1..SHARK_NODES {
                let px = sh.nodes_x[k - 1];
                let py = sh.nodes_y[k - 1];
                let mut angle = (sh.nodes_y[k] - py).atan2(sh.nodes_x[k] - px);
                angle = prev_angle + angle_diff(prev_angle, angle).clamp(-max_bend, max_bend);
                sh.nodes_x[k] = px + angle.cos() * seg;
                sh.nodes_y[k] = py + angle.sin() * seg;
                prev_angle = angle;
            }

            if sh.hunger > 0.15 {
                let mouth_r = l * 0.05 + 6.0;
                let mouth_r2 = mouth_r * mouth_r;
                let mx = sh.nodes_x[0];
                let my = sh.nodes_y[0];
                for fi in 0..self.fish_count {
                    let f = &mut self.buf.fish[fi];
                    if !f.alive {
                        continue;
                    }
                    if (f.x - mx).powi(2) + (f.y - my).powi(2) < mouth_r2 {
                        let fx = f.x;
                        let fy = f.y;
                        f.alive = false;
                        f.respawn_at = time + 3.0 + (fi as f64 % 5.0);
                        sh.hunger = (sh.hunger - 0.18).max(0.0);
                        if self.event_count < MAX_EVENTS {
                            self.buf.events[self.event_count] = SimEvent {
                                eat: true,
                                x: fx,
                                y: fy,
                            };
                            self.event_count += 1;
                        }
                    }
                }
            }

            self.buf.sharks[idx] = sh;
        }
    }

    fn respawn_fish(&mut self) {
        let time = self.time;
        let mut due_count = 0usize;
        for i in 0..self.fish_count {
            if !self.buf.fish[i].alive && self.buf.fish[i].respawn_at <= time {
                due_count += 1;
            }
        }
        if due_count == 0 || (due_count < 4 && time - self.last_spawn < 7.0) {
            return;
        }
        self.last_spawn = time;
        let w = self.width;
        let h = self.height;
        let side = self.rand_usize(0, 3);
        let along = self.rand(0.18, 0.82);
        let x = match side {
            0 => -12.0,
            1 => w + 12.0,
            _ => along * w,
        };
        let y = match side {
            2 => -12.0,
            3 => h + 12.0,
            _ => along * h,
        };
        let inward = (h * 0.5 - y).atan2(w * 0.5 - x) + self.rand(-0.45, 0.45);
        let sp_idx = self.pick_species();
        let sp = SPECIES[sp_idx];
        let mill_dir = if self.next_f64() < 0.5 { 1.0 } else { -1.0 };
        let mut spawned = 0usize;
        for i in 0..self.fish_count {
            if spawned >= sp.school_max {
                break;
            }
            if !self.buf.fish[i].alive && self.buf.fish[i].respawn_at <= time {
                let ox = self.rand(-1.0, 1.0) * self.perception * 0.6;
                let oy = self.rand(-1.0, 1.0) * self.perception * 0.6;
                let f = &mut self.buf.fish[i];
                f.alive = true;
                f.species = sp_idx as u8;
                f.alarm = 0.0;
                f.turn = 0.0;
                f.mill_dir = mill_dir;
                f.x = x + ox;
                f.y = y + oy;
                f.vx = inward.cos() * sp.cruise * 1.35;
                f.vy = inward.sin() * sp.cruise * 1.35;
                spawned += 1;
            }
        }
    }

    #[inline]
    fn cell_index(&self, x: f64, y: f64) -> Option<usize> {
        let c = (x / self.cw).floor() as isize;
        let r = (y / self.ch).floor() as isize;
        if c < 0 || r < 0 || c >= self.cols as isize || r >= self.rows as isize {
            return None;
        }
        Some(r as usize * self.cols + c as usize)
    }

    fn stamp_energy(&mut self, x: f64, y: f64, radius: isize, amount: f32) {
        let c0 = (x / self.cw).floor() as isize;
        let r0 = (y / self.ch).floor() as isize;
        for r in (r0 - radius)..=(r0 + radius) {
            for c in (c0 - radius)..=(c0 + radius) {
                if c < 0 || r < 0 || c >= self.cols as isize || r >= self.rows as isize {
                    continue;
                }
                let d = ((c - c0) as f64).hypot((r - r0) as f64 * 1.4);
                if d > radius as f64 + 0.5 {
                    continue;
                }
                let i = r as usize * self.cols + c as usize;
                let add = amount * (1.0 - (d / (radius as f64 + 1.0)) as f32);
                self.buf.energy[i] = (self.buf.energy[i] + add).min(1.6);
            }
        }
    }

    fn stamp_heat(&mut self, x: f64, y: f64, radius: isize, amount: f32) {
        let c0 = (x / self.cw).floor() as isize;
        let r0 = (y / self.ch).floor() as isize;
        for r in (r0 - radius)..=(r0 + radius) {
            for c in (c0 - radius)..=(c0 + radius) {
                if c < 0 || r < 0 || c >= self.cols as isize || r >= self.rows as isize {
                    continue;
                }
                let d = ((c - c0) as f64).hypot((r - r0) as f64 * 1.4);
                if d > radius as f64 + 0.5 {
                    continue;
                }
                let i = r as usize * self.cols + c as usize;
                let add = amount * (1.0 - (d / (radius as f64 + 1.0)) as f32);
                self.buf.heat[i] = (self.buf.heat[i] + add).min(1.6);
            }
        }
    }

    fn consume_events(&mut self) {
        let count = self.event_count;
        self.event_count = 0;
        for i in 0..count {
            let e = self.buf.events[i];
            if e.eat {
                self.stamp_heat(e.x, e.y, 1, 0.95);
                self.stamp_energy(e.x, e.y, 2, 0.85);
            } else {
                self.stamp_energy(e.x, e.y, 4, 1.2);
            }
        }
    }

    fn deposit_wake(&mut self, dt: f64) {
        let scale = (dt * 24.0) as f32;
        for fi in 0..self.fish_count {
            let f = self.buf.fish[fi];
            if !f.alive {
                continue;
            }
            if let Some(i) = self.cell_index(f.x, f.y) {
                let add = (0.022 + f.alarm as f32 * 0.045) * scale;
                self.buf.energy[i] = (self.buf.energy[i] + add).min(1.6);
            }
        }
        for si in 0..self.shark_count {
            let sh = self.buf.sharks[si];
            for k in (SHARK_NODES - 7)..SHARK_NODES {
                if let Some(i) = self.cell_index(sh.nodes_x[k], sh.nodes_y[k]) {
                    let add = (0.075 + sh.speed as f32 * 0.0016) * scale;
                    self.buf.energy[i] = (self.buf.energy[i] + add).min(1.6);
                }
            }
        }
    }

    fn diffuse(&mut self, dt: f64) {
        let cols = self.cols;
        let rows = self.rows;
        let n = cols * rows;
        let decay = (-dt * 1.45).exp() as f32;
        let mix = (0.25 * (1.0 - 0.5f64.powf(dt * 24.0))) as f32;
        let center_w = 1.0 - 4.0 * mix;
        for r in 0..rows {
            let row_off = r * cols;
            for c in 0..cols {
                let i = row_off + c;
                let e = self.buf.energy[i];
                let l = if c > 0 { self.buf.energy[i - 1] } else { e };
                let rt = if c + 1 < cols { self.buf.energy[i + 1] } else { e };
                let u = if r > 0 { self.buf.energy[i - cols] } else { e };
                let d = if r + 1 < rows { self.buf.energy[i + cols] } else { e };
                self.buf.energy_tmp[i] = (e * center_w + (l + rt + u + d) * mix) * decay;
            }
        }
        self.buf.energy[..n].copy_from_slice(&self.buf.energy_tmp[..n]);
        let heat_decay = (-dt * 2.2).exp() as f32;
        for h in &mut self.buf.heat[..n] {
            *h *= heat_decay;
        }
    }

    fn sample_shark(&mut self, px: f64, py: f64, l: f64, kind: SharkKind) -> Option<SampleHit> {
        let mut best_k = self.nearest_seg;
        let ax = self.buf.seg_ax[best_k];
        let ay = self.buf.seg_ay[best_k];
        let sx = self.buf.seg_sx[best_k];
        let sy = self.buf.seg_sy[best_k];
        let frac = (((px - ax) * sx + (py - ay) * sy) / self.buf.seg_len2[best_k]).clamp(0.0, 1.0);
        let qx = ax + sx * frac;
        let qy = ay + sy * frac;
        let mut best = (px - qx).powi(2) + (py - qy).powi(2);
        let mut best_u = frac;

        for group in 0..5 {
            let gb = self.buf.group_bounds[group];
            let ex = if px < gb[0] {
                gb[0] - px
            } else if px > gb[1] {
                px - gb[1]
            } else {
                0.0
            };
            let ey = if py < gb[2] {
                gb[2] - py
            } else if py > gb[3] {
                py - gb[3]
            } else {
                0.0
            };
            if ex * ex + ey * ey > best {
                continue;
            }
            let k_end = (group * 4 + 4).min(SHARK_NODES - 1);
            for k in (group * 4)..k_end {
                if k == self.nearest_seg {
                    continue;
                }
                let ax = self.buf.seg_ax[k];
                let ay = self.buf.seg_ay[k];
                let sx = self.buf.seg_sx[k];
                let sy = self.buf.seg_sy[k];
                let f = (((px - ax) * sx + (py - ay) * sy) / self.buf.seg_len2[k]).clamp(0.0, 1.0);
                let qx = ax + sx * f;
                let qy = ay + sy * f;
                let d2 = (px - qx).powi(2) + (py - qy).powi(2);
                if d2 < best || (d2 == best && k < best_k) {
                    best = d2;
                    best_k = k;
                    best_u = f;
                }
            }
        }
        self.nearest_seg = best_k;

        let ax = self.buf.seg_ax[best_k];
        let ay = self.buf.seg_ay[best_k];
        let sx = self.buf.seg_sx[best_k];
        let sy = self.buf.seg_sy[best_k];
        let len = self.buf.seg_len[best_k].max(1e-6);
        let s = (self.buf.arc[best_k] + best_u * len) / self.arc_total;
        let sign = if sx * (py - ay) - sy * (px - ax) >= 0.0 {
            1.0
        } else {
            -1.0
        };
        let nx = -sy / len * sign;
        let ny = sx / len * sign;
        let a = best.sqrt();
        let u = s * l;
        let w = kind.half_width(s) * l;
        let v = a * sign;

        if let Some((h_span, h_sweep, h_depth, h_notch)) = kind.head() {
            if u < l * (h_sweep + h_depth + h_notch) {
                let span = l * h_span;
                let r = a / span.max(1e-6);
                let front = l * h_sweep * r * r + l * h_notch * (1.0 - r / 0.14).max(0.0);
                let depth = l * h_depth * (1.0 - 0.2 * r.powi(4));
                if r <= 1.0 && u >= front && u <= front + depth {
                    let is_eye = r > 0.84;
                    return Some(SampleHit {
                        flag: if is_eye { FLAG_EYE } else { FLAG_BODY },
                        shade: if is_eye {
                            0.0
                        } else {
                            0.62 - 0.2 * r + if u < front + l * 0.012 { 0.1 } else { 0.0 }
                        },
                        s,
                        v,
                    });
                }
            }
        }

        if a <= w {
            let across = a / w.max(1e-6);
            let facing = (nx * -0.6 + ny * -0.8) * across;
            let mut shade = 0.58 - across * across * 0.42 + facing * 0.26;
            let mut flag = FLAG_BODY;
            let dorsal = kind.dorsal();
            let dorsal2 = kind.second_dorsal();
            let gills = kind.gills();
            if s > dorsal.0 && s < dorsal.1 && across < 0.30 {
                flag = FLAG_RIDGE;
                shade = 1.0;
            } else if s > dorsal2.0 && s < dorsal2.1 && across < 0.40 {
                shade = shade.max(0.82);
            } else if kind.eye().is_some_and(|e| s > e.0 && s < e.1) && across > 0.60 {
                flag = FLAG_EYE;
                shade = 0.0;
            } else if s > gills.0 && s < gills.1 && across > 0.58 {
                let band = (((s - gills.0) / (gills.1 - gills.0)) * 5.0).floor() as i32;
                if band % 2 == 0 {
                    shade *= 0.45;
                }
            } else if s < 0.05 {
                shade = shade.max(0.70);
            } else if kind == SharkKind::Tiger && tiger_marked(s, v, l, across) {
                flag = FLAG_MARK;
            }
            return Some(SampleHit {
                flag,
                shade,
                s,
                v,
            });
        }

        let tip = if sign > 0.0 {
            self.fin_tip_right
        } else {
            self.fin_tip_left
        };
        let [p0, p1, p2, _] = kind.pectoral();
        if in_triangle(u, a, l * p0, 0.0, l * p1, 0.0, l * p2, tip)
            && !in_triangle(
                u,
                a,
                l * p1,
                0.0,
                l * (p1 + (p2 - p1) * 0.33),
                tip * 0.55,
                l * p2,
                tip,
            )
        {
            return Some(SampleHit {
                flag: if kind == SharkKind::Tiger && tiger_marked(s, v, l, 0.0) {
                    FLAG_MARK
                } else {
                    FLAG_FIN
                },
                shade: 0.38 + 0.22 * (1.0 - (a / tip.max(1e-6)).clamp(0.0, 1.0)),
                s,
                v,
            });
        }

        let [v0, v1, v2, vr] = kind.pelvic();
        let caudal = kind.caudal();
        if in_triangle(u, a, l * v0, 0.0, l * v1, 0.0, l * v2, l * vr)
            || (caudal > 0.0 && in_triangle(u, a, l * 0.86, 0.0, l * 0.95, 0.0, l, l * caudal))
        {
            return Some(SampleHit {
                flag: FLAG_FIN,
                shade: 0.36,
                s,
                v,
            });
        }

        None
    }

    fn rasterize_frame(&mut self) {
        let cols = self.cols;
        let rows = self.rows;
        let n = cols * rows;
        self.buf.shark_flag[..n].fill(0);
        self.buf.shark_shadow[..n].fill(0);

        let cw = self.cw;
        let ch = self.ch;
        let t = self.time;

        for si in 0..self.shark_count {
            let sh = self.buf.sharks[si];
            let l = sh.length;
            let swim = (sh.speed / 60.0).clamp(0.4, 1.4);
            let kind = sh.kind;

            // Undulating render spine from articulated sim spine.
            for k in 0..SHARK_NODES {
                let s = k as f64 / (SHARK_NODES - 1) as f64;
                let a = k.saturating_sub(1);
                let b = (k + 1).min(SHARK_NODES - 1);
                let mut tx = sh.nodes_x[a] - sh.nodes_x[b];
                let mut ty = sh.nodes_y[a] - sh.nodes_y[b];
                let tl = tx.hypot(ty).max(1e-6);
                tx /= tl;
                ty /= tl;
                let amp = l * 0.05 * (0.1 + 0.9 * s.powf(1.8)) * swim;
                let off = amp * (sh.phase - s * 5.2).sin();
                self.buf.spine_x[k] = sh.nodes_x[k] - ty * off;
                self.buf.spine_y[k] = sh.nodes_y[k] + tx * off;
            }
            self.buf.arc[0] = 0.0;
            for k in 1..SHARK_NODES {
                let seg_l = (self.buf.spine_x[k] - self.buf.spine_x[k - 1])
                    .hypot(self.buf.spine_y[k] - self.buf.spine_y[k - 1]);
                self.buf.arc[k] = self.buf.arc[k - 1] + seg_l;
            }
            self.arc_total = self.buf.arc[SHARK_NODES - 1].max(1.0);

            for k in 0..(SHARK_NODES - 1) {
                let ax = self.buf.spine_x[k];
                let ay = self.buf.spine_y[k];
                let bx = self.buf.spine_x[k + 1];
                let by = self.buf.spine_y[k + 1];
                let sx = bx - ax;
                let sy = by - ay;
                let len2 = (sx * sx + sy * sy).max(1e-6);
                self.buf.seg_ax[k] = ax;
                self.buf.seg_ay[k] = ay;
                self.buf.seg_sx[k] = sx;
                self.buf.seg_sy[k] = sy;
                self.buf.seg_len2[k] = len2;
                self.buf.seg_len[k] = len2.sqrt();
                self.buf.seg_min_x[k] = ax.min(bx);
                self.buf.seg_max_x[k] = ax.max(bx);
                self.buf.seg_min_y[k] = ay.min(by);
                self.buf.seg_max_y[k] = ay.max(by);
            }
            self.nearest_seg = 0;
            for group in 0..5 {
                let mut x0 = f64::INFINITY;
                let mut x1 = f64::NEG_INFINITY;
                let mut y0 = f64::INFINITY;
                let mut y1 = f64::NEG_INFINITY;
                let k_end = (group * 4 + 4).min(SHARK_NODES - 1);
                for k in (group * 4)..k_end {
                    x0 = x0.min(self.buf.seg_min_x[k]);
                    x1 = x1.max(self.buf.seg_max_x[k]);
                    y0 = y0.min(self.buf.seg_min_y[k]);
                    y1 = y1.max(self.buf.seg_max_y[k]);
                }
                self.buf.group_bounds[group] = [x0, x1, y0, y1];
            }

            let bank = (sh.turn * 0.45).clamp(-0.35, 0.35);
            let flex = 1.0 + 0.06 * (sh.phase * 0.5).sin();
            let reach_fin = kind.pectoral()[3];
            self.fin_tip_right = l * reach_fin * flex * (1.0 - bank);
            self.fin_tip_left = l * reach_fin * flex * (1.0 + bank);

            let mut min_x = f64::INFINITY;
            let mut max_x = f64::NEG_INFINITY;
            let mut min_y = f64::INFINITY;
            let mut max_y = f64::NEG_INFINITY;
            for k in 0..SHARK_NODES {
                min_x = min_x.min(self.buf.spine_x[k]);
                max_x = max_x.max(self.buf.spine_x[k]);
                min_y = min_y.min(self.buf.spine_y[k]);
                max_y = max_y.max(self.buf.spine_y[k]);
            }

            let reach = l * 0.36;
            let c0 = (((min_x - reach) / cw).floor() as isize).max(0) as usize;
            let c1 = (((max_x + reach) / cw).floor() as isize).clamp(-1, (cols - 1) as isize);
            let r0 = (((min_y - reach) / ch).floor() as isize).max(0) as usize;
            let r1 = (((max_y + reach) / ch).floor() as isize).clamp(-1, (rows - 1) as isize);
            if c1 < c0 as isize || r1 < r0 as isize {
                continue;
            }
            let c1 = c1 as usize;
            let r1 = r1 as usize;

            let shadow_dc = ((l * 0.035 / cw).round() as usize) + 1;
            let shadow_dr = ((l * 0.020 / ch).round() as usize) + 1;
            let flicker_t = (t * 6.0).floor() as i32;

            for r in r0..=r1 {
                for c in c0..=c1 {
                    let x = c as f64 * cw;
                    let y = r as f64 * ch;
                    let center = self.sample_shark(x + cw * 0.5, y + ch * 0.5, l, kind);
                    let mut hits = usize::from(center.is_some());
                    for &(ox, oy) in &SUBSAMPLES {
                        if self.sample_shark(x + ox * cw, y + oy * ch, l, kind).is_some() {
                            hits += 1;
                        }
                    }
                    if hits == 0 {
                        continue;
                    }
                    let coverage = hits as f64 / 5.0;
                    let idx = r * cols + c;
                    let (s_val, v_val) = center.map_or((0.5, 0.0), |h| (h.s, h.v));
                    let key = hash32(
                        (s_val * 52.0).round() as i32,
                        (v_val / (cw * 0.9)).round() as i32,
                        sh.id as i32,
                    );
                    self.buf.shark_key[idx] = key;
                    self.buf.shark_depth[idx] = sh.depth as f32;
                    self.buf.shark_kind[idx] = kind as u8;
                    if let (Some(hit), true) = (center, coverage >= 0.6) {
                        self.buf.shark_flag[idx] = hit.flag;
                        let flicker = (hash3(c as i32, r as i32, flicker_t) - 0.5) * 0.06;
                        self.buf.shark_shade[idx] = (hit.shade + flicker).clamp(0.0, 1.0) as f32;
                        let sc = c + shadow_dc;
                        let sr = r + shadow_dr;
                        if sc < cols && sr < rows {
                            self.buf.shark_shadow[sr * cols + sc] = 1;
                        }
                    } else {
                        self.buf.shark_flag[idx] = FLAG_EDGE;
                        self.buf.shark_shade[idx] = coverage as f32;
                    }
                }
            }
        }

        // Stamp fish cells (nearer fish win over deeper fish; sharks occlude fish).
        self.frame_id = self.frame_id.wrapping_add(1).max(1);
        let fid = self.frame_id;
        for pass in 0..2 {
            for fi in 0..self.fish_count {
                let f = self.buf.fish[fi];
                if !f.alive || (if f.depth > 0.78 { 0 } else { 1 }) != pass {
                    continue;
                }
                let Some(idx) = self.cell_index(f.x, f.y) else {
                    continue;
                };
                if self.buf.fish_stamp[idx] == fid || self.buf.shark_flag[idx] != 0 {
                    continue;
                }
                self.buf.fish_stamp[idx] = fid;
                let glint = (f.turn.abs() / 3.5).clamp(0.0, 1.0);
                let v = 0.30 + 0.40 * ((f.depth - 0.55) / 0.45) + 0.30 * glint.max(f.alarm);
                let b = ((v * FISH_ALPHAS.len() as f64).floor() as usize)
                    .min(FISH_ALPHAS.len() - 1) as u8;
                self.buf.fish_bucket[idx] = b;
            }
        }
    }

    /// Emits all visible ocean primitives inside `cap` (clipped analytically to the superellipse
    /// shell interior with `inset` breathing room) with zero heap allocations.
    pub fn visit<F>(&self, cap: RectF, rad: f64, master: f64, mut emit: F)
    where
        F: FnMut(OceanDraw),
    {
        if self.class == SizeClass::None || self.cols == 0 || self.rows == 0 || master <= 0.004 {
            return;
        }
        let cols = self.cols;
        let rows = self.rows;
        let cw = self.cw;
        let ch = self.ch;
        let t = self.time;
        let fid = self.frame_id;
        let inset = if self.class == SizeClass::Pill { 3.5 } else { 5.0 };

        // Overall subtlety factor: airy & readable on top of clear glass, never competing with white UI ink.
        let class_gain = match self.class {
            SizeClass::Panel => 1.0,
            SizeClass::Card => 0.88,
            SizeClass::Pill => 0.62,
            SizeClass::None => 0.0,
        };
        let base_gain = master * class_gain;

        let dot_small = (cw * 0.24).clamp(1.3, 2.1);
        let dot_wake = dot_small + 0.6;

        for r in 0..rows {
            let cy_local = (r as f64 + 0.5) * ch;
            // Gentle vertical envelope: keep the top title bar clean, open up clearly in the airy lower glass.
            let v_fade = match self.class {
                SizeClass::Panel => smoothstep(14.0, 86.0, cy_local) * 0.72 + 0.28,
                SizeClass::Card => smoothstep(6.0, 44.0, cy_local) * 0.50 + 0.50,
                SizeClass::Pill => 0.76,
                SizeClass::None => 0.0,
            };
            let row_gain = base_gain * v_fade;
            if row_gain <= 0.004 {
                continue;
            }
            let row_off = r * cols;

            for c in 0..cols {
                let cx_local = (c as f64 + 0.5) * cw;
                if !squircle_inset_contains(cx_local, cy_local, cap.w, cap.h, rad, inset) {
                    continue;
                }
                let idx = row_off + c;
                let cell_x = cap.x + c as f64 * cw;
                let cell_y = cap.y + r as f64 * ch;
                let cell = RectF {
                    x: cell_x,
                    y: cell_y,
                    w: cw,
                    h: ch,
                };

                let flag = self.buf.shark_flag[idx];
                let fish_here = self.buf.fish_stamp[idx] == fid;
                let e = self.buf.energy[idx] as f64;
                let heat = self.buf.heat[idx] as f64;

                // 1. Background ocean caustic dots & cyan wake ripples
                if flag == 0 && !fish_here {
                    let kind = self.buf.dot_kind[idx];
                    if e > 0.22 {
                        let lvl = ((e - 0.22) * 1.45).clamp(0.0, 1.0);
                        let a = (0.12 + 0.32 * lvl) * row_gain;
                        if a > 0.006 {
                            emit(OceanDraw::Rect {
                                rect: RectF {
                                    x: cell_x + cw * 0.5 - dot_wake * 0.5,
                                    y: cell_y + ch * 0.5 - dot_wake * 0.5,
                                    w: dot_wake,
                                    h: dot_wake,
                                },
                                rgb: (118, 236, 255),
                                alpha: a,
                            });
                        }
                    } else if kind != 0 {
                        let twinkle = 0.5
                            + 0.5 * (t * self.buf.dot_freq[idx] as f64 + self.buf.dot_phase[idx] as f64).sin();
                        let caustic = 0.84
                            + 0.16 * (c as f64 * 0.11 + t * 0.35).sin()
                                * (r as f64 * 0.17 - t * 0.27).sin();
                        let mut v = ((0.52 + 0.48 * twinkle) * caustic + e * 1.6).clamp(0.0, 1.0);
                        if self.buf.shark_shadow[idx] != 0 {
                            v *= 0.22;
                        }
                        let (rgb, base_a) = if kind == 1 {
                            ((118, 186, 255), 0.19)
                        } else {
                            ((182, 232, 255), 0.16)
                        };
                        let a = base_a * v * row_gain;
                        if a > 0.006 {
                            emit(OceanDraw::Rect {
                                rect: RectF {
                                    x: cell_x + cw * 0.62 - dot_small * 0.5,
                                    y: cell_y + ch * 0.60 - dot_small * 0.5,
                                    w: dot_small,
                                    h: dot_small,
                                },
                                rgb,
                                alpha: a,
                            });
                        }
                    }
                }

                // 2. Feeding glint (`*` / `·`)
                if heat >= 0.10 {
                    let ch_glyph = if heat > 0.58 { '*' } else { '·' };
                    let rgb = if heat > 0.50 {
                        (255, 168, 112)
                    } else {
                        (142, 234, 255)
                    };
                    emit(OceanDraw::Glyph {
                        ch: ch_glyph,
                        rect: cell,
                        rgb,
                        alpha: (heat * 0.48 * row_gain).clamp(0.0, 0.65),
                    });
                }

                // 3. Schooling fish (`-`)
                if fish_here {
                    let b = (self.buf.fish_bucket[idx] as usize).min(FISH_ALPHAS.len() - 1);
                    let rgb = if b >= 3 {
                        (232, 248, 255)
                    } else {
                        (166, 224, 252)
                    };
                    emit(OceanDraw::Glyph {
                        ch: '-',
                        rect: cell,
                        rgb,
                        alpha: (FISH_ALPHAS[b] * 0.86 * row_gain).clamp(0.0, 0.86),
                    });
                    continue;
                }

                // 4. Articulated ASCII shark (translucent frosted cell tile + crisp dot-matrix glyph)
                if flag != 0 {
                    let key = self.buf.shark_key[idx];
                    let shade = self.buf.shark_shade[idx] as f64;
                    let dim = 0.74 + 0.26 * self.buf.shark_depth[idx] as f64;
                    let tint = SharkKind::from_u8(self.buf.shark_kind[idx]).tint();
                    let tick = (t * 2.4 + (key % 997) as f64 / 97.0).floor() as i32;
                    let roll = hash3(key as i32, tick, 7);

                    if flag == FLAG_EDGE {
                        let set = if shade >= 0.5 { EDGE_HEAVY } else { EDGE_LIGHT };
                        let glyph = set[((key >> 8) as usize) % set.len()] as char;
                        let g = (118.0 + shade * 92.0) * dim;
                        let rgb = if roll < 0.08 {
                            GLASS_ACCENTS[(key as usize) % GLASS_ACCENTS.len()]
                        } else {
                            (
                                (g * tint[0]).clamp(0.0, 255.0) as u8,
                                (g * tint[1]).clamp(0.0, 255.0) as u8,
                                (g * tint[2] + 10.0).clamp(0.0, 255.0) as u8,
                            )
                        };
                        emit(OceanDraw::Glyph {
                            ch: glyph,
                            rect: cell,
                            rgb,
                            alpha: ((0.16 + 0.22 * shade) * row_gain).clamp(0.0, 0.48),
                        });
                        continue;
                    }

                    let (level, glyph, tile_a, glyph_a) = match flag {
                        FLAG_RIDGE => (
                            232.0,
                            RIDGE_GLYPHS[((key >> 8) as usize) % RIDGE_GLYPHS.len()] as char,
                            0.20,
                            0.44,
                        ),
                        FLAG_EYE => (26.0, 'o', 0.24, 0.48),
                        FLAG_MARK => (
                            46.0 + shade * 32.0,
                            MARK_GLYPHS[((key >> 8) as usize) % MARK_GLYPHS.len()] as char,
                            0.15,
                            0.34,
                        ),
                        FLAG_FIN => (
                            82.0 + shade * 110.0,
                            FIN_GLYPHS[((key >> 8) as usize) % FIN_GLYPHS.len()] as char,
                            0.12,
                            0.33,
                        ),
                        _ => {
                            let jitter = ((key >> 4) % 3) as isize - 1;
                            let ramp_i = (((1.0 - shade) * 8.99).floor() as isize + jitter)
                                .clamp(0, (SKIN_RAMP.len() - 1) as isize)
                                as usize;
                            (78.0 + shade * 144.0, SKIN_RAMP[ramp_i] as char, 0.14, 0.37)
                        }
                    };

                    let l_scaled = level * dim;
                    let tile_rgb = (
                        (l_scaled * tint[0]).clamp(0.0, 255.0) as u8,
                        (l_scaled * tint[1]).clamp(0.0, 255.0) as u8,
                        (l_scaled * tint[2] + 10.0).clamp(0.0, 255.0) as u8,
                    );
                    emit(OceanDraw::Rect {
                        rect: RectF {
                            x: cell_x + 0.5,
                            y: cell_y + 0.5,
                            w: (cw - 0.8).max(1.0),
                            h: (ch - 0.8).max(1.0),
                        },
                        rgb: tile_rgb,
                        alpha: (tile_a * row_gain).clamp(0.0, 0.34),
                    });

                    let glyph_rgb = if flag == FLAG_EYE {
                        (180, 220, 245)
                    } else if flag == FLAG_MARK {
                        (96, 134, 158)
                    } else if roll < 0.08 {
                        GLASS_ACCENTS[(key as usize) % GLASS_ACCENTS.len()]
                    } else if roll < 0.15 {
                        (248, 252, 255)
                    } else if shade > 0.52 {
                        (212, 240, 255)
                    } else {
                        (142, 198, 232)
                    };
                    emit(OceanDraw::Glyph {
                        ch: glyph,
                        rect: cell,
                        rgb: glyph_rgb,
                        alpha: (glyph_a * row_gain).clamp(0.0, 0.62),
                    });
                }
            }
        }
    }
}

#[inline]
fn smoothstep(e0: f64, e1: f64, x: f64) -> f64 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[inline]
fn angle_diff(a: f64, b: f64) -> f64 {
    let mut d = (b - a) % TAU;
    if d > PI {
        d -= TAU;
    }
    if d < -PI {
        d += TAU;
    }
    d
}

#[inline]
fn hash32(x: i32, y: i32, z: i32) -> u32 {
    let mut h = (x as u32)
        .wrapping_mul(374_761_393)
        ^ (y as u32).wrapping_mul(668_265_263)
        ^ (z as u32).wrapping_mul(1_442_695_041);
    h = (h ^ (h >> 13)).wrapping_mul(1_274_126_177);
    h ^ (h >> 16)
}

#[inline]
fn hash3(x: i32, y: i32, z: i32) -> f64 {
    hash32(x, y, z) as f64 * (1.0 / 4_294_967_296.0)
}

#[inline]
fn ocean_current(x: f64, y: f64, t: f64) -> (f64, f64) {
    let a = x * K1 + t * 0.07;
    let b = y * K2 - t * 0.05;
    let c = (x + y) * K3 + t * 0.11;
    (
        (-K2 * a.sin() * b.sin() + 0.5 * K3 * c.cos()) * CURRENT_SCALE,
        (-K1 * a.cos() * b.cos() - 0.5 * K3 * c.cos()) * CURRENT_SCALE,
    )
}

#[inline]
fn classic_half_width(s: f64) -> f64 {
    if s < 0.13 {
        0.09 * ((s / 0.13) * PI * 0.5).sin().powf(0.95)
    } else if s < 0.30 {
        0.09 + 0.016 * smoothstep(0.13, 0.30, s)
    } else if s < 0.84 {
        0.019 + 0.087 * (1.0 - (s - 0.30) / 0.54).max(0.0).powf(1.25)
    } else {
        let k = (s - 0.84) / 0.16;
        0.019 * (1.0 - k) + 0.012 * (k * PI).sin()
    }
}

#[inline]
fn in_triangle(px: f64, py: f64, ax: f64, ay: f64, bx: f64, by: f64, cx: f64, cy: f64) -> bool {
    let d1 = (px - bx) * (ay - by) - (ax - bx) * (py - by);
    let d2 = (px - cx) * (by - cy) - (bx - cx) * (py - cy);
    let d3 = (px - ax) * (cy - ay) - (cx - ax) * (py - ay);
    let neg = d1 < 0.0 || d2 < 0.0 || d3 < 0.0;
    let pos = d1 > 0.0 || d2 > 0.0 || d3 > 0.0;
    !(neg && pos)
}

#[inline]
fn tiger_marked(s: f64, v: f64, l: f64, across: f64) -> bool {
    if s < 0.20 || s > 0.90 || across > 0.85 {
        return false;
    }
    let wobble = 0.35 * (v / l.max(1.0) * 25.0 + s * 5.0).sin();
    let bar = (s * TAU * 9.0 + wobble).sin();
    bar > 0.65 - 0.5 * smoothstep(0.20, 0.42, s) + 0.4 * smoothstep(0.80, 0.90, s)
}

/// Analytical interior check for an inset superellipse (`n` matches `glass::corner_exponent`).
#[inline]
fn squircle_inset_contains(x: f64, y: f64, w: f64, h: f64, rad: f64, inset: f64) -> bool {
    let iw = w - inset * 2.0;
    let ih = h - inset * 2.0;
    if iw <= 2.0 || ih <= 2.0 {
        return false;
    }
    let lx = x - inset;
    let ly = y - inset;
    if lx < 0.0 || ly < 0.0 || lx > iw || ly > ih {
        return false;
    }
    let limit = iw.min(ih) * 0.5;
    let ext = (rad - inset).clamp(0.0, limit);
    if ext <= 0.5 {
        return true;
    }
    let dx = (ext - lx).max(lx - (iw - ext)).max(0.0) / ext;
    let dy = (ext - ly).max(ly - (ih - ext)).max(0.0) / ext;
    if dx <= 0.0 || dy <= 0.0 {
        return true;
    }
    let n = glass::corner_exponent(ext, limit);
    dx.powf(n) + dy.powf(n) <= 1.0
}

/// Compact crisp 5×7 dot-matrix bitmap font for CPU-buffer rendering (chat sidebar), covering
/// every glyph emitted by `OceanEngine`: `:;t%SX8#@o.',\`-*·`.
pub fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch {
        ':' => [0b00000, 0b00100, 0b00100, 0b00000, 0b00100, 0b00100, 0b00000],
        ';' => [0b00000, 0b00100, 0b00100, 0b00000, 0b00100, 0b00100, 0b01000],
        't' => [0b00100, 0b01110, 0b00100, 0b00100, 0b00100, 0b00101, 0b00010],
        '%' => [0b11001, 0b11010, 0b00100, 0b00100, 0b01011, 0b10011, 0b00000],
        'S' => [0b01110, 0b10001, 0b10000, 0b01110, 0b00001, 0b10001, 0b01110],
        'X' => [0b10001, 0b10001, 0b01010, 0b00100, 0b01010, 0b10001, 0b10001],
        '8' => [0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110],
        '#' => [0b01010, 0b11111, 0b01010, 0b01010, 0b11111, 0b01010, 0b00000],
        '@' => [0b01110, 0b10001, 0b10111, 0b10101, 0b10110, 0b10000, 0b01110],
        'o' => [0b00000, 0b00000, 0b01110, 0b10001, 0b10001, 0b10001, 0b01110],
        '.' => [0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b00100, 0b00100],
        '\'' => [0b00100, 0b00100, 0b01000, 0b00000, 0b00000, 0b00000, 0b00000],
        ',' => [0b00000, 0b00000, 0b00000, 0b00000, 0b00100, 0b00100, 0b01000],
        '`' => [0b01000, 0b00100, 0b00000, 0b00000, 0b00000, 0b00000, 0b00000],
        '-' => [0b00000, 0b00000, 0b00000, 0b11110, 0b00000, 0b00000, 0b00000],
        '*' => [0b00000, 0b10101, 0b01110, 0b11111, 0b01110, 0b10101, 0b00000],
        '·' => [0b00000, 0b00000, 0b00000, 0b00100, 0b00000, 0b00000, 0b00000],
        _ => [0; 7],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ocean_emits_sharks_fish_and_wakes_inside_superellipse() {
        let mut eng = OceanEngine::new(42);
        let cap = RectF {
            x: 20.0,
            y: 12.0,
            w: 464.0,
            h: 544.0,
        };
        assert!(eng.prepare(cap.w, cap.h, 0.74, false));
        let mut rects = 0usize;
        let mut glyphs = 0usize;
        let mut fish_glyphs = 0usize;
        let mut shark_glyphs = 0usize;
        let rad = glass::capsule_radius(cap.h);
        eng.visit(cap, rad, 1.0, |item| match item {
            OceanDraw::Rect { rect: r, alpha: a, .. } => {
                assert!(r.x >= cap.x && r.y >= cap.y && r.x + r.w <= cap.x + cap.w + 1.0);
                assert!(a > 0.0 && a <= 1.0);
                rects += 1;
            }
            OceanDraw::Glyph { ch, rect: r, alpha: a, .. } => {
                assert!(r.x >= cap.x && r.y >= cap.y);
                assert!(a > 0.0 && a <= 1.0);
                glyphs += 1;
                if ch == '-' {
                    fish_glyphs += 1;
                } else {
                    shark_glyphs += 1;
                }
            }
        });
        assert!(rects > 60, "expected ocean dots + shark tiles, got {rects}");
        assert!(fish_glyphs >= 10, "expected schooling fish glyphs, got {fish_glyphs}");
        assert!(shark_glyphs >= 40, "expected articulated shark ASCII cells, got {shark_glyphs}");
        assert!(glyphs > 60);
    }

    #[test]
    fn ocean_skips_dormant_thin_strip() {
        let mut eng = OceanEngine::new(1);
        assert!(!eng.prepare(96.0, 10.0, 1.0, false));
    }
}
