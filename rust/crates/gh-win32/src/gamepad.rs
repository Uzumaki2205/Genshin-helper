//! Read-only XInput 1.4 + RawInput HID controller manager for Windows.
//!
//! Architecture:
//! - Pure `GamepadEngineCore` handles chord specificity (`R3+DpadUp` > `DpadUp`),
//!   analog trigger hysteresis, hotplug stuck-combo clearing, record-binding
//!   capture, and non-PII diagnostic telemetry.
//! - `GamepadManager` runs a dedicated Win32 background thread owning:
//!   1. `XInputGetState` across all 4 slots (`0..4`) so HOTAS/wheel on Slot 0
//!      cannot lock out a controller on Slot 1..3.
//!   2. Hidden `HWND_MESSAGE` window receiving `WM_INPUT` (`RIDEV_INPUTSINK |
//!      RIDEV_DEVNOTIFY`) for non-XInput HID gamepads (`DualSense`, `DualShock 4`,
//!      `Switch Pro`, `SDL_GameControllerDB`), filtering `IG_` paths so XInput
//!      devices never double-fire.
//!   3. Zero `SendInput` calls — input is strictly read-only.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use gh_core::gamepad::{
    GAMEPAD_ACTION_NAMES, GamepadButton, GamepadConfig, GamepadGlyphStyle, ParsedGamepadCombo,
    format_gamepad_combo_display, parse_gamepad_combo,
};
use serde::{Deserialize, Serialize};

use crate::gamepad_db::GamepadDb;
use crate::gamepad_hid::{
    GenericHidDescriptor, decode_known_hid_report, format_vid_pid, infer_glyph_family,
    is_xinput_raw_device_path, parse_vid_pid_from_raw_device_path, should_ignore_raw_hid_device,
};

pub type GamepadActionCallback = Arc<dyn Fn(&str) + Send + Sync>;
pub type GamepadControllerConnectedCallback = Arc<dyn Fn() + Send + Sync>;
pub type GamepadForegroundCheck = Arc<dyn Fn() -> bool + Send + Sync>;

const ACTION_RETRIGGER_GUARD_MS: u64 = 120;
const RECORD_TIMEOUT_MS: u64 = 15_000;
const ACTIVE_POLL_INTERVAL_MS: u64 = 16; // ~60 Hz
const BACKGROUND_POLL_INTERVAL_MS: u64 = 250; // ~4 Hz
const IDLE_POLL_INTERVAL_MS: u64 = 1000; // ~1 Hz when no pad connected

const XINPUT_GAMEPAD_DPAD_UP: u16 = 0x0001;
const XINPUT_GAMEPAD_DPAD_DOWN: u16 = 0x0002;
const XINPUT_GAMEPAD_DPAD_LEFT: u16 = 0x0004;
const XINPUT_GAMEPAD_DPAD_RIGHT: u16 = 0x0008;
const XINPUT_GAMEPAD_START: u16 = 0x0010;
const XINPUT_GAMEPAD_BACK: u16 = 0x0020;
const XINPUT_GAMEPAD_LEFT_THUMB: u16 = 0x0040;
const XINPUT_GAMEPAD_RIGHT_THUMB: u16 = 0x0080;
const XINPUT_GAMEPAD_LEFT_SHOULDER: u16 = 0x0100;
const XINPUT_GAMEPAD_RIGHT_SHOULDER: u16 = 0x0200;
const XINPUT_GAMEPAD_A: u16 = 0x1000;
const XINPUT_GAMEPAD_B: u16 = 0x2000;
const XINPUT_GAMEPAD_X: u16 = 0x4000;
const XINPUT_GAMEPAD_Y: u16 = 0x8000;

/// Backend identifier stored in non-PII diagnostics and runtime state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GamepadBackend {
    XInput,
    RawInputHid,
}

impl GamepadBackend {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::XInput => "xinput",
            Self::RawInputHid => "rawinput_hid",
        }
    }
}

/// Unique handle key per connected controller instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DeviceKey {
    XInput(u8),
    RawHid(usize),
}

/// Non-PII per-controller telemetry item emitted in status and `03_report.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConnectedControllerInfo {
    pub backend: String,
    pub vid_pid: String,
    pub slot: Option<u8>,
    pub protocol: String,
    pub glyph_family: String,
    pub last_event_age_ms: u64,
    pub deadzone: f32,
    pub poll_hz: u32,
}

/// Snapshot of current record-binding state exposed to `/gamepad/record/status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GamepadRecordStatus {
    pub state: String,
    pub action: Option<String>,
    pub combo: Option<String>,
    pub display: Option<String>,
    pub live_combo: Option<String>,
    pub live_display: Option<String>,
    pub detected_glyph_style: String,
}

/// Non-PII aggregate gamepad telemetry for `03_report.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GamepadTelemetrySnapshot {
    pub enabled: bool,
    pub hud_safe_area: bool,
    pub glyph_style: String,
    pub detected_glyph_style: String,
    pub trigger_threshold: f32,
    pub stick_deadzone: f32,
    pub poll_hz: u32,
    pub foreground_active: bool,
    pub connected_controllers: Vec<ConnectedControllerInfo>,
}

#[derive(Debug, Clone)]
struct CompiledBinding {
    action: String,
    combo: ParsedGamepadCombo,
    latched: bool,
    last_fired_ms: Option<u64>,
}

#[derive(Debug, Clone)]
struct DeviceRuntimeState {
    backend: GamepadBackend,
    vid_pid: String,
    slot: Option<u8>,
    protocol: &'static str,
    glyph_family: GamepadGlyphStyle,
    effective_mask: u32,
    lt_active: bool,
    rt_active: bool,
    last_event_ms: u64,
}

#[derive(Debug, Clone)]
enum RecordPhase {
    Idle,
    Listening {
        action: String,
        started_ms: u64,
        had_press: bool,
        peak_mask: u32,
        current_mask: u32,
    },
    Captured {
        action: String,
        combo: String,
        display: String,
    },
    Cancelled {
        action: Option<String>,
    },
    Expired {
        action: Option<String>,
    },
}

/// Deterministic controller state machine (chord evaluation, hysteresis, hotplug, capture).
pub struct GamepadEngineCore {
    config: GamepadConfig,
    compiled: Vec<CompiledBinding>,
    devices: HashMap<DeviceKey, DeviceRuntimeState>,
    combined_mask: u32,
    record: RecordPhase,
    poll_hz: u32,
    foreground_active: bool,
}

impl GamepadEngineCore {
    pub fn new(mut config: GamepadConfig) -> Self {
        config.normalize();
        let compiled = compile_bindings(&config);
        Self {
            config,
            compiled,
            devices: HashMap::new(),
            combined_mask: 0,
            record: RecordPhase::Idle,
            poll_hz: 1,
            foreground_active: false,
        }
    }

    pub fn update_config(&mut self, mut config: GamepadConfig) {
        config.normalize();
        self.compiled = compile_bindings(&config);
        self.config = config;
        // Re-evaluate latch cleanly against current held buttons without edge firing.
        for b in &mut self.compiled {
            b.latched = (self.combined_mask & b.combo.full_mask) == b.combo.full_mask;
        }
    }

    pub fn config(&self) -> &GamepadConfig {
        &self.config
    }

    pub fn set_poll_metrics(&mut self, poll_hz: u32, foreground_active: bool) {
        self.poll_hz = poll_hz;
        self.foreground_active = foreground_active;
    }

    pub fn connected_count(&self) -> usize {
        self.devices.len()
    }

    pub fn resolved_glyph_style(&self) -> GamepadGlyphStyle {
        let configured = GamepadGlyphStyle::from_str_lossy(&self.config.glyph_style);
        if configured != GamepadGlyphStyle::Auto {
            return configured;
        }
        // Prefer RawInput PlayStation/Nintendo over generic XInput when both exist.
        for dev in self.devices.values() {
            if dev.glyph_family != GamepadGlyphStyle::Xbox {
                return dev.glyph_family;
            }
        }
        GamepadGlyphStyle::Xbox
    }

    pub fn is_recording(&self) -> bool {
        matches!(self.record, RecordPhase::Listening { .. })
    }

    pub fn start_recording(&mut self, action: &str, now_ms: u64) -> Result<(), String> {
        if !GAMEPAD_ACTION_NAMES.contains(&action) {
            return Err(format!("Unknown gamepad action: {action}"));
        }
        self.record = RecordPhase::Listening {
            action: action.to_string(),
            started_ms: now_ms,
            had_press: false,
            peak_mask: 0,
            current_mask: self.combined_mask,
        };
        Ok(())
    }

    pub fn cancel_recording(&mut self) {
        let action = match &self.record {
            RecordPhase::Listening { action, .. } => Some(action.clone()),
            _ => None,
        };
        self.record = RecordPhase::Cancelled { action };
    }

    pub fn poll_record_status(&mut self, now_ms: u64) -> GamepadRecordStatus {
        if let RecordPhase::Listening {
            action, started_ms, ..
        } = &self.record
            && now_ms.saturating_sub(*started_ms) >= RECORD_TIMEOUT_MS
        {
            self.record = RecordPhase::Expired {
                action: Some(action.clone()),
            };
        }

        let style = self.resolved_glyph_style();
        match &self.record {
            RecordPhase::Idle => GamepadRecordStatus {
                state: "idle".to_string(),
                action: None,
                combo: None,
                display: None,
                live_combo: None,
                live_display: None,
                detected_glyph_style: style.as_str().to_string(),
            },
            RecordPhase::Listening {
                action,
                peak_mask,
                current_mask,
                ..
            } => {
                let preview_mask = if *current_mask != 0 {
                    *current_mask
                } else {
                    *peak_mask
                };
                let live_combo = mask_to_canonical_combo(preview_mask);
                let live_display = live_combo
                    .as_deref()
                    .map(|c| format_gamepad_combo_display(c, style));
                GamepadRecordStatus {
                    state: "listening".to_string(),
                    action: Some(action.clone()),
                    combo: None,
                    display: None,
                    live_combo,
                    live_display,
                    detected_glyph_style: style.as_str().to_string(),
                }
            }
            RecordPhase::Captured {
                action,
                combo,
                display,
            } => GamepadRecordStatus {
                state: "captured".to_string(),
                action: Some(action.clone()),
                combo: Some(combo.clone()),
                display: Some(display.clone()),
                live_combo: Some(combo.clone()),
                live_display: Some(display.clone()),
                detected_glyph_style: style.as_str().to_string(),
            },
            RecordPhase::Cancelled { action } => GamepadRecordStatus {
                state: "cancelled".to_string(),
                action: action.clone(),
                combo: None,
                display: None,
                live_combo: None,
                live_display: None,
                detected_glyph_style: style.as_str().to_string(),
            },
            RecordPhase::Expired { action } => GamepadRecordStatus {
                state: "expired".to_string(),
                action: action.clone(),
                combo: None,
                display: None,
                live_combo: None,
                live_display: None,
                detected_glyph_style: style.as_str().to_string(),
            },
        }
    }

    /// Register an idle connected controller (for immediate UI/telemetry visibility before first report).
    #[allow(clippy::too_many_arguments)]
    pub fn register_connected_device(
        &mut self,
        key: DeviceKey,
        backend: GamepadBackend,
        vid_pid: &str,
        slot: Option<u8>,
        protocol: &'static str,
        glyph_family: GamepadGlyphStyle,
        now_ms: u64,
    ) {
        self.devices.entry(key).or_insert_with(|| DeviceRuntimeState {
            backend,
            vid_pid: vid_pid.to_owned(),
            slot,
            protocol,
            glyph_family,
            effective_mask: 0,
            lt_active: false,
            rt_active: false,
            last_event_ms: now_ms,
        });
    }

    /// Process a raw device input snapshot and return any triggered hotkey actions.
    #[allow(clippy::too_many_arguments)]
    pub fn update_device(
        &mut self,
        key: DeviceKey,
        backend: GamepadBackend,
        vid_pid: &str,
        slot: Option<u8>,
        protocol: &'static str,
        glyph_family: GamepadGlyphStyle,
        raw_digital_mask: u32,
        lt_analog: f32,
        rt_analog: f32,
        now_ms: u64,
        foreground_active: bool,
    ) -> Vec<String> {
        let press_thresh = self.config.trigger_threshold.clamp(0.15, 0.90);
        let release_thresh = (press_thresh - 0.12).max(0.05);

        let (prev_lt, prev_rt) = self
            .devices
            .get(&key)
            .map(|d| (d.lt_active, d.rt_active))
            .unwrap_or((false, false));

        let lt_digital = (raw_digital_mask & GamepadButton::Lt.bit()) != 0;
        let rt_digital = (raw_digital_mask & GamepadButton::Rt.bit()) != 0;

        let next_lt = if prev_lt {
            lt_analog >= release_thresh || lt_digital
        } else {
            lt_analog >= press_thresh || lt_digital
        };
        let next_rt = if prev_rt {
            rt_analog >= release_thresh || rt_digital
        } else {
            rt_analog >= press_thresh || rt_digital
        };

        let mut effective_mask =
            raw_digital_mask & !(GamepadButton::Lt.bit() | GamepadButton::Rt.bit());
        if next_lt {
            effective_mask |= GamepadButton::Lt.bit();
        }
        if next_rt {
            effective_mask |= GamepadButton::Rt.bit();
        }

        let prev_dev_mask = self
            .devices
            .get(&key)
            .map(|d| d.effective_mask)
            .unwrap_or(0);
        let is_new_device = !self.devices.contains_key(&key);
        let state_changed = is_new_device || prev_dev_mask != effective_mask;

        if let Some(existing) = self.devices.get_mut(&key) {
            existing.effective_mask = effective_mask;
            existing.lt_active = next_lt;
            existing.rt_active = next_rt;
            if state_changed {
                existing.last_event_ms = now_ms;
            }
            existing.protocol = protocol;
        } else {
            self.devices.insert(
                key,
                DeviceRuntimeState {
                    backend,
                    vid_pid: vid_pid.to_owned(),
                    slot,
                    protocol,
                    glyph_family,
                    effective_mask,
                    lt_active: next_lt,
                    rt_active: next_rt,
                    last_event_ms: now_ms,
                },
            );
        }

        let prev_combined = self.combined_mask;
        self.recompute_combined_mask();
        self.foreground_active = foreground_active;

        // Recording mode intercepts inputs before normal dispatch.
        if let RecordPhase::Listening {
            action,
            started_ms,
            had_press,
            peak_mask,
            current_mask,
        } = &mut self.record
        {
            if now_ms.saturating_sub(*started_ms) >= RECORD_TIMEOUT_MS {
                self.record = RecordPhase::Expired {
                    action: Some(action.clone()),
                };
                return Vec::new();
            }
            *current_mask = self.combined_mask;
            if self.combined_mask != 0 {
                // Only count newly-added buttons or fresh gesture after release.
                let new_bits = self.combined_mask & !prev_combined;
                if *had_press || new_bits != 0 {
                    *had_press = true;
                    let candidate = *peak_mask | self.combined_mask;
                    if candidate.count_ones() <= 3 {
                        *peak_mask = candidate;
                    }
                }
            } else if *had_press && *peak_mask != 0 {
                let final_mask = *peak_mask;
                let act = action.clone();
                let style = self.resolved_glyph_style();
                if let Some(combo) = mask_to_canonical_combo(final_mask) {
                    let display = format_gamepad_combo_display(&combo, style);
                    self.record = RecordPhase::Captured {
                        action: act,
                        combo,
                        display,
                    };
                }
            }
            return Vec::new();
        }

        // Release latch for any binding whose buttons are no longer all held.
        for b in &mut self.compiled {
            if b.latched && (self.combined_mask & b.combo.full_mask) != b.combo.full_mask {
                b.latched = false;
            }
        }

        if !self.config.enabled || !foreground_active {
            return Vec::new();
        }

        let rising_bits = self.combined_mask & !prev_combined;
        if rising_bits == 0 {
            return Vec::new();
        }

        // Gather unlatched satisfied bindings that include at least one rising edge button.
        let mut candidates: Vec<usize> = self
            .compiled
            .iter()
            .enumerate()
            .filter_map(|(idx, b)| {
                let all_held = (self.combined_mask & b.combo.full_mask) == b.combo.full_mask;
                let has_rising = (b.combo.full_mask & rising_bits) != 0;
                if all_held && !b.latched && has_rising {
                    Some(idx)
                } else {
                    None
                }
            })
            .collect();

        // Sort highest specificity (most buttons in chord) first.
        candidates.sort_by(|&a, &b| {
            let ca = self.compiled[a].combo.full_mask.count_ones();
            let cb = self.compiled[b].combo.full_mask.count_ones();
            cb.cmp(&ca).then_with(|| a.cmp(&b))
        });

        let mut consumed_bits = 0u32;
        let mut triggered = Vec::new();
        for idx in candidates {
            let mask = self.compiled[idx].combo.full_mask;
            // Skip strict subset bindings already absorbed by a higher-specificity chord.
            if (mask & !consumed_bits) == 0 {
                continue;
            }
            let guard_ok = self.compiled[idx]
                .last_fired_ms
                .map(|last| now_ms.saturating_sub(last) >= ACTION_RETRIGGER_GUARD_MS)
                .unwrap_or(true);
            if !guard_ok {
                continue;
            }
            self.compiled[idx].latched = true;
            self.compiled[idx].last_fired_ms = Some(now_ms);
            consumed_bits |= mask;
            triggered.push(self.compiled[idx].action.clone());
        }

        triggered
    }

    /// Clear a disconnected controller so held buttons never stay stuck.
    pub fn remove_device(&mut self, key: DeviceKey, now_ms: u64) {
        if self.devices.remove(&key).is_some() {
            self.recompute_combined_mask();
            for b in &mut self.compiled {
                if b.latched && (self.combined_mask & b.combo.full_mask) != b.combo.full_mask {
                    b.latched = false;
                }
            }
            if let RecordPhase::Listening {
                action,
                had_press,
                peak_mask,
                current_mask,
                ..
            } = &mut self.record
            {
                *current_mask = self.combined_mask;
                if self.combined_mask == 0 && *had_press && *peak_mask != 0 {
                    let final_mask = *peak_mask;
                    let act = action.clone();
                    let configured = GamepadGlyphStyle::from_str_lossy(&self.config.glyph_style);
                    let style = if configured != GamepadGlyphStyle::Auto {
                        configured
                    } else {
                        GamepadGlyphStyle::Xbox
                    };
                    if let Some(combo) = mask_to_canonical_combo(final_mask) {
                        let display = format_gamepad_combo_display(&combo, style);
                        self.record = RecordPhase::Captured {
                            action: act,
                            combo,
                            display,
                        };
                    }
                }
            }
            let _ = now_ms;
        }
    }

    fn recompute_combined_mask(&mut self) {
        self.combined_mask = self
            .devices
            .values()
            .fold(0u32, |acc, d| acc | d.effective_mask);
    }

    /// Build zero-PII diagnostic snapshot (`03_report.json` + `/status`).
    pub fn telemetry_snapshot(&self, now_ms: u64) -> GamepadTelemetrySnapshot {
        let mut controllers: Vec<ConnectedControllerInfo> = self
            .devices
            .values()
            .map(|d| ConnectedControllerInfo {
                backend: d.backend.as_str().to_string(),
                vid_pid: d.vid_pid.clone(),
                slot: d.slot,
                protocol: d.protocol.to_string(),
                glyph_family: d.glyph_family.as_str().to_string(),
                last_event_age_ms: now_ms.saturating_sub(d.last_event_ms),
                deadzone: self.config.stick_deadzone,
                poll_hz: self.poll_hz,
            })
            .collect();
        controllers.sort_by(|a, b| {
            a.backend
                .cmp(&b.backend)
                .then_with(|| a.slot.cmp(&b.slot))
                .then_with(|| a.vid_pid.cmp(&b.vid_pid))
        });

        GamepadTelemetrySnapshot {
            enabled: self.config.enabled,
            hud_safe_area: self.config.hud_safe_area,
            glyph_style: self.config.glyph_style.as_str().to_string(),
            detected_glyph_style: self.resolved_glyph_style().as_str().to_string(),
            trigger_threshold: self.config.trigger_threshold,
            stick_deadzone: self.config.stick_deadzone,
            poll_hz: self.poll_hz,
            foreground_active: self.foreground_active,
            connected_controllers: controllers,
        }
    }
}

fn compile_bindings(config: &GamepadConfig) -> Vec<CompiledBinding> {
    let mut out = Vec::new();
    for action in GAMEPAD_ACTION_NAMES {
        if let Some(raw) = config.bindings.get(action)
            && !raw.trim().is_empty()
            && let Some(combo) = parse_gamepad_combo(raw)
        {
            out.push(CompiledBinding {
                action: action.to_string(),
                combo,
                latched: false,
                last_fired_ms: None,
            });
        }
    }
    out
}

fn mask_to_canonical_combo(mask: u32) -> Option<String> {
    if mask == 0 {
        return None;
    }
    const DISPLAY_ORDER: [GamepadButton; 17] = [
        GamepadButton::R3,
        GamepadButton::L3,
        GamepadButton::Lb,
        GamepadButton::Rb,
        GamepadButton::Lt,
        GamepadButton::Rt,
        GamepadButton::View,
        GamepadButton::Menu,
        GamepadButton::Touchpad,
        GamepadButton::South,
        GamepadButton::East,
        GamepadButton::West,
        GamepadButton::North,
        GamepadButton::DpadUp,
        GamepadButton::DpadDown,
        GamepadButton::DpadLeft,
        GamepadButton::DpadRight,
    ];
    let mut parts = Vec::new();
    for btn in DISPLAY_ORDER {
        if (mask & btn.bit()) != 0 {
            parts.push(btn.canonical_token());
            if parts.len() >= 3 {
                break;
            }
        }
    }
    if parts.is_empty() {
        None
    } else {
        normalize_or_join(&parts)
    }
}

fn normalize_or_join(parts: &[&str]) -> Option<String> {
    let joined = parts.join("+");
    let norm = gh_core::gamepad::normalize_gamepad_combo(&joined);
    if norm.is_empty() { Some(joined) } else { Some(norm) }
}

fn xinput_buttons_to_mask(w_buttons: u16) -> u32 {
    let mut mask = 0u32;
    let map = [
        (XINPUT_GAMEPAD_A, GamepadButton::South),
        (XINPUT_GAMEPAD_B, GamepadButton::East),
        (XINPUT_GAMEPAD_X, GamepadButton::West),
        (XINPUT_GAMEPAD_Y, GamepadButton::North),
        (XINPUT_GAMEPAD_DPAD_UP, GamepadButton::DpadUp),
        (XINPUT_GAMEPAD_DPAD_DOWN, GamepadButton::DpadDown),
        (XINPUT_GAMEPAD_DPAD_LEFT, GamepadButton::DpadLeft),
        (XINPUT_GAMEPAD_DPAD_RIGHT, GamepadButton::DpadRight),
        (XINPUT_GAMEPAD_LEFT_SHOULDER, GamepadButton::Lb),
        (XINPUT_GAMEPAD_RIGHT_SHOULDER, GamepadButton::Rb),
        (XINPUT_GAMEPAD_BACK, GamepadButton::View),
        (XINPUT_GAMEPAD_START, GamepadButton::Menu),
        (XINPUT_GAMEPAD_LEFT_THUMB, GamepadButton::L3),
        (XINPUT_GAMEPAD_RIGHT_THUMB, GamepadButton::R3),
    ];
    for (bit, btn) in map {
        if (w_buttons & bit) != 0 {
            mask |= btn.bit();
        }
    }
    mask
}

struct RawHidDeviceEntry {
    vid: u16,
    pid: u16,
    vid_pid: String,
    glyph: GamepadGlyphStyle,
    device_path: Option<String>,
    report_len: usize,
    generic_desc: Option<GenericHidDescriptor>,
    reader_open_attempted: bool,
    reader: Option<OverlappedHidReader>,
}

struct OverlappedHidReader {
    file: windows::Win32::Foundation::HANDLE,
    event: windows::Win32::Foundation::HANDLE,
    overlapped: Box<windows::Win32::System::IO::OVERLAPPED>,
    buf: Box<[u8]>,
    pending: bool,
}

impl OverlappedHidReader {
    fn open(device_path: &str, report_len: usize) -> Option<Self> {
        use windows::Win32::Foundation::{CloseHandle, ERROR_IO_PENDING, GENERIC_READ};
        use windows::Win32::Storage::FileSystem::{
            CreateFileW, FILE_FLAG_OVERLAPPED, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
        };
        use windows::Win32::System::IO::OVERLAPPED;
        use windows::Win32::System::Threading::CreateEventW;
        use windows::core::PCWSTR;

        let mut wide: Vec<u16> = device_path.encode_utf16().collect();
        wide.push(0);

        let file = unsafe {
            CreateFileW(
                PCWSTR(wide.as_ptr()),
                GENERIC_READ.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                None,
            )
        }
        .ok()?;

        let event = match unsafe { CreateEventW(None, true, false, None) } {
            Ok(ev) => ev,
            Err(_) => {
                unsafe {
                    let _ = CloseHandle(file);
                }
                return None;
            }
        };

        let mut reader = Self {
            file,
            event,
            overlapped: Box::new(OVERLAPPED {
                hEvent: event,
                ..Default::default()
            }),
            buf: vec![0u8; report_len.clamp(64, 512)].into_boxed_slice(),
            pending: false,
        };
        // Pre-arm initial overlapped read so MsgWaitForMultipleObjects wakes on first packet.
        if let Err(()) = reader.arm_read() {
            // Expected only if not supported; caller may fall back to WM_INPUT.
            let _ = ERROR_IO_PENDING;
            return None;
        }
        Some(reader)
    }

    fn event_handle(&self) -> windows::Win32::Foundation::HANDLE {
        self.event
    }

    fn arm_read(&mut self) -> Result<Option<usize>, ()> {
        use windows::Win32::Foundation::ERROR_IO_PENDING;
        use windows::Win32::Storage::FileSystem::ReadFile;
        use windows::Win32::System::IO::OVERLAPPED;
        use windows::Win32::System::Threading::ResetEvent;

        if self.pending {
            return Ok(None);
        }
        *self.overlapped = OVERLAPPED {
            hEvent: self.event,
            ..Default::default()
        };
        let _ = unsafe { ResetEvent(self.event) };
        let mut nread = 0u32;
        let res = unsafe {
            ReadFile(
                self.file,
                Some(&mut self.buf),
                Some(&mut nread),
                Some(self.overlapped.as_mut()),
            )
        };
        match res {
            Ok(()) => {
                self.pending = false;
                Ok(Some(nread as usize))
            }
            Err(err) if err.code() == ERROR_IO_PENDING.to_hresult() => {
                self.pending = true;
                Ok(None)
            }
            Err(_) => {
                self.pending = false;
                Err(())
            }
        }
    }

    fn drain_ready<F>(&mut self, max_reports: usize, mut on_report: F) -> bool
    where
        F: FnMut(&[u8]),
    {
        use windows::Win32::Foundation::ERROR_IO_INCOMPLETE;
        use windows::Win32::System::IO::GetOverlappedResult;

        for _ in 0..max_reports {
            if self.pending {
                let mut nread = 0u32;
                let res = unsafe {
                    GetOverlappedResult(
                        self.file,
                        self.overlapped.as_ref(),
                        &mut nread,
                        false,
                    )
                };
                match res {
                    Ok(()) => {
                        self.pending = false;
                        let len = (nread as usize).min(self.buf.len());
                        if len > 0 {
                            on_report(&self.buf[..len]);
                        }
                    }
                    Err(err) if err.code() == ERROR_IO_INCOMPLETE.to_hresult() => break,
                    Err(_) => {
                        self.pending = false;
                        return false;
                    }
                }
            }
            match self.arm_read() {
                Ok(Some(n)) => {
                    let len = n.min(self.buf.len());
                    if len > 0 {
                        on_report(&self.buf[..len]);
                    }
                }
                Ok(None) => break,
                Err(()) => return false,
            }
        }
        true
    }
}

impl Drop for OverlappedHidReader {
    fn drop(&mut self) {
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::IO::{CancelIo, GetOverlappedResult};

        if self.pending {
            unsafe {
                let _ = CancelIo(self.file);
                let mut dummy = 0u32;
                let _ = GetOverlappedResult(
                    self.file,
                    self.overlapped.as_ref(),
                    &mut dummy,
                    true,
                );
            }
            self.pending = false;
        }
        unsafe {
            let _ = CloseHandle(self.event);
            let _ = CloseHandle(self.file);
        }
    }
}

enum GamepadDispatchEvent {
    Action(String),
    ControllerConnected,
}

/// Thread-safe Win32 controller hotkey manager.
pub struct GamepadManager {
    core: Arc<Mutex<GamepadEngineCore>>,
    on_action: GamepadActionCallback,
    on_controller_connected: Mutex<Option<GamepadControllerConnectedCallback>>,
    foreground_check: Mutex<Option<GamepadForegroundCheck>>,
    running: Arc<AtomicBool>,
    epoch: Arc<Instant>,
    worker: Mutex<Option<JoinHandle<()>>>,
    dispatcher_tx: Mutex<Option<std::sync::mpsc::Sender<GamepadDispatchEvent>>>,
    dispatcher_thread: Mutex<Option<JoinHandle<()>>>,
    msg_hwnd: Arc<Mutex<Option<isize>>>,
}

impl GamepadManager {
    pub fn new(config: GamepadConfig, on_action: GamepadActionCallback) -> Arc<Self> {
        Arc::new(Self {
            core: Arc::new(Mutex::new(GamepadEngineCore::new(config))),
            on_action,
            on_controller_connected: Mutex::new(None),
            foreground_check: Mutex::new(None),
            running: Arc::new(AtomicBool::new(false)),
            epoch: Arc::new(Instant::now()),
            worker: Mutex::new(None),
            dispatcher_tx: Mutex::new(None),
            dispatcher_thread: Mutex::new(None),
            msg_hwnd: Arc::new(Mutex::new(None)),
        })
    }

    pub fn set_on_controller_connected(&self, cb: GamepadControllerConnectedCallback) {
        if let Ok(mut guard) = self.on_controller_connected.lock() {
            *guard = Some(cb);
        }
    }

    pub fn set_foreground_check(&self, check: GamepadForegroundCheck) {
        if let Ok(mut guard) = self.foreground_check.lock() {
            *guard = Some(check);
        }
    }

    fn now_ms(&self) -> u64 {
        self.epoch.elapsed().as_millis() as u64
    }

    fn is_foreground_active(&self) -> bool {
        self.foreground_check
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|f| f()))
            .unwrap_or(false)
    }

    pub fn update_config(&self, config: GamepadConfig) {
        if let Ok(mut core) = self.core.lock() {
            core.update_config(config);
        }
        self.wake_worker();
    }

    pub fn start_recording(&self, action: &str) -> Result<(), String> {
        let now_ms = self.now_ms();
        let res = self
            .core
            .lock()
            .map_err(|_| "Gamepad state lock poisoned".to_string())?
            .start_recording(action, now_ms);
        self.wake_worker();
        res
    }

    pub fn cancel_recording(&self) {
        if let Ok(mut core) = self.core.lock() {
            core.cancel_recording();
        }
        self.wake_worker();
    }

    pub fn poll_record_status(&self) -> GamepadRecordStatus {
        let now_ms = self.now_ms();
        self.core
            .lock()
            .map(|mut core| core.poll_record_status(now_ms))
            .unwrap_or_else(|_| GamepadRecordStatus {
                state: "idle".to_string(),
                action: None,
                combo: None,
                display: None,
                live_combo: None,
                live_display: None,
                detected_glyph_style: "xbox".to_string(),
            })
    }

    pub fn telemetry_snapshot(&self) -> GamepadTelemetrySnapshot {
        let now_ms = self.now_ms();
        self.core
            .lock()
            .map(|core| core.telemetry_snapshot(now_ms))
            .unwrap_or_else(|_| GamepadTelemetrySnapshot {
                enabled: false,
                hud_safe_area: false,
                glyph_style: "auto".to_string(),
                detected_glyph_style: "xbox".to_string(),
                trigger_threshold: 0.45,
                stick_deadzone: 0.20,
                poll_hz: 0,
                foreground_active: false,
                connected_controllers: Vec::new(),
            })
    }

    /// Start the background XInput + RawInput HID worker thread and non-blocking action dispatcher
    /// (skipped in `GH_DESKTOP_SANDBOX`).
    pub fn start(self: &Arc<Self>) {
        if crate::runtime::is_desktop_sandbox_env() {
            return;
        }
        if self.running.swap(true, Ordering::SeqCst) {
            return;
        }

        let (tx, rx) = std::sync::mpsc::channel::<GamepadDispatchEvent>();
        let running_disp = Arc::clone(&self.running);
        let on_action_disp = Arc::clone(&self.on_action);
        let me_disp = Arc::downgrade(self);
        match std::thread::Builder::new()
            .name("gh-gamepad-dispatch".into())
            .spawn(move || {
                while let Ok(evt) = rx.recv() {
                    if !running_disp.load(Ordering::Acquire) {
                        break;
                    }
                    match evt {
                        GamepadDispatchEvent::Action(act) => on_action_disp(&act),
                        GamepadDispatchEvent::ControllerConnected => {
                            if let Some(mgr) = me_disp.upgrade()
                                && let Some(cb) = mgr
                                    .on_controller_connected
                                    .lock()
                                    .ok()
                                    .and_then(|g| g.clone())
                            {
                                cb();
                            }
                        }
                    }
                }
            }) {
            Ok(h) => {
                if let Ok(mut guard) = self.dispatcher_tx.lock() {
                    *guard = Some(tx);
                }
                if let Ok(mut guard) = self.dispatcher_thread.lock() {
                    *guard = Some(h);
                }
            }
            Err(_) => {
                self.running.store(false, Ordering::SeqCst);
                return;
            }
        }

        let me = Arc::clone(self);
        match std::thread::Builder::new()
            .name("gh-gamepad".into())
            .spawn(move || me.worker_loop())
        {
            Ok(handle) => {
                if let Ok(mut guard) = self.worker.lock() {
                    *guard = Some(handle);
                }
            }
            Err(_) => {
                self.running.store(false, Ordering::SeqCst);
                let _ = self.dispatcher_tx.lock().ok().and_then(|mut g| g.take());
                if let Some(h) = self.dispatcher_thread.lock().ok().and_then(|mut g| g.take()) {
                    let _ = h.join();
                }
            }
        }
    }

    /// Stop background threads cleanly (never holds a mutex across join).
    pub fn stop(&self) {
        self.running.store(false, Ordering::SeqCst);
        let _ = self.dispatcher_tx.lock().ok().and_then(|mut g| g.take());
        self.wake_worker();
        let worker = self.worker.lock().ok().and_then(|mut g| g.take());
        if let Some(h) = worker {
            let _ = h.join();
        }
        let disp = self.dispatcher_thread.lock().ok().and_then(|mut g| g.take());
        if let Some(h) = disp {
            let _ = h.join();
        }
    }

    fn wake_worker(&self) {
        use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
        use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};
        const WM_APP_WAKE: u32 = WM_APP + 1;
        if let Ok(guard) = self.msg_hwnd.lock()
            && let Some(raw) = *guard
            && raw != 0
        {
            let _ = unsafe { PostMessageW(Some(HWND(raw as *mut _)), WM_APP_WAKE, WPARAM(0), LPARAM(0)) };
        }
    }

    fn dispatch_actions(&self, actions: Vec<String>) {
        if actions.is_empty() {
            return;
        }
        if let Ok(guard) = self.dispatcher_tx.lock()
            && let Some(ref tx) = *guard
        {
            for act in actions {
                let _ = tx.send(GamepadDispatchEvent::Action(act));
            }
        }
    }

    fn notify_connected_transition(&self, prev_count: usize, new_count: usize) {
        if prev_count == 0
            && new_count > 0
            && let Ok(guard) = self.dispatcher_tx.lock()
            && let Some(ref tx) = *guard
        {
            let _ = tx.send(GamepadDispatchEvent::ControllerConnected);
        }
    }

    fn register_raw_hid_entry(&self, handle_key: usize, entry: &RawHidDeviceEntry, now_ms: u64) {
        let mut prev_count = 0usize;
        let mut new_count = 0usize;
        if let Ok(mut core) = self.core.lock() {
            prev_count = core.connected_count();
            core.register_connected_device(
                DeviceKey::RawHid(handle_key),
                GamepadBackend::RawInputHid,
                &entry.vid_pid,
                None,
                "rawinput_idle",
                entry.glyph,
                now_ms,
            );
            new_count = core.connected_count();
        }
        self.notify_connected_transition(prev_count, new_count);
    }

    fn try_register_vacant_raw_hid(
        &self,
        raw_devices: &mut HashMap<usize, RawHidDeviceEntry>,
        handle_key: usize,
        raw_handle: *mut std::ffi::c_void,
        db: &GamepadDb,
        now_ms: u64,
    ) {
        if let std::collections::hash_map::Entry::Vacant(slot) = raw_devices.entry(handle_key) {
            let kb_ids = collect_keyboard_vid_pids();
            if let Some(entry) = inspect_raw_hid_device(raw_handle, db, &kb_ids) {
                self.register_raw_hid_entry(handle_key, &entry, now_ms);
                slot.insert(entry);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn process_raw_hid_report(
        &self,
        handle_key: usize,
        vid: u16,
        pid: u16,
        vid_pid: &str,
        glyph: GamepadGlyphStyle,
        generic_desc: Option<&GenericHidDescriptor>,
        db: &GamepadDb,
        report: &[u8],
        now_ms: u64,
        fg_active: bool,
        scratch_report: &mut Vec<u8>,
    ) {
        let threshold = self
            .core
            .lock()
            .map(|c| c.config().trigger_threshold)
            .unwrap_or(0.45);
        let decoded = decode_known_hid_report(vid, pid, report, threshold).or_else(|| {
            generic_desc.and_then(|d| {
                d.decode_with_db(vid, pid, report, db, threshold, scratch_report)
            })
        });
        if let Some(st) = decoded {
            let mut prev_count = 0usize;
            let mut new_count = 0usize;
            let actions = self
                .core
                .lock()
                .map(|mut core| {
                    prev_count = core.connected_count();
                    let out = core.update_device(
                        DeviceKey::RawHid(handle_key),
                        GamepadBackend::RawInputHid,
                        vid_pid,
                        None,
                        st.protocol,
                        glyph,
                        st.button_mask,
                        st.lt,
                        st.rt,
                        now_ms,
                        fg_active,
                    );
                    new_count = core.connected_count();
                    out
                })
                .unwrap_or_default();
            self.notify_connected_transition(prev_count, new_count);
            self.dispatch_actions(actions);
        }
    }

    fn worker_loop(self: Arc<Self>) {
        use std::ffi::c_void;
        use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, WPARAM};
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows::Win32::UI::Input::XboxController::{
            XINPUT_STATE, XInputGetState,
        };
        use windows::Win32::UI::Input::{
            HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER, RID_INPUT,
            RIDEV_DEVNOTIFY, RIDEV_INPUTSINK, RIM_TYPEHID, RegisterRawInputDevices,
            GetRawInputData,
        };
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, HWND_MESSAGE, MSG,
            PM_REMOVE, PeekMessageW, RegisterClassW, TranslateMessage, WM_INPUT,
            WM_INPUT_DEVICE_CHANGE, WNDCLASSW,
        };
        use windows::Win32::UI::WindowsAndMessaging::{MsgWaitForMultipleObjects, QS_ALLINPUT};

        const GIDC_ARRIVAL: usize = 1;
        const GIDC_REMOVAL: usize = 2;
        const WM_APP_WAKE: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 1;
        const FG_REFRESH_INTERVAL: Duration = Duration::from_millis(100);

        unsafe extern "system" fn msg_wnd_proc(
            hwnd: HWND,
            msg: u32,
            wparam: WPARAM,
            lparam: LPARAM,
        ) -> LRESULT {
            unsafe { windows::Win32::UI::WindowsAndMessaging::DefWindowProcW(hwnd, msg, wparam, lparam) }
        }

        let db = GamepadDb::load_default();
        let mut raw_devices: HashMap<usize, RawHidDeviceEntry> = HashMap::new();
        let mut xinput_connected = [false; 4];
        let mut raw_buf_u64: Vec<u64> = Vec::with_capacity(64);
        let mut scratch_report: Vec<u8> = Vec::with_capacity(128);
        let mut wait_handles: Vec<HANDLE> = Vec::with_capacity(16);
        let mut disconnected_raw: Vec<usize> = Vec::new();
        let mut cached_fg_active = false;
        let mut next_fg_refresh = Instant::now();
        let mut next_xinput_poll = Instant::now();

        let class_name = windows::core::w!("GenshinHelperGamepadMsg");
        let hinstance = unsafe { GetModuleHandleW(None).ok().map(Into::into) };
        let wc = WNDCLASSW {
            lpfnWndProc: Some(msg_wnd_proc),
            hInstance: hinstance.unwrap_or_default(),
            lpszClassName: class_name,
            ..Default::default()
        };
        unsafe {
            RegisterClassW(&wc);
        }

        let hwnd = unsafe {
            CreateWindowExW(
                Default::default(),
                class_name,
                windows::core::w!("GH_Gamepad"),
                Default::default(),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                hinstance,
                None,
            )
        }
        .ok();

        if let Some(h) = hwnd {
            if let Ok(mut guard) = self.msg_hwnd.lock() {
                *guard = Some(h.0 as isize);
            }
            let rids = [
                RAWINPUTDEVICE {
                    usUsagePage: 0x01,
                    usUsage: 0x05, // Gamepad
                    dwFlags: RIDEV_INPUTSINK | RIDEV_DEVNOTIFY,
                    hwndTarget: h,
                },
                RAWINPUTDEVICE {
                    usUsagePage: 0x01,
                    usUsage: 0x04, // Joystick
                    dwFlags: RIDEV_INPUTSINK | RIDEV_DEVNOTIFY,
                    hwndTarget: h,
                },
            ];
            if unsafe { RegisterRawInputDevices(&rids, size_of::<RAWINPUTDEVICE>() as u32) }.is_ok() {
                refresh_raw_device_catalog(&mut raw_devices, &db);
                let init_ms = self.now_ms();
                for (&handle_key, dev) in &raw_devices {
                    self.register_raw_hid_entry(handle_key, dev, init_ms);
                }
            }
        }

        while self.running.load(Ordering::SeqCst) {
            let now_inst = Instant::now();
            let now_ms = self.now_ms();
            let mut wake_requested = false;
            let mut should_stream = self
                .core
                .lock()
                .map(|c| c.config().enabled || c.is_recording())
                .unwrap_or(false);

            if now_inst >= next_fg_refresh {
                cached_fg_active = self.is_foreground_active();
                next_fg_refresh = now_inst + FG_REFRESH_INTERVAL;
            }
            let mut fg_active = cached_fg_active;

            // 1. Poll RawInput messages cleanly (device arrival/removal, wakeups, and fallback WM_INPUT).
            if let Some(_h) = hwnd {
                let mut msg = MSG::default();
                while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() } {
                    match msg.message {
                        WM_APP_WAKE => {
                            wake_requested = true;
                        }
                        WM_INPUT_DEVICE_CHANGE => {
                            wake_requested = true;
                            let handle_key = msg.lParam.0 as usize;
                            match msg.wParam.0 {
                                GIDC_ARRIVAL => {
                                    self.try_register_vacant_raw_hid(
                                        &mut raw_devices,
                                        handle_key,
                                        msg.lParam.0 as *mut c_void,
                                        &db,
                                        now_ms,
                                    );
                                }
                                GIDC_REMOVAL => {
                                    raw_devices.remove(&handle_key);
                                    if let Ok(mut core) = self.core.lock() {
                                        core.remove_device(DeviceKey::RawHid(handle_key), now_ms);
                                    }
                                }
                                _ => {}
                            }
                        }
                        WM_INPUT => {
                            let hraw = HRAWINPUT(msg.lParam.0 as *mut c_void);
                            let mut cb_size = 0u32;
                            let hdr_size = size_of::<RAWINPUTHEADER>() as u32;
                            let res0 = unsafe {
                                GetRawInputData(hraw, RID_INPUT, None, &mut cb_size, hdr_size)
                            };
                            if res0 == 0 && cb_size > 0 && cb_size <= 16384 {
                                let needed_u64 = (cb_size as usize).div_ceil(8);
                                if raw_buf_u64.len() < needed_u64 {
                                    raw_buf_u64.resize(needed_u64, 0);
                                }
                                let copied = unsafe {
                                    GetRawInputData(
                                        hraw,
                                        RID_INPUT,
                                        Some(raw_buf_u64.as_mut_ptr() as *mut c_void),
                                        &mut cb_size,
                                        hdr_size,
                                    )
                                };
                                if copied != u32::MAX && (copied as usize) >= size_of::<RAWINPUTHEADER>() {
                                    let raw_ptr = raw_buf_u64.as_ptr() as *const RAWINPUT;
                                    let header = unsafe { (*raw_ptr).header };
                                    if header.dwType == RIM_TYPEHID.0 && !header.hDevice.is_invalid() {
                                        let handle_key = header.hDevice.0 as usize;
                                        self.try_register_vacant_raw_hid(
                                            &mut raw_devices,
                                            handle_key,
                                            header.hDevice.0,
                                            &db,
                                            now_ms,
                                        );
                                        if should_stream
                                            && let Some(dev) = raw_devices.get(&handle_key)
                                            && dev.reader.is_none()
                                        {
                                            let base_offset = std::mem::offset_of!(RAWINPUT, data.hid.bRawData);
                                            if (copied as usize) >= base_offset {
                                                let hid_header = unsafe { &(*raw_ptr).data.hid };
                                                let report_len = hid_header.dwSizeHid as usize;
                                                let report_count = hid_header.dwCount as usize;
                                                let total_needed = base_offset.saturating_add(report_len.saturating_mul(report_count));
                                                let raw_bytes = unsafe {
                                                    std::slice::from_raw_parts(
                                                        raw_buf_u64.as_ptr() as *const u8,
                                                        copied as usize,
                                                    )
                                                };
                                                if report_len > 0 && total_needed <= raw_bytes.len() {
                                                    for idx in 0..report_count {
                                                        let start = base_offset + idx * report_len;
                                                        let report = &raw_bytes[start..start + report_len];
                                                        self.process_raw_hid_report(
                                                            handle_key,
                                                            dev.vid,
                                                            dev.pid,
                                                            &dev.vid_pid,
                                                            dev.glyph,
                                                            dev.generic_desc.as_ref(),
                                                            &db,
                                                            report,
                                                            now_ms,
                                                            fg_active,
                                                            &mut scratch_report,
                                                        );
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            unsafe {
                                let _ = DefWindowProcW(msg.hwnd, msg.message, msg.wParam, msg.lParam);
                            }
                        }
                        _ => unsafe {
                            let _ = TranslateMessage(&msg);
                            DispatchMessageW(&msg);
                        },
                    }
                }
            }

            if wake_requested {
                cached_fg_active = self.is_foreground_active();
                next_fg_refresh = Instant::now() + FG_REFRESH_INTERVAL;
                fg_active = cached_fg_active;
                should_stream = self
                    .core
                    .lock()
                    .map(|c| c.config().enabled || c.is_recording())
                    .unwrap_or(false);
            }

            // Lazily open OverlappedHidReader handles only while active or recording, and close
            // immediately when disabled (zero idle CreateFileW handles on user peripherals).
            sync_raw_hid_readers(&mut raw_devices, should_stream);

            // 1b. Drain non-blocking shared overlapped HID streams (works reliably even when Win11 withholds background WM_INPUT).
            if should_stream {
                disconnected_raw.clear();
                for (&handle_key, dev) in &mut raw_devices {
                    let vid = dev.vid;
                    let pid = dev.pid;
                    let vid_pid = dev.vid_pid.clone();
                    let glyph = dev.glyph;
                    let generic_desc = dev.generic_desc.clone();
                    let Some(reader) = dev.reader.as_mut() else {
                        continue;
                    };
                    let ok = reader.drain_ready(16, |report| {
                        self.process_raw_hid_report(
                            handle_key,
                            vid,
                            pid,
                            &vid_pid,
                            glyph,
                            generic_desc.as_ref(),
                            &db,
                            report,
                            now_ms,
                            fg_active,
                            &mut scratch_report,
                        );
                    });
                    if !ok {
                        disconnected_raw.push(handle_key);
                    }
                }
                for handle_key in disconnected_raw.drain(..) {
                    raw_devices.remove(&handle_key);
                    if let Ok(mut core) = self.core.lock() {
                        core.remove_device(DeviceKey::RawHid(handle_key), now_ms);
                    }
                }
            }

            // 2. Poll all 4 XInput slots (0..4) only when due (prevents 1000Hz storm when HID streams).
            let poll_due = wake_requested || Instant::now() >= next_xinput_poll;
            if poll_due {
                for (slot_idx, was_connected) in xinput_connected.iter_mut().enumerate() {
                    let mut xstate = XINPUT_STATE::default();
                    let rc = unsafe { XInputGetState(slot_idx as u32, &mut xstate) };
                    if rc == 0 {
                        *was_connected = true;
                        let mask = xinput_buttons_to_mask(xstate.Gamepad.wButtons.0);
                        let lt = f32::from(xstate.Gamepad.bLeftTrigger) / 255.0;
                        let rt = f32::from(xstate.Gamepad.bRightTrigger) / 255.0;
                        let mut prev_count = 0usize;
                        let mut new_count = 0usize;
                        let actions = self
                            .core
                            .lock()
                            .map(|mut core| {
                                prev_count = core.connected_count();
                                let out = core.update_device(
                                    DeviceKey::XInput(slot_idx as u8),
                                    GamepadBackend::XInput,
                                    "045E:028E",
                                    Some(slot_idx as u8),
                                    "xinput_1_4",
                                    GamepadGlyphStyle::Xbox,
                                    mask,
                                    lt,
                                    rt,
                                    now_ms,
                                    fg_active,
                                );
                                new_count = core.connected_count();
                                out
                            })
                            .unwrap_or_default();
                        self.notify_connected_transition(prev_count, new_count);
                        self.dispatch_actions(actions);
                    } else if *was_connected {
                        *was_connected = false;
                        if let Ok(mut core) = self.core.lock() {
                            core.remove_device(DeviceKey::XInput(slot_idx as u8), now_ms);
                        }
                    }
                }
            }

            // 3. Adaptive sleep using MsgWaitForMultipleObjects (instant wakeup on WM_INPUT/device arrival).
            let (sleep_ms, _poll_hz) = {
                if let Ok(mut core) = self.core.lock() {
                    let connected = core.connected_count() > 0;
                    let rec = core.is_recording();
                    let active_mode = rec || (core.config().enabled && fg_active && connected);
                    let (ms, hz) = if active_mode {
                        (ACTIVE_POLL_INTERVAL_MS, 60u32)
                    } else if connected {
                        (BACKGROUND_POLL_INTERVAL_MS, 4u32)
                    } else {
                        (IDLE_POLL_INTERVAL_MS, 1u32)
                    };
                    core.set_poll_metrics(hz, fg_active);
                    (ms as u32, hz)
                } else {
                    (IDLE_POLL_INTERVAL_MS as u32, 1u32)
                }
            };
            if poll_due {
                next_xinput_poll = Instant::now() + Duration::from_millis(u64::from(sleep_ms));
            }
            let wait_ms = next_xinput_poll
                .saturating_duration_since(Instant::now())
                .as_millis()
                .min(u128::from(sleep_ms))
                .max(1) as u32;

            wait_handles.clear();
            for dev in raw_devices.values() {
                if let Some(ref reader) = dev.reader
                    && wait_handles.len() < 63
                {
                    wait_handles.push(reader.event_handle());
                }
            }

            if hwnd.is_some() || !wait_handles.is_empty() {
                let slice = if wait_handles.is_empty() {
                    None
                } else {
                    Some(wait_handles.as_slice())
                };
                unsafe {
                    let _ = MsgWaitForMultipleObjects(slice, false, wait_ms, QS_ALLINPUT);
                }
            } else {
                std::thread::sleep(Duration::from_millis(u64::from(wait_ms)));
            }
        }

        if let Ok(mut guard) = self.msg_hwnd.lock() {
            *guard = None;
        }
        if let Some(h) = hwnd {
            unsafe {
                let _ = DestroyWindow(h);
            }
        }
    }
}

impl Drop for GamepadManager {
    fn drop(&mut self) {
        self.stop();
    }
}

fn query_raw_device_path(hdev: windows::Win32::Foundation::HANDLE) -> Option<String> {
    use std::ffi::c_void;
    use windows::Win32::UI::Input::{GetRawInputDeviceInfoW, RIDI_DEVICENAME};

    let mut name_chars = 0u32;
    unsafe {
        GetRawInputDeviceInfoW(Some(hdev), RIDI_DEVICENAME, None, &mut name_chars);
    }
    if name_chars == 0 || name_chars >= 1024 {
        return None;
    }
    let mut wide = vec![0u16; name_chars as usize];
    let rc_name = unsafe {
        GetRawInputDeviceInfoW(
            Some(hdev),
            RIDI_DEVICENAME,
            Some(wide.as_mut_ptr().cast::<c_void>()),
            &mut name_chars,
        )
    };
    if rc_name == u32::MAX {
        return None;
    }
    let len = wide.iter().position(|&c| c == 0).unwrap_or(wide.len());
    let path = String::from_utf16_lossy(&wide[..len]);
    if path.is_empty() { None } else { Some(path) }
}

fn collect_keyboard_vid_pids() -> HashSet<(u16, u16)> {
    use windows::Win32::UI::Input::{GetRawInputDeviceList, RAWINPUTDEVICELIST, RIM_TYPEKEYBOARD};

    let mut out = HashSet::new();
    let mut count = 0u32;
    let elem_size = size_of::<RAWINPUTDEVICELIST>() as u32;
    if unsafe { GetRawInputDeviceList(None, &mut count, elem_size) } == u32::MAX || count == 0 {
        return out;
    }
    let mut list = vec![RAWINPUTDEVICELIST::default(); count as usize];
    let got = unsafe { GetRawInputDeviceList(Some(list.as_mut_ptr()), &mut count, elem_size) };
    if got == u32::MAX {
        return out;
    }
    for dev in list.into_iter().take(got as usize) {
        if dev.dwType == RIM_TYPEKEYBOARD
            && !dev.hDevice.is_invalid()
            && let Some(path) = query_raw_device_path(dev.hDevice)
            && let Some((vid, pid)) = parse_vid_pid_from_raw_device_path(&path)
        {
            out.insert((vid, pid));
        }
    }
    out
}

fn sync_raw_hid_readers(raw_devices: &mut HashMap<usize, RawHidDeviceEntry>, should_stream: bool) {
    for dev in raw_devices.values_mut() {
        if !should_stream {
            dev.reader = None;
            dev.reader_open_attempted = false;
        } else if dev.reader.is_none() && !dev.reader_open_attempted {
            dev.reader_open_attempted = true;
            if let Some(ref path) = dev.device_path {
                dev.reader = OverlappedHidReader::open(path, dev.report_len);
            }
        }
    }
}

fn inspect_raw_hid_device(
    raw_handle: *mut std::ffi::c_void,
    db: &GamepadDb,
    keyboard_vid_pids: &HashSet<(u16, u16)>,
) -> Option<RawHidDeviceEntry> {
    use std::ffi::c_void;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::UI::Input::{
        GetRawInputDeviceInfoW, RID_DEVICE_INFO, RIDI_DEVICEINFO, RIDI_PREPARSEDDATA, RIM_TYPEHID,
    };

    if raw_handle.is_null() {
        return None;
    }
    let hdev = HANDLE(raw_handle);

    let mut info = RID_DEVICE_INFO {
        cbSize: size_of::<RID_DEVICE_INFO>() as u32,
        ..Default::default()
    };
    let mut info_size = info.cbSize;
    let rc_info = unsafe {
        GetRawInputDeviceInfoW(
            Some(hdev),
            RIDI_DEVICEINFO,
            Some((&mut info as *mut RID_DEVICE_INFO).cast::<c_void>()),
            &mut info_size,
        )
    };
    if rc_info == u32::MAX || info.dwType != RIM_TYPEHID {
        return None;
    }
    let hid = unsafe { info.Anonymous.hid };
    if hid.usUsagePage != 0x01 || !matches!(hid.usUsage, 0x04 | 0x05) {
        return None;
    }

    // Check RawInput path solely for Microsoft `IG_` XInput mirror exclusion and
    // transient shared-read Overlapped HID opening (never persisted or logged).
    let device_path = query_raw_device_path(hdev);
    if device_path.as_deref().is_some_and(is_xinput_raw_device_path) {
        return None;
    }

    let vid = hid.dwVendorId as u16;
    let pid = hid.dwProductId as u16;

    let mut preparsed_size = 0u32;
    unsafe {
        GetRawInputDeviceInfoW(Some(hdev), RIDI_PREPARSEDDATA, None, &mut preparsed_size);
    }
    let generic_desc = if preparsed_size > 0 && preparsed_size <= 65536 {
        let mut bytes = vec![0u8; preparsed_size as usize];
        let rc_pp = unsafe {
            GetRawInputDeviceInfoW(
                Some(hdev),
                RIDI_PREPARSEDDATA,
                Some(bytes.as_mut_ptr().cast::<c_void>()),
                &mut preparsed_size,
            )
        };
        if rc_pp != u32::MAX {
            GenericHidDescriptor::from_preparsed_bytes(bytes)
        } else {
            None
        }
    } else {
        None
    };

    if should_ignore_raw_hid_device(
        vid,
        pid,
        device_path.as_deref(),
        generic_desc.as_ref(),
        db,
        keyboard_vid_pids,
    )
    .is_some()
    {
        return None;
    }

    let report_len = generic_desc
        .as_ref()
        .map(|d| d.input_report_len())
        .unwrap_or(64);

    Some(RawHidDeviceEntry {
        vid,
        pid,
        vid_pid: format_vid_pid(vid, pid),
        glyph: infer_glyph_family(vid, pid),
        device_path,
        report_len,
        generic_desc,
        reader_open_attempted: false,
        reader: None,
    })
}

fn refresh_raw_device_catalog(raw_devices: &mut HashMap<usize, RawHidDeviceEntry>, db: &GamepadDb) {
    use windows::Win32::UI::Input::{
        GetRawInputDeviceList, RAWINPUTDEVICELIST, RIM_TYPEHID, RIM_TYPEKEYBOARD,
    };

    let mut count = 0u32;
    let elem_size = size_of::<RAWINPUTDEVICELIST>() as u32;
    if unsafe { GetRawInputDeviceList(None, &mut count, elem_size) } == u32::MAX || count == 0 {
        return;
    }
    let mut list = vec![RAWINPUTDEVICELIST::default(); count as usize];
    let got = unsafe { GetRawInputDeviceList(Some(list.as_mut_ptr()), &mut count, elem_size) };
    if got == u32::MAX {
        return;
    }
    let slice = &list[..got as usize];
    let mut keyboard_vid_pids = HashSet::new();
    for dev in slice {
        if dev.dwType == RIM_TYPEKEYBOARD
            && !dev.hDevice.is_invalid()
            && let Some(path) = query_raw_device_path(dev.hDevice)
            && let Some((vid, pid)) = parse_vid_pid_from_raw_device_path(&path)
        {
            keyboard_vid_pids.insert((vid, pid));
        }
    }
    for dev in slice {
        if dev.dwType == RIM_TYPEHID && !dev.hDevice.is_invalid() {
            let key = dev.hDevice.0 as usize;
            if !raw_devices.contains_key(&key)
                && let Some(entry) = inspect_raw_hid_device(dev.hDevice.0, db, &keyboard_vid_pids)
            {
                raw_devices.insert(key, entry);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn config_with_bindings(pairs: &[(&str, &str)]) -> GamepadConfig {
        let mut bindings = BTreeMap::new();
        for &(k, v) in pairs {
            bindings.insert(k.to_string(), v.to_string());
        }
        GamepadConfig {
            enabled: true,
            bindings,
            ..GamepadConfig::default()
        }
    }

    #[test]
    fn chord_specificity_prefers_r3_plus_dpad_up_over_single_dpad_up() {
        let cfg = config_with_bindings(&[
            ("nav_mark", "r3+dpad_up"),
            ("nav_next", "dpad_up"),
        ]);
        let mut core = GamepadEngineCore::new(cfg);

        // Hold R3 first -> nothing fires.
        let r1 = core.update_device(
            DeviceKey::XInput(0),
            GamepadBackend::XInput,
            "045E:028E",
            Some(0),
            "xinput_1_4",
            GamepadGlyphStyle::Xbox,
            GamepadButton::R3.bit(),
            0.0,
            0.0,
            1000,
            true,
        );
        assert!(r1.is_empty());

        // Press DpadUp while holding R3 -> only nav_mark fires, NOT nav_next!
        let r2 = core.update_device(
            DeviceKey::XInput(0),
            GamepadBackend::XInput,
            "045E:028E",
            Some(0),
            "xinput_1_4",
            GamepadGlyphStyle::Xbox,
            GamepadButton::R3.bit() | GamepadButton::DpadUp.bit(),
            0.0,
            0.0,
            1020,
            true,
        );
        assert_eq!(r2, vec!["nav_mark".to_string()]);

        // Releasing R3 while still holding DpadUp must NOT fire nav_next.
        let r3 = core.update_device(
            DeviceKey::XInput(0),
            GamepadBackend::XInput,
            "045E:028E",
            Some(0),
            "xinput_1_4",
            GamepadGlyphStyle::Xbox,
            GamepadButton::DpadUp.bit(),
            0.0,
            0.0,
            1050,
            true,
        );
        assert!(r3.is_empty());
    }

    #[test]
    fn analog_trigger_hysteresis_prevents_jitter_chatter() {
        let cfg = config_with_bindings(&[("nav_mark", "rt")]);
        let mut core = GamepadEngineCore::new(cfg);

        // Below 0.45 threshold -> off.
        assert!(
            core.update_device(
                DeviceKey::XInput(0),
                GamepadBackend::XInput,
                "045E:028E",
                Some(0),
                "xinput_1_4",
                GamepadGlyphStyle::Xbox,
                0,
                0.0,
                0.40,
                1000,
                true,
            )
            .is_empty()
        );

        // Crosses 0.45 -> fires once.
        let fired = core.update_device(
            DeviceKey::XInput(0),
            GamepadBackend::XInput,
            "045E:028E",
            Some(0),
            "xinput_1_4",
            GamepadGlyphStyle::Xbox,
            0,
            0.0,
            0.52,
            1020,
            true,
        );
        assert_eq!(fired, vec!["nav_mark".to_string()]);

        // Jitters down to 0.40 (above release threshold 0.38) -> stays latched!
        assert!(
            core.update_device(
                DeviceKey::XInput(0),
                GamepadBackend::XInput,
                "045E:028E",
                Some(0),
                "xinput_1_4",
                GamepadGlyphStyle::Xbox,
                0,
                0.0,
                0.40,
                1040,
                true,
            )
            .is_empty()
        );

        // Rises back to 0.55 -> must NOT double-fire because hysteresis kept it active!
        assert!(
            core.update_device(
                DeviceKey::XInput(0),
                GamepadBackend::XInput,
                "045E:028E",
                Some(0),
                "xinput_1_4",
                GamepadGlyphStyle::Xbox,
                0,
                0.0,
                0.55,
                1200,
                true,
            )
            .is_empty()
        );

        // Drops below release threshold -> unlatches.
        assert!(
            core.update_device(
                DeviceKey::XInput(0),
                GamepadBackend::XInput,
                "045E:028E",
                Some(0),
                "xinput_1_4",
                GamepadGlyphStyle::Xbox,
                0,
                0.0,
                0.20,
                1250,
                true,
            )
            .is_empty()
        );

        // Press again after guard -> fires cleanly.
        let refired = core.update_device(
            DeviceKey::XInput(0),
            GamepadBackend::XInput,
            "045E:028E",
            Some(0),
            "xinput_1_4",
            GamepadGlyphStyle::Xbox,
            0,
            0.0,
            0.60,
            1400,
            true,
        );
        assert_eq!(refired, vec!["nav_mark".to_string()]);
    }

    #[test]
    fn multi_slot_slot1_works_and_disconnect_prevents_stuck_combo() {
        let cfg = config_with_bindings(&[("nav_mark", "r3+dpad_up")]);
        let mut core = GamepadEngineCore::new(cfg);

        // Slot 0 present idle; Slot 1 holds R3 then abruptly disconnects!
        core.update_device(
            DeviceKey::XInput(0),
            GamepadBackend::XInput,
            "045E:028E",
            Some(0),
            "xinput_1_4",
            GamepadGlyphStyle::Xbox,
            0,
            0.0,
            0.0,
            1000,
            true,
        );
        core.update_device(
            DeviceKey::XInput(1),
            GamepadBackend::XInput,
            "045E:028E",
            Some(1),
            "xinput_1_4",
            GamepadGlyphStyle::Xbox,
            GamepadButton::R3.bit(),
            0.0,
            0.0,
            1010,
            true,
        );
        core.remove_device(DeviceKey::XInput(1), 1020);
        assert_eq!(core.connected_count(), 1);

        // Pressing only DpadUp on Slot 0 must NOT trigger r3+dpad_up!
        let r = core.update_device(
            DeviceKey::XInput(0),
            GamepadBackend::XInput,
            "045E:028E",
            Some(0),
            "xinput_1_4",
            GamepadGlyphStyle::Xbox,
            GamepadButton::DpadUp.bit(),
            0.0,
            0.0,
            1040,
            true,
        );
        assert!(r.is_empty());
    }

    #[test]
    fn foreground_gate_blocks_dispatch_when_inactive() {
        let cfg = config_with_bindings(&[("nav_mark", "r3+dpad_up")]);
        let mut core = GamepadEngineCore::new(cfg);
        let r = core.update_device(
            DeviceKey::XInput(0),
            GamepadBackend::XInput,
            "045E:028E",
            Some(0),
            "xinput_1_4",
            GamepadGlyphStyle::Xbox,
            GamepadButton::R3.bit() | GamepadButton::DpadUp.bit(),
            0.0,
            0.0,
            1000,
            false,
        );
        assert!(r.is_empty());
    }

    #[test]
    fn record_session_captures_peak_chord_on_release_and_displays_ps_glyphs() {
        let cfg = GamepadConfig::default();
        let mut core = GamepadEngineCore::new(cfg);

        // Connect a PlayStation DualSense device first so Auto detects PS glyphs.
        core.update_device(
            DeviceKey::RawHid(99),
            GamepadBackend::RawInputHid,
            "054C:0CE6",
            None,
            "dualsense_usb_01",
            GamepadGlyphStyle::PlayStation,
            0,
            0.0,
            0.0,
            1000,
            true,
        );
        core.start_recording("nav_mark", 1010).unwrap();

        // Press R3 then DpadUp, then release R3, then release all.
        core.update_device(
            DeviceKey::RawHid(99),
            GamepadBackend::RawInputHid,
            "054C:0CE6",
            None,
            "dualsense_usb_01",
            GamepadGlyphStyle::PlayStation,
            GamepadButton::R3.bit(),
            0.0,
            0.0,
            1020,
            false,
        );
        core.update_device(
            DeviceKey::RawHid(99),
            GamepadBackend::RawInputHid,
            "054C:0CE6",
            None,
            "dualsense_usb_01",
            GamepadGlyphStyle::PlayStation,
            GamepadButton::R3.bit() | GamepadButton::DpadUp.bit(),
            0.0,
            0.0,
            1040,
            false,
        );
        let mid = core.poll_record_status(1045);
        assert_eq!(mid.state, "listening");
        assert_eq!(mid.live_display.as_deref(), Some("R3 + D-Up"));

        // Release all -> Captured!
        core.update_device(
            DeviceKey::RawHid(99),
            GamepadBackend::RawInputHid,
            "054C:0CE6",
            None,
            "dualsense_usb_01",
            GamepadGlyphStyle::PlayStation,
            0,
            0.0,
            0.0,
            1080,
            false,
        );
        let done = core.poll_record_status(1090);
        assert_eq!(done.state, "captured");
        assert_eq!(done.combo.as_deref(), Some("r3+dpad_up"));
        assert_eq!(done.display.as_deref(), Some("R3 + D-Up"));
        assert_eq!(done.detected_glyph_style, "playstation");
    }

    #[test]
    fn xinput_mask_conversion_covers_face_and_shoulders() {
        let mask = xinput_buttons_to_mask(
            XINPUT_GAMEPAD_A | XINPUT_GAMEPAD_RIGHT_THUMB | XINPUT_GAMEPAD_LEFT_SHOULDER,
        );
        assert_ne!(mask & GamepadButton::South.bit(), 0);
        assert_ne!(mask & GamepadButton::R3.bit(), 0);
        assert_ne!(mask & GamepadButton::Lb.bit(), 0);
        assert_eq!(mask & GamepadButton::North.bit(), 0);
    }

    #[test]
    fn sync_raw_hid_readers_stays_closed_when_idle_and_marks_attempted_when_active() {
        let mut map = HashMap::new();
        map.insert(
            1usize,
            RawHidDeviceEntry {
                vid: 0x054C,
                pid: 0x0CE6,
                vid_pid: "054C:0CE6".to_string(),
                glyph: GamepadGlyphStyle::PlayStation,
                device_path: None,
                report_len: 64,
                generic_desc: None,
                reader_open_attempted: false,
                reader: None,
            },
        );
        sync_raw_hid_readers(&mut map, false);
        assert!(!map[&1].reader_open_attempted);
        assert!(map[&1].reader.is_none());

        sync_raw_hid_readers(&mut map, true);
        assert!(map[&1].reader_open_attempted);

        sync_raw_hid_readers(&mut map, false);
        assert!(!map[&1].reader_open_attempted);
    }
}
