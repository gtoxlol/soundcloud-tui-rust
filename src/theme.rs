use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use ratatui::style::Color;
use serde::{Deserialize, Serialize};

/// Built-in UI color themes selectable from Settings or exported to `theme.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemePreset {
    WarmStudioCharcoal,
    PureGraphite,
    TerminalNative,
}

impl ThemePreset {
    pub fn label(self) -> &'static str {
        match self {
            ThemePreset::WarmStudioCharcoal => "Warm Studio Charcoal",
            ThemePreset::PureGraphite => "Pure Graphite",
            ThemePreset::TerminalNative => "Terminal Native",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "warm studio charcoal" | "warm" | "warm_studio_charcoal" => {
                Some(ThemePreset::WarmStudioCharcoal)
            }
            "pure graphite" | "graphite" | "pure_graphite" => Some(ThemePreset::PureGraphite),
            "terminal native" | "native" | "terminal_native" | "transparent" => {
                Some(ThemePreset::TerminalNative)
            }
            _ => None,
        }
    }

    pub fn next(self) -> Self {
        match self {
            ThemePreset::WarmStudioCharcoal => ThemePreset::PureGraphite,
            ThemePreset::PureGraphite => ThemePreset::TerminalNative,
            ThemePreset::TerminalNative => ThemePreset::WarmStudioCharcoal,
        }
    }

    pub fn palette(self) -> ThemePalette {
        match self {
            ThemePreset::WarmStudioCharcoal => ThemePalette::warm_studio_charcoal(),
            ThemePreset::PureGraphite => ThemePalette::pure_graphite(),
            ThemePreset::TerminalNative => ThemePalette::terminal_native(),
        }
    }
}

/// Serializable JSON color theme persisted at `theme.json`.
///
/// Colors accept 6-digit hex (`"#161513"`), 3-digit hex (`"#f50"`), or `"reset"` for
/// inheriting the host terminal background.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct ThemePalette {
    pub name: String,
    pub sidebar_bg: String,
    pub bg: String,
    pub surface: String,
    pub selected_bg: String,
    pub border: String,
    pub border_focus: String,
    pub text: String,
    pub text_secondary: String,
    pub text_muted: String,
    pub accent: String,
    pub accent_soft: String,
    pub waveform_unplayed: String,
    pub positive: String,
    pub warning: String,
    pub negative: String,
}

impl Default for ThemePalette {
    fn default() -> Self {
        Self::warm_studio_charcoal()
    }
}

impl ThemePalette {
    pub fn warm_studio_charcoal() -> Self {
        Self {
            name: "Warm Studio Charcoal".into(),
            sidebar_bg: "#12110f".into(),
            bg: "#161513".into(),
            surface: "#1c1a18".into(),
            selected_bg: "#262421".into(),
            border: "#2e2a25".into(),
            border_focus: "#5c5247".into(),
            text: "#efe9de".into(),
            text_secondary: "#aaa398".into(),
            text_muted: "#8a847a".into(),
            accent: "#ff5500".into(),
            accent_soft: "#9a3b0f".into(),
            waveform_unplayed: "#4d463e".into(),
            positive: "#4cc38a".into(),
            warning: "#d49b42".into(),
            negative: "#e5484d".into(),
        }
    }

    pub fn pure_graphite() -> Self {
        Self {
            name: "Pure Graphite".into(),
            sidebar_bg: "#0f0f10".into(),
            bg: "#141415".into(),
            surface: "#19191b".into(),
            selected_bg: "#232325".into(),
            border: "#2b2b2e".into(),
            border_focus: "#54545a".into(),
            text: "#ededed".into(),
            text_secondary: "#a1a1a6".into(),
            text_muted: "#85858b".into(),
            accent: "#ff5500".into(),
            accent_soft: "#943910".into(),
            waveform_unplayed: "#48484e".into(),
            positive: "#4cc38a".into(),
            warning: "#d49b42".into(),
            negative: "#e5484d".into(),
        }
    }

    pub fn terminal_native() -> Self {
        Self {
            name: "Terminal Native".into(),
            sidebar_bg: "reset".into(),
            bg: "reset".into(),
            surface: "reset".into(),
            selected_bg: "#262421".into(),
            border: "#3b3630".into(),
            border_focus: "#6e6357".into(),
            text: "#efe9de".into(),
            text_secondary: "#aaa398".into(),
            text_muted: "#8a847a".into(),
            accent: "#ff5500".into(),
            accent_soft: "#9a3b0f".into(),
            waveform_unplayed: "#4d463e".into(),
            positive: "#4cc38a".into(),
            warning: "#d49b42".into(),
            negative: "#e5484d".into(),
        }
    }

    /// Reads `theme.json` from disk, or creates it with the Warm Studio Charcoal default if absent.
    /// Returns `(palette, optional_warning)` so invalid JSON never crashes the TUI.
    pub fn load_or_create(path: &Path) -> (Self, Option<String>) {
        if !path.exists() {
            let def = Self::default();
            let _ = def.save_to(path);
            return (def, None);
        }
        match Self::load_from(path) {
            Ok(p) => (p, None),
            Err(e) => (Self::default(), Some(format!("theme.json invalid ({e}) — using default"))),
        }
    }

    pub fn load_from(path: &Path) -> Result<Self> {
        let raw = fs::read_to_string(path)
            .with_context(|| format!("failed reading theme file {}", path.display()))?;
        let parsed: Self = serde_json::from_str(&raw)
            .with_context(|| format!("failed parsing theme JSON {}", path.display()))?;
        Ok(parsed)
    }

    pub fn save_to(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).with_context(|| {
                format!("failed creating theme directory {}", parent.display())
            })?;
        }
        let body = serde_json::to_string_pretty(self).context("failed serializing theme")?;
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, format!("{body}\n"))
            .with_context(|| format!("failed writing {}", tmp.display()))?;
        fs::rename(&tmp, path)
            .with_context(|| format!("failed replacing {}", path.display()))?;
        Ok(())
    }

    pub fn resolve(&self) -> ResolvedTheme {
        let fb = ResolvedTheme::warm_studio_charcoal_defaults();
        ResolvedTheme {
            sidebar_bg: parse_color(&self.sidebar_bg).unwrap_or(fb.sidebar_bg),
            bg: parse_color(&self.bg).unwrap_or(fb.bg),
            surface: parse_color(&self.surface).unwrap_or(fb.surface),
            selected_bg: parse_color(&self.selected_bg).unwrap_or(fb.selected_bg),
            border: parse_color(&self.border).unwrap_or(fb.border),
            border_focus: parse_color(&self.border_focus).unwrap_or(fb.border_focus),
            text: parse_color(&self.text).unwrap_or(fb.text),
            text_secondary: parse_color(&self.text_secondary).unwrap_or(fb.text_secondary),
            text_muted: parse_color(&self.text_muted).unwrap_or(fb.text_muted),
            accent: parse_color(&self.accent).unwrap_or(fb.accent),
            accent_soft: parse_color(&self.accent_soft).unwrap_or(fb.accent_soft),
            waveform_unplayed: parse_color(&self.waveform_unplayed)
                .unwrap_or(fb.waveform_unplayed),
            positive: parse_color(&self.positive).unwrap_or(fb.positive),
            warning: parse_color(&self.warning).unwrap_or(fb.warning),
            negative: parse_color(&self.negative).unwrap_or(fb.negative),
        }
    }
}

/// Pre-parsed ratatui colors ready for zero-allocation frame rendering.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResolvedTheme {
    pub sidebar_bg: Color,
    pub bg: Color,
    pub surface: Color,
    pub selected_bg: Color,
    pub border: Color,
    pub border_focus: Color,
    pub text: Color,
    pub text_secondary: Color,
    pub text_muted: Color,
    pub accent: Color,
    pub accent_soft: Color,
    pub waveform_unplayed: Color,
    pub positive: Color,
    pub warning: Color,
    pub negative: Color,
}

impl Default for ResolvedTheme {
    fn default() -> Self {
        Self::warm_studio_charcoal_defaults()
    }
}

impl ResolvedTheme {
    const fn warm_studio_charcoal_defaults() -> Self {
        Self {
            sidebar_bg: Color::Rgb(0x12, 0x11, 0x0f),
            bg: Color::Rgb(0x16, 0x15, 0x13),
            surface: Color::Rgb(0x1c, 0x1a, 0x18),
            selected_bg: Color::Rgb(0x26, 0x24, 0x21),
            border: Color::Rgb(0x2e, 0x2a, 0x25),
            border_focus: Color::Rgb(0x5c, 0x52, 0x47),
            text: Color::Rgb(0xef, 0xe9, 0xde),
            text_secondary: Color::Rgb(0xaa, 0xa3, 0x98),
            text_muted: Color::Rgb(0x8a, 0x84, 0x7a),
            accent: Color::Rgb(0xff, 0x55, 0x00),
            accent_soft: Color::Rgb(0x9a, 0x3b, 0x0f),
            waveform_unplayed: Color::Rgb(0x4d, 0x46, 0x3e),
            positive: Color::Rgb(0x4c, 0xc3, 0x8a),
            warning: Color::Rgb(0xd4, 0x9b, 0x42),
            negative: Color::Rgb(0xe5, 0x48, 0x4d),
        }
    }
}

pub fn parse_color(raw: &str) -> Option<Color> {
    let s = raw.trim();
    if matches!(
        s.to_ascii_lowercase().as_str(),
        "reset" | "transparent" | "default"
    ) {
        return Some(Color::Reset);
    }
    let hex = s.strip_prefix('#')?;
    match hex.len() {
        6 => {
            let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
            let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
            let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
            Some(Color::Rgb(r, g, b))
        }
        3 => {
            let r = u8::from_str_radix(&hex[0..1], 16).ok()? * 17;
            let g = u8::from_str_radix(&hex[1..2], 16).ok()? * 17;
            let b = u8::from_str_radix(&hex[2..3], 16).ok()? * 17;
            Some(Color::Rgb(r, g, b))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warm_studio_charcoal_is_default_and_resolves_cleanly() {
        let palette = ThemePalette::default();
        assert_eq!(palette.name, "Warm Studio Charcoal");
        let resolved = palette.resolve();
        assert_eq!(resolved.sidebar_bg, Color::Rgb(0x12, 0x11, 0x0f));
        assert_eq!(resolved.bg, Color::Rgb(0x16, 0x15, 0x13));
        assert_eq!(resolved.accent, Color::Rgb(0xff, 0x55, 0x00));
    }

    #[test]
    fn json_round_trip_and_partial_override_preserve_defaults() {
        let dir = std::env::temp_dir().join(format!("sc_cli_theme_test_{}", std::process::id()));
        let path = dir.join("theme.json");
        std::fs::create_dir_all(&dir).unwrap();

        std::fs::write(&path, r##"{ "name": "Custom", "bg": "reset", "accent": "#00aa88" }"##)
            .unwrap();
        let (loaded, warn) = ThemePalette::load_or_create(&path);
        assert!(warn.is_none());
        assert_eq!(loaded.name, "Custom");
        assert_eq!(loaded.sidebar_bg, "#12110f");
        let resolved = loaded.resolve();
        assert_eq!(resolved.bg, Color::Reset);
        assert_eq!(resolved.accent, Color::Rgb(0x00, 0xaa, 0x88));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shorthand_hex_and_invalid_colors_fall_back_gracefully() {
        assert_eq!(parse_color("#f50"), Some(Color::Rgb(0xff, 0x55, 0x00)));
        let palette = ThemePalette {
            accent: "invalid-color".into(),
            ..ThemePalette::default()
        };
        assert_eq!(palette.resolve().accent, Color::Rgb(0xff, 0x55, 0x00));
    }
}
