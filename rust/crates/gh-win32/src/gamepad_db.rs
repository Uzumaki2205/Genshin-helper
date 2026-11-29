//! Embedded Windows `SDL_GameControllerDB` parser and lookup table.
//!
//! Covers community-verified SDL2 controller mapping strings (zlib License) for
//! Windows HID controllers (DualShock 4, DualSense, Switch Pro, 8BitDo, Flydigi,
//! GameSir, Logitech DirectInput, Stadia, generic USB HID) plus optional runtime
//! override loading from `%LOCALAPPDATA%\GenshinHelper\data\gamecontrollerdb.txt`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use gh_core::gamepad::GamepadButton;

/// Source that provided a parsed controller mapping entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GamepadDbSource {
    Builtin,
    UserOverride,
}

/// Logical input binding extracted from an SDL_GameControllerDB token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SdlInputBinding {
    /// Zero-based HID button index (`b0`, `b1`, ...).
    Button(u16),
    /// Zero-based POV hat index and SDL bitmask (`h0.1`, `h0.2`, `h0.4`, `h0.8`).
    Hat { hat: u16, mask: u8 },
    /// Zero-based normalized axis index (`a2`, `+a4`, `-a4`, `a5~`).
    Axis {
        axis: u16,
        /// `0` = full `[0..1]` trigger style, `1` = positive half, `-1` = negative half.
        dir: i8,
        inverted: bool,
    },
}

/// Target button in `gh_core::gamepad::GamepadButton`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SdlMappedControl {
    pub button: GamepadButton,
    pub binding: SdlInputBinding,
}

/// Parsed SDL_GameControllerDB entry keyed by `(vid, pid)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GamepadDbEntry {
    pub vid: u16,
    pub pid: u16,
    pub guid: String,
    pub name: String,
    pub controls: Vec<SdlMappedControl>,
    pub source: GamepadDbSource,
}

impl GamepadDbEntry {
    /// Evaluate normalized button, hat (bitmask 1=U,2=R,4=D,8=L), and axis `[0.0..=1.0]` / `[-1.0..=1.0]`
    /// arrays into `(pressed_mask, lt, rt)` using `trigger_threshold`.
    pub fn evaluate_inputs(
        &self,
        buttons: &[bool],
        hats: &[u8],
        axes_signed: &[f32],
        axes_unsigned: &[f32],
        trigger_threshold: f32,
    ) -> (u32, f32, f32) {
        let mut mask = 0u32;
        let mut lt = 0.0f32;
        let mut rt = 0.0f32;

        for ctrl in &self.controls {
            let active = match ctrl.binding {
                SdlInputBinding::Button(idx) => buttons.get(idx as usize).copied().unwrap_or(false),
                SdlInputBinding::Hat { hat, mask: hat_mask } => {
                    (hats.get(hat as usize).copied().unwrap_or(0) & hat_mask) != 0
                }
                SdlInputBinding::Axis {
                    axis,
                    dir,
                    inverted,
                } => {
                    let idx = axis as usize;
                    if matches!(ctrl.button, GamepadButton::Lt | GamepadButton::Rt) {
                        let raw_u = axes_unsigned.get(idx).copied().unwrap_or(0.0);
                        let raw_s = axes_signed.get(idx).copied().unwrap_or(0.0);
                        let mut val = if dir > 0 {
                            raw_s.max(0.0)
                        } else if dir < 0 {
                            (-raw_s).max(0.0)
                        } else {
                            raw_u.clamp(0.0, 1.0)
                        };
                        if inverted {
                            val = (1.0 - val).clamp(0.0, 1.0);
                        }
                        if ctrl.button == GamepadButton::Lt {
                            lt = lt.max(val);
                        } else {
                            rt = rt.max(val);
                        }
                        val >= trigger_threshold
                    } else {
                        let val = axes_signed.get(idx).copied().unwrap_or(0.0);
                        let adjusted = if inverted { -val } else { val };
                        if dir >= 0 {
                            adjusted >= 0.55
                        } else {
                            adjusted <= -0.55
                        }
                    }
                }
            };

            if active {
                if ctrl.button == GamepadButton::Lt && lt < 0.01 {
                    lt = 1.0;
                } else if ctrl.button == GamepadButton::Rt && rt < 0.01 {
                    rt = 1.0;
                }
                mask |= ctrl.button.bit();
            }
        }

        (mask, lt.clamp(0.0, 1.0), rt.clamp(0.0, 1.0))
    }
}

/// Collection of Windows `SDL_GameControllerDB` entries keyed by `(vid, pid)`.
#[derive(Debug, Clone, Default)]
pub struct GamepadDb {
    by_vid_pid: HashMap<(u16, u16), GamepadDbEntry>,
}

impl GamepadDb {
    /// Load the embedded Windows `SDL_GameControllerDB` baseline.
    pub fn with_builtin() -> Self {
        let mut db = Self::default();
        db.ingest_str(BUILTIN_SDL_GAMECONTROLLER_DB, GamepadDbSource::Builtin);
        db
    }

    /// Load the embedded baseline plus optional user override file if present.
    pub fn load_with_user_file(override_path: Option<&Path>) -> Self {
        let mut db = Self::with_builtin();
        if let Some(path) = override_path
            && let Ok(text) = std::fs::read_to_string(path)
        {
            db.ingest_str(&text, GamepadDbSource::UserOverride);
        }
        db
    }

    /// Load the embedded baseline plus `%LOCALAPPDATA%\GenshinHelper\data\gamecontrollerdb.txt`.
    pub fn load_default() -> Self {
        let path = default_user_db_path();
        Self::load_with_user_file(path.as_deref())
    }

    /// Parse and insert Windows mappings from an `SDL_GameControllerDB` text blob.
    pub fn ingest_str(&mut self, text: &str, source: GamepadDbSource) -> usize {
        let mut count = 0usize;
        for raw_line in text.lines() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some(entry) = parse_sdl_mapping_line(line, source) {
                self.by_vid_pid.insert((entry.vid, entry.pid), entry);
                count += 1;
            }
        }
        count
    }

    pub fn lookup(&self, vid: u16, pid: u16) -> Option<&GamepadDbEntry> {
        self.by_vid_pid.get(&(vid, pid))
    }

    pub fn len(&self) -> usize {
        self.by_vid_pid.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_vid_pid.is_empty()
    }
}

/// Return `%LOCALAPPDATA%\GenshinHelper\data\gamecontrollerdb.txt` when available.
pub fn default_user_db_path() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|base| {
        PathBuf::from(base)
            .join("GenshinHelper")
            .join("data")
            .join("gamecontrollerdb.txt")
    })
}

/// Extract `(vid, pid)` from an SDL2 32-hex-char GUID.
///
/// Windows SDL2 USB/BT HID GUIDs pack little-endian VID in bytes `4..6`
/// (hex chars `8..12`) and little-endian PID in bytes `8..10` (hex chars `16..20`),
/// e.g. `030000004c050000c405000000000000` -> `VID 0x054C`, `PID 0x05C4`.
pub fn parse_vid_pid_from_sdl_guid(guid: &str) -> Option<(u16, u16)> {
    let g = guid.trim();
    if g.len() != 32 || !g.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let vid_lo = u8::from_str_radix(&g[8..10], 16).ok()?;
    let vid_hi = u8::from_str_radix(&g[10..12], 16).ok()?;
    let pid_lo = u8::from_str_radix(&g[16..18], 16).ok()?;
    let pid_hi = u8::from_str_radix(&g[18..20], 16).ok()?;
    let vid = u16::from_le_bytes([vid_lo, vid_hi]);
    let pid = u16::from_le_bytes([pid_lo, pid_hi]);
    if vid == 0 || pid == 0 {
        return None;
    }
    Some((vid, pid))
}

fn map_sdl_target_key(key: &str) -> Option<GamepadButton> {
    match key.trim().to_ascii_lowercase().as_str() {
        "a" => Some(GamepadButton::South),
        "b" => Some(GamepadButton::East),
        "x" => Some(GamepadButton::West),
        "y" => Some(GamepadButton::North),
        "dpup" => Some(GamepadButton::DpadUp),
        "dpdown" => Some(GamepadButton::DpadDown),
        "dpleft" => Some(GamepadButton::DpadLeft),
        "dpright" => Some(GamepadButton::DpadRight),
        "leftshoulder" => Some(GamepadButton::Lb),
        "rightshoulder" => Some(GamepadButton::Rb),
        "lefttrigger" => Some(GamepadButton::Lt),
        "righttrigger" => Some(GamepadButton::Rt),
        "back" => Some(GamepadButton::View),
        "start" => Some(GamepadButton::Menu),
        "leftstick" => Some(GamepadButton::L3),
        "rightstick" => Some(GamepadButton::R3),
        "touchpad" | "misc1" => Some(GamepadButton::Touchpad),
        _ => None,
    }
}

fn parse_sdl_input_binding(raw_val: &str) -> Option<SdlInputBinding> {
    let mut s = raw_val.trim();
    if s.is_empty() {
        return None;
    }

    let mut inverted = false;
    if let Some(stripped) = s.strip_suffix('~') {
        inverted = true;
        s = stripped;
    }

    if let Some(rest) = s.strip_prefix('b') {
        let idx = rest.parse::<u16>().ok()?;
        return Some(SdlInputBinding::Button(idx));
    }

    if let Some(rest) = s.strip_prefix('h') {
        let (hat_str, mask_str) = rest.split_once('.')?;
        let hat = hat_str.parse::<u16>().ok()?;
        let mask = mask_str.parse::<u8>().ok()?;
        return Some(SdlInputBinding::Hat { hat, mask });
    }

    let (dir, axis_part) = if let Some(rest) = s.strip_prefix("+a") {
        (1i8, rest)
    } else if let Some(rest) = s.strip_prefix("-a") {
        (-1i8, rest)
    } else {
        let rest = s.strip_prefix('a')?;
        (0i8, rest)
    };

    let axis = axis_part.parse::<u16>().ok()?;
    Some(SdlInputBinding::Axis {
        axis,
        dir,
        inverted,
    })
}

/// Parse one Windows `SDL_GameControllerDB` line (`guid,name,key:val,...,platform:Windows,`).
pub fn parse_sdl_mapping_line(line: &str, source: GamepadDbSource) -> Option<GamepadDbEntry> {
    let mut parts = line.split(',');
    let guid = parts.next()?.trim();
    let name = parts.next()?.trim();
    let (vid, pid) = parse_vid_pid_from_sdl_guid(guid)?;

    let mut platform_ok: Option<bool> = None;
    let mut controls = Vec::new();

    for field in parts {
        let token = field.trim();
        if token.is_empty() {
            continue;
        }
        let Some((k, v)) = token.split_once(':') else {
            continue;
        };
        let key = k.trim();
        let val = v.trim();
        if key.eq_ignore_ascii_case("platform") {
            platform_ok = Some(val.eq_ignore_ascii_case("Windows"));
            continue;
        }
        if let (Some(btn), Some(binding)) = (map_sdl_target_key(key), parse_sdl_input_binding(val))
        {
            controls.push(SdlMappedControl {
                button: btn,
                binding,
            });
        }
    }

    if platform_ok == Some(false) || controls.is_empty() {
        return None;
    }

    Some(GamepadDbEntry {
        vid,
        pid,
        guid: guid.to_ascii_lowercase(),
        name: name.to_string(),
        controls,
        source,
    })
}

/// Embedded community-verified Windows `SDL_GameControllerDB` entries (zlib License).
pub const BUILTIN_SDL_GAMECONTROLLER_DB: &str = r#"
# Sony DualShock 4 (v1, v2, Wireless Adapter) - Windows HID
030000004c050000c405000000000000,PS4 Controller,a:b1,b:b2,back:b8,dpdown:h0.4,dpleft:h0.8,dpright:h0.2,dpup:h0.1,guide:b12,leftshoulder:b4,leftstick:b10,lefttrigger:a3,leftx:a0,lefty:a1,rightshoulder:b5,rightstick:b11,righttrigger:a4,rightx:a2,righty:a5,start:b9,touchpad:b13,x:b0,y:b3,platform:Windows,
030000004c050000cc09000000000000,PS4 Controller,a:b1,b:b2,back:b8,dpdown:h0.4,dpleft:h0.8,dpright:h0.2,dpup:h0.1,guide:b12,leftshoulder:b4,leftstick:b10,lefttrigger:a3,leftx:a0,lefty:a1,rightshoulder:b5,rightstick:b11,righttrigger:a4,rightx:a2,righty:a5,start:b9,touchpad:b13,x:b0,y:b3,platform:Windows,
030000004c050000a00b000000000000,PS4 Wireless Adapter,a:b1,b:b2,back:b8,dpdown:h0.4,dpleft:h0.8,dpright:h0.2,dpup:h0.1,guide:b12,leftshoulder:b4,leftstick:b10,lefttrigger:a3,leftx:a0,lefty:a1,rightshoulder:b5,rightstick:b11,righttrigger:a4,rightx:a2,righty:a5,start:b9,touchpad:b13,x:b0,y:b3,platform:Windows,

# Sony DualSense & DualSense Edge - Windows HID
030000004c050000e60c000000000000,DualSense Wireless Controller,a:b1,b:b2,back:b8,dpdown:h0.4,dpleft:h0.8,dpright:h0.2,dpup:h0.1,guide:b12,leftshoulder:b4,leftstick:b10,lefttrigger:a3,leftx:a0,lefty:a1,rightshoulder:b5,rightstick:b11,righttrigger:a4,rightx:a2,righty:a5,start:b9,touchpad:b13,x:b0,y:b3,platform:Windows,
030000004c050000f20d000000000000,DualSense Edge Wireless Controller,a:b1,b:b2,back:b8,dpdown:h0.4,dpleft:h0.8,dpright:h0.2,dpup:h0.1,guide:b12,leftshoulder:b4,leftstick:b10,lefttrigger:a3,leftx:a0,lefty:a1,rightshoulder:b5,rightstick:b11,righttrigger:a4,rightx:a2,righty:a5,start:b9,touchpad:b13,x:b0,y:b3,platform:Windows,

# Nintendo Switch Pro Controller & Joy-Con - Windows HID
030000007e0500000920000000000000,Nintendo Switch Pro Controller,a:b0,b:b1,back:b8,dpdown:h0.4,dpleft:h0.8,dpright:h0.2,dpup:h0.1,guide:b12,leftshoulder:b4,leftstick:b10,lefttrigger:b6,leftx:a0,lefty:a1,rightshoulder:b5,rightstick:b11,righttrigger:b7,rightx:a2,righty:a3,start:b9,x:b2,y:b3,platform:Windows,
030000007e0500000620000000000000,Nintendo Switch Joy-Con (L),a:b0,b:b1,back:b8,dpdown:h0.4,dpleft:h0.8,dpright:h0.2,dpup:h0.1,leftshoulder:b4,leftstick:b10,lefttrigger:b6,start:b9,x:b2,y:b3,platform:Windows,
030000007e0500000720000000000000,Nintendo Switch Joy-Con (R),a:b0,b:b1,back:b8,dpdown:h0.4,dpleft:h0.8,dpright:h0.2,dpup:h0.1,rightshoulder:b5,rightstick:b11,righttrigger:b7,start:b9,x:b2,y:b3,platform:Windows,

# 8BitDo (SN30 Pro, SN30 Pro+, Pro 2, Ultimate) - Windows HID
03000000c82d00000161000000000000,8BitDo SN30 Pro,a:b1,b:b0,back:b10,dpdown:h0.4,dpleft:h0.8,dpright:h0.2,dpup:h0.1,guide:b2,leftshoulder:b6,leftstick:b13,lefttrigger:a5,leftx:a0,lefty:a1,rightshoulder:b7,rightstick:b14,righttrigger:a4,rightx:a2,righty:a3,start:b11,x:b4,y:b3,platform:Windows,
03000000c82d00000260000000000000,8BitDo SN30 Pro+,a:b1,b:b0,back:b10,dpdown:h0.4,dpleft:h0.8,dpright:h0.2,dpup:h0.1,guide:b12,leftshoulder:b6,leftstick:b13,lefttrigger:a5,leftx:a0,lefty:a1,rightshoulder:b7,rightstick:b14,righttrigger:a4,rightx:a2,righty:a3,start:b11,x:b4,y:b3,platform:Windows,
03000000c82d00000660000000000000,8BitDo Pro 2,a:b1,b:b0,back:b10,dpdown:h0.4,dpleft:h0.8,dpright:h0.2,dpup:h0.1,guide:b12,leftshoulder:b6,leftstick:b13,lefttrigger:a5,leftx:a0,lefty:a1,rightshoulder:b7,rightstick:b14,righttrigger:a4,rightx:a2,righty:a3,start:b11,x:b4,y:b3,platform:Windows,
03000000c82d00000f31000000000000,8BitDo Ultimate Wireless,a:b0,b:b1,back:b10,dpdown:h0.4,dpleft:h0.8,dpright:h0.2,dpup:h0.1,guide:b12,leftshoulder:b6,leftstick:b13,lefttrigger:b8,leftx:a0,lefty:a1,rightshoulder:b7,rightstick:b14,righttrigger:b9,rightx:a2,righty:a5,start:b11,x:b3,y:b4,platform:Windows,

# Logitech F310 / F510 / F710 (DirectInput mode) - Windows HID
030000006d04000016c2000000000000,Logitech Dual Action,a:b1,b:b2,back:b8,dpdown:h0.4,dpleft:h0.8,dpright:h0.2,dpup:h0.1,leftshoulder:b4,leftstick:b10,lefttrigger:b6,leftx:a0,lefty:a1,rightshoulder:b5,rightstick:b11,righttrigger:b7,rightx:a2,righty:a3,start:b9,x:b0,y:b3,platform:Windows,
030000006d04000018c2000000000000,Logitech RumblePad 2,a:b1,b:b2,back:b8,dpdown:h0.4,dpleft:h0.8,dpright:h0.2,dpup:h0.1,leftshoulder:b4,leftstick:b10,lefttrigger:b6,leftx:a0,lefty:a1,rightshoulder:b5,rightstick:b11,righttrigger:b7,rightx:a2,righty:a3,start:b9,x:b0,y:b3,platform:Windows,
030000006d04000019c2000000000000,Logitech F710 (DInput),a:b1,b:b2,back:b8,dpdown:h0.4,dpleft:h0.8,dpright:h0.2,dpup:h0.1,leftshoulder:b4,leftstick:b10,lefttrigger:b6,leftx:a0,lefty:a1,rightshoulder:b5,rightstick:b11,righttrigger:b7,rightx:a2,righty:a3,start:b9,x:b0,y:b3,platform:Windows,

# GameSir / Flydigi / Gulikit / Razer / Stadia (Windows HID fallback modes)
03000000383500000101000000000000,GameSir T4 Pro,a:b0,b:b1,back:b10,dpdown:h0.4,dpleft:h0.8,dpright:h0.2,dpup:h0.1,guide:b12,leftshoulder:b6,leftstick:b13,lefttrigger:b8,leftx:a0,lefty:a1,rightshoulder:b7,rightstick:b14,righttrigger:b9,rightx:a2,righty:a3,start:b11,x:b3,y:b4,platform:Windows,
03000000b40400001224000000000000,Flydigi Vader / Apex,a:b0,b:b1,back:b10,dpdown:h0.4,dpleft:h0.8,dpright:h0.2,dpup:h0.1,leftshoulder:b6,leftstick:b13,lefttrigger:b8,leftx:a0,lefty:a1,rightshoulder:b7,rightstick:b14,righttrigger:b9,rightx:a2,righty:a3,start:b11,x:b3,y:b4,platform:Windows,
03000000d620000013a7000000000000,PowerA / Switch HID Pad,a:b1,b:b2,back:b8,dpdown:h0.4,dpleft:h0.8,dpright:h0.2,dpup:h0.1,guide:b12,leftshoulder:b4,leftstick:b10,lefttrigger:b6,leftx:a0,lefty:a1,rightshoulder:b5,rightstick:b11,righttrigger:b7,rightx:a2,righty:a3,start:b9,x:b0,y:b3,platform:Windows,
03000000e10600000094000000000000,Google Stadia Controller,a:b0,b:b1,back:b10,dpdown:h0.4,dpleft:h0.8,dpright:h0.2,dpup:h0.1,guide:b12,leftshoulder:b6,leftstick:b13,lefttrigger:a5,leftx:a0,lefty:a1,rightshoulder:b7,rightstick:b14,righttrigger:a4,rightx:a2,righty:a3,start:b11,x:b3,y:b4,platform:Windows,
03000000790000000600000000000000,Generic USB Joystick,a:b2,b:b1,back:b8,dpdown:h0.4,dpleft:h0.8,dpright:h0.2,dpup:h0.1,leftshoulder:b4,leftstick:b10,lefttrigger:b6,leftx:a0,lefty:a1,rightshoulder:b5,rightstick:b11,righttrigger:b7,rightx:a2,righty:a3,start:b9,x:b3,y:b0,platform:Windows,
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_sdl_guid_vid_pid_little_endian() {
        // Sony DualShock 4 v1: 054C:05C4
        assert_eq!(
            parse_vid_pid_from_sdl_guid("030000004c050000c405000000000000"),
            Some((0x054C, 0x05C4))
        );
        // Sony DualSense: 054C:0CE6
        assert_eq!(
            parse_vid_pid_from_sdl_guid("030000004c050000e60c000000000000"),
            Some((0x054C, 0x0CE6))
        );
        // Nintendo Switch Pro: 057E:2009
        assert_eq!(
            parse_vid_pid_from_sdl_guid("030000007e0500000920000000000000"),
            Some((0x057E, 0x2009))
        );
        assert_eq!(parse_vid_pid_from_sdl_guid("invalid"), None);
    }

    #[test]
    fn builtin_db_filters_windows_and_resolves_known_controllers() {
        let db = GamepadDb::with_builtin();
        assert!(db.len() >= 15);
        assert!(db.lookup(0x054C, 0x05C4).is_some());
        assert!(db.lookup(0x054C, 0x0CE6).is_some());
        assert!(db.lookup(0x057E, 0x2009).is_some());
        assert!(db.lookup(0x046D, 0xC219).is_some());
    }

    #[test]
    fn non_windows_lines_are_ignored_and_user_override_wins() {
        let mut db = GamepadDb::with_builtin();
        let inserted = db.ingest_str(
            "030000004c050000e60c000000000000,DualSense Linux,a:b0,platform:Linux,\n\
             030000004c050000e60c000000000000,Custom DualSense,a:b5,r3:b11,rightstick:b15,platform:Windows,\n",
            GamepadDbSource::UserOverride,
        );
        assert_eq!(inserted, 1);
        let entry = db.lookup(0x054C, 0x0CE6).expect("dualsense entry");
        assert_eq!(entry.source, GamepadDbSource::UserOverride);
        assert!(entry.controls.iter().any(|c| {
            c.button == GamepadButton::South && c.binding == SdlInputBinding::Button(5)
        }));
    }

    #[test]
    fn evaluate_inputs_handles_buttons_hats_and_triggers() {
        let db = GamepadDb::with_builtin();
        let entry = db.lookup(0x054C, 0x0CE6).expect("dualsense");
        let mut buttons = vec![false; 16];
        buttons[11] = true; // rightstick (R3)
        let hats = [0x01u8]; // D-Pad Up
        let axes_signed = [0.0f32; 6];
        let mut axes_unsigned = [0.0f32; 6];
        axes_unsigned[3] = 0.85; // lefttrigger

        let (mask, lt, rt) =
            entry.evaluate_inputs(&buttons, &hats, &axes_signed, &axes_unsigned, 0.45);
        assert_ne!(mask & GamepadButton::R3.bit(), 0);
        assert_ne!(mask & GamepadButton::DpadUp.bit(), 0);
        assert_ne!(mask & GamepadButton::Lt.bit(), 0);
        assert_eq!(mask & GamepadButton::Rt.bit(), 0);
        assert!((lt - 0.85).abs() < 0.01);
        assert_eq!(rt, 0.0);
    }
}
