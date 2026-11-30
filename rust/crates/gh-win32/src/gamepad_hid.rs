//! Windows RawInput HID controller decoders and device classification helpers.
//!
//! Includes byte-exact decoders for Sony DualSense (USB `0x01` 64B, Bluetooth
//! Extended `0x31` 78B, Bluetooth Simple `0x01` 10B), Sony DualShock 4 (USB/Simple
//! `0x01`, Bluetooth `0x11`), and Nintendo Switch Pro (`0x30`, `0x3F`), plus a
//! fallback `HidP_*` + `SDL_GameControllerDB` extractor for other HID controllers.

use std::collections::HashSet;

use gh_core::gamepad::{GamepadButton, GamepadGlyphStyle};

use crate::gamepad_db::GamepadDb;

pub const VID_MICROSOFT: u16 = 0x045E;
pub const VID_SONY: u16 = 0x054C;
pub const VID_NINTENDO: u16 = 0x057E;

pub const PID_DS4_V1: u16 = 0x05C4;
pub const PID_DS4_V2: u16 = 0x09CC;
pub const PID_DS4_DONGLE: u16 = 0x0BA0;
pub const PID_DUALSENSE: u16 = 0x0CE6;
pub const PID_DUALSENSE_EDGE: u16 = 0x0DF2;
pub const PID_SWITCH_PRO: u16 = 0x2009;

/// Decoded button bitmask and normalized trigger values from one HID report.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DecodedGamepadState {
    pub button_mask: u32,
    pub lt: f32,
    pub rt: f32,
    pub protocol: &'static str,
}

/// Check Microsoft's documented `IG_` interface tag in RawInput device paths.
///
/// Any HID path containing `IG_` (e.g. `\\?\HID#VID_045E&PID_028E&IG_00#...`)
/// is an XInput mirror device and must be skipped by RawInput so XInput +
/// RawInput never double-fire on Xbox or ViGEm Xbox 360 virtual controllers.
pub fn is_xinput_raw_device_path(device_path: &str) -> bool {
    let upper = device_path.to_ascii_uppercase();
    upper.contains("&IG_") || upper.contains("#IG_")
}

/// Format VID:PID non-PII diagnostic identifier.
pub fn format_vid_pid(vid: u16, pid: u16) -> String {
    format!("{vid:04X}:{pid:04X}")
}

/// Infer controller button glyph family from USB/BT VID:PID.
pub fn infer_glyph_family(vid: u16, pid: u16) -> GamepadGlyphStyle {
    let _ = pid;
    match vid {
        VID_SONY => GamepadGlyphStyle::PlayStation,
        VID_NINTENDO | 0x20D6 => GamepadGlyphStyle::Nintendo,
        _ => GamepadGlyphStyle::Xbox,
    }
}

pub fn is_sony_dualsense(vid: u16, pid: u16) -> bool {
    vid == VID_SONY && matches!(pid, PID_DUALSENSE | PID_DUALSENSE_EDGE)
}

pub fn is_sony_ds4(vid: u16, pid: u16) -> bool {
    vid == VID_SONY && matches!(pid, PID_DS4_V1 | PID_DS4_V2 | PID_DS4_DONGLE)
}

pub fn is_switch_pro(vid: u16, pid: u16) -> bool {
    vid == VID_NINTENDO && pid == PID_SWITCH_PRO
}

/// Returns `true` when `(vid, pid)` matches an explicit protocol decoder or `SDL_GameControllerDB` entry.
pub fn is_known_hid_controller(vid: u16, pid: u16, db: &GamepadDb) -> bool {
    is_sony_dualsense(vid, pid)
        || is_sony_ds4(vid, pid)
        || is_switch_pro(vid, pid)
        || db.lookup(vid, pid).is_some()
}

fn parse_last_hex4_after(upper: &str, tags: &[&str]) -> Option<u16> {
    for tag in tags {
        if let Some(pos) = upper.find(tag) {
            let rest = &upper[pos + tag.len()..];
            let hex: String = rest.chars().take_while(|c| c.is_ascii_hexdigit()).collect();
            if hex.len() >= 4 {
                let tail = &hex[hex.len() - 4..];
                if let Ok(val) = u16::from_str_radix(tail, 16) {
                    return Some(val);
                }
            }
        }
    }
    None
}

/// Extract `(vid, pid)` from a Windows RawInput `RIDI_DEVICENAME` string (USB or Bluetooth HOGP).
pub fn parse_vid_pid_from_raw_device_path(device_path: &str) -> Option<(u16, u16)> {
    let upper = device_path.to_ascii_uppercase();
    let vid = parse_last_hex4_after(&upper, &["VID_", "VID&"])?;
    let pid = parse_last_hex4_after(&upper, &["PID_", "PID&"])?;
    Some((vid, pid))
}

/// Decide whether a RawInput HID TLC (`UsagePage=0x01, Usage=0x04|0x05`) should be rejected
/// to avoid intercepting XInput mirrors or compound gaming-keyboard virtual HID collections.
pub fn should_ignore_raw_hid_device(
    vid: u16,
    pid: u16,
    device_path: Option<&str>,
    desc: Option<&GenericHidDescriptor>,
    db: &GamepadDb,
    keyboard_vid_pids: &HashSet<(u16, u16)>,
) -> Option<&'static str> {
    if device_path.is_some_and(is_xinput_raw_device_path) {
        return Some("xinput_ig_mirror");
    }
    if is_known_hid_controller(vid, pid, db) {
        return None;
    }
    if keyboard_vid_pids.contains(&(vid, pid)) {
        return Some("keyboard_hid_sibling");
    }
    match desc {
        Some(d) if d.is_viable_generic_gamepad() => None,
        _ => Some("insufficient_hid_gamepad_caps"),
    }
}

/// Convert standard 4-bit HID hat value (`0..=7`, `>= 8` center) to `Dpad*` bits.
pub fn hat_nibble_to_dpad_mask(hat: u8) -> u32 {
    match hat & 0x0F {
        0 => GamepadButton::DpadUp.bit(),
        1 => GamepadButton::DpadUp.bit() | GamepadButton::DpadRight.bit(),
        2 => GamepadButton::DpadRight.bit(),
        3 => GamepadButton::DpadDown.bit() | GamepadButton::DpadRight.bit(),
        4 => GamepadButton::DpadDown.bit(),
        5 => GamepadButton::DpadDown.bit() | GamepadButton::DpadLeft.bit(),
        6 => GamepadButton::DpadLeft.bit(),
        7 => GamepadButton::DpadUp.bit() | GamepadButton::DpadLeft.bit(),
        _ => 0,
    }
}

fn decode_sony_common(
    btn1: u8,
    btn2: u8,
    btn3: u8,
    lt_byte: u8,
    rt_byte: u8,
    trigger_threshold: f32,
    protocol: &'static str,
) -> DecodedGamepadState {
    let mut mask = hat_nibble_to_dpad_mask(btn1 & 0x0F);
    if (btn1 & 0x10) != 0 {
        mask |= GamepadButton::West.bit();
    }
    if (btn1 & 0x20) != 0 {
        mask |= GamepadButton::South.bit();
    }
    if (btn1 & 0x40) != 0 {
        mask |= GamepadButton::East.bit();
    }
    if (btn1 & 0x80) != 0 {
        mask |= GamepadButton::North.bit();
    }

    if (btn2 & 0x01) != 0 {
        mask |= GamepadButton::Lb.bit();
    }
    if (btn2 & 0x02) != 0 {
        mask |= GamepadButton::Rb.bit();
    }
    if (btn2 & 0x10) != 0 {
        mask |= GamepadButton::View.bit();
    }
    if (btn2 & 0x20) != 0 {
        mask |= GamepadButton::Menu.bit();
    }
    if (btn2 & 0x40) != 0 {
        mask |= GamepadButton::L3.bit();
    }
    if (btn2 & 0x80) != 0 {
        mask |= GamepadButton::R3.bit();
    }

    if (btn3 & 0x02) != 0 {
        mask |= GamepadButton::Touchpad.bit();
    }

    let lt = f32::from(lt_byte) / 255.0;
    let rt = f32::from(rt_byte) / 255.0;
    if lt >= trigger_threshold || (btn2 & 0x04) != 0 {
        mask |= GamepadButton::Lt.bit();
    }
    if rt >= trigger_threshold || (btn2 & 0x08) != 0 {
        mask |= GamepadButton::Rt.bit();
    }

    DecodedGamepadState {
        button_mask: mask,
        lt,
        rt,
        protocol,
    }
}

/// Decode Sony DualSense USB (`0x01` 64B), Bluetooth Extended (`0x31` 78B), or BT Simple (`0x01` 10B).
pub fn decode_dualsense_report(report: &[u8], trigger_threshold: f32) -> Option<DecodedGamepadState> {
    if report.is_empty() {
        return None;
    }
    match report[0] {
        // USB full report (64 bytes): LT at 5, RT at 6, btn1 at 8, btn2 at 9, btn3 at 10.
        0x01 if report.len() >= 64 => Some(decode_sony_common(
            report[8],
            report[9],
            report[10],
            report[5],
            report[6],
            trigger_threshold,
            "dualsense_usb_01",
        )),
        // Bluetooth simple fallback before extended mode activation (10+ bytes).
        0x01 if report.len() >= 10 => Some(decode_sony_common(
            report[5],
            report[6],
            report[7],
            report[8],
            report[9],
            trigger_threshold,
            "dualsense_bt_01",
        )),
        // Bluetooth extended report (78 bytes): offset +1 from USB due to BT flags/seq header.
        0x31 if report.len() >= 78 => Some(decode_sony_common(
            report[9],
            report[10],
            report[11],
            report[6],
            report[7],
            trigger_threshold,
            "dualsense_bt_31",
        )),
        _ => None,
    }
}

/// Decode Sony DualShock 4 USB / BT Simple (`0x01`) or BT Extended (`0x11`).
pub fn decode_ds4_report(report: &[u8], trigger_threshold: f32) -> Option<DecodedGamepadState> {
    if report.is_empty() {
        return None;
    }
    match report[0] {
        0x01 if report.len() >= 10 => Some(decode_sony_common(
            report[5],
            report[6],
            report[7],
            report[8],
            report[9],
            trigger_threshold,
            "ds4_usb_01",
        )),
        0x11 if report.len() >= 12 => Some(decode_sony_common(
            report[7],
            report[8],
            report[9],
            report[10],
            report[11],
            trigger_threshold,
            "ds4_bt_11",
        )),
        _ => None,
    }
}

/// Decode Nintendo Switch Pro Controller full (`0x30`) and simple HID (`0x3F`) reports.
pub fn decode_switch_pro_report(report: &[u8]) -> Option<DecodedGamepadState> {
    if report.is_empty() {
        return None;
    }
    match report[0] {
        0x30 if report.len() >= 6 => {
            let right = report[3];
            let shared = report[4];
            let left = report[5];
            let mut mask = 0u32;

            if (right & 0x01) != 0 {
                mask |= GamepadButton::West.bit(); // Y
            }
            if (right & 0x02) != 0 {
                mask |= GamepadButton::North.bit(); // X
            }
            if (right & 0x04) != 0 {
                mask |= GamepadButton::South.bit(); // B
            }
            if (right & 0x08) != 0 {
                mask |= GamepadButton::East.bit(); // A
            }
            if (right & 0x40) != 0 {
                mask |= GamepadButton::Rb.bit(); // R
            }
            if (right & 0x80) != 0 {
                mask |= GamepadButton::Rt.bit(); // ZR
            }

            if (shared & 0x01) != 0 {
                mask |= GamepadButton::View.bit(); // Minus
            }
            if (shared & 0x02) != 0 {
                mask |= GamepadButton::Menu.bit(); // Plus
            }
            if (shared & 0x04) != 0 {
                mask |= GamepadButton::R3.bit();
            }
            if (shared & 0x08) != 0 {
                mask |= GamepadButton::L3.bit();
            }
            if (shared & 0x20) != 0 {
                mask |= GamepadButton::Touchpad.bit(); // Capture
            }

            if (left & 0x01) != 0 {
                mask |= GamepadButton::DpadDown.bit();
            }
            if (left & 0x02) != 0 {
                mask |= GamepadButton::DpadUp.bit();
            }
            if (left & 0x04) != 0 {
                mask |= GamepadButton::DpadRight.bit();
            }
            if (left & 0x08) != 0 {
                mask |= GamepadButton::DpadLeft.bit();
            }
            if (left & 0x40) != 0 {
                mask |= GamepadButton::Lb.bit(); // L
            }
            if (left & 0x80) != 0 {
                mask |= GamepadButton::Lt.bit(); // ZL
            }

            let lt = if (mask & GamepadButton::Lt.bit()) != 0 {
                1.0
            } else {
                0.0
            };
            let rt = if (mask & GamepadButton::Rt.bit()) != 0 {
                1.0
            } else {
                0.0
            };
            Some(DecodedGamepadState {
                button_mask: mask,
                lt,
                rt,
                protocol: "switch_pro_30",
            })
        }
        0x3F if report.len() >= 4 => {
            let b1 = report[1];
            let b2 = report[2];
            let hat = report[3] & 0x0F;
            let mut mask = hat_nibble_to_dpad_mask(hat);
            if (b1 & 0x01) != 0 {
                mask |= GamepadButton::South.bit();
            }
            if (b1 & 0x02) != 0 {
                mask |= GamepadButton::East.bit();
            }
            if (b1 & 0x04) != 0 {
                mask |= GamepadButton::West.bit();
            }
            if (b1 & 0x08) != 0 {
                mask |= GamepadButton::North.bit();
            }
            if (b1 & 0x10) != 0 {
                mask |= GamepadButton::Lb.bit();
            }
            if (b1 & 0x20) != 0 {
                mask |= GamepadButton::Rb.bit();
            }
            if (b1 & 0x40) != 0 {
                mask |= GamepadButton::Lt.bit();
            }
            if (b1 & 0x80) != 0 {
                mask |= GamepadButton::Rt.bit();
            }
            if (b2 & 0x01) != 0 {
                mask |= GamepadButton::View.bit();
            }
            if (b2 & 0x02) != 0 {
                mask |= GamepadButton::Menu.bit();
            }
            if (b2 & 0x04) != 0 {
                mask |= GamepadButton::L3.bit();
            }
            if (b2 & 0x08) != 0 {
                mask |= GamepadButton::R3.bit();
            }
            if (b2 & 0x20) != 0 {
                mask |= GamepadButton::Touchpad.bit();
            }

            let lt = if (mask & GamepadButton::Lt.bit()) != 0 {
                1.0
            } else {
                0.0
            };
            let rt = if (mask & GamepadButton::Rt.bit()) != 0 {
                1.0
            } else {
                0.0
            };
            Some(DecodedGamepadState {
                button_mask: mask,
                lt,
                rt,
                protocol: "switch_pro_3f",
            })
        }
        _ => None,
    }
}

/// Decode a raw HID packet by VID:PID fast-path when known, returning `None`
/// if generic `HidP` + `SDL_GameControllerDB` extraction should be used instead.
pub fn decode_known_hid_report(
    vid: u16,
    pid: u16,
    report: &[u8],
    trigger_threshold: f32,
) -> Option<DecodedGamepadState> {
    if is_sony_dualsense(vid, pid) {
        return decode_dualsense_report(report, trigger_threshold);
    }
    if is_sony_ds4(vid, pid) {
        return decode_ds4_report(report, trigger_threshold);
    }
    if is_switch_pro(vid, pid) {
        return decode_switch_pro_report(report);
    }
    None
}

/// Windows `HidP_*` parsed descriptor cache for generic HID controllers backed by `SDL_GameControllerDB`.
#[derive(Debug, Clone)]
pub struct GenericHidDescriptor {
    preparsed_data: Vec<u8>,
    report_len: usize,
    has_button_page_09: bool,
    button_page: u16,
    button_min_usage: u16,
    button_max_usage: u16,
    max_usages: usize,
    hat_spec: Option<HatValueSpec>,
    axis_specs: Vec<AxisValueSpec>,
}

#[derive(Debug, Clone, Copy)]
struct HatValueSpec {
    usage_page: u16,
    usage: u16,
    logical_min: i32,
}

#[derive(Debug, Clone, Copy)]
struct AxisValueSpec {
    sdl_axis: usize,
    usage_page: u16,
    usage: u16,
    logical_min: i32,
    logical_max: i32,
}

fn hid_axis_usage_to_sdl_index(usage: u16) -> Option<usize> {
    match usage {
        0x30 => Some(0), // X -> a0
        0x31 => Some(1), // Y -> a1
        0x32 => Some(2), // Z -> a2
        0x33 => Some(3), // Rx -> a3
        0x34 => Some(4), // Ry -> a4
        0x35 => Some(5), // Rz -> a5
        0x36 => Some(6), // Slider -> a6
        _ => None,
    }
}

impl GenericHidDescriptor {
    /// Expected HID input report byte length from `HIDP_CAPS::InputReportByteLength`.
    pub fn input_report_len(&self) -> usize {
        self.report_len
    }

    /// True when the descriptor exposes real gamepad controls (`UsagePage == 0x09` buttons
    /// alongside axes/hat, or >= 8 standard buttons) rather than an empty vendor HID stub.
    pub fn is_viable_generic_gamepad(&self) -> bool {
        if !self.has_button_page_09 || self.report_len == 0 {
            return false;
        }
        let btn_count = usize::from(
            self.button_max_usage
                .saturating_sub(self.button_min_usage)
                .saturating_add(1),
        );
        btn_count >= 4 && (!self.axis_specs.is_empty() || self.hat_spec.is_some() || btn_count >= 8)
    }

    #[cfg(test)]
    pub(crate) fn synthetic_for_test(
        report_len: usize,
        has_button_page_09: bool,
        button_min_usage: u16,
        button_max_usage: u16,
        has_hat: bool,
        axis_count: usize,
    ) -> Self {
        Self {
            preparsed_data: Vec::new(),
            report_len,
            has_button_page_09,
            button_page: 0x09,
            button_min_usage,
            button_max_usage,
            max_usages: 16,
            hat_spec: has_hat.then_some(HatValueSpec {
                usage_page: 0x01,
                usage: 0x39,
                logical_min: 0,
            }),
            axis_specs: (0..axis_count)
                .map(|i| AxisValueSpec {
                    sdl_axis: i,
                    usage_page: 0x01,
                    usage: 0x30 + i as u16,
                    logical_min: 0,
                    logical_max: 255,
                })
                .collect(),
        }
    }

    /// Inspect `RIDI_PREPARSEDDATA` once on device discovery using `windows::Win32::Devices::HumanInterfaceDevice`.
    pub fn from_preparsed_bytes(preparsed_data: Vec<u8>) -> Option<Self> {
        use windows::Win32::Devices::HumanInterfaceDevice::{
            HIDP_CAPS, HIDP_STATUS_SUCCESS, HidP_GetButtonCaps, HidP_GetCaps,
            HidP_GetValueCaps, HidP_Input, HidP_MaxUsageListLength, PHIDP_PREPARSED_DATA,
        };

        if preparsed_data.is_empty() {
            return None;
        }
        let phid = PHIDP_PREPARSED_DATA(preparsed_data.as_ptr() as isize);
        let mut caps = HIDP_CAPS::default();
        let status = unsafe { HidP_GetCaps(phid, &mut caps) };
        if status != HIDP_STATUS_SUCCESS {
            return None;
        }

        let mut btn_len = caps.NumberInputButtonCaps;
        let mut btn_caps = vec![Default::default(); usize::from(btn_len)];
        if btn_len > 0 {
            let st =
                unsafe { HidP_GetButtonCaps(HidP_Input, btn_caps.as_mut_ptr(), &mut btn_len, phid) };
            if st == HIDP_STATUS_SUCCESS {
                btn_caps.truncate(usize::from(btn_len));
            } else {
                btn_caps.clear();
            }
        }

        let mut val_len = caps.NumberInputValueCaps;
        let mut val_caps = vec![Default::default(); usize::from(val_len)];
        if val_len > 0 {
            let st =
                unsafe { HidP_GetValueCaps(HidP_Input, val_caps.as_mut_ptr(), &mut val_len, phid) };
            if st == HIDP_STATUS_SUCCESS {
                val_caps.truncate(usize::from(val_len));
            } else {
                val_caps.clear();
            }
        }

        let cap_09 = btn_caps.iter().find(|c| c.UsagePage == 0x09);
        let has_button_page_09 = cap_09.is_some();
        let (button_page, button_min_usage, button_max_usage) = cap_09
            .map(|c| {
                let (umin, umax) = if c.IsRange {
                    unsafe { (c.Anonymous.Range.UsageMin, c.Anonymous.Range.UsageMax) }
                } else {
                    unsafe { (c.Anonymous.NotRange.Usage, c.Anonymous.NotRange.Usage) }
                };
                (c.UsagePage, umin, umax)
            })
            .unwrap_or((0x09, 1, 32));

        let max_usages = unsafe { HidP_MaxUsageListLength(HidP_Input, Some(button_page), phid) }
            .clamp(16, 128) as usize;

        let mut hat_spec = None;
        let mut axis_specs = Vec::new();
        for vc in &val_caps {
            if vc.UsagePage != 0x01 {
                continue;
            }
            let usage = if vc.IsRange {
                unsafe { vc.Anonymous.Range.UsageMin }
            } else {
                unsafe { vc.Anonymous.NotRange.Usage }
            };
            if usage == 0x39 && hat_spec.is_none() {
                hat_spec = Some(HatValueSpec {
                    usage_page: vc.UsagePage,
                    usage,
                    logical_min: vc.LogicalMin,
                });
            } else if let Some(sdl_axis) = hid_axis_usage_to_sdl_index(usage) {
                axis_specs.push(AxisValueSpec {
                    sdl_axis,
                    usage_page: vc.UsagePage,
                    usage,
                    logical_min: vc.LogicalMin,
                    logical_max: vc.LogicalMax,
                });
            }
        }

        Some(Self {
            preparsed_data,
            report_len: usize::from(caps.InputReportByteLength),
            has_button_page_09,
            button_page,
            button_min_usage,
            button_max_usage,
            max_usages,
            hat_spec,
            axis_specs,
        })
    }

    /// Decode a raw HID packet into `DecodedGamepadState` using `GamepadDb` or standard fallback layout.
    pub fn decode_with_db(
        &self,
        vid: u16,
        pid: u16,
        report: &[u8],
        db: &GamepadDb,
        trigger_threshold: f32,
        scratch_report: &mut Vec<u8>,
    ) -> Option<DecodedGamepadState> {
        use windows::Win32::Devices::HumanInterfaceDevice::{
            HIDP_STATUS_SUCCESS, HidP_GetUsageValue, HidP_GetUsages, HidP_Input,
            PHIDP_PREPARSED_DATA,
        };

        if report.is_empty() {
            return None;
        }
        scratch_report.clear();
        scratch_report.extend_from_slice(report);
        if self.report_len > scratch_report.len() {
            scratch_report.resize(self.report_len, 0);
        }

        let phid = PHIDP_PREPARSED_DATA(self.preparsed_data.as_ptr() as isize);
        let mut usages = vec![0u16; self.max_usages];
        let mut usage_count = usages.len() as u32;
        let st = unsafe {
            HidP_GetUsages(
                HidP_Input,
                self.button_page,
                Some(0),
                usages.as_mut_ptr(),
                &mut usage_count,
                phid,
                scratch_report.as_mut_slice(),
            )
        };
        let btn_count = usize::from(
            self.button_max_usage
                .saturating_sub(self.button_min_usage)
                .saturating_add(1)
                .clamp(16, 64),
        );
        let mut buttons = vec![false; btn_count];
        if st == HIDP_STATUS_SUCCESS {
            for &u in usages.iter().take(usage_count as usize) {
                if u >= self.button_min_usage {
                    let idx = usize::from(u - self.button_min_usage);
                    if idx < buttons.len() {
                        buttons[idx] = true;
                    }
                }
            }
        }

        let mut hats = [0u8; 2];
        if let Some(hat) = self.hat_spec {
            let mut val = 0u32;
            let vst = unsafe {
                HidP_GetUsageValue(
                    HidP_Input,
                    hat.usage_page,
                    Some(0),
                    hat.usage,
                    &mut val,
                    phid,
                    scratch_report.as_slice(),
                )
            };
            if vst == HIDP_STATUS_SUCCESS {
                let norm_hat = (val as i64 - i64::from(hat.logical_min)).max(0) as u8;
                hats[0] = match norm_hat {
                    0 => 1,
                    1 => 1 | 2,
                    2 => 2,
                    3 => 2 | 4,
                    4 => 4,
                    5 => 4 | 8,
                    6 => 8,
                    7 => 8 | 1,
                    _ => 0,
                };
            }
        }

        let mut axes_signed = [0.0f32; 8];
        let mut axes_unsigned = [0.0f32; 8];
        for ax in &self.axis_specs {
            let mut raw = 0u32;
            let vst = unsafe {
                HidP_GetUsageValue(
                    HidP_Input,
                    ax.usage_page,
                    Some(0),
                    ax.usage,
                    &mut raw,
                    phid,
                    scratch_report.as_slice(),
                )
            };
            if vst == HIDP_STATUS_SUCCESS && ax.sdl_axis < 8 {
                let span = (i64::from(ax.logical_max) - i64::from(ax.logical_min)).max(1) as f64;
                let norm_u = ((f64::from(raw) - f64::from(ax.logical_min)) / span).clamp(0.0, 1.0);
                axes_unsigned[ax.sdl_axis] = norm_u as f32;
                axes_signed[ax.sdl_axis] = (norm_u * 2.0 - 1.0) as f32;
            }
        }

        if let Some(entry) = db.lookup(vid, pid) {
            let (mask, lt, rt) = entry.evaluate_inputs(
                &buttons,
                &hats,
                &axes_signed,
                &axes_unsigned,
                trigger_threshold,
            );
            return Some(DecodedGamepadState {
                button_mask: mask,
                lt,
                rt,
                protocol: "sdl_db_hidp",
            });
        }

        // Standard generic HID gamepad fallback (b0..b11 + hat0).
        let mut mask = 0u32;
        if hats[0] & 1 != 0 {
            mask |= GamepadButton::DpadUp.bit();
        }
        if hats[0] & 2 != 0 {
            mask |= GamepadButton::DpadRight.bit();
        }
        if hats[0] & 4 != 0 {
            mask |= GamepadButton::DpadDown.bit();
        }
        if hats[0] & 8 != 0 {
            mask |= GamepadButton::DpadLeft.bit();
        }
        let standard_btns = [
            (0usize, GamepadButton::South),
            (1, GamepadButton::East),
            (2, GamepadButton::West),
            (3, GamepadButton::North),
            (4, GamepadButton::Lb),
            (5, GamepadButton::Rb),
            (6, GamepadButton::Lt),
            (7, GamepadButton::Rt),
            (8, GamepadButton::View),
            (9, GamepadButton::Menu),
            (10, GamepadButton::L3),
            (11, GamepadButton::R3),
            (13, GamepadButton::Touchpad),
        ];
        for (idx, btn) in standard_btns {
            if buttons.get(idx).copied().unwrap_or(false) {
                mask |= btn.bit();
            }
        }
        let lt = if (mask & GamepadButton::Lt.bit()) != 0 {
            1.0
        } else {
            0.0
        };
        let rt = if (mask & GamepadButton::Rt.bit()) != 0 {
            1.0
        } else {
            0.0
        };
        Some(DecodedGamepadState {
            button_mask: mask,
            lt,
            rt,
            protocol: "generic_hidp",
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skips_xinput_ig_device_paths() {
        assert!(is_xinput_raw_device_path(
            r"\\?\HID#VID_045E&PID_028E&IG_00#7&1234abcd&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}"
        ));
        assert!(is_xinput_raw_device_path(
            r"\\?\hid#vid_045e&pid_0b12&ig_01#0"
        ));
        assert!(!is_xinput_raw_device_path(
            r"\\?\HID#VID_054C&PID_0CE6#7&abcd1234&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}"
        ));
        assert!(!is_xinput_raw_device_path(
            r"\\?\HID#VID_054C&PID_05C4#1&0"
        ));
    }

    #[test]
    fn dualsense_usb_01_and_bt_31_real_offset_fixtures() {
        // USB 0x01 (64 bytes): Dpad neutral (0x08), Cross (0x20), R3 (0x80 at byte 9), LT=0, RT=220
        let mut usb = [0u8; 64];
        usb[0] = 0x01;
        usb[5] = 0;
        usb[6] = 220;
        usb[8] = 0x08 | 0x20; // Cross + neutral dpad
        usb[9] = 0x80; // R3

        let dec_usb = decode_known_hid_report(VID_SONY, PID_DUALSENSE, &usb, 0.45).unwrap();
        assert_eq!(dec_usb.protocol, "dualsense_usb_01");
        assert_ne!(dec_usb.button_mask & GamepadButton::South.bit(), 0);
        assert_ne!(dec_usb.button_mask & GamepadButton::R3.bit(), 0);
        assert_ne!(dec_usb.button_mask & GamepadButton::Rt.bit(), 0);
        assert_eq!(dec_usb.button_mask & GamepadButton::Lt.bit(), 0);

        // Bluetooth Extended 0x31 (78 bytes): same logical inputs shifted +1 byte!
        let mut bt = [0u8; 78];
        bt[0] = 0x31;
        bt[6] = 0;
        bt[7] = 220;
        bt[9] = 0x08 | 0x20; // Cross + neutral dpad
        bt[10] = 0x80; // R3

        let dec_bt = decode_known_hid_report(VID_SONY, PID_DUALSENSE, &bt, 0.45).unwrap();
        assert_eq!(dec_bt.protocol, "dualsense_bt_31");
        assert_eq!(dec_bt.button_mask, dec_usb.button_mask);
        assert!((dec_bt.rt - dec_usb.rt).abs() < 0.01);

        // If USB bytes were mistakenly fed into BT 0x31 without +1 offset, R3/Cross would be wrong:
        let mut bt_simple = [0u8; 10];
        bt_simple[0] = 0x01;
        bt_simple[5] = 0x10; // DpadUp (0) + Square (West)
        bt_simple[6] = 0x40; // L3
        bt_simple[7] = 0x02; // Touchpad
        let dec_bt01 =
            decode_known_hid_report(VID_SONY, PID_DUALSENSE, &bt_simple, 0.45).unwrap();
        assert_eq!(dec_bt01.protocol, "dualsense_bt_01");
        assert_ne!(dec_bt01.button_mask & GamepadButton::DpadUp.bit(), 0);
        assert_ne!(dec_bt01.button_mask & GamepadButton::West.bit(), 0);
        assert_ne!(dec_bt01.button_mask & GamepadButton::L3.bit(), 0);
        assert_ne!(dec_bt01.button_mask & GamepadButton::Touchpad.bit(), 0);
    }

    #[test]
    fn ds4_usb_01_and_bt_11_fixtures() {
        let mut usb = [0u8; 64];
        usb[0] = 0x01;
        usb[5] = 0x02 | 0x40; // DpadRight (2) + Circle (East)
        usb[6] = 0x01 | 0x80; // L1 (Lb) + R3
        usb[7] = 0x02; // Touchpad
        usb[8] = 200; // L2

        let d_usb = decode_known_hid_report(VID_SONY, PID_DS4_V2, &usb, 0.45).unwrap();
        assert_eq!(d_usb.protocol, "ds4_usb_01");
        assert_ne!(d_usb.button_mask & GamepadButton::DpadRight.bit(), 0);
        assert_ne!(d_usb.button_mask & GamepadButton::East.bit(), 0);
        assert_ne!(d_usb.button_mask & GamepadButton::Lb.bit(), 0);
        assert_ne!(d_usb.button_mask & GamepadButton::R3.bit(), 0);
        assert_ne!(d_usb.button_mask & GamepadButton::Touchpad.bit(), 0);
        assert_ne!(d_usb.button_mask & GamepadButton::Lt.bit(), 0);

        let mut bt = [0u8; 78];
        bt[0] = 0x11;
        bt[7] = usb[5];
        bt[8] = usb[6];
        bt[9] = usb[7];
        bt[10] = usb[8];
        let d_bt = decode_known_hid_report(VID_SONY, PID_DS4_V1, &bt, 0.45).unwrap();
        assert_eq!(d_bt.protocol, "ds4_bt_11");
        assert_eq!(d_bt.button_mask, d_usb.button_mask);
    }

    #[test]
    fn switch_pro_30_and_3f_fixtures() {
        let mut full = [0u8; 16];
        full[0] = 0x30;
        full[3] = 0x08 | 0x40; // A (East) + R (Rb)
        full[4] = 0x04; // R3
        full[5] = 0x02 | 0x80; // Up + ZL (Lt)

        let d30 = decode_known_hid_report(VID_NINTENDO, PID_SWITCH_PRO, &full, 0.45).unwrap();
        assert_eq!(d30.protocol, "switch_pro_30");
        assert_ne!(d30.button_mask & GamepadButton::East.bit(), 0);
        assert_ne!(d30.button_mask & GamepadButton::Rb.bit(), 0);
        assert_ne!(d30.button_mask & GamepadButton::R3.bit(), 0);
        assert_ne!(d30.button_mask & GamepadButton::DpadUp.bit(), 0);
        assert_ne!(d30.button_mask & GamepadButton::Lt.bit(), 0);

        let mut simple = [0u8; 12];
        simple[0] = 0x3F;
        simple[1] = 0x01 | 0x20; // B (South) + R (Rb)
        simple[2] = 0x08; // R3
        simple[3] = 0x04; // DpadDown (4)
        let d3f = decode_known_hid_report(VID_NINTENDO, PID_SWITCH_PRO, &simple, 0.45).unwrap();
        assert_eq!(d3f.protocol, "switch_pro_3f");
        assert_ne!(d3f.button_mask & GamepadButton::South.bit(), 0);
        assert_ne!(d3f.button_mask & GamepadButton::Rb.bit(), 0);
        assert_ne!(d3f.button_mask & GamepadButton::R3.bit(), 0);
        assert_ne!(d3f.button_mask & GamepadButton::DpadDown.bit(), 0);
    }

    #[test]
    fn vigem_ds4_64b_r3_plus_dpad_up_fixture() {
        let mut rpt = [0u8; 64];
        rpt[0] = 0x01;
        rpt[1] = 0x80;
        rpt[2] = 0x80;
        rpt[3] = 0x80;
        rpt[4] = 0x80;
        rpt[5] = 0x00; // D-Pad North (0) in low nibble
        rpt[6] = 0x80; // R3 (bit 7)
        let d = decode_known_hid_report(VID_SONY, PID_DS4_V1, &rpt, 0.5).unwrap();
        assert_eq!(d.protocol, "ds4_usb_01");
        assert_eq!(
            d.button_mask,
            GamepadButton::R3.bit() | GamepadButton::DpadUp.bit()
        );
    }

    #[test]
    fn compound_keyboard_hid_and_empty_descriptor_filters_reject_false_devices() {
        let db = GamepadDb::with_builtin();
        assert_eq!(
            parse_vid_pid_from_raw_device_path(
                r"\\?\HID#VID_1532&PID_0258&MI_01&Col01#8&2a1f3b&0&0000#{884b96c3}"
            ),
            Some((0x1532, 0x0258))
        );
        assert_eq!(
            parse_vid_pid_from_raw_device_path(
                r"\\?\HID#{00001812-0000-1000-8000-00805f9b34fb}_Dev_VID&02046d_PID&b35b#0"
            ),
            Some((0x046D, 0xB35B))
        );

        let mut kb_ids = HashSet::new();
        kb_ids.insert((0x1532, 0x0258)); // Razer keyboard
        kb_ids.insert((0x054C, 0x0CE6)); // Even if same VID:PID claimed keyboard, Sony controller wins

        let valid_desc = GenericHidDescriptor::synthetic_for_test(64, true, 1, 12, true, 4);
        let empty_btn_desc = GenericHidDescriptor::synthetic_for_test(64, false, 1, 32, false, 2);
        let one_btn_desc = GenericHidDescriptor::synthetic_for_test(16, true, 1, 1, false, 1);

        assert_eq!(
            should_ignore_raw_hid_device(0x1532, 0x0258, None, Some(&valid_desc), &db, &kb_ids),
            Some("keyboard_hid_sibling")
        );
        assert_eq!(
            should_ignore_raw_hid_device(0x054C, 0x0CE6, None, None, &db, &kb_ids),
            None
        );
        assert_eq!(
            should_ignore_raw_hid_device(0x1234, 0x5678, None, None, &db, &kb_ids),
            Some("insufficient_hid_gamepad_caps")
        );
        assert_eq!(
            should_ignore_raw_hid_device(
                0x1234,
                0x5678,
                None,
                Some(&empty_btn_desc),
                &db,
                &kb_ids
            ),
            Some("insufficient_hid_gamepad_caps")
        );
        assert_eq!(
            should_ignore_raw_hid_device(0x1234, 0x5678, None, Some(&one_btn_desc), &db, &kb_ids),
            Some("insufficient_hid_gamepad_caps")
        );
        assert_eq!(
            should_ignore_raw_hid_device(0x1234, 0x5678, None, Some(&valid_desc), &db, &kb_ids),
            None
        );
    }
}
