//! Canonical controller / gamepad button model, combo parser, glyph formatter, and config.
//!
//! Kept 100% pure-Rust in `gh-core` with zero Win32 dependencies so core, net, HUD,
//! and Win32 backends share exact token normalization and display formatting.

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};

/// Canonical 14 app actions supported by controller bindings.
pub const GAMEPAD_ACTION_NAMES: [&str; 14] = [
    "sync",
    "debug",
    "switch",
    "nav_mark",
    "nav_undo",
    "nav_guide",
    "nav_guide_next",
    "nav_next",
    "nav_layout",
    "nav_toggle",
    "nav_unlock",
    "radar_toggle",
    "route_prev",
    "route_next",
];

pub const VALID_GAMEPAD_GLYPHS: [&str; 4] = ["auto", "xbox", "playstation", "nintendo"];
pub const DEFAULT_GAMEPAD_TRIGGER_THRESHOLD: f32 = 0.50;
pub const DEFAULT_GAMEPAD_STICK_DEADZONE: f32 = 0.25;
pub const CURRENT_GAMEPAD_PROFILE_VERSION: u32 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GamepadGlyphStyle {
    #[default]
    Auto,
    Xbox,
    PlayStation,
    Nintendo,
}

impl GamepadGlyphStyle {
    pub fn from_str_lossy(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "xbox" => Self::Xbox,
            "playstation" | "ps" | "ps4" | "ps5" | "dualsense" | "ds4" => Self::PlayStation,
            "nintendo" | "switch" | "procon" => Self::Nintendo,
            _ => Self::Auto,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Xbox => "xbox",
            Self::PlayStation => "playstation",
            Self::Nintendo => "nintendo",
        }
    }
}

#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum GamepadButton {
    South = 0,
    East = 1,
    West = 2,
    North = 3,
    Lb = 4,
    Rb = 5,
    Lt = 6,
    Rt = 7,
    L3 = 8,
    R3 = 9,
    View = 10,
    Menu = 11,
    DpadUp = 12,
    DpadDown = 13,
    DpadLeft = 14,
    DpadRight = 15,
    Touchpad = 16,
}

impl GamepadButton {
    pub const ALL: [GamepadButton; 17] = [
        Self::South,
        Self::East,
        Self::West,
        Self::North,
        Self::Lb,
        Self::Rb,
        Self::Lt,
        Self::Rt,
        Self::L3,
        Self::R3,
        Self::View,
        Self::Menu,
        Self::DpadUp,
        Self::DpadDown,
        Self::DpadLeft,
        Self::DpadRight,
        Self::Touchpad,
    ];

    #[inline]
    pub const fn bit(self) -> u32 {
        1u32 << (self as u32)
    }

    /// Canonical lowercase persistence token (Xbox-neutral internal representation).
    pub const fn canonical_token(self) -> &'static str {
        match self {
            Self::South => "a",
            Self::East => "b",
            Self::West => "x",
            Self::North => "y",
            Self::Lb => "lb",
            Self::Rb => "rb",
            Self::Lt => "lt",
            Self::Rt => "rt",
            Self::L3 => "l3",
            Self::R3 => "r3",
            Self::View => "view",
            Self::Menu => "menu",
            Self::DpadUp => "dpad_up",
            Self::DpadDown => "dpad_down",
            Self::DpadLeft => "dpad_left",
            Self::DpadRight => "dpad_right",
            Self::Touchpad => "touchpad",
        }
    }

    /// Deterministic modifier sort rank (`R3`, `L3`, bumpers/triggers, `View`, `Menu`, then ordinal).
    const fn modifier_rank(self) -> u8 {
        match self {
            Self::R3 => 0,
            Self::L3 => 1,
            Self::Lb => 2,
            Self::Rb => 3,
            Self::Lt => 4,
            Self::Rt => 5,
            Self::View => 6,
            Self::Menu => 7,
            other => 10 + (other as u8),
        }
    }

    pub fn parse_token(raw: &str) -> Option<Self> {
        let cleaned = raw.trim().to_ascii_lowercase().replace('-', "_");
        match cleaned.as_str() {
            "a" | "south" | "cross" => Some(Self::South),
            "b" | "east" | "circle" => Some(Self::East),
            "x" | "west" | "square" => Some(Self::West),
            "y" | "north" | "triangle" => Some(Self::North),
            "lb" | "l1" | "l" | "leftshoulder" | "lbumper" => Some(Self::Lb),
            "rb" | "r1" | "r" | "rightshoulder" | "rbumper" => Some(Self::Rb),
            "lt" | "l2" | "zl" | "lefttrigger" | "ltrigger" => Some(Self::Lt),
            "rt" | "r2" | "zr" | "righttrigger" | "rtrigger" => Some(Self::Rt),
            "l3" | "ls" | "leftstick" | "lthumb" => Some(Self::L3),
            "r3" | "rs" | "rightstick" | "rthumb" => Some(Self::R3),
            "view" | "back" | "select" | "create" | "share" | "minus" => Some(Self::View),
            "menu" | "start" | "options" | "plus" => Some(Self::Menu),
            "dpad_up" | "dpup" | "d_up" | "up" => Some(Self::DpadUp),
            "dpad_down" | "dpdown" | "d_down" | "down" => Some(Self::DpadDown),
            "dpad_left" | "dpleft" | "d_left" | "left" => Some(Self::DpadLeft),
            "dpad_right" | "dpright" | "d_right" | "right" => Some(Self::DpadRight),
            "touchpad" | "touch" | "pad" => Some(Self::Touchpad),
            _ => None,
        }
    }

    pub const fn display_label(self, style: GamepadGlyphStyle) -> &'static str {
        match style {
            GamepadGlyphStyle::Auto | GamepadGlyphStyle::Xbox => match self {
                Self::South => "A",
                Self::East => "B",
                Self::West => "X",
                Self::North => "Y",
                Self::Lb => "LB",
                Self::Rb => "RB",
                Self::Lt => "LT",
                Self::Rt => "RT",
                Self::L3 => "L3",
                Self::R3 => "R3",
                Self::View => "View",
                Self::Menu => "Menu",
                Self::DpadUp => "D-Up",
                Self::DpadDown => "D-Down",
                Self::DpadLeft => "D-Left",
                Self::DpadRight => "D-Right",
                Self::Touchpad => "Touchpad",
            },
            GamepadGlyphStyle::PlayStation => match self {
                Self::South => "✕",
                Self::East => "○",
                Self::West => "□",
                Self::North => "△",
                Self::Lb => "L1",
                Self::Rb => "R1",
                Self::Lt => "L2",
                Self::Rt => "R2",
                Self::L3 => "L3",
                Self::R3 => "R3",
                Self::View => "Create",
                Self::Menu => "Options",
                Self::DpadUp => "D-Up",
                Self::DpadDown => "D-Down",
                Self::DpadLeft => "D-Left",
                Self::DpadRight => "D-Right",
                Self::Touchpad => "Touchpad",
            },
            GamepadGlyphStyle::Nintendo => match self {
                Self::South => "B",
                Self::East => "A",
                Self::West => "Y",
                Self::North => "X",
                Self::Lb => "L",
                Self::Rb => "R",
                Self::Lt => "ZL",
                Self::Rt => "ZR",
                Self::L3 => "L3",
                Self::R3 => "R3",
                Self::View => "-",
                Self::Menu => "+",
                Self::DpadUp => "D-Up",
                Self::DpadDown => "D-Down",
                Self::DpadLeft => "D-Left",
                Self::DpadRight => "D-Right",
                Self::Touchpad => "Touchpad",
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedGamepadCombo {
    pub modifiers: Vec<GamepadButton>,
    pub trigger: GamepadButton,
    pub modifier_mask: u32,
    pub trigger_mask: u32,
    pub full_mask: u32,
    pub normalized: String,
}

/// Parses 1..=3 button chord (`"<mod1>+<mod2>+<trigger>"`), keeping order of trigger at the end
/// and sorting distinct modifiers deterministically. Rejects invalid tokens or duplicate trigger.
pub fn parse_gamepad_combo(raw: &str) -> Option<ParsedGamepadCombo> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    let mut buttons = Vec::new();
    for tok in trimmed.split('+').map(str::trim).filter(|s| !s.is_empty()) {
        let btn = GamepadButton::parse_token(tok)?;
        buttons.push(btn);
    }
    if buttons.is_empty() || buttons.len() > 3 {
        return None;
    }

    let trigger = *buttons.last()?;
    let mut mod_set = BTreeSet::new();
    for &b in &buttons[..buttons.len() - 1] {
        if b == trigger || !mod_set.insert(b) {
            return None;
        }
    }

    let mut modifiers: Vec<GamepadButton> = mod_set.into_iter().collect();
    modifiers.sort_by_key(|b| (b.modifier_rank(), *b as u8));

    let mut modifier_mask = 0u32;
    let mut parts: Vec<&'static str> = Vec::with_capacity(modifiers.len() + 1);
    for &m in &modifiers {
        modifier_mask |= m.bit();
        parts.push(m.canonical_token());
    }
    let trigger_mask = trigger.bit();
    parts.push(trigger.canonical_token());

    Some(ParsedGamepadCombo {
        modifiers,
        trigger,
        modifier_mask,
        trigger_mask,
        full_mask: modifier_mask | trigger_mask,
        normalized: parts.join("+"),
    })
}

pub fn normalize_gamepad_combo(raw: &str) -> String {
    parse_gamepad_combo(raw)
        .map(|p| p.normalized)
        .unwrap_or_default()
}

pub fn format_gamepad_combo_display(raw: &str, style: GamepadGlyphStyle) -> String {
    let Some(parsed) = parse_gamepad_combo(raw) else {
        return String::new();
    };
    let mut parts: Vec<&'static str> = Vec::with_capacity(parsed.modifiers.len() + 1);
    for m in parsed.modifiers {
        parts.push(m.display_label(style));
    }
    parts.push(parsed.trigger.display_label(style));
    parts.join(" + ")
}

/// Non-conflicting default chord preset using `R3`/`L3` holds (minimal Genshin overlap).
pub fn safe_default_gamepad_bindings() -> BTreeMap<String, String> {
    let pairs = [
        ("nav_mark", "r3+x"),
        ("nav_undo", "r3+b"),
        ("nav_next", "r3+rb"),
        ("nav_guide", "r3+y"),
        ("nav_guide_next", "r3+a"),
        ("radar_toggle", "l3+rb"),
        ("route_prev", "r3+dpad_left"),
        ("route_next", "r3+dpad_right"),
        ("switch", "r3+view"),
        ("nav_unlock", "r3+l3"),
        ("sync", "l3+view"),
        ("nav_toggle", "l3+lb"),
        ("nav_layout", ""),
        ("debug", ""),
    ];
    let mut out = BTreeMap::new();
    for (k, v) in pairs {
        out.insert(k.to_owned(), v.to_owned());
    }
    out
}

fn is_false(v: &bool) -> bool {
    !*v
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct GamepadConfig {
    pub enabled: bool,
    /// Set to `true` once the user explicitly toggles, binds, clears, or applies a preset,
    /// preventing automatic out-of-the-box activation from overriding explicit opt-out.
    #[serde(default, skip_serializing_if = "is_false")]
    pub user_configured: bool,
    pub profile_version: u32,
    pub glyph_style: String,
    pub hud_safe_area: bool,
    pub trigger_threshold: f32,
    pub stick_deadzone: f32,
    pub bindings: BTreeMap<String, String>,
}

impl Default for GamepadConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            user_configured: false,
            profile_version: CURRENT_GAMEPAD_PROFILE_VERSION,
            glyph_style: "auto".to_owned(),
            hud_safe_area: false,
            trigger_threshold: DEFAULT_GAMEPAD_TRIGGER_THRESHOLD,
            stick_deadzone: DEFAULT_GAMEPAD_STICK_DEADZONE,
            bindings: BTreeMap::new(),
        }
    }
}

impl<'de> Deserialize<'de> for GamepadConfig {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let val = Value::deserialize(deserializer)?;
        let Some(map) = val.as_object() else {
            return Err(serde::de::Error::custom("gamepad config must be an object"));
        };
        Ok(Self::from_json_map(map))
    }
}

impl GamepadConfig {
    pub fn from_json_map(map: &Map<String, Value>) -> Self {
        let mut cfg = Self::default();
        let loaded_ver = map
            .get("profile_version")
            .and_then(Value::as_u64)
            .unwrap_or(1) as u32;
        if let Some(b) = map.get("enabled").and_then(Value::as_bool) {
            cfg.enabled = b;
        }
        if let Some(uc) = map.get("user_configured").and_then(Value::as_bool) {
            cfg.user_configured = uc;
        }
        if let Some(gs) = map.get("glyph_style").and_then(Value::as_str) {
            cfg.glyph_style = gs.to_owned();
        }
        if let Some(sa) = map
            .get("hud_safe_area")
            .or_else(|| map.get("gamepad_hud_layout"))
            .and_then(Value::as_bool)
        {
            cfg.hud_safe_area = sa;
        }
        if let Some(tt) = map.get("trigger_threshold").and_then(Value::as_f64)
            && tt.is_finite()
        {
            cfg.trigger_threshold = tt as f32;
        }
        if let Some(sd) = map.get("stick_deadzone").and_then(Value::as_f64)
            && sd.is_finite()
        {
            cfg.stick_deadzone = sd as f32;
        }
        if let Some(obj) = map.get("bindings").and_then(Value::as_object) {
            for (k, v) in obj {
                if let Some(s) = v.as_str() {
                    cfg.bindings.insert(k.to_ascii_lowercase(), s.to_owned());
                }
            }
        }
        cfg.normalize();
        if loaded_ver < CURRENT_GAMEPAD_PROFILE_VERSION {
            let radar_is_legacy = cfg
                .bindings
                .get("radar_toggle")
                .is_some_and(|v| v == "r3+lb");
            let target_taken = cfg
                .bindings
                .iter()
                .any(|(act, combo)| act != "radar_toggle" && combo == "l3+rb");
            if radar_is_legacy && !target_taken {
                cfg.bindings
                    .insert("radar_toggle".to_owned(), "l3+rb".to_owned());
            }
        }
        cfg.profile_version = CURRENT_GAMEPAD_PROFILE_VERSION;
        cfg
    }

    pub fn normalize(&mut self) {
        if self.profile_version < CURRENT_GAMEPAD_PROFILE_VERSION {
            self.profile_version = CURRENT_GAMEPAD_PROFILE_VERSION;
        }
        self.glyph_style = GamepadGlyphStyle::from_str_lossy(&self.glyph_style)
            .as_str()
            .to_owned();

        if !self.trigger_threshold.is_finite() {
            self.trigger_threshold = DEFAULT_GAMEPAD_TRIGGER_THRESHOLD;
        } else {
            self.trigger_threshold =
                (self.trigger_threshold.clamp(0.20, 0.85) * 100.0).round() / 100.0;
        }

        if !self.stick_deadzone.is_finite() {
            self.stick_deadzone = DEFAULT_GAMEPAD_STICK_DEADZONE;
        } else {
            self.stick_deadzone = (self.stick_deadzone.clamp(0.05, 0.60) * 100.0).round() / 100.0;
        }

        let mut clean = BTreeMap::new();
        for (act, raw) in &self.bindings {
            let act_norm = act.trim().to_ascii_lowercase();
            if !GAMEPAD_ACTION_NAMES.contains(&act_norm.as_str()) {
                continue;
            }
            let norm_combo = normalize_gamepad_combo(raw);
            if !norm_combo.is_empty() {
                clean.insert(act_norm, norm_combo);
            }
        }
        self.bindings = clean;
    }

    pub fn resolved_bindings_map(&self) -> BTreeMap<String, String> {
        let mut out = BTreeMap::new();
        for act in GAMEPAD_ACTION_NAMES {
            let val = self
                .bindings
                .get(act)
                .map(|s| normalize_gamepad_combo(s))
                .unwrap_or_default();
            out.insert(act.to_owned(), val);
        }
        out
    }

    pub fn set_action_binding(&mut self, action: &str, combo: &str) -> bool {
        let act_norm = action.trim().to_ascii_lowercase();
        if !GAMEPAD_ACTION_NAMES.contains(&act_norm.as_str()) {
            return false;
        }
        if combo.trim().is_empty() {
            self.bindings.remove(&act_norm);
            return true;
        }
        let norm = normalize_gamepad_combo(combo);
        if norm.is_empty() {
            return false;
        }
        self.bindings.insert(act_norm, norm);
        true
    }

    /// True when no explicit user choice was recorded and a verified real controller
    /// may safely auto-activate `safe_default_gamepad_bindings()` out of the box.
    pub fn should_auto_enable_on_connect(&self) -> bool {
        !self.enabled && !self.user_configured && self.bindings.is_empty()
    }

    /// Enable controller support with the conflict-safe default chords.
    pub fn activate_safe_defaults(&mut self) {
        self.enabled = true;
        self.bindings = safe_default_gamepad_bindings();
        self.normalize();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn button_aliases_and_glyphs_cover_all_families() {
        assert_eq!(GamepadButton::parse_token("Cross"), Some(GamepadButton::South));
        assert_eq!(GamepadButton::parse_token("Circle"), Some(GamepadButton::East));
        assert_eq!(GamepadButton::parse_token("Square"), Some(GamepadButton::West));
        assert_eq!(GamepadButton::parse_token("Triangle"), Some(GamepadButton::North));
        assert_eq!(GamepadButton::parse_token("R1"), Some(GamepadButton::Rb));
        assert_eq!(GamepadButton::parse_token("ZL"), Some(GamepadButton::Lt));
        assert_eq!(GamepadButton::parse_token("Options"), Some(GamepadButton::Menu));
        assert_eq!(GamepadButton::parse_token("Create"), Some(GamepadButton::View));
        assert_eq!(GamepadButton::parse_token("dpup"), Some(GamepadButton::DpadUp));

        assert_eq!(
            format_gamepad_combo_display("R3+Square", GamepadGlyphStyle::PlayStation),
            "R3 + □"
        );
        assert_eq!(
            format_gamepad_combo_display("r3+x", GamepadGlyphStyle::Xbox),
            "R3 + X"
        );
        assert_eq!(
            format_gamepad_combo_display("r3+x", GamepadGlyphStyle::Nintendo),
            "R3 + Y"
        );
        assert_eq!(
            format_gamepad_combo_display("r3+view", GamepadGlyphStyle::Nintendo),
            "R3 + -"
        );
    }

    #[test]
    fn combo_parser_orders_modifiers_and_rejects_invalid() {
        let parsed = parse_gamepad_combo("lb+R3+square").expect("3-button chord");
        assert_eq!(parsed.normalized, "r3+lb+x");
        assert_eq!(parsed.modifiers, vec![GamepadButton::R3, GamepadButton::Lb]);
        assert_eq!(parsed.trigger, GamepadButton::West);
        assert_eq!(
            parsed.full_mask,
            GamepadButton::R3.bit() | GamepadButton::Lb.bit() | GamepadButton::West.bit()
        );

        assert!(parse_gamepad_combo("").is_none());
        assert!(parse_gamepad_combo("r3+r3").is_none());
        assert!(parse_gamepad_combo("a+b+x+y").is_none());
        assert!(parse_gamepad_combo("unknown_btn").is_none());
    }

    #[test]
    fn safe_defaults_have_no_duplicates_among_non_empty_entries() {
        let defaults = safe_default_gamepad_bindings();
        let mut seen = HashSet::new();
        for act in GAMEPAD_ACTION_NAMES {
            let val = defaults.get(act).expect("action key present");
            if !val.is_empty() {
                assert!(parse_gamepad_combo(val).is_some(), "invalid preset for {act}");
                assert!(seen.insert(val.as_str()), "duplicate preset combo {val}");
            }
        }
    }

    #[test]
    fn gamepad_config_normalizes_and_roundtrips() {
        let raw = serde_json::json!({
            "enabled": true,
            "glyph_style": "PS5",
            "hud_safe_area": true,
            "trigger_threshold": 0.99,
            "stick_deadzone": 0.01,
            "bindings": {
                "nav_mark": "R3 + Square",
                "nav_undo": "",
                "bogus_action": "r3+a",
                "nav_next": "not_a_button"
            }
        });
        let cfg = GamepadConfig::from_json_map(raw.as_object().unwrap());
        assert!(cfg.enabled);
        assert_eq!(cfg.glyph_style, "playstation");
        assert!(cfg.hud_safe_area);
        assert!((cfg.trigger_threshold - 0.85).abs() < 1e-6);
        assert!((cfg.stick_deadzone - 0.05).abs() < 1e-6);
        assert_eq!(cfg.bindings.get("nav_mark").map(String::as_str), Some("r3+x"));
        assert!(!cfg.bindings.contains_key("nav_undo"));
        assert!(!cfg.bindings.contains_key("bogus_action"));
        assert!(!cfg.bindings.contains_key("nav_next"));

        let resolved = cfg.resolved_bindings_map();
        assert_eq!(resolved.len(), GAMEPAD_ACTION_NAMES.len());
        assert_eq!(resolved["nav_undo"], "");
    }

    #[test]
    fn auto_enable_helper_activates_fresh_config_and_respects_user_opt_out() {
        let mut fresh = GamepadConfig::default();
        assert!(fresh.should_auto_enable_on_connect());
        fresh.activate_safe_defaults();
        assert!(fresh.enabled);
        assert!(!fresh.user_configured);
        assert_eq!(fresh.bindings.get("nav_mark").map(String::as_str), Some("r3+x"));
        assert!(!fresh.should_auto_enable_on_connect());

        let opt_out = GamepadConfig {
            enabled: false,
            user_configured: true,
            ..GamepadConfig::default()
        };
        assert!(!opt_out.should_auto_enable_on_connect());
        let json = serde_json::to_value(&opt_out).expect("serialize");
        assert_eq!(json.get("user_configured").and_then(Value::as_bool), Some(true));
        let reparsed: GamepadConfig = serde_json::from_value(json).expect("deserialize");
        assert!(reparsed.user_configured);
    }

    #[test]
    fn safe_default_radar_is_l3_rb_and_legacy_v1_migrates_safely() {
        let defaults = safe_default_gamepad_bindings();
        assert_eq!(defaults.get("radar_toggle").map(String::as_str), Some("l3+rb"));

        // 1. Legacy v1 config (no profile_version) with `r3+lb` migrates to `l3+rb`.
        let v1_json = serde_json::json!({
            "enabled": true,
            "bindings": {
                "nav_mark": "r3+x",
                "radar_toggle": "R3 + LB"
            }
        });
        let cfg1 = GamepadConfig::from_json_map(v1_json.as_object().unwrap());
        assert_eq!(cfg1.profile_version, CURRENT_GAMEPAD_PROFILE_VERSION);
        assert_eq!(
            cfg1.bindings.get("radar_toggle").map(String::as_str),
            Some("l3+rb")
        );

        // 2. Legacy v1 config where another action already uses `l3+rb` does not duplicate it.
        let v1_taken_json = serde_json::json!({
            "enabled": true,
            "bindings": {
                "nav_mark": "l3+rb",
                "radar_toggle": "r3+lb"
            }
        });
        let cfg2 = GamepadConfig::from_json_map(v1_taken_json.as_object().unwrap());
        assert_eq!(
            cfg2.bindings.get("radar_toggle").map(String::as_str),
            Some("r3+lb")
        );

        // 3. Legacy v1 config with custom `radar_toggle` preserves the custom binding.
        let v1_custom_json = serde_json::json!({
            "enabled": true,
            "bindings": {
                "radar_toggle": "r3+dpad_up"
            }
        });
        let cfg3 = GamepadConfig::from_json_map(v1_custom_json.as_object().unwrap());
        assert_eq!(
            cfg3.bindings.get("radar_toggle").map(String::as_str),
            Some("r3+dpad_up")
        );

        // 4. v2 config where the user explicitly chose `r3+lb` keeps `r3+lb`.
        let v2_explicit_json = serde_json::json!({
            "enabled": true,
            "profile_version": 2,
            "bindings": {
                "radar_toggle": "r3+lb"
            }
        });
        let cfg4 = GamepadConfig::from_json_map(v2_explicit_json.as_object().unwrap());
        assert_eq!(
            cfg4.bindings.get("radar_toggle").map(String::as_str),
            Some("r3+lb")
        );
    }
}
