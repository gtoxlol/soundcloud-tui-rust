use std::collections::HashMap;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow};
use reqwest::header::{ACCEPT, AUTHORIZATION, HeaderMap, HeaderValue, USER_AGENT};
use reqwest::{Client, Method, StatusCode};
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::sync::RwLock;

use crate::config::StreamQuality;
use crate::sc::client_id::extract_web_client_id;
use crate::sc::models::*;

pub const DEFAULT_API_V2_BASE: &str = "https://api-v2.soundcloud.com";
pub const DEFAULT_WEB_BASE: &str = "https://soundcloud.com";

const BROWSER_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

/// Asynchronous client for SoundCloud's web app `api-v2` surface.
#[derive(Clone)]
pub struct SoundCloudClient {
    http: Client,
    api_base: String,
    web_base: String,
    state: Arc<RwLock<AuthState>>,
}

#[derive(Debug, Default)]
struct AuthState {
    client_id: Option<String>,
    client_id_updated_at: Option<u64>,
    oauth_token: Option<String>,
}

#[allow(dead_code)]
impl SoundCloudClient {
    pub fn new(client_id: Option<String>, oauth_token: Option<String>) -> Result<Self> {
        Self::with_bases(
            DEFAULT_API_V2_BASE.to_string(),
            DEFAULT_WEB_BASE.to_string(),
            client_id,
            oauth_token,
        )
    }

    pub fn with_bases(
        api_base: String,
        web_base: String,
        client_id: Option<String>,
        oauth_token: Option<String>,
    ) -> Result<Self> {
        let mut headers = HeaderMap::new();
        headers.insert(USER_AGENT, HeaderValue::from_static(BROWSER_USER_AGENT));
        headers.insert(ACCEPT, HeaderValue::from_static("application/json"));

        let http = Client::builder()
            .default_headers(headers)
            .build()
            .context("failed constructing HTTP client")?;

        Ok(Self {
            http,
            api_base: api_base.trim_end_matches('/').to_string(),
            web_base: web_base.trim_end_matches('/').to_string(),
            state: Arc::new(RwLock::new(AuthState {
                client_id,
                client_id_updated_at: None,
                oauth_token,
            })),
        })
    }

    pub fn http(&self) -> &Client {
        &self.http
    }

    pub async fn set_oauth_token(&self, token: Option<String>) {
        self.state.write().await.oauth_token = token;
    }

    pub async fn oauth_token(&self) -> Option<String> {
        self.state.read().await.oauth_token.clone()
    }

    pub async fn client_id(&self) -> Option<String> {
        self.state.read().await.client_id.clone()
    }

    pub async fn ensure_client_id(&self) -> Result<String> {
        if let Some(id) = self.state.read().await.client_id.clone()
            && !id.is_empty()
        {
            return Ok(id);
        }
        self.refresh_client_id().await
    }

    pub async fn refresh_client_id(&self) -> Result<String> {
        let id = extract_web_client_id(&self.http, &self.web_base).await?;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let mut guard = self.state.write().await;
        guard.client_id = Some(id.clone());
        guard.client_id_updated_at = Some(now);
        Ok(id)
    }

    /// Perform an authenticated `api-v2` request, auto-refreshing `client_id` once if `401`/`403` occurs.
    async fn request_json<T: DeserializeOwned>(
        &self,
        method: Method,
        path_or_url: &str,
        extra_params: &[(&str, String)],
        body: Option<serde_json::Value>,
    ) -> Result<T> {
        let mut cid = self.ensure_client_id().await?;
        for attempt in 0..2 {
            let url = self.build_url(path_or_url, &cid, extra_params);
            let mut req = self.http.request(method.clone(), &url);
            if let Some(tok) = self.state.read().await.oauth_token.clone() {
                req = req.header(AUTHORIZATION, format!("OAuth {tok}"));
            }
            if let Some(ref b) = body {
                req = req.json(b);
            }
            let resp = req
                .send()
                .await
                .with_context(|| format!("request failed: {method} {url}"))?;
            let status = resp.status();
            if (status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN)
                && attempt == 0
                && self.state.read().await.oauth_token.is_none()
            {
                // Public client_id may have rotated; refresh and retry once.
                cid = self.refresh_client_id().await?;
                continue;
            }
            if !status.is_success() {
                return Err(format_api_error(resp, path_or_url).await);
            }
            let parsed = resp
                .json::<T>()
                .await
                .with_context(|| format!("failed decoding JSON from {path_or_url}"))?;
            return Ok(parsed);
        }
        Err(anyhow!("request exhausted retries for {path_or_url}"))
    }

    async fn request_empty(
        &self,
        method: Method,
        path_or_url: &str,
        body: Option<serde_json::Value>,
    ) -> Result<()> {
        let cid = self.ensure_client_id().await?;
        let url = self.build_url(path_or_url, &cid, &[]);
        let mut req = self.http.request(method.clone(), &url);
        if let Some(tok) = self.state.read().await.oauth_token.clone() {
            req = req.header(AUTHORIZATION, format!("OAuth {tok}"));
        }
        if let Some(ref b) = body {
            req = req.json(b);
        }
        let resp = req
            .send()
            .await
            .with_context(|| format!("request failed: {method} {url}"))?;
        let status = resp.status();
        if !status.is_success() {
            return Err(format_api_error(resp, path_or_url).await);
        }
        Ok(())
    }

    fn build_url(&self, path_or_url: &str, client_id: &str, extra: &[(&str, String)]) -> String {
        let base = if path_or_url.starts_with("http://") || path_or_url.starts_with("https://") {
            path_or_url.to_string()
        } else {
            let path = if path_or_url.starts_with('/') {
                path_or_url.to_string()
            } else {
                format!("/{path_or_url}")
            };
            format!("{}{}", self.api_base, path)
        };
        let mut params: Vec<String> = Vec::new();
        if !base.contains("client_id=") {
            params.push(format!("client_id={}", urlencoding::encode(client_id)));
        }
        for (k, v) in extra {
            params.push(format!(
                "{}={}",
                urlencoding::encode(k),
                urlencoding::encode(v)
            ));
        }
        if params.is_empty() {
            base
        } else if base.contains('?') {
            format!("{base}&{}", params.join("&"))
        } else {
            format!("{base}?{}", params.join("&"))
        }
    }

    // -------------------------------------------------------------------------
    // User & Account Endpoints
    // -------------------------------------------------------------------------

    pub async fn me(&self) -> Result<User> {
        self.request_json(Method::GET, "/me", &[], None).await
    }

    pub async fn user(&self, user_id: u64) -> Result<User> {
        self.request_json(Method::GET, &format!("/users/{user_id}"), &[], None)
            .await
    }

    pub async fn stream_feed(&self, next_href: Option<&str>) -> Result<Collection<StreamFeedItem>> {
        if let Some(href) = next_href {
            return self.request_json(Method::GET, href, &[], None).await;
        }
        self.request_json(
            Method::GET,
            "/stream",
            &[("limit", "50".into()), ("linked_partitioning", "1".into())],
            None,
        )
        .await
    }

    pub async fn discover_mixed_selections(&self) -> Result<Collection<MixedSelection>> {
        self.request_json(
            Method::GET,
            "/mixed-selections",
            &[("limit", "20".into()), ("linked_partitioning", "1".into())],
            None,
        )
        .await
    }

    /// Fetch live chart playlists from `/charts/selections` and hydrate the matching chart tracks.
    pub async fn discover_chart_tracks(&self, kind: &str) -> Result<Vec<Track>> {
        let selections: Collection<MixedSelection> = self
            .request_json(
                Method::GET,
                "/charts/selections",
                &[("limit", "10".into()), ("linked_partitioning", "1".into())],
                None,
            )
            .await?;

        let mut playlist_ids = Vec::new();
        for sel in selections.collection {
            if let Some(items) = sel.items {
                for raw in items.collection {
                    if let Some(id) = raw.get("id").and_then(|v| v.as_u64()) {
                        playlist_ids.push(id);
                    }
                }
            }
        }

        // Fall back to /mixed-selections if /charts/selections had no playlist entries.
        if playlist_ids.is_empty()
            && let Ok(mixed) = self.discover_mixed_selections().await
        {
            for sel in mixed.collection {
                if let Some(items) = sel.items {
                    for raw in items.collection {
                        if raw.get("kind").and_then(|k| k.as_str()) == Some("playlist")
                            && let Some(id) = raw.get("id").and_then(|v| v.as_u64())
                        {
                            playlist_ids.push(id);
                        }
                    }
                }
            }
        }

        if playlist_ids.is_empty() {
            return Ok(Vec::new());
        }

        let target_idx = if kind == "trending" && playlist_ids.len() > 1 {
            1
        } else {
            0
        };
        let (_, tracks) = self.playlist_hydrated(playlist_ids[target_idx]).await?;
        Ok(tracks)
    }

    pub async fn user_playlists_without_albums(
        &self,
        user_id: u64,
        next_href: Option<&str>,
    ) -> Result<Collection<Playlist>> {
        if let Some(href) = next_href {
            return self.request_json(Method::GET, href, &[], None).await;
        }
        self.request_json(
            Method::GET,
            &format!("/users/{user_id}/playlists_without_albums"),
            &[("limit", "100".into()), ("linked_partitioning", "1".into())],
            None,
        )
        .await
    }

    pub async fn user_playlist_likes(
        &self,
        user_id: u64,
        next_href: Option<&str>,
    ) -> Result<Collection<LikeEntry>> {
        if let Some(href) = next_href {
            return self.request_json(Method::GET, href, &[], None).await;
        }
        self.request_json(
            Method::GET,
            &format!("/users/{user_id}/playlist_likes"),
            &[("limit", "50".into()), ("linked_partitioning", "1".into())],
            None,
        )
        .await
    }

    /// Load both user-created playlists and liked/library playlists, merged and deduplicated.
    pub async fn my_all_playlists(
        &self,
        user_id: u64,
    ) -> Result<(Vec<Playlist>, Option<String>)> {
        let (own_res, liked_res, lib_res) = tokio::join!(
            self.user_playlists_without_albums(user_id, None),
            self.user_playlist_likes(user_id, None),
            self.my_library_all(None)
        );

        let mut out = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut next_href = None;

        let own_err = match own_res {
            Ok(own) => {
                next_href = own.next_href;
                for pl in own.collection {
                    if seen.insert(pl.id) {
                        out.push(pl);
                    }
                }
                None
            }
            Err(e) => Some(e),
        };
        if let Ok(liked) = liked_res {
            for entry in liked.collection {
                if let Some(pl) = entry.playlist
                    && seen.insert(pl.id)
                {
                    out.push(pl);
                }
            }
        }
        if let Ok(lib) = lib_res {
            for entry in lib.collection {
                if let Some(pl) = entry.playlist
                    && seen.insert(pl.id)
                {
                    out.push(pl);
                }
            }
        }

        if out.is_empty()
            && let Some(e) = own_err
        {
            return Err(e);
        }
        Ok((out, next_href))
    }

    pub async fn my_library_all(&self, next_href: Option<&str>) -> Result<Collection<LibraryEntry>> {
        if let Some(href) = next_href {
            return self.request_json(Method::GET, href, &[], None).await;
        }
        self.request_json(
            Method::GET,
            "/me/library/all",
            &[("limit", "50".into()), ("linked_partitioning", "1".into())],
            None,
        )
        .await
    }

    pub async fn user_likes(
        &self,
        user_id: u64,
        next_href: Option<&str>,
    ) -> Result<Collection<LikeEntry>> {
        if let Some(href) = next_href {
            return self.request_json(Method::GET, href, &[], None).await;
        }
        self.request_json(
            Method::GET,
            &format!("/users/{user_id}/likes"),
            &[("limit", "100".into()), ("linked_partitioning", "1".into())],
            None,
        )
        .await
    }

    pub async fn user_tracks(
        &self,
        user_id: u64,
        next_href: Option<&str>,
    ) -> Result<Collection<Track>> {
        if let Some(href) = next_href {
            return self.request_json(Method::GET, href, &[], None).await;
        }
        self.request_json(
            Method::GET,
            &format!("/users/{user_id}/tracks"),
            &[("limit", "30".into()), ("linked_partitioning", "1".into())],
            None,
        )
        .await
    }

    pub async fn user_top_tracks(&self, user_id: u64) -> Result<Collection<Track>> {
        self.request_json(
            Method::GET,
            &format!("/users/{user_id}/toptracks"),
            &[("limit", "25".into()), ("linked_partitioning", "1".into())],
            None,
        )
        .await
    }

    pub async fn user_spotlight(&self, user_id: u64) -> Result<Collection<serde_json::Value>> {
        self.request_json(
            Method::GET,
            &format!("/users/{user_id}/spotlight"),
            &[("limit", "20".into()), ("linked_partitioning", "1".into())],
            None,
        )
        .await
    }

    pub async fn user_followings(
        &self,
        user_id: u64,
        next_href: Option<&str>,
    ) -> Result<Collection<User>> {
        if let Some(href) = next_href {
            return self.request_json(Method::GET, href, &[], None).await;
        }
        self.request_json(
            Method::GET,
            &format!("/users/{user_id}/followings"),
            &[("limit", "100".into()), ("linked_partitioning", "1".into())],
            None,
        )
        .await
    }

    pub async fn play_history(
        &self,
        next_href: Option<&str>,
    ) -> Result<Collection<PlayHistoryEntry>> {
        if let Some(href) = next_href {
            return self.request_json(Method::GET, href, &[], None).await;
        }
        self.request_json(
            Method::GET,
            "/me/play-history/tracks",
            &[("limit", "50".into()), ("linked_partitioning", "1".into())],
            None,
        )
        .await
    }

    pub async fn activities(&self, next_href: Option<&str>) -> Result<Collection<ActivityEntry>> {
        if let Some(href) = next_href {
            return self.request_json(Method::GET, href, &[], None).await;
        }
        self.request_json(
            Method::GET,
            "/activities",
            &[("limit", "30".into()), ("linked_partitioning", "1".into())],
            None,
        )
        .await
    }

    // -------------------------------------------------------------------------
    // Playlists & Hydration
    // -------------------------------------------------------------------------

    pub async fn playlist_raw(&self, playlist_id: u64) -> Result<Playlist> {
        self.request_json(
            Method::GET,
            &format!("/playlists/{playlist_id}"),
            &[("representation", "full".into())],
            None,
        )
        .await
    }

    /// Fetch a playlist and batch-hydrate any stub track IDs via `/tracks?ids=...`.
    pub async fn playlist_hydrated(&self, playlist_id: u64) -> Result<(Playlist, Vec<Track>)> {
        let playlist = self.playlist_raw(playlist_id).await?;
        let tracks = self.hydrate_playlist_tracks(&playlist).await?;
        Ok((playlist, tracks))
    }

    pub async fn hydrate_playlist_tracks(&self, playlist: &Playlist) -> Result<Vec<Track>> {
        let (slots, missing) = playlist.split_hydrated_and_missing();
        if missing.is_empty() {
            return Ok(slots.into_iter().flatten().collect());
        }
        let fetched = self.tracks_batch(&missing).await?;
        let mut by_id: HashMap<u64, Track> = fetched.into_iter().map(|t| (t.id, t)).collect();

        let mut ordered = Vec::with_capacity(playlist.tracks.len());
        for (slot, raw) in slots.into_iter().zip(&playlist.tracks) {
            if let Some(track) = slot {
                ordered.push(track);
            } else if let Some(id) = raw.get("id").and_then(|v| v.as_u64())
                && let Some(track) = by_id.remove(&id)
            {
                ordered.push(track);
            }
        }
        Ok(ordered)
    }

    pub async fn tracks_batch(&self, ids: &[u64]) -> Result<Vec<Track>> {
        let mut out = Vec::with_capacity(ids.len());
        for chunk in ids.chunks(50) {
            let joined = chunk
                .iter()
                .map(|id| id.to_string())
                .collect::<Vec<_>>()
                .join(",");
            let batch: Vec<Track> = self
                .request_json(Method::GET, "/tracks", &[("ids", joined)], None)
                .await?;
            out.extend(batch);
        }
        Ok(out)
    }

    pub async fn create_playlist(
        &self,
        title: &str,
        sharing: &str,
        track_ids: &[u64],
    ) -> Result<Playlist> {
        #[derive(Serialize)]
        struct CreatePlaylistBody<'a> {
            playlist: CreatePlaylistInner<'a>,
        }
        #[derive(Serialize)]
        struct CreatePlaylistInner<'a> {
            title: &'a str,
            sharing: &'a str,
            tracks: &'a [u64],
        }
        let payload = serde_json::to_value(CreatePlaylistBody {
            playlist: CreatePlaylistInner {
                title,
                sharing,
                tracks: track_ids,
            },
        })?;
        self.request_json(Method::POST, "/playlists", &[], Some(payload))
            .await
    }

    pub async fn update_playlist_tracks(
        &self,
        playlist_id: u64,
        track_ids: &[u64],
    ) -> Result<Playlist> {
        let payload = serde_json::json!({
            "playlist": {
                "tracks": track_ids,
            }
        });
        self.request_json(
            Method::PUT,
            &format!("/playlists/{playlist_id}"),
            &[],
            Some(payload),
        )
        .await
    }

    pub async fn delete_playlist(&self, playlist_id: u64) -> Result<()> {
        self.request_empty(Method::DELETE, &format!("/playlists/{playlist_id}"), None)
            .await
    }

    // -------------------------------------------------------------------------
    // Social Actions (Likes, Reposts, Follows, Comments)
    // -------------------------------------------------------------------------

    pub async fn like_track(&self, me_id: u64, track_id: u64) -> Result<()> {
        self.request_empty(
            Method::PUT,
            &format!("/users/{me_id}/track_likes/{track_id}"),
            None,
        )
        .await
    }

    pub async fn unlike_track(&self, me_id: u64, track_id: u64) -> Result<()> {
        self.request_empty(
            Method::DELETE,
            &format!("/users/{me_id}/track_likes/{track_id}"),
            None,
        )
        .await
    }

    pub async fn repost_track(&self, track_id: u64) -> Result<()> {
        self.request_empty(Method::PUT, &format!("/me/track_reposts/{track_id}"), None)
            .await
    }

    pub async fn unrepost_track(&self, track_id: u64) -> Result<()> {
        self.request_empty(
            Method::DELETE,
            &format!("/me/track_reposts/{track_id}"),
            None,
        )
        .await
    }

    pub async fn follow_user(&self, user_id: u64) -> Result<()> {
        self.request_empty(Method::POST, &format!("/me/followings/{user_id}"), None)
            .await
    }

    pub async fn unfollow_user(&self, user_id: u64) -> Result<()> {
        self.request_empty(Method::DELETE, &format!("/me/followings/{user_id}"), None)
            .await
    }

    pub async fn track_comments(
        &self,
        track_id: u64,
        next_href: Option<&str>,
    ) -> Result<Collection<Comment>> {
        if let Some(href) = next_href {
            return self.request_json(Method::GET, href, &[], None).await;
        }
        self.request_json(
            Method::GET,
            &format!("/tracks/{track_id}/comments"),
            &[
                ("threaded", "1".into()),
                ("limit", "80".into()),
                ("linked_partitioning", "1".into()),
            ],
            None,
        )
        .await
    }

    pub async fn post_comment(
        &self,
        track_id: u64,
        body: &str,
        timestamp_ms: u64,
    ) -> Result<Comment> {
        let payload = serde_json::json!({
            "comment": {
                "body": body,
                "timestamp": timestamp_ms,
            }
        });
        self.request_json(
            Method::POST,
            &format!("/tracks/{track_id}/comments"),
            &[],
            Some(payload),
        )
        .await
    }

    // -------------------------------------------------------------------------
    // Search, Tracks, Related, Stations, Resolve
    // -------------------------------------------------------------------------

    pub async fn search_tracks(
        &self,
        query: &str,
        next_href: Option<&str>,
    ) -> Result<Collection<Track>> {
        if let Some(href) = next_href {
            return self.request_json(Method::GET, href, &[], None).await;
        }
        self.request_json(
            Method::GET,
            "/search/tracks",
            &[
                ("q", query.to_string()),
                ("limit", "30".into()),
                ("linked_partitioning", "1".into()),
            ],
            None,
        )
        .await
    }

    pub async fn search_playlists(
        &self,
        query: &str,
        next_href: Option<&str>,
    ) -> Result<Collection<Playlist>> {
        if let Some(href) = next_href {
            return self.request_json(Method::GET, href, &[], None).await;
        }
        self.request_json(
            Method::GET,
            "/search/playlists",
            &[
                ("q", query.to_string()),
                ("limit", "30".into()),
                ("linked_partitioning", "1".into()),
            ],
            None,
        )
        .await
    }

    pub async fn search_users(
        &self,
        query: &str,
        next_href: Option<&str>,
    ) -> Result<Collection<User>> {
        if let Some(href) = next_href {
            return self.request_json(Method::GET, href, &[], None).await;
        }
        self.request_json(
            Method::GET,
            "/search/users",
            &[
                ("q", query.to_string()),
                ("limit", "30".into()),
                ("linked_partitioning", "1".into()),
            ],
            None,
        )
        .await
    }

    pub async fn search_suggestions(&self, query: &str) -> Result<Collection<SearchQuerySuggestion>> {
        self.request_json(
            Method::GET,
            "/search/queries",
            &[("q", query.to_string()), ("limit", "8".into())],
            None,
        )
        .await
    }

    pub async fn track(&self, track_id: u64) -> Result<Track> {
        self.request_json(Method::GET, &format!("/tracks/{track_id}"), &[], None)
            .await
    }

    pub async fn related_tracks(&self, track_id: u64) -> Result<Collection<Track>> {
        self.request_json(
            Method::GET,
            &format!("/tracks/{track_id}/related"),
            &[("limit", "25".into()), ("linked_partitioning", "1".into())],
            None,
        )
        .await
    }

    pub async fn track_station(&self, track_id: u64) -> Result<Playlist> {
        self.request_json(
            Method::GET,
            &format!("/stations/soundcloud:system-playlists:track-stations:{track_id}"),
            &[],
            None,
        )
        .await
    }

    pub async fn resolve_url(&self, soundcloud_url: &str) -> Result<ResolvedResource> {
        let val: serde_json::Value = self
            .request_json(
                Method::GET,
                "/resolve",
                &[("url", soundcloud_url.to_string())],
                None,
            )
            .await?;
        let kind = val.get("kind").and_then(|k| k.as_str()).unwrap_or("");
        match kind {
            "track" => Ok(ResolvedResource::Track(Box::new(serde_json::from_value(val)?))),
            "playlist" => Ok(ResolvedResource::Playlist(Box::new(serde_json::from_value(val)?))),
            "user" => Ok(ResolvedResource::User(Box::new(serde_json::from_value(val)?))),
            _ => Ok(ResolvedResource::Other),
        }
    }

    pub async fn fetch_waveform(&self, waveform_url: &str) -> Result<WaveformData> {
        self.http
            .get(waveform_url)
            .send()
            .await
            .context("failed fetching waveform JSON")?
            .error_for_status()
            .context("waveform endpoint returned HTTP error")?
            .json::<WaveformData>()
            .await
            .context("failed decoding waveform JSON")
    }

    pub async fn fetch_bytes(&self, url: &str) -> Result<Vec<u8>> {
        let bytes = self
            .http
            .get(url)
            .send()
            .await
            .context("failed fetching media bytes")?
            .error_for_status()
            .context("media fetch returned HTTP error")?
            .bytes()
            .await?;
        Ok(bytes.to_vec())
    }

    // -------------------------------------------------------------------------
    // Stream Transcoding Resolution
    // -------------------------------------------------------------------------

    /// Select and resolve the best playable stream URL for a track.
    /// Returns `ResolvedStream::DrmProtected` when no unencrypted full stream is available
    /// and DRM-encrypted transcodings are present.
    pub async fn resolve_track_stream(
        &self,
        track: &Track,
        quality: StreamQuality,
    ) -> Result<ResolvedStream> {
        // Refresh full track details if transcodings weren't included (e.g. search/stub payloads).
        let fresh;
        let target = if track.media.transcodings.is_empty() && track.id != 0 {
            fresh = self.track(track.id).await?;
            &fresh
        } else {
            track
        };

        let mut candidates: Vec<&Transcoding> = target
            .media
            .transcodings
            .iter()
            .filter(|t| !t.url.is_empty())
            .collect();

        if candidates.is_empty() {
            return Err(anyhow!(
                "track '{}' has no streamable transcodings (policy={:?})",
                target.title,
                target.policy
            ));
        }

        // Partition unencrypted vs DRM-encrypted transcodings.
        let non_drm: Vec<&Transcoding> = candidates
            .iter()
            .copied()
            .filter(|t| !t.is_encrypted_drm())
            .collect();

        let full_non_drm: Vec<&Transcoding> =
            non_drm.iter().copied().filter(|t| !t.snipped).collect();

        let has_drm = candidates.iter().any(|t| t.is_encrypted_drm());

        if full_non_drm.is_empty() && has_drm {
            // Only DRM-protected full streams exist; optionally keep a non-DRM preview URL.
            let preview_transcoding = non_drm.into_iter().next();
            let (preview_url, preview_mime) = match preview_transcoding {
                Some(tc) => {
                    let resolved = self
                        .resolve_transcoding_endpoint(tc, target.track_authorization.as_deref())
                        .await
                        .ok();
                    (resolved, Some(tc.format.mime_type.clone()))
                }
                None => (None, None),
            };
            let drm_proto = candidates
                .drain(..)
                .find(|t| t.is_encrypted_drm())
                .map(|t| t.format.protocol.clone())
                .unwrap_or_else(|| "encrypted-hls".into());

            return Ok(ResolvedStream::DrmProtected {
                permalink_url: target.permalink_url.clone(),
                preview_url,
                preview_mime,
                protocol: drm_proto,
            });
        }

        let pool = if !full_non_drm.is_empty() {
            full_non_drm
        } else {
            non_drm
        };

        let chosen = pick_best_transcoding(&pool, quality)
            .ok_or_else(|| anyhow!("no supported audio transcoding found for '{}'", target.title))?;

        let stream_url = self
            .resolve_transcoding_endpoint(chosen, target.track_authorization.as_deref())
            .await?;

        if chosen.is_progressive() {
            Ok(ResolvedStream::Progressive {
                url: stream_url,
                mime_type: chosen.format.mime_type.clone(),
                snipped: chosen.snipped,
            })
        } else {
            Ok(ResolvedStream::Hls {
                manifest_url: stream_url,
                mime_type: chosen.format.mime_type.clone(),
                preset: chosen.preset.clone(),
                snipped: chosen.snipped,
            })
        }
    }

    async fn resolve_transcoding_endpoint(
        &self,
        tc: &Transcoding,
        track_authorization: Option<&str>,
    ) -> Result<String> {
        let mut extra = Vec::new();
        if let Some(auth) = track_authorization {
            extra.push(("track_authorization", auth.to_string()));
        }
        let resp: TranscodingUrlResponse = self
            .request_json(Method::GET, &tc.url, &extra, None)
            .await?;
        Ok(resp.url)
    }
}

async fn format_api_error(resp: reqwest::Response, path_or_url: &str) -> anyhow::Error {
    let status = resp.status();
    let is_datadome = resp.headers().contains_key("x-datadome");
    let text = resp.text().await.unwrap_or_default();
    let preview: String = text.chars().take(240).collect();
    if status == StatusCode::FORBIDDEN && (is_datadome || preview.trim().is_empty()) {
        anyhow!(
            "SoundCloud blocked write action ({status}, DataDome anti-bot gate) on {path_or_url} — press 'o' to open in browser"
        )
    } else {
        anyhow!("SoundCloud API error ({status}) on {path_or_url}: {preview}")
    }
}

fn pick_best_transcoding<'a>(
    pool: &[&'a Transcoding],
    quality: StreamQuality,
) -> Option<&'a Transcoding> {
    pool.iter()
        .copied()
        .max_by_key(|tc| score_transcoding(tc, quality))
}

fn score_transcoding(tc: &Transcoding, quality: StreamQuality) -> i32 {
    let mut score = 0;
    if !tc.snipped {
        score += 10_000;
    }
    if tc.is_plain_hls() {
        score += 500;
    } else if tc.is_progressive() {
        score += 400;
    }
    let preset = tc.preset.as_str();
    let mime = tc.format.mime_type.as_str();
    let is_aac = preset.contains("aac") || mime.contains("mp4a");
    let is_mp3 = preset.contains("mp3") || mime.contains("mpeg");

    if is_aac {
        score += 200;
    } else if is_mp3 {
        score += 150;
    }

    match quality {
        StreamQuality::High => {
            if preset.contains("256") || tc.quality == "hq" {
                score += 90;
            } else if preset.contains("160") {
                score += 70;
            } else if preset.contains("128") {
                score += 50;
            } else if preset.contains("96") {
                score += 30;
            }
        }
        StreamQuality::DataSaver => {
            if preset.contains("96") {
                score += 90;
            } else if preset.contains("128") {
                score += 70;
            } else if preset.contains("160") {
                score += 50;
            }
        }
    }
    score
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    async fn spawn_mock_server(responses: Vec<(&'static str, &'static str)>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            for (expected_prefix, body) in responses {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..n]);
                assert!(
                    req.contains(expected_prefix),
                    "expected `{expected_prefix}` in `{req}`"
                );
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                sock.write_all(reply.as_bytes()).await.unwrap();
            }
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn hydrates_playlist_stubs_via_batch_tracks() {
        let base = spawn_mock_server(vec![
            (
                "GET /playlists/42",
                r#"{"id":42,"title":"My Mix","track_count":2,"tracks":[{"id":10,"title":"Track One","duration":120000,"media":{"transcodings":[]}},{"id":20}]}"#,
            ),
            (
                "GET /tracks?client_id=cid123&ids=20",
                r#"[{"id":20,"title":"Track Two","duration":180000,"media":{"transcodings":[]}}]"#,
            ),
        ])
        .await;

        let client = SoundCloudClient::with_bases(
            base.clone(),
            base,
            Some("cid123".into()),
            Some("2-token".into()),
        )
        .unwrap();

        let (pl, tracks) = client.playlist_hydrated(42).await.unwrap();
        assert_eq!(pl.title, "My Mix");
        assert_eq!(tracks.len(), 2);
        assert_eq!(tracks[0].title, "Track One");
        assert_eq!(tracks[1].title, "Track Two");
    }

    #[tokio::test]
    async fn classifies_drm_only_vs_plain_hls() {
        let base = spawn_mock_server(vec![(
            "GET /transcode/preview",
            r#"{"url":"https://cdn.example/preview.m3u8"}"#,
        )])
        .await;

        let client =
            SoundCloudClient::with_bases(base.clone(), base.clone(), Some("cid".into()), None)
                .unwrap();

        let drm_track = Track {
            id: 99,
            title: "Major Label Hit".into(),
            permalink_url: "https://soundcloud.com/label/hit".into(),
            media: Media {
                transcodings: vec![
                    Transcoding {
                        url: format!("{base}/transcode/drm"),
                        preset: "aac_160k".into(),
                        snipped: false,
                        format: TranscodingFormat {
                            protocol: "ctr-encrypted-hls".into(),
                            mime_type: "audio/mp4; codecs=\"mp4a.40.2\"".into(),
                        },
                        ..Default::default()
                    },
                    Transcoding {
                        url: format!("{base}/transcode/preview"),
                        preset: "mp3_0_0".into(),
                        snipped: true,
                        format: TranscodingFormat {
                            protocol: "hls".into(),
                            mime_type: "audio/mpeg".into(),
                        },
                        ..Default::default()
                    },
                ],
            },
            ..Default::default()
        };

        let resolved = client
            .resolve_track_stream(&drm_track, StreamQuality::High)
            .await
            .unwrap();
        match resolved {
            ResolvedStream::DrmProtected {
                permalink_url,
                preview_url,
                protocol,
                ..
            } => {
                assert_eq!(permalink_url, "https://soundcloud.com/label/hit");
                assert_eq!(
                    preview_url.as_deref(),
                    Some("https://cdn.example/preview.m3u8")
                );
                assert_eq!(protocol, "ctr-encrypted-hls");
            }
            other => panic!("expected DrmProtected, got {other:?}"),
        }
    }

    async fn spawn_mock_router(routes: Vec<(&'static str, &'static str)>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let count = routes.len();
        tokio::spawn(async move {
            for _ in 0..count {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..n]);
                let body = routes
                    .iter()
                    .find(|(prefix, _)| req.contains(prefix))
                    .map(|(_, b)| *b)
                    .unwrap_or_else(|| panic!("unexpected request: {req}"));
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                sock.write_all(reply.as_bytes()).await.unwrap();
            }
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn loads_merged_playlists_followings_and_discover_charts() {
        let base = spawn_mock_router(vec![
            (
                "GET /users/7/playlists_without_albums",
                r#"{"collection":[{"id":101,"title":"Own Mix","track_count":4,"tracks":[]}],"next_href":"https://api-v2.soundcloud.com/users/7/playlists_without_albums?offset=50"}"#,
            ),
            (
                "GET /users/7/playlist_likes",
                r#"{"collection":[{"playlist":{"id":101,"title":"Own Mix","track_count":4,"tracks":[]}},{"playlist":{"id":202,"title":"Liked Set","track_count":8,"tracks":[]}}]}"#,
            ),
            (
                "GET /me/library/all",
                r#"{"collection":[{"type":"playlist","playlist":{"id":303,"title":"Library Mix","track_count":3,"tracks":[]}}]}"#,
            ),
            (
                "GET /users/7/followings",
                r#"{"collection":[{"id":9,"username":"artist_nine"}]}"#,
            ),
            (
                "GET /charts/selections",
                r#"{"collection":[{"title":"Music Charts","items":{"collection":[{"id":555,"kind":"playlist"}]}}]}"#,
            ),
            (
                "GET /playlists/555",
                r#"{"id":555,"title":"Top 50","track_count":1,"tracks":[{"id":777,"title":"Chart Hit","duration":150000,"media":{"transcodings":[]}}]}"#,
            ),
        ])
        .await;

        let client = SoundCloudClient::with_bases(
            base.clone(),
            base,
            Some("cid".into()),
            Some("2-token".into()),
        )
        .unwrap();

        let (playlists, next) = client.my_all_playlists(7).await.unwrap();
        assert_eq!(playlists.len(), 3);
        assert_eq!(playlists[0].title, "Own Mix");
        assert_eq!(playlists[1].title, "Liked Set");
        assert_eq!(playlists[2].title, "Library Mix");
        assert!(next.is_some());

        let followings = client.user_followings(7, None).await.unwrap();
        assert_eq!(followings.collection.len(), 1);
        assert_eq!(followings.collection[0].username, "artist_nine");

        let discover = client.discover_chart_tracks("top").await.unwrap();
        assert_eq!(discover.len(), 1);
        assert_eq!(discover[0].title, "Chart Hit");
    }

    #[tokio::test]
    async fn surfaces_datadome_403_clearly_on_write_endpoints() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let _ = sock.read(&mut buf).await.unwrap();
            let reply = "HTTP/1.1 403 Forbidden\r\nx-datadome: protected\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
            sock.write_all(reply.as_bytes()).await.unwrap();
        });

        let base = format!("http://{addr}");
        let client = SoundCloudClient::with_bases(
            base.clone(),
            base,
            Some("cid".into()),
            Some("2-token".into()),
        )
        .unwrap();

        let err = client.like_track(1, 2).await.unwrap_err();
        assert!(err.to_string().contains("DataDome"));
    }
}
