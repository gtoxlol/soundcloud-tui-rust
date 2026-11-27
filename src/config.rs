use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};

/// Preferred audio streaming quality when multiple non-DRM HLS transcodings exist.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum StreamQuality {
    /// Prefer highest available non-DRM stream (typically 160k or 256k AAC).
    #[default]
    High,
    /// Prefer lower bandwidth AAC stream (96k AAC) when available.
    DataSaver,
}

impl StreamQuality {
    pub fn label(self) -> &'static str {
        match self {
            StreamQuality::High => "High (160k/256k AAC)",
            StreamQuality::DataSaver => "Data Saver (96k AAC)",
        }
    }

    pub fn toggle(self) -> Self {
        match self {
            StreamQuality::High => StreamQuality::DataSaver,
            StreamQuality::DataSaver => StreamQuality::High,
        }
    }
}

/// Behavior when a DRM-protected track is encountered while the browser bridge is disabled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DrmFallbackMode {
    /// Play the 30-second non-DRM preview if SoundCloud provides one, otherwise mark as DRM-only.
    #[default]
    Preview30s,
    /// Automatically open the track URL in the system's default browser.
    OpenDefaultBrowser,
    /// Immediately skip to the next track in the queue.
    Skip,
}

impl DrmFallbackMode {
    pub fn label(self) -> &'static str {
        match self {
            DrmFallbackMode::Preview30s => "Play 30s Preview (if available)",
            DrmFallbackMode::OpenDefaultBrowser => "Open in Default Browser",
            DrmFallbackMode::Skip => "Skip Track",
        }
    }

    pub fn next(self) -> Self {
        match self {
            DrmFallbackMode::Preview30s => DrmFallbackMode::OpenDefaultBrowser,
            DrmFallbackMode::OpenDefaultBrowser => DrmFallbackMode::Skip,
            DrmFallbackMode::Skip => DrmFallbackMode::Preview30s,
        }
    }
}

/// Launch mode for the optional Chromium CDP bridge when enabled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum BrowserBridgeMode {
    /// Modern headless Chromium (`--headless=new`) with audio playback.
    #[default]
    Headless,
    /// Minimized off-screen Chromium window (useful if a browser fork only enables Widevine in headed mode).
    MinimizedWindow,
}

impl BrowserBridgeMode {
    pub fn label(self) -> &'static str {
        match self {
            BrowserBridgeMode::Headless => "Headless (--headless=new)",
            BrowserBridgeMode::MinimizedWindow => "Minimized Window (headed CDM)",
        }
    }

    pub fn toggle(self) -> Self {
        match self {
            BrowserBridgeMode::Headless => BrowserBridgeMode::MinimizedWindow,
            BrowserBridgeMode::MinimizedWindow => BrowserBridgeMode::Headless,
        }
    }
}

/// Repeat mode for queue playback.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RepeatMode {
    #[default]
    Off,
    All,
    One,
}

impl RepeatMode {
    pub fn label(self) -> &'static str {
        match self {
            RepeatMode::Off => "Off",
            RepeatMode::All => "All",
            RepeatMode::One => "One",
        }
    }

    pub fn next(self) -> Self {
        match self {
            RepeatMode::Off => RepeatMode::All,
            RepeatMode::All => RepeatMode::One,
            RepeatMode::One => RepeatMode::Off,
        }
    }
}

/// Persistent application settings and cached session tokens.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    /// Logged-in SoundCloud `oauth_token` (extracted from browser or entered manually).
    pub oauth_token: Option<String>,
    /// Cached public `client_id` scraped from SoundCloud's web JS bundles.
    pub client_id: Option<String>,
    /// Unix timestamp (seconds) when `client_id` was last refreshed.
    pub client_id_updated_at: Option<u64>,

    // Audio & Playback
    pub volume: u8,
    pub stream_quality: StreamQuality,
    pub shuffle: bool,
    pub repeat_mode: RepeatMode,
    pub autoplay_related: bool,

    // DRM Browser Bridge & Performance Settings
    /// Master toggle: when `false` (default), zero browser processes are ever spawned for max performance.
    pub drm_browser_bridge: bool,
    /// Behavior when `drm_browser_bridge == false` and a DRM-only track is played.
    pub drm_fallback_mode: DrmFallbackMode,
    /// Optional explicit path to a Chromium-based executable (Chrome/Edge/Helium/Brave).
    pub browser_path: Option<String>,
    /// How the CDP browser bridge is launched when enabled.
    pub browser_bridge_mode: BrowserBridgeMode,
    /// Automatically terminate the Chromium CDP worker when playing non-DRM tracks to reclaim RAM.
    pub auto_close_bridge_on_non_drm: bool,

    // UI Preferences
    pub show_waveform: bool,
    pub show_timed_comments: bool,
    pub show_cover_art: bool,
    pub show_visualizer: bool,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            oauth_token: None,
            client_id: None,
            client_id_updated_at: None,
            volume: 85,
            stream_quality: StreamQuality::High,
            shuffle: false,
            repeat_mode: RepeatMode::Off,
            autoplay_related: true,
            drm_browser_bridge: false, // Max performance by default
            drm_fallback_mode: DrmFallbackMode::Preview30s,
            browser_path: None,
            browser_bridge_mode: BrowserBridgeMode::Headless,
            auto_close_bridge_on_non_drm: true,
            show_waveform: true,
            show_timed_comments: true,
            show_cover_art: true,
            show_visualizer: true,
        }
    }
}

impl AppConfig {
    /// Normalize any pasted token (`OAuth <tok>`, `oauth_token=<tok>`, or raw `<tok>`).
    pub fn set_oauth_token(&mut self, raw: impl AsRef<str>) {
        let cleaned = normalize_oauth_token(raw.as_ref());
        self.oauth_token = if cleaned.is_empty() {
            None
        } else {
            Some(cleaned)
        };
    }

    pub fn load_from(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(path)
            .with_context(|| format!("failed reading config file {}", path.display()))?;
        let parsed: Self = toml::from_str(&raw)
            .with_context(|| format!("failed parsing config file {}", path.display()))?;
        Ok(parsed)
    }

    pub fn save_to(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("failed creating config directory {}", parent.display()))?;
        }
        let body = toml::to_string_pretty(self).context("failed serializing config")?;
        let tmp = path.with_extension("toml.tmp");
        fs::write(&tmp, body).with_context(|| format!("failed writing {}", tmp.display()))?;
        fs::rename(&tmp, path).with_context(|| format!("failed replacing {}", path.display()))?;
        restrict_file_permissions(path);
        Ok(())
    }
}

/// Normalize pasted OAuth tokens or cookie strings into the bare token value.
pub fn normalize_oauth_token(raw: &str) -> String {
    let mut s = raw.trim();
    if let Some(rest) = s.strip_prefix("Authorization:") {
        s = rest.trim();
    }
    if let Some(rest) = s
        .strip_prefix("OAuth ")
        .or_else(|| s.strip_prefix("oauth "))
        .or_else(|| s.strip_prefix("Bearer "))
    {
        s = rest.trim();
    }
    if let Some(rest) = s.strip_prefix("oauth_token=") {
        s = rest.trim();
    }
    if let Some((first, _)) = s.split_once(';') {
        s = first.trim();
    }
    s.trim_matches('"').trim_matches('\'').trim().to_string()
}

#[cfg(unix)]
fn restrict_file_permissions(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
}

#[cfg(not(unix))]
fn restrict_file_permissions(_path: &Path) {}

/// Resolved OS-standard directories for `sc-cli`.
#[derive(Debug, Clone)]
pub struct AppPaths {
    pub config_file: PathBuf,
    pub theme_file: PathBuf,
    pub cache_dir: PathBuf,
    pub cdp_profile_dir: PathBuf,
}

impl AppPaths {
    pub fn resolve() -> Result<Self> {
        let proj = ProjectDirs::from("io", "sc-cli", "sc-cli")
            .context("unable to resolve OS config/cache directories")?;
        let config_dir = proj.config_dir().to_path_buf();
        let cache_dir = proj.cache_dir().to_path_buf();
        let cdp_profile_dir = proj.data_local_dir().join("cdp-profile");
        Ok(Self {
            config_file: config_dir.join("config.toml"),
            theme_file: config_dir.join("theme.json"),
            cache_dir,
            cdp_profile_dir,
        })
    }

    #[cfg(test)]
    pub fn for_test(tag: &str) -> Self {
        let root = std::env::temp_dir().join(format!("sc_cli_test_{tag}_{}", std::process::id()));
        Self {
            config_file: root.join("config.toml"),
            theme_file: root.join("theme.json"),
            cache_dir: root.join("cache"),
            cdp_profile_dir: root.join("cdp-profile"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_various_oauth_token_inputs() {
        assert_eq!(normalize_oauth_token("2-123456-abc"), "2-123456-abc");
        assert_eq!(normalize_oauth_token("OAuth 2-123456-abc"), "2-123456-abc");
        assert_eq!(
            normalize_oauth_token("Authorization: OAuth 2-123456-abc"),
            "2-123456-abc"
        );
        assert_eq!(
            normalize_oauth_token("oauth_token=\"2-123456-abc\"; Path=/"),
            "2-123456-abc"
        );
    }

    #[test]
    fn round_trips_config_toml() {
        let dir = std::env::temp_dir().join(format!("sc_cli_cfg_test_{}", std::process::id()));
        let path = dir.join("config.toml");

        let mut cfg = AppConfig::default();
        cfg.set_oauth_token("OAuth 2-999-xyz");
        cfg.drm_browser_bridge = true;
        cfg.volume = 62;
        cfg.save_to(&path).unwrap();

        let loaded = AppConfig::load_from(&path).unwrap();
        assert_eq!(loaded.oauth_token.as_deref(), Some("2-999-xyz"));
        assert!(loaded.drm_browser_bridge);
        assert_eq!(loaded.volume, 62);

        let _ = fs::remove_dir_all(&dir);
    }
}
