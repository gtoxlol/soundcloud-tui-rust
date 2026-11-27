use serde::{Deserialize, Serialize};

/// Generic paginated collection returned by `api-v2.soundcloud.com`.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Collection<T> {
    #[serde(default = "Vec::new")]
    pub collection: Vec<T>,
    pub next_href: Option<String>,
    pub query_urn: Option<String>,
    pub total_results: Option<u64>,
}

impl<T> Default for Collection<T> {
    fn default() -> Self {
        Self {
            collection: Vec::new(),
            next_href: None,
            query_urn: None,
            total_results: None,
        }
    }
}

/// SoundCloud user object.
#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct User {
    pub id: u64,
    #[serde(default)]
    pub urn: String,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub permalink: String,
    #[serde(default)]
    pub permalink_url: String,
    pub avatar_url: Option<String>,
    pub description: Option<String>,
    pub city: Option<String>,
    pub country_code: Option<String>,
    #[serde(default)]
    pub followers_count: u64,
    #[serde(default)]
    pub followings_count: u64,
    #[serde(default)]
    pub track_count: u64,
    #[serde(default)]
    pub playlist_count: u64,
    #[serde(default)]
    pub verified: bool,
    #[serde(default)]
    pub badges: UserBadges,
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct UserBadges {
    #[serde(default)]
    pub pro: bool,
    #[serde(default)]
    pub pro_unlimited: bool,
    #[serde(default)]
    pub verified: bool,
}

/// Track media container with streaming transcoding descriptors.
#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct Media {
    #[serde(default)]
    pub transcodings: Vec<Transcoding>,
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct Transcoding {
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub preset: String,
    #[serde(default)]
    pub duration: u64,
    #[serde(default)]
    pub snipped: bool,
    #[serde(default)]
    pub quality: String,
    #[serde(default)]
    pub format: TranscodingFormat,
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct TranscodingFormat {
    #[serde(default)]
    pub protocol: String,
    #[serde(default)]
    pub mime_type: String,
}

impl Transcoding {
    pub fn is_encrypted_drm(&self) -> bool {
        let p = self.format.protocol.as_str();
        p.contains("encrypted") || p.starts_with("ctr-") || p.starts_with("cbc-")
    }

    pub fn is_plain_hls(&self) -> bool {
        self.format.protocol == "hls"
    }

    pub fn is_progressive(&self) -> bool {
        self.format.protocol == "progressive"
    }
}

/// SoundCloud track object.
#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct Track {
    pub id: u64,
    #[serde(default)]
    pub urn: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub permalink: String,
    #[serde(default)]
    pub permalink_url: String,
    pub artwork_url: Option<String>,
    pub waveform_url: Option<String>,
    /// Playable duration in ms (may be 30_000 for snipped previews).
    #[serde(default)]
    pub duration: u64,
    /// Full track duration in ms when reported separately.
    pub full_duration: Option<u64>,
    pub genre: Option<String>,
    pub tag_list: Option<String>,
    pub description: Option<String>,
    pub created_at: Option<String>,
    pub playback_count: Option<u64>,
    pub likes_count: Option<u64>,
    pub reposts_count: Option<u64>,
    pub comment_count: Option<u64>,
    pub user: Option<User>,
    #[serde(default)]
    pub media: Media,
    pub track_authorization: Option<String>,
    pub policy: Option<String>,
    pub monetization_model: Option<String>,
    pub streamable: Option<bool>,
    pub station_urn: Option<String>,
    pub station_permalink: Option<String>,
}

impl Track {
    pub fn artist_name(&self) -> &str {
        self.user
            .as_ref()
            .map(|u| u.username.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("Unknown Artist")
    }

    pub fn display_duration_ms(&self) -> u64 {
        self.full_duration.unwrap_or(self.duration).max(self.duration)
    }

    /// Upgrade SoundCloud `-large.jpg` artwork URLs to higher-resolution `-t500x500.jpg`.
    pub fn best_artwork_url(&self) -> Option<String> {
        let base = self
            .artwork_url
            .as_deref()
            .or_else(|| self.user.as_ref().and_then(|u| u.avatar_url.as_deref()))?;
        if base.contains("-large.") {
            Some(base.replace("-large.", "-t500x500."))
        } else {
            Some(base.to_string())
        }
    }

    /// True if all available transcodings are encrypted/DRM-only or blocked.
    pub fn is_drm_locked(&self) -> bool {
        if self.media.transcodings.is_empty() {
            return self.policy.as_deref() == Some("SNIP")
                || self.policy.as_deref() == Some("BLOCK");
        }
        let has_unencrypted_full = self
            .media
            .transcodings
            .iter()
            .any(|t| !t.is_encrypted_drm() && !t.snipped);
        let has_encrypted = self
            .media
            .transcodings
            .iter()
            .any(Transcoding::is_encrypted_drm);
        !has_unencrypted_full && has_encrypted
    }

    pub fn is_snipped_preview_only(&self) -> bool {
        !self.media.transcodings.is_empty()
            && self
                .media
                .transcodings
                .iter()
                .filter(|t| !t.is_encrypted_drm())
                .all(|t| t.snipped)
    }
}

/// SoundCloud playlist / album object.
#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct Playlist {
    pub id: u64,
    #[serde(default)]
    pub urn: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub permalink_url: String,
    pub artwork_url: Option<String>,
    pub description: Option<String>,
    #[serde(default)]
    pub duration: u64,
    #[serde(default)]
    pub track_count: u64,
    pub likes_count: Option<u64>,
    pub reposts_count: Option<u64>,
    #[serde(default)]
    pub is_album: bool,
    pub sharing: Option<String>,
    pub secret_token: Option<String>,
    pub created_at: Option<String>,
    pub user: Option<User>,
    #[serde(default)]
    pub tracks: Vec<serde_json::Value>,
}

impl Playlist {
    /// Extract IDs of tracks in order, returning any already-hydrated `Track`s alongside missing IDs.
    pub fn split_hydrated_and_missing(&self) -> (Vec<Option<Track>>, Vec<u64>) {
        let mut slots = Vec::with_capacity(self.tracks.len());
        let mut missing = Vec::new();
        for raw in &self.tracks {
            let id = raw.get("id").and_then(|v| v.as_u64()).unwrap_or(0);
            let has_title = raw.get("title").and_then(|v| v.as_str()).is_some();
            if has_title
                && let Ok(track) = serde_json::from_value::<Track>(raw.clone())
            {
                slots.push(Some(track));
                continue;
            }
            if id != 0 {
                missing.push(id);
            }
            slots.push(None);
        }
        (slots, missing)
    }

    pub fn track_ids(&self) -> Vec<u64> {
        self.tracks
            .iter()
            .filter_map(|v| v.get("id").and_then(|x| x.as_u64()))
            .collect()
    }
}

/// Entry from `/stream` feed.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct StreamFeedItem {
    #[serde(rename = "type", default)]
    pub item_type: String,
    pub created_at: Option<String>,
    pub user: Option<User>,
    pub track: Option<Track>,
    pub playlist: Option<Playlist>,
}

/// Entry from `/users/{id}/likes`.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct LikeEntry {
    pub created_at: Option<String>,
    pub track: Option<Track>,
    pub playlist: Option<Playlist>,
}

/// Entry from `/me/library/all`.
#[allow(dead_code)]
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct LibraryEntry {
    #[serde(rename = "type", default)]
    pub entry_type: String,
    pub created_at: Option<String>,
    pub track: Option<Track>,
    pub playlist: Option<Playlist>,
    pub user: Option<User>,
}

/// Entry from `/me/play-history/tracks`.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct PlayHistoryEntry {
    pub played_at: Option<u64>,
    pub track: Option<Track>,
}

/// Mixed selection shelf from `/mixed-selections` and `/charts/selections`.
#[allow(dead_code)]
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct MixedSelection {
    pub urn: Option<String>,
    pub title: Option<String>,
    pub description: Option<String>,
    pub items: Option<Collection<serde_json::Value>>,
}

/// Timed track comment from `/tracks/{id}/comments`.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Comment {
    pub id: u64,
    #[serde(default)]
    pub body: String,
    /// Offset in milliseconds inside the track.
    pub timestamp: Option<u64>,
    pub created_at: Option<String>,
    pub user: Option<User>,
}

/// Waveform amplitude samples from `track.waveform_url`.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct WaveformData {
    pub width: usize,
    pub height: usize,
    #[serde(default)]
    pub samples: Vec<i32>,
}

/// Search autocomplete suggestion from `/search/queries`.
#[allow(dead_code)]
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct SearchQuerySuggestion {
    #[serde(default)]
    pub output: String,
    #[serde(default)]
    pub query: String,
}

/// Notification/activity item from `/me/activities/all/own`.
#[allow(dead_code)]
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ActivityEntry {
    #[serde(rename = "type", default)]
    pub activity_type: String,
    pub created_at: Option<String>,
    pub origin: Option<serde_json::Value>,
}

/// Response from calling a transcoding `url`.
#[derive(Debug, Clone, Deserialize)]
pub struct TranscodingUrlResponse {
    pub url: String,
}

/// Outcome of resolving playback for a track.
#[allow(dead_code)]
#[derive(Debug, Clone)]
pub enum ResolvedStream {
    Hls {
        manifest_url: String,
        mime_type: String,
        preset: String,
        snipped: bool,
    },
    Progressive {
        url: String,
        mime_type: String,
        snipped: bool,
    },
    DrmProtected {
        permalink_url: String,
        preview_url: Option<String>,
        preview_mime: Option<String>,
        protocol: String,
    },
}

/// Resource returned by `/resolve`.
#[derive(Debug, Clone)]
pub enum ResolvedResource {
    Track(Box<Track>),
    Playlist(Box<Playlist>),
    User(Box<User>),
    Other,
}
