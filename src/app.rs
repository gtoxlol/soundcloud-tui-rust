use std::cell::Cell;
use std::collections::HashSet;
use std::time::{Duration, Instant};

use tokio::sync::mpsc;

use crate::audio::{AudioCommand, AudioEngineHandle, AudioEvent, PlaybackStatus};
use crate::bridge::{
    BridgeCommand, BridgeEngineHandle, BridgeEvent, capture_oauth_token_via_browser,
    detect_chromium_browser,
};
use crate::cache::AppCache;
use crate::config::{AppConfig, AppPaths, DrmFallbackMode};
use crate::discord::{DiscordCommand, DiscordPresence, DiscordRpcHandle};
use crate::sc::SoundCloudClient;
use crate::sc::models::{
    Playlist, ResolvedResource, ResolvedStream, Track, User, WaveformData,
};
use crate::theme::{ResolvedTheme, ThemePalette, ThemePreset};

/// Minimum track count targeted on initial Likes load; tops up once if non-track entries are filtered out.
const LIKES_INITIAL_TARGET: usize = 100;
/// Start pre-fetching the next page once selection moves within this many rows of the list end.
const PREFETCH_MARGIN: usize = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Section {
    Stream,
    Discover,
    Likes,
    Playlists,
    Following,
    History,
    Search,
    Queue,
    Settings,
}

impl Section {
    pub const ALL: [Section; 9] = [
        Section::Stream,
        Section::Discover,
        Section::Likes,
        Section::Playlists,
        Section::Following,
        Section::History,
        Section::Search,
        Section::Queue,
        Section::Settings,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Section::Stream => "Stream",
            Section::Discover => "Discover",
            Section::Likes => "Likes",
            Section::Playlists => "Playlists",
            Section::Following => "Following",
            Section::History => "History",
            Section::Search => "Search",
            Section::Queue => "Queue",
            Section::Settings => "Settings",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusArea {
    Sidebar,
    Main,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveBackend {
    PureRust,
    Preview30s,
    BrowserBridge,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchScope {
    Tracks,
    Playlists,
    Users,
}

impl SearchScope {
    pub fn next(self) -> Self {
        match self {
            SearchScope::Tracks => SearchScope::Playlists,
            SearchScope::Playlists => SearchScope::Users,
            SearchScope::Users => SearchScope::Tracks,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            SearchScope::Tracks => "Tracks",
            SearchScope::Playlists => "Playlists",
            SearchScope::Users => "Users",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiscoverMode {
    TrendingTop,
    NewAndHot,
}

impl DiscoverMode {
    pub fn toggle(self) -> Self {
        match self {
            DiscoverMode::TrendingTop => DiscoverMode::NewAndHot,
            DiscoverMode::NewAndHot => DiscoverMode::TrendingTop,
        }
    }

    pub fn api_kind(self) -> &'static str {
        match self {
            DiscoverMode::TrendingTop => "top",
            DiscoverMode::NewAndHot => "trending",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            DiscoverMode::TrendingTop => "Top 50",
            DiscoverMode::NewAndHot => "New & Hot",
        }
    }
}

#[derive(Debug, Clone)]
pub enum InputPurpose {
    SearchOrUrl,
    OAuthToken,
    BrowserPath,
    NewPlaylistTitle,
}

#[derive(Debug, Clone)]
pub enum ModalState {
    Help,
    TextInput {
        title: String,
        hint: String,
        buffer: String,
        purpose: InputPurpose,
    },
    PlaylistPicker {
        track: Box<Track>,
        selected: usize,
    },
}

#[allow(clippy::large_enum_variant)]
#[derive(Debug)]
pub enum AppMsg {
    Audio(AudioEvent),
    Bridge(BridgeEvent),
    ClientIdReady(Result<String, String>),
    AuthMeLoaded(Result<User, String>),
    OAuthCaptured(Result<String, String>),
    StreamLoaded {
        items: Vec<Track>,
        next_href: Option<String>,
        append: bool,
    },
    DiscoverLoaded(Result<Vec<Track>, String>),
    LikesLoaded {
        items: Vec<Track>,
        next_href: Option<String>,
        append: bool,
    },
    PlaylistsLoaded {
        items: Vec<Playlist>,
        next_href: Option<String>,
        append: bool,
    },
    PlaylistTracksLoaded {
        playlist: Playlist,
        tracks: Vec<Track>,
    },
    FollowingLoaded {
        items: Vec<User>,
        next_href: Option<String>,
        append: bool,
    },
    ArtistTracksLoaded {
        user: User,
        tracks: Vec<Track>,
    },
    HistoryLoaded {
        items: Vec<Track>,
        next_href: Option<String>,
        append: bool,
    },
    SearchResults {
        scope: SearchScope,
        tracks: Vec<Track>,
        playlists: Vec<Playlist>,
        users: Vec<User>,
        next_href: Option<String>,
        append: bool,
    },
    ResolvedUrl(Result<ResolvedResource, String>),
    StreamResolved {
        track: Track,
        stream: Result<ResolvedStream, String>,
    },
    RelatedLoaded(Vec<Track>),
    WaveformLoaded {
        track_id: u64,
        data: WaveformData,
    },
    ArtworkLoaded {
        url: String,
        width: u32,
        height: u32,
        rgb: Vec<u8>,
    },
    PlaylistCreated(Result<Playlist, String>),
    PlaylistUpdated(Result<Playlist, String>),
    LikeFailed {
        track_id: u64,
        was_liked: bool,
        err: String,
    },
    PageLoadFailed {
        cursor: Option<String>,
        err: String,
    },
    Toast(String),
    Error(String),
}

/// Cover image decoded into RGB pixels for crisp half-block TUI rendering.
#[derive(Debug, Clone)]
pub struct DecodedArt {
    pub url: String,
    pub width: u32,
    pub height: u32,
    pub rgb: Vec<u8>,
}

/// Screen coordinates and scroll offset of a rendered list widget for accurate mouse hit-testing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ListHitbox {
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
    pub offset: usize,
}

impl ListHitbox {
    pub fn contains(self, col: u16, row: u16) -> bool {
        col >= self.x
            && col < self.x.saturating_add(self.width)
            && row >= self.y
            && row < self.y.saturating_add(self.height)
    }

    pub fn row_at(self, col: u16, row: u16) -> Option<usize> {
        if self.contains(col, row) {
            Some(self.offset + (row - self.y) as usize)
        } else {
            None
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MainViewKind {
    Section(Section),
    OpenedPlaylist(u64),
    OpenedArtist(u64),
    SearchScope(SearchScope),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct UiLayout {
    pub sidebar: ListHitbox,
    pub sidebar_area: ListHitbox,
    pub main_area: ListHitbox,
    pub main_inner: ListHitbox,
    pub main_view: Option<MainViewKind>,
    pub picker_inner: ListHitbox,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RpcSyncKey {
    track_id: u64,
    is_playing: bool,
    anchor_epoch_ms: u64,
    duration_ms: u64,
}

pub struct AppState {
    pub should_quit: bool,
    pub paths: AppPaths,
    pub config: AppConfig,
    pub client: SoundCloudClient,
    pub cache: std::sync::Arc<AppCache>,
    pub audio: AudioEngineHandle,
    pub bridge: BridgeEngineHandle,
    pub discord: DiscordRpcHandle,
    pub msg_tx: mpsc::UnboundedSender<AppMsg>,

    pub focus: FocusArea,
    pub section: Section,
    pub sidebar_index: usize,
    pub show_inspector: bool,
    pub modal: Option<ModalState>,

    // Logged-in account
    pub me: Option<User>,
    pub liked_ids: HashSet<u64>,
    pub followed_ids: HashSet<u64>,

    // Section lists & cursors
    pub stream_tracks: Vec<Track>,
    pub stream_next: Option<String>,
    pub stream_sel: usize,

    pub discover_mode: DiscoverMode,
    pub discover_tracks: Vec<Track>,
    pub discover_sel: usize,

    pub likes_tracks: Vec<Track>,
    pub likes_next: Option<String>,
    pub likes_sel: usize,

    pub playlists: Vec<Playlist>,
    pub playlists_next: Option<String>,
    pub playlists_sel: usize,
    pub opened_playlist: Option<(Playlist, Vec<Track>)>,
    pub playlist_tracks_sel: usize,

    pub following: Vec<User>,
    pub following_next: Option<String>,
    pub following_sel: usize,
    pub opened_artist: Option<(User, Vec<Track>)>,
    pub artist_tracks_sel: usize,

    pub history_tracks: Vec<Track>,
    pub history_next: Option<String>,
    pub history_sel: usize,

    pub search_query: String,
    pub search_scope: SearchScope,
    pub search_tracks: Vec<Track>,
    pub search_playlists: Vec<Playlist>,
    pub search_users: Vec<User>,
    pub search_next: Option<String>,
    pub search_sel: usize,

    pub settings_sel: usize,
    pub detected_browser: Option<String>,

    // Playback state
    pub queue: Vec<Track>,
    pub unshuffled_queue: Vec<Track>,
    pub queue_index: Option<usize>,
    pub queue_sel: usize,
    pub current_track: Option<Track>,
    pub playback_status: PlaybackStatus,
    pub active_backend: ActiveBackend,
    pub bridge_running: bool,
    pub position_ms: u64,
    pub duration_ms: u64,
    pub muted: bool,
    pub spectrum: [f32; 24],

    // Inspector data for current track
    pub current_waveform: Option<(u64, WaveformData)>,
    pub current_art: Option<DecodedArt>,

    pub status_banner: Option<(String, Instant)>,
    pub is_loading: bool,
    pub in_flight_cursors: HashSet<String>,
    pub ui_layout: Cell<UiLayout>,
    pub theme_palette: ThemePalette,
    pub theme: ResolvedTheme,
    last_rpc_sync: Option<RpcSyncKey>,
}

impl AppState {
    #[expect(clippy::too_many_arguments)]
    pub fn new(
        paths: AppPaths,
        config: AppConfig,
        client: SoundCloudClient,
        cache: std::sync::Arc<AppCache>,
        audio: AudioEngineHandle,
        bridge: BridgeEngineHandle,
        discord: DiscordRpcHandle,
        msg_tx: mpsc::UnboundedSender<AppMsg>,
    ) -> Self {
        let detected_browser =
            detect_chromium_browser(config.browser_path.as_deref()).map(|p| p.display().to_string());
        Self {
            should_quit: false,
            paths,
            config,
            client,
            cache,
            audio,
            bridge,
            discord,
            msg_tx,
            focus: FocusArea::Main,
            section: Section::Discover,
            sidebar_index: 1,
            show_inspector: true,
            modal: None,
            me: None,
            liked_ids: HashSet::new(),
            followed_ids: HashSet::new(),
            stream_tracks: Vec::new(),
            stream_next: None,
            stream_sel: 0,
            discover_mode: DiscoverMode::TrendingTop,
            discover_tracks: Vec::new(),
            discover_sel: 0,
            likes_tracks: Vec::new(),
            likes_next: None,
            likes_sel: 0,
            playlists: Vec::new(),
            playlists_next: None,
            playlists_sel: 0,
            opened_playlist: None,
            playlist_tracks_sel: 0,
            following: Vec::new(),
            following_next: None,
            following_sel: 0,
            opened_artist: None,
            artist_tracks_sel: 0,
            history_tracks: Vec::new(),
            history_next: None,
            history_sel: 0,
            search_query: String::new(),
            search_scope: SearchScope::Tracks,
            search_tracks: Vec::new(),
            search_playlists: Vec::new(),
            search_users: Vec::new(),
            search_next: None,
            search_sel: 0,
            settings_sel: 0,
            detected_browser,
            queue: Vec::new(),
            unshuffled_queue: Vec::new(),
            queue_index: None,
            queue_sel: 0,
            current_track: None,
            playback_status: PlaybackStatus::Stopped,
            active_backend: ActiveBackend::PureRust,
            bridge_running: false,
            position_ms: 0,
            duration_ms: 0,
            muted: false,
            spectrum: [0.0; 24],
            current_waveform: None,
            current_art: None,
            status_banner: None,
            is_loading: false,
            in_flight_cursors: HashSet::new(),
            ui_layout: Cell::new(UiLayout::default()),
            theme_palette: ThemePalette::default(),
            theme: ResolvedTheme::default(),
            last_rpc_sync: None,
        }
    }

    pub fn set_toast(&mut self, text: impl Into<String>) {
        self.status_banner = Some((text.into(), Instant::now() + Duration::from_secs(6)));
    }

    pub fn active_toast(&self) -> Option<&str> {
        self.status_banner
            .as_ref()
            .filter(|(_, exp)| Instant::now() < *exp)
            .map(|(s, _)| s.as_str())
    }

    pub fn save_config(&mut self) {
        if let Err(err) = self.config.save_to(&self.paths.config_file) {
            self.set_toast(format!("Config save failed: {err}"));
        }
    }

    pub fn load_or_init_theme(&mut self, notify: bool) {
        let (palette, warning) = ThemePalette::load_or_create(&self.paths.theme_file);
        self.theme = palette.resolve();
        self.theme_palette = palette;
        if let Some(warn) = warning {
            self.set_toast(warn);
        } else if notify {
            self.set_toast(format!("Loaded theme: {}", self.theme_palette.name));
        }
    }

    pub fn cycle_theme_preset(&mut self) {
        let current = ThemePreset::from_name(&self.theme_palette.name)
            .unwrap_or(ThemePreset::WarmStudioCharcoal);
        let next = current.next();
        let palette = next.palette();
        if let Err(err) = palette.save_to(&self.paths.theme_file) {
            self.set_toast(format!("Theme save failed: {err}"));
            return;
        }
        self.theme = palette.resolve();
        self.theme_palette = palette;
        self.set_toast(format!("Theme: {} (saved to theme.json)", next.label()));
    }

    /// Initial network bootstrap: resolve `client_id` and load authenticated or discover data.
    pub fn bootstrap(&mut self) {
        self.load_or_init_theme(false);
        self.is_loading = true;
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let has_oauth = self.config.oauth_token.is_some();
        if has_oauth {
            self.section = Section::Stream;
            self.sidebar_index = 0;
        }
        tokio::spawn(async move {
            match client.ensure_client_id().await {
                Ok(cid) => {
                    let _ = tx.send(AppMsg::ClientIdReady(Ok(cid)));
                    if has_oauth {
                        match client.me().await {
                            Ok(u) => {
                                let _ = tx.send(AppMsg::AuthMeLoaded(Ok(u)));
                            }
                            Err(e) => {
                                let _ = tx.send(AppMsg::AuthMeLoaded(Err(format!("{e:#}"))));
                            }
                        }
                    }
                }
                Err(e) => {
                    let _ = tx.send(AppMsg::ClientIdReady(Err(format!("{e:#}"))));
                }
            }
        });
        if !has_oauth {
            self.load_discover();
        }
    }

    pub fn select_section(&mut self, sec: Section) {
        self.section = sec;
        if let Some(idx) = Section::ALL.iter().position(|s| *s == sec) {
            self.sidebar_index = idx;
        }
        match sec {
            Section::Stream if self.stream_tracks.is_empty() && self.me.is_some() => {
                self.load_stream(false);
            }
            Section::Discover if self.discover_tracks.is_empty() => self.load_discover(),
            Section::Likes if self.likes_tracks.is_empty() && self.me.is_some() => {
                self.load_likes(false);
            }
            Section::Playlists if self.playlists.is_empty() && self.me.is_some() => {
                self.load_playlists(false);
            }
            Section::Following if self.following.is_empty() && self.me.is_some() => {
                self.load_following(false);
            }
            Section::History if self.history_tracks.is_empty() && self.me.is_some() => {
                self.load_history(false);
            }
            _ => {}
        }
    }

    pub fn load_stream(&mut self, append: bool) {
        let Some(cursor) =
            prepare_cursor_fetch(&mut self.stream_next, &mut self.in_flight_cursors, append)
        else {
            return;
        };
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        self.is_loading = true;
        tokio::spawn(async move {
            match client.stream_feed(cursor.as_deref()).await {
                Ok(col) => {
                    let mut tracks = Vec::new();
                    for item in col.collection {
                        if let Some(t) = item.track {
                            tracks.push(t);
                        } else if let Some(pl) = item.playlist {
                            let (slots, _) = pl.split_hydrated_and_missing();
                            tracks.extend(slots.into_iter().flatten());
                        }
                    }
                    let _ = tx.send(AppMsg::StreamLoaded {
                        items: tracks,
                        next_href: col.next_href,
                        append,
                    });
                }
                Err(e) => {
                    let _ = tx.send(AppMsg::PageLoadFailed {
                        cursor,
                        err: format!("Stream load failed: {e:#}"),
                    });
                }
            }
        });
    }

    pub fn load_discover(&mut self) {
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let kind = self.discover_mode.api_kind();
        self.is_loading = true;
        tokio::spawn(async move {
            match client.discover_chart_tracks(kind).await {
                Ok(tracks) => {
                    let _ = tx.send(AppMsg::DiscoverLoaded(Ok(tracks)));
                }
                Err(e) => {
                    let _ = tx.send(AppMsg::DiscoverLoaded(Err(format!("{e:#}"))));
                }
            }
        });
    }

    pub fn load_likes(&mut self, append: bool) {
        let Some(me_id) = self.me.as_ref().map(|u| u.id) else {
            return;
        };
        let Some(cursor) =
            prepare_cursor_fetch(&mut self.likes_next, &mut self.in_flight_cursors, append)
        else {
            return;
        };
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        self.is_loading = true;
        tokio::spawn(async move {
            match client.user_likes(me_id, cursor.as_deref()).await {
                Ok(col) => {
                    let tracks = col
                        .collection
                        .into_iter()
                        .filter_map(|e| e.track)
                        .collect();
                    let _ = tx.send(AppMsg::LikesLoaded {
                        items: tracks,
                        next_href: col.next_href,
                        append,
                    });
                }
                Err(e) => {
                    let _ = tx.send(AppMsg::PageLoadFailed {
                        cursor,
                        err: format!("Likes load failed: {e:#}"),
                    });
                }
            }
        });
    }

    pub fn load_playlists(&mut self, append: bool) {
        let Some(me_id) = self.me.as_ref().map(|u| u.id) else {
            return;
        };
        let Some(cursor) = prepare_cursor_fetch(
            &mut self.playlists_next,
            &mut self.in_flight_cursors,
            append,
        ) else {
            return;
        };
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        self.is_loading = true;
        tokio::spawn(async move {
            if let Some(href) = cursor {
                match client.user_playlists_without_albums(me_id, Some(&href)).await {
                    Ok(col) => {
                        let _ = tx.send(AppMsg::PlaylistsLoaded {
                            items: col.collection,
                            next_href: col.next_href,
                            append: true,
                        });
                    }
                    Err(e) => {
                        let _ = tx.send(AppMsg::PageLoadFailed {
                            cursor: Some(href),
                            err: format!("Playlists load failed: {e:#}"),
                        });
                    }
                }
            } else {
                match client.my_all_playlists(me_id).await {
                    Ok((items, next_href)) => {
                        let _ = tx.send(AppMsg::PlaylistsLoaded {
                            items,
                            next_href,
                            append: false,
                        });
                    }
                    Err(e) => {
                        let _ = tx.send(AppMsg::PageLoadFailed {
                            cursor: None,
                            err: format!("Playlists load failed: {e:#}"),
                        });
                    }
                }
            }
        });
    }

    pub fn open_playlist(&mut self, playlist_id: u64) {
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        self.is_loading = true;
        tokio::spawn(async move {
            match client.playlist_hydrated(playlist_id).await {
                Ok((playlist, tracks)) => {
                    let _ = tx.send(AppMsg::PlaylistTracksLoaded { playlist, tracks });
                }
                Err(e) => {
                    let _ = tx.send(AppMsg::Error(format!("Playlist load failed: {e:#}")));
                }
            }
        });
    }

    pub fn load_following(&mut self, append: bool) {
        let Some(me_id) = self.me.as_ref().map(|u| u.id) else {
            return;
        };
        let Some(cursor) = prepare_cursor_fetch(
            &mut self.following_next,
            &mut self.in_flight_cursors,
            append,
        ) else {
            return;
        };
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        self.is_loading = true;
        tokio::spawn(async move {
            match client.user_followings(me_id, cursor.as_deref()).await {
                Ok(col) => {
                    let _ = tx.send(AppMsg::FollowingLoaded {
                        items: col.collection,
                        next_href: col.next_href,
                        append,
                    });
                }
                Err(e) => {
                    let _ = tx.send(AppMsg::PageLoadFailed {
                        cursor,
                        err: format!("Following load failed: {e:#}"),
                    });
                }
            }
        });
    }

    pub fn open_artist(&mut self, user: User) {
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        self.is_loading = true;
        tokio::spawn(async move {
            match client.user_tracks(user.id, None).await {
                Ok(col) => {
                    let _ = tx.send(AppMsg::ArtistTracksLoaded {
                        user,
                        tracks: col.collection,
                    });
                }
                Err(e) => {
                    let _ = tx.send(AppMsg::Error(format!("Artist tracks failed: {e:#}")));
                }
            }
        });
    }

    pub fn load_history(&mut self, append: bool) {
        let Some(cursor) =
            prepare_cursor_fetch(&mut self.history_next, &mut self.in_flight_cursors, append)
        else {
            return;
        };
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        self.is_loading = true;
        tokio::spawn(async move {
            match client.play_history(cursor.as_deref()).await {
                Ok(col) => {
                    let tracks = col
                        .collection
                        .into_iter()
                        .filter_map(|e| e.track)
                        .collect();
                    let _ = tx.send(AppMsg::HistoryLoaded {
                        items: tracks,
                        next_href: col.next_href,
                        append,
                    });
                }
                Err(e) => {
                    let _ = tx.send(AppMsg::PageLoadFailed {
                        cursor,
                        err: format!("History load failed: {e:#}"),
                    });
                }
            }
        });
    }

    pub fn run_search(&mut self, query: String, append: bool) {
        let trimmed = query.trim().to_string();
        if trimmed.is_empty() {
            return;
        }
        if !append && trimmed.starts_with("http") && trimmed.contains("soundcloud.com") {
            let client = self.client.clone();
            let tx = self.msg_tx.clone();
            self.is_loading = true;
            tokio::spawn(async move {
                match client.resolve_url(&trimmed).await {
                    Ok(res) => {
                        let _ = tx.send(AppMsg::ResolvedUrl(Ok(res)));
                    }
                    Err(e) => {
                        let _ = tx.send(AppMsg::ResolvedUrl(Err(format!("{e:#}"))));
                    }
                }
            });
            return;
        }

        let Some(cursor) =
            prepare_cursor_fetch(&mut self.search_next, &mut self.in_flight_cursors, append)
        else {
            return;
        };
        self.search_query = trimmed.clone();
        self.section = Section::Search;
        self.sidebar_index = 6;
        let scope = self.search_scope;
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        self.is_loading = true;
        tokio::spawn(async move {
            match scope {
                SearchScope::Tracks => match client.search_tracks(&trimmed, cursor.as_deref()).await {
                    Ok(col) => {
                        let _ = tx.send(AppMsg::SearchResults {
                            scope,
                            tracks: col.collection,
                            playlists: vec![],
                            users: vec![],
                            next_href: col.next_href,
                            append,
                        });
                    }
                    Err(e) => {
                        let _ = tx.send(AppMsg::PageLoadFailed {
                            cursor,
                            err: format!("Search failed: {e:#}"),
                        });
                    }
                },
                SearchScope::Playlists => {
                    match client.search_playlists(&trimmed, cursor.as_deref()).await {
                        Ok(col) => {
                            let _ = tx.send(AppMsg::SearchResults {
                                scope,
                                tracks: vec![],
                                playlists: col.collection,
                                users: vec![],
                                next_href: col.next_href,
                                append,
                            });
                        }
                        Err(e) => {
                            let _ = tx.send(AppMsg::PageLoadFailed {
                                cursor,
                                err: format!("Search failed: {e:#}"),
                            });
                        }
                    }
                }
                SearchScope::Users => match client.search_users(&trimmed, cursor.as_deref()).await {
                    Ok(col) => {
                        let _ = tx.send(AppMsg::SearchResults {
                            scope,
                            tracks: vec![],
                            playlists: vec![],
                            users: col.collection,
                            next_href: col.next_href,
                            append,
                        });
                    }
                    Err(e) => {
                        let _ = tx.send(AppMsg::PageLoadFailed {
                            cursor,
                            err: format!("Search failed: {e:#}"),
                        });
                    }
                },
            }
        });
    }

    /// Triggers fetching the next page automatically once selection nears the end of a paginated list.
    pub fn maybe_load_more_for_section(&mut self) {
        match self.section {
            Section::Stream => {
                if should_prefetch(
                    self.stream_sel,
                    self.stream_tracks.len(),
                    self.stream_next.is_some(),
                ) {
                    self.load_stream(true);
                }
            }
            Section::Likes => {
                if should_prefetch(
                    self.likes_sel,
                    self.likes_tracks.len(),
                    self.likes_next.is_some(),
                ) {
                    self.load_likes(true);
                }
            }
            Section::Playlists if self.opened_playlist.is_none() => {
                if should_prefetch(
                    self.playlists_sel,
                    self.playlists.len(),
                    self.playlists_next.is_some(),
                ) {
                    self.load_playlists(true);
                }
            }
            Section::Following if self.opened_artist.is_none() => {
                if should_prefetch(
                    self.following_sel,
                    self.following.len(),
                    self.following_next.is_some(),
                ) {
                    self.load_following(true);
                }
            }
            Section::History => {
                if should_prefetch(
                    self.history_sel,
                    self.history_tracks.len(),
                    self.history_next.is_some(),
                ) {
                    self.load_history(true);
                }
            }
            Section::Search => {
                let len = match self.search_scope {
                    SearchScope::Tracks => self.search_tracks.len(),
                    SearchScope::Playlists => self.search_playlists.len(),
                    SearchScope::Users => self.search_users.len(),
                };
                if should_prefetch(self.search_sel, len, self.search_next.is_some())
                    && !self.search_query.is_empty()
                {
                    let q = self.search_query.clone();
                    self.run_search(q, true);
                }
            }
            _ => {}
        }
    }

    /// Play a track from a list context, replacing the queue (shuffled when shuffle is active)
    /// and starting at the chosen track.
    pub fn play_from_list(&mut self, mut list: Vec<Track>, idx: usize) {
        if list.is_empty() {
            return;
        }
        let clamped = idx.min(list.len() - 1);
        self.unshuffled_queue = list.clone();
        if self.config.shuffle {
            list.swap(0, clamped);
            shuffle_tracks_slice(&mut list[1..]);
            self.queue = list;
            self.queue_index = Some(0);
        } else {
            self.queue = list;
            self.queue_index = Some(clamped);
        }
        let start_idx = self.queue_index.unwrap_or(0);
        let track = self.queue[start_idx].clone();
        self.start_track(track);
    }

    pub fn toggle_shuffle(&mut self) {
        self.config.shuffle = !self.config.shuffle;
        if self.config.shuffle {
            if !self.queue.is_empty() {
                if self.unshuffled_queue.is_empty() {
                    self.unshuffled_queue = self.queue.clone();
                }
                let active_idx = self
                    .queue_index
                    .filter(|&i| i < self.queue.len())
                    .or_else(|| {
                        let cid = self.current_track.as_ref().map(|t| t.id)?;
                        self.queue.iter().position(|t| t.id == cid)
                    });
                if let Some(ci) = active_idx {
                    self.queue.swap(0, ci);
                    shuffle_tracks_slice(&mut self.queue[1..]);
                    self.queue_index = Some(0);
                } else {
                    shuffle_tracks_slice(&mut self.queue);
                    self.queue_index = None;
                }
                self.queue_sel = self.queue_sel.min(self.queue.len().saturating_sub(1));
                self.set_toast("Shuffle on — queue shuffled");
            } else {
                self.set_toast("Shuffle on");
            }
        } else if !self.unshuffled_queue.is_empty() {
            let active_id = self
                .current_track
                .as_ref()
                .map(|t| t.id)
                .or_else(|| self.queue_index.and_then(|i| self.queue.get(i).map(|t| t.id)));
            self.queue = self.unshuffled_queue.clone();
            self.queue_index =
                active_id.and_then(|cid| self.queue.iter().position(|t| t.id == cid));
            self.queue_sel = self
                .queue_index
                .unwrap_or(0)
                .min(self.queue.len().saturating_sub(1));
            self.set_toast("Shuffle off — sequential queue restored");
        } else {
            self.set_toast("Shuffle off");
        }
        self.save_config();
    }

    pub fn push_to_queue(&mut self, tr: Track) {
        let title = tr.title.clone();
        self.unshuffled_queue.push(tr.clone());
        self.queue.push(tr);
        self.set_toast(format!("Queued: {title}"));
    }

    pub fn clear_queue(&mut self) {
        self.queue.clear();
        self.unshuffled_queue.clear();
        self.queue_index = None;
        self.queue_sel = 0;
        self.set_toast("Cleared queue");
    }

    pub fn remove_queue_at(&mut self, idx: usize) {
        if idx >= self.queue.len() {
            return;
        }
        let removed = self.queue.remove(idx);
        if let Some(pos) = self
            .unshuffled_queue
            .iter()
            .position(|t| t.id == removed.id)
        {
            self.unshuffled_queue.remove(pos);
        }
        if self.queue.is_empty() {
            self.queue_index = None;
        } else if let Some(cur) = self.queue_index {
            if idx < cur {
                self.queue_index = Some(cur - 1);
            } else if cur >= self.queue.len() {
                self.queue_index = Some(self.queue.len() - 1);
            }
        }
        if self.queue_sel >= self.queue.len() && self.queue_sel > 0 {
            self.queue_sel -= 1;
        }
    }

    pub fn start_track(&mut self, mut track: Track) {
        if track.media.transcodings.is_empty()
            && let Some(cached) = self.cache.get_track(track.id)
        {
            track = cached;
        } else if !track.media.transcodings.is_empty() {
            self.cache.put_track(track.clone());
        }
        self.current_track = Some(track.clone());
        self.position_ms = 0;
        self.duration_ms = track.display_duration_ms();
        self.playback_status = PlaybackStatus::Buffering;
        self.spectrum = [0.0; 24];

        let client = self.client.clone();
        let quality = self.config.stream_quality;
        let tx = self.msg_tx.clone();
        let t_clone = track.clone();
        tokio::spawn(async move {
            let res = client
                .resolve_track_stream(&t_clone, quality)
                .await
                .map_err(|e| format!("{e:#}"));
            let _ = tx.send(AppMsg::StreamResolved {
                track: t_clone,
                stream: res,
            });
        });

        self.load_track_inspector_assets(&track);
    }

    fn load_track_inspector_assets(&mut self, track: &Track) {
        let tid = track.id;
        // Waveform
        if let Some(cached) = self.cache.get_waveform(tid) {
            self.current_waveform = Some((tid, cached));
        } else if let Some(ref wf_url) = track.waveform_url {
            let client = self.client.clone();
            let cache = self.cache.clone();
            let tx = self.msg_tx.clone();
            let url = wf_url.clone();
            tokio::spawn(async move {
                if let Ok(data) = client.fetch_waveform(&url).await {
                    cache.put_waveform(tid, data.clone());
                    let _ = tx.send(AppMsg::WaveformLoaded { track_id: tid, data });
                }
            });
        }

        // Artwork
        if self.config.show_cover_art
            && let Some(art_url) = track.best_artwork_url()
        {
            if let Some(bytes) = self.cache.get_artwork(&art_url) {
                if let Some(art) = decode_art_pixels(&art_url, &bytes) {
                    self.current_art = Some(art);
                }
            } else {
                let client = self.client.clone();
                let cache = self.cache.clone();
                let tx = self.msg_tx.clone();
                tokio::spawn(async move {
                    if let Ok(bytes) = client.fetch_bytes(&art_url).await {
                        cache.put_artwork(art_url.clone(), bytes.clone());
                        if let Some(art) = decode_art_pixels(&art_url, &bytes) {
                            let _ = tx.send(AppMsg::ArtworkLoaded {
                                url: art.url,
                                width: art.width,
                                height: art.height,
                                rgb: art.rgb,
                            });
                        }
                    }
                });
            }
        }
    }

    pub fn play_next(&mut self) {
        if self.queue.is_empty() {
            return;
        }
        let len = self.queue.len();
        let next_idx = if let Some(cur) = self.queue_index {
            if cur + 1 < len {
                cur + 1
            } else if self.config.repeat_mode == crate::config::RepeatMode::All {
                0
            } else {
                // End of queue: optionally fetch related tracks for endless autoplay.
                if self.config.autoplay_related
                    && let Some(ref tr) = self.current_track
                {
                    let client = self.client.clone();
                    let tx = self.msg_tx.clone();
                    let tid = tr.id;
                    tokio::spawn(async move {
                        if let Ok(col) = client.related_tracks(tid).await {
                            let _ = tx.send(AppMsg::RelatedLoaded(col.collection));
                        }
                    });
                }
                return;
            }
        } else {
            0
        };
        self.queue_index = Some(next_idx);
        let tr = self.queue[next_idx].clone();
        self.start_track(tr);
    }

    pub fn play_prev(&mut self) {
        if self.position_ms > 4_000 {
            self.seek_to(0);
            return;
        }
        if self.queue.is_empty() {
            return;
        }
        let prev_idx = match self.queue_index {
            Some(i) if i > 0 => i - 1,
            _ => 0,
        };
        self.queue_index = Some(prev_idx);
        let tr = self.queue[prev_idx].clone();
        self.start_track(tr);
    }

    pub fn toggle_pause(&mut self) {
        match self.active_backend {
            ActiveBackend::PureRust | ActiveBackend::Preview30s => {
                if self.playback_status == PlaybackStatus::Paused {
                    self.audio.send(AudioCommand::Resume);
                } else if self.playback_status == PlaybackStatus::Playing {
                    self.audio.send(AudioCommand::Pause);
                }
            }
            ActiveBackend::BrowserBridge => {
                if self.playback_status == PlaybackStatus::Paused {
                    self.bridge.send(BridgeCommand::Resume);
                } else if self.playback_status == PlaybackStatus::Playing {
                    self.bridge.send(BridgeCommand::Pause);
                }
            }
        }
    }

    pub fn seek_delta_ms(&mut self, delta: i64) {
        let target = if delta < 0 {
            self.position_ms.saturating_sub(delta.unsigned_abs())
        } else {
            (self.position_ms + delta as u64).min(self.duration_ms.max(self.position_ms))
        };
        self.seek_to(target);
    }

    pub fn seek_to(&mut self, target_ms: u64) {
        self.position_ms = target_ms;
        match self.active_backend {
            ActiveBackend::PureRust | ActiveBackend::Preview30s => {
                self.audio.send(AudioCommand::SeekMs(target_ms));
            }
            ActiveBackend::BrowserBridge => {
                self.bridge.send(BridgeCommand::SeekMs(target_ms));
            }
        }
        self.sync_discord_rpc();
    }

    pub fn sync_discord_rpc(&mut self) {
        if !self.config.discord_rpc
            || self.playback_status == PlaybackStatus::Stopped
            || self.current_track.is_none()
        {
            if self.last_rpc_sync.take().is_some() {
                self.discord.send(DiscordCommand::Clear);
            }
            return;
        }
        if self.playback_status == PlaybackStatus::Buffering {
            return;
        }
        let Some(ref tr) = self.current_track else {
            return;
        };
        let is_playing = self.playback_status == PlaybackStatus::Playing;
        let dur_ms = self.duration_ms.max(tr.display_duration_ms());
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let anchor_epoch_ms = now_ms.saturating_sub(self.position_ms);

        let should_send = match self.last_rpc_sync {
            None => true,
            Some(prev) => {
                prev.track_id != tr.id
                    || prev.is_playing != is_playing
                    || (is_playing && prev.duration_ms != dur_ms)
                    || (is_playing && prev.anchor_epoch_ms.abs_diff(anchor_epoch_ms) > 3_000)
            }
        };
        if !should_send {
            return;
        }

        self.last_rpc_sync = Some(RpcSyncKey {
            track_id: tr.id,
            is_playing,
            anchor_epoch_ms,
            duration_ms: dur_ms,
        });
        self.discord.send(DiscordCommand::Update(DiscordPresence {
            track_id: tr.id,
            title: tr.title.clone(),
            artist: tr.artist_name().to_string(),
            artwork_url: tr.best_artwork_url(),
            permalink_url: (!tr.permalink_url.is_empty()).then(|| tr.permalink_url.clone()),
            duration_ms: dur_ms,
            position_ms: self.position_ms,
            is_playing,
        }));
    }

    pub fn adjust_volume(&mut self, delta: i8) {
        let next = (self.config.volume as i16 + delta as i16).clamp(0, 100) as u8;
        self.config.volume = next;
        self.muted = false;
        self.apply_volume();
        self.save_config();
    }

    pub fn toggle_mute(&mut self) {
        self.muted = !self.muted;
        self.apply_volume();
    }

    fn apply_volume(&self) {
        let effective = if self.muted { 0 } else { self.config.volume };
        self.audio.send(AudioCommand::SetVolume(effective));
        if self.bridge_running {
            self.bridge.send(BridgeCommand::SetVolume(effective));
        }
    }

    pub fn toggle_like_selected_or_current(&mut self) {
        let Some(me_id) = self.me.as_ref().map(|u| u.id) else {
            self.set_toast("Sign in first to like tracks");
            return;
        };
        let Some(track) = self.selected_track().or_else(|| self.current_track.clone()) else {
            return;
        };
        let tid = track.id;
        let currently_liked = self.liked_ids.contains(&tid);
        if currently_liked {
            self.liked_ids.remove(&tid);
        } else {
            self.liked_ids.insert(tid);
        }
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let title = track.title.clone();
        tokio::spawn(async move {
            let res = if currently_liked {
                client.unlike_track(me_id, tid).await
            } else {
                client.like_track(me_id, tid).await
            };
            match res {
                Ok(()) => {
                    let verb = if currently_liked { "Unliked" } else { "Liked" };
                    let _ = tx.send(AppMsg::Toast(format!("{verb}: {title}")));
                }
                Err(e) => {
                    let _ = tx.send(AppMsg::LikeFailed {
                        track_id: tid,
                        was_liked: currently_liked,
                        err: format!("Like toggle failed: {e:#}"),
                    });
                }
            }
        });
    }

    pub fn open_selected_or_current_in_browser(&mut self) {
        let target = self.selected_track().or_else(|| self.current_track.clone());
        if let Some(t) = target
            && !t.permalink_url.is_empty()
        {
            match open::that(&t.permalink_url) {
                Ok(()) => self.set_toast(format!("Opened in browser: {}", t.title)),
                Err(e) => self.set_toast(format!("Failed opening browser: {e}")),
            }
        }
    }

    pub fn selected_track(&self) -> Option<Track> {
        match self.section {
            Section::Stream => self.stream_tracks.get(self.stream_sel).cloned(),
            Section::Discover => self.discover_tracks.get(self.discover_sel).cloned(),
            Section::Likes => self.likes_tracks.get(self.likes_sel).cloned(),
            Section::Playlists => self
                .opened_playlist
                .as_ref()
                .and_then(|(_, tracks)| tracks.get(self.playlist_tracks_sel).cloned()),
            Section::Following => self
                .opened_artist
                .as_ref()
                .and_then(|(_, tracks)| tracks.get(self.artist_tracks_sel).cloned()),
            Section::History => self.history_tracks.get(self.history_sel).cloned(),
            Section::Search if self.search_scope == SearchScope::Tracks => {
                self.search_tracks.get(self.search_sel).cloned()
            }
            Section::Queue => self.queue.get(self.queue_sel).cloned(),
            _ => None,
        }
    }

    pub fn start_browser_oauth_login(&mut self) {
        let http = self.client.http().clone();
        let bp = self.config.browser_path.clone();
        let profile = self.paths.cdp_profile_dir.clone();
        let tx = self.msg_tx.clone();
        self.set_toast("Opening browser for SoundCloud sign-in...");
        tokio::spawn(async move {
            let res = capture_oauth_token_via_browser(http, bp, profile)
                .await
                .map_err(|e| format!("{e:#}"));
            let _ = tx.send(AppMsg::OAuthCaptured(res));
        });
    }

    pub fn apply_new_oauth_token(&mut self, raw: &str) {
        self.config.set_oauth_token(raw);
        self.save_config();
        let tok = self.config.oauth_token.clone();
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        tokio::spawn(async move {
            client.set_oauth_token(tok.clone()).await;
            if tok.is_some() {
                match client.me().await {
                    Ok(u) => {
                        let _ = tx.send(AppMsg::AuthMeLoaded(Ok(u)));
                    }
                    Err(e) => {
                        let _ = tx.send(AppMsg::AuthMeLoaded(Err(format!("{e:#}"))));
                    }
                }
            }
        });
    }

    pub fn handle_msg(&mut self, msg: AppMsg) {
        match msg {
            AppMsg::Audio(ev) => match ev {
                AudioEvent::Status(st) => {
                    if matches!(
                        self.active_backend,
                        ActiveBackend::PureRust | ActiveBackend::Preview30s
                    ) {
                        self.playback_status = st;
                        self.sync_discord_rpc();
                    }
                }
                AudioEvent::Progress {
                    track_id,
                    position_ms,
                    duration_ms,
                    spectrum,
                } => {
                    if matches!(
                        self.active_backend,
                        ActiveBackend::PureRust | ActiveBackend::Preview30s
                    ) && self.current_track.as_ref().map(|t| t.id) == Some(track_id)
                    {
                        self.position_ms = position_ms;
                        if duration_ms > 0 {
                            self.duration_ms = duration_ms;
                        }
                        self.spectrum = spectrum;
                        self.sync_discord_rpc();
                    }
                }
                AudioEvent::TrackEnded(tid) => {
                    if matches!(
                        self.active_backend,
                        ActiveBackend::PureRust | ActiveBackend::Preview30s
                    ) && self.current_track.as_ref().map(|t| t.id) == Some(tid)
                    {
                        if self.config.repeat_mode == crate::config::RepeatMode::One {
                            if let Some(t) = self.current_track.clone() {
                                self.start_track(t);
                            }
                        } else {
                            self.play_next();
                        }
                    }
                }
                AudioEvent::DrmEncountered(proto) => {
                    self.set_toast(format!("Encrypted DRM stream encountered ({proto})"));
                    self.playback_status = PlaybackStatus::Stopped;
                    self.sync_discord_rpc();
                }
                AudioEvent::Error(e) => {
                    self.set_toast(e);
                }
            },
            AppMsg::Bridge(ev) => match ev {
                BridgeEvent::Active(is_on) => {
                    self.bridge_running = is_on;
                }
                BridgeEvent::Buffering => {
                    if self.active_backend == ActiveBackend::BrowserBridge {
                        self.playback_status = PlaybackStatus::Buffering;
                    }
                }
                BridgeEvent::Playing => {
                    if self.active_backend == ActiveBackend::BrowserBridge {
                        self.playback_status = PlaybackStatus::Playing;
                        self.sync_discord_rpc();
                    }
                }
                BridgeEvent::Paused => {
                    if self.active_backend == ActiveBackend::BrowserBridge {
                        self.playback_status = PlaybackStatus::Paused;
                        self.sync_discord_rpc();
                    }
                }
                BridgeEvent::Progress {
                    track_id,
                    position_ms,
                    duration_ms,
                } => {
                    if self.active_backend == ActiveBackend::BrowserBridge
                        && self.current_track.as_ref().map(|t| t.id) == Some(track_id)
                    {
                        self.position_ms = position_ms;
                        if duration_ms > 0 {
                            self.duration_ms = duration_ms;
                        }
                        self.sync_discord_rpc();
                    }
                }
                BridgeEvent::TrackEnded(tid) => {
                    if self.active_backend == ActiveBackend::BrowserBridge
                        && self.current_track.as_ref().map(|t| t.id) == Some(tid)
                    {
                        if self.config.repeat_mode == crate::config::RepeatMode::One {
                            if let Some(t) = self.current_track.clone() {
                                self.start_track(t);
                            }
                        } else {
                            self.play_next();
                        }
                    }
                }
                BridgeEvent::Error(e) => {
                    self.set_toast(e);
                }
            },
            AppMsg::ClientIdReady(Ok(cid)) => {
                self.config.client_id = Some(cid);
                self.save_config();
            }
            AppMsg::ClientIdReady(Err(e)) => {
                self.is_loading = false;
                self.set_toast(format!("client_id error: {e}"));
            }
            AppMsg::AuthMeLoaded(Ok(user)) => {
                self.set_toast(format!("Signed in as @{}", user.username));
                self.me = Some(user);
                self.load_stream(false);
                self.load_playlists(false);
                self.load_likes(false);
                self.load_following(false);
            }
            AppMsg::AuthMeLoaded(Err(e)) => {
                self.is_loading = false;
                self.me = None;
                self.set_toast(format!("Auth check failed (using guest Discover): {e}"));
                self.load_discover();
            }
            AppMsg::OAuthCaptured(Ok(tok)) => {
                self.apply_new_oauth_token(&tok);
            }
            AppMsg::OAuthCaptured(Err(e)) => {
                self.set_toast(format!("Browser login failed: {e}"));
            }
            AppMsg::StreamLoaded {
                items,
                next_href,
                append,
            } => {
                self.is_loading = false;
                finish_paginated_vec(
                    &mut self.stream_tracks,
                    &mut self.stream_sel,
                    &mut self.stream_next,
                    &mut self.in_flight_cursors,
                    items,
                    next_href,
                    append,
                    |t| t.id,
                );
            }
            AppMsg::DiscoverLoaded(Ok(items)) => {
                self.is_loading = false;
                self.discover_tracks = items;
                self.discover_sel = 0;
            }
            AppMsg::DiscoverLoaded(Err(e)) => {
                self.is_loading = false;
                self.set_toast(format!("Discover failed: {e}"));
            }
            AppMsg::LikesLoaded {
                items,
                next_href,
                append,
            } => {
                self.is_loading = false;
                for t in &items {
                    self.liked_ids.insert(t.id);
                }
                finish_paginated_vec(
                    &mut self.likes_tracks,
                    &mut self.likes_sel,
                    &mut self.likes_next,
                    &mut self.in_flight_cursors,
                    items,
                    next_href,
                    append,
                    |t| t.id,
                );
                if !append
                    && self.likes_tracks.len() < LIKES_INITIAL_TARGET
                    && self.likes_next.is_some()
                {
                    self.load_likes(true);
                }
            }
            AppMsg::PlaylistsLoaded {
                items,
                next_href,
                append,
            } => {
                self.is_loading = false;
                finish_paginated_vec(
                    &mut self.playlists,
                    &mut self.playlists_sel,
                    &mut self.playlists_next,
                    &mut self.in_flight_cursors,
                    items,
                    next_href,
                    append,
                    |p| p.id,
                );
            }
            AppMsg::PlaylistTracksLoaded { playlist, tracks } => {
                self.is_loading = false;
                self.opened_playlist = Some((playlist, tracks));
                self.playlist_tracks_sel = 0;
            }
            AppMsg::FollowingLoaded {
                items,
                next_href,
                append,
            } => {
                self.is_loading = false;
                for u in &items {
                    self.followed_ids.insert(u.id);
                }
                finish_paginated_vec(
                    &mut self.following,
                    &mut self.following_sel,
                    &mut self.following_next,
                    &mut self.in_flight_cursors,
                    items,
                    next_href,
                    append,
                    |u| u.id,
                );
            }
            AppMsg::ArtistTracksLoaded { user, tracks } => {
                self.is_loading = false;
                self.opened_artist = Some((user, tracks));
                self.artist_tracks_sel = 0;
            }
            AppMsg::HistoryLoaded {
                items,
                next_href,
                append,
            } => {
                self.is_loading = false;
                finish_paginated_vec(
                    &mut self.history_tracks,
                    &mut self.history_sel,
                    &mut self.history_next,
                    &mut self.in_flight_cursors,
                    items,
                    next_href,
                    append,
                    |t| t.id,
                );
            }
            AppMsg::SearchResults {
                scope,
                tracks,
                playlists,
                users,
                next_href,
                append,
            } => {
                self.is_loading = false;
                match scope {
                    SearchScope::Tracks => finish_paginated_vec(
                        &mut self.search_tracks,
                        &mut self.search_sel,
                        &mut self.search_next,
                        &mut self.in_flight_cursors,
                        tracks,
                        next_href,
                        append,
                        |t| t.id,
                    ),
                    SearchScope::Playlists => finish_paginated_vec(
                        &mut self.search_playlists,
                        &mut self.search_sel,
                        &mut self.search_next,
                        &mut self.in_flight_cursors,
                        playlists,
                        next_href,
                        append,
                        |p| p.id,
                    ),
                    SearchScope::Users => finish_paginated_vec(
                        &mut self.search_users,
                        &mut self.search_sel,
                        &mut self.search_next,
                        &mut self.in_flight_cursors,
                        users,
                        next_href,
                        append,
                        |u| u.id,
                    ),
                }
            }
            AppMsg::ResolvedUrl(Ok(res)) => {
                self.is_loading = false;
                match res {
                    ResolvedResource::Track(t) => {
                        self.play_from_list(vec![*t], 0);
                    }
                    ResolvedResource::Playlist(p) => {
                        self.section = Section::Playlists;
                        self.sidebar_index = 3;
                        self.open_playlist(p.id);
                    }
                    ResolvedResource::User(u) => {
                        self.section = Section::Following;
                        self.sidebar_index = 4;
                        self.open_artist(*u);
                    }
                    ResolvedResource::Other => {
                        self.set_toast("Resolved URL is not a track, playlist, or user");
                    }
                }
            }
            AppMsg::ResolvedUrl(Err(e)) => {
                self.is_loading = false;
                self.set_toast(format!("URL resolve failed: {e}"));
            }
            AppMsg::StreamResolved { track, stream } => {
                if self.current_track.as_ref().map(|t| t.id) != Some(track.id) {
                    return;
                }
                match stream {
                    Ok(ResolvedStream::Hls {
                        manifest_url,
                        snipped,
                        ..
                    }) => {
                        if self.bridge_running && self.config.auto_close_bridge_on_non_drm {
                            self.bridge.send(BridgeCommand::StopAndShutdown);
                        } else if self.bridge_running {
                            self.bridge.send(BridgeCommand::Pause);
                        }
                        self.active_backend = if snipped {
                            ActiveBackend::Preview30s
                        } else {
                            ActiveBackend::PureRust
                        };
                        let dur = if snipped {
                            track.duration.min(30_000)
                        } else {
                            track.display_duration_ms()
                        };
                        self.audio.send(AudioCommand::PlayHls {
                            track_id: track.id,
                            manifest_url,
                            duration_ms: dur,
                        });
                    }
                    Ok(ResolvedStream::Progressive {
                        url,
                        mime_type,
                        snipped,
                    }) => {
                        if self.bridge_running && self.config.auto_close_bridge_on_non_drm {
                            self.bridge.send(BridgeCommand::StopAndShutdown);
                        }
                        self.active_backend = if snipped {
                            ActiveBackend::Preview30s
                        } else {
                            ActiveBackend::PureRust
                        };
                        self.audio.send(AudioCommand::PlayProgressive {
                            track_id: track.id,
                            url,
                            mime_type,
                            duration_ms: track.display_duration_ms(),
                        });
                    }
                    Ok(ResolvedStream::DrmProtected {
                        permalink_url,
                        preview_url,
                        protocol,
                        ..
                    }) => {
                        self.audio.send(AudioCommand::Stop);
                        if self.config.drm_browser_bridge {
                            self.active_backend = ActiveBackend::BrowserBridge;
                            self.bridge.send(BridgeCommand::Configure {
                                browser_path: self.config.browser_path.clone(),
                                mode: self.config.browser_bridge_mode,
                                profile_dir: self.paths.cdp_profile_dir.clone(),
                            });
                            self.bridge.send(BridgeCommand::PlayTrack {
                                track_id: track.id,
                                permalink_url,
                                volume: if self.muted { 0 } else { self.config.volume },
                            });
                            self.set_toast(format!("DRM track ({protocol}) -> Browser Bridge"));
                        } else {
                            match self.config.drm_fallback_mode {
                                DrmFallbackMode::Preview30s => {
                                    if let Some(prev) = preview_url {
                                        self.active_backend = ActiveBackend::Preview30s;
                                        self.duration_ms = 30_000;
                                        self.audio.send(AudioCommand::PlayHls {
                                            track_id: track.id,
                                            manifest_url: prev,
                                            duration_ms: 30_000,
                                        });
                                        self.set_toast(
                                            "DRM track: playing 30s preview (Bridge OFF; press 'o' for browser)",
                                        );
                                    } else {
                                        self.playback_status = PlaybackStatus::Stopped;
                                        self.sync_discord_rpc();
                                        self.set_toast(
                                            "DRM track & no preview available (enable Bridge in Settings or press 'o')",
                                        );
                                    }
                                }
                                DrmFallbackMode::OpenDefaultBrowser => {
                                    self.playback_status = PlaybackStatus::Stopped;
                                    self.sync_discord_rpc();
                                    let _ = open::that(&permalink_url);
                                    self.set_toast("DRM track opened in default browser");
                                }
                                DrmFallbackMode::Skip => {
                                    self.set_toast("Skipped DRM-protected track");
                                    self.play_next();
                                }
                            }
                        }
                    }
                    Err(e) => {
                        self.playback_status = PlaybackStatus::Stopped;
                        self.sync_discord_rpc();
                        self.set_toast(format!("Stream error: {e}"));
                    }
                }
            }
            AppMsg::RelatedLoaded(mut tracks) => {
                if !tracks.is_empty() {
                    self.unshuffled_queue.extend(tracks.clone());
                    if self.config.shuffle {
                        shuffle_tracks_slice(&mut tracks);
                    }
                    let start_at = self.queue.len();
                    self.queue.extend(tracks);
                    self.queue_index = Some(start_at);
                    let tr = self.queue[start_at].clone();
                    self.start_track(tr);
                }
            }
            AppMsg::WaveformLoaded { track_id, data } => {
                if self.current_track.as_ref().map(|t| t.id) == Some(track_id) {
                    self.current_waveform = Some((track_id, data));
                }
            }
            AppMsg::ArtworkLoaded {
                url,
                width,
                height,
                rgb,
            } => {
                self.current_art = Some(DecodedArt {
                    url,
                    width,
                    height,
                    rgb,
                });
            }
            AppMsg::PlaylistCreated(Ok(pl)) => {
                self.set_toast(format!("Created playlist: {}", pl.title));
                self.playlists.insert(0, pl);
            }
            AppMsg::PlaylistCreated(Err(e)) => {
                self.set_toast(format!("Playlist create failed: {e}"));
            }
            AppMsg::PlaylistUpdated(Ok(pl)) => {
                self.set_toast(format!("Updated playlist: {}", pl.title));
                self.load_playlists(false);
            }
            AppMsg::PlaylistUpdated(Err(e)) => {
                self.set_toast(format!("Playlist update failed: {e}"));
            }
            AppMsg::LikeFailed {
                track_id,
                was_liked,
                err,
            } => {
                if was_liked {
                    self.liked_ids.insert(track_id);
                } else {
                    self.liked_ids.remove(&track_id);
                }
                self.set_toast(err);
            }
            AppMsg::PageLoadFailed { cursor, err } => {
                self.is_loading = false;
                if let Some(c) = cursor {
                    self.in_flight_cursors.remove(&c);
                }
                self.set_toast(err);
            }
            AppMsg::Toast(t) | AppMsg::Error(t) => {
                self.is_loading = false;
                self.set_toast(t);
            }
        }
    }

    pub fn settings_count(&self) -> usize {
        17
    }

    pub fn activate_setting(&mut self) {
        match self.settings_sel {
            0 => {
                self.config.drm_browser_bridge = !self.config.drm_browser_bridge;
                if !self.config.drm_browser_bridge {
                    self.bridge.send(BridgeCommand::StopAndShutdown);
                    self.set_toast("DRM Browser Bridge OFF (Max Performance)");
                } else {
                    self.set_toast("DRM Browser Bridge ON (On-demand Chromium CDP)");
                }
                self.save_config();
            }
            1 => {
                self.config.drm_fallback_mode = self.config.drm_fallback_mode.next();
                self.save_config();
            }
            2 => {
                self.config.browser_bridge_mode = self.config.browser_bridge_mode.toggle();
                self.save_config();
            }
            3 => {
                self.config.auto_close_bridge_on_non_drm =
                    !self.config.auto_close_bridge_on_non_drm;
                self.save_config();
            }
            4 => {
                self.modal = Some(ModalState::TextInput {
                    title: "Browser Executable Path (empty = auto-detect)".into(),
                    hint: self
                        .detected_browser
                        .clone()
                        .unwrap_or_else(|| "Path to chrome.exe / msedge.exe".into()),
                    buffer: self.config.browser_path.clone().unwrap_or_default(),
                    purpose: InputPurpose::BrowserPath,
                });
            }
            5 => {
                self.config.stream_quality = self.config.stream_quality.toggle();
                self.save_config();
            }
            6 => {
                self.config.autoplay_related = !self.config.autoplay_related;
                self.save_config();
            }
            7 => {
                self.config.show_waveform = !self.config.show_waveform;
                self.save_config();
            }
            8 => {
                self.config.show_cover_art = !self.config.show_cover_art;
                self.save_config();
            }
            9 => {
                self.config.show_visualizer = !self.config.show_visualizer;
                self.save_config();
            }
            10 => self.cycle_theme_preset(),
            11 => self.load_or_init_theme(true),
            12 => {
                self.config.discord_rpc = !self.config.discord_rpc;
                self.save_config();
                self.sync_discord_rpc();
                self.set_toast(if self.config.discord_rpc {
                    "Discord Rich Presence ON"
                } else {
                    "Discord Rich Presence OFF"
                });
            }
            13 => self.start_browser_oauth_login(),
            14 => {
                self.modal = Some(ModalState::TextInput {
                    title: "Paste SoundCloud oauth_token".into(),
                    hint: "DevTools -> Application -> Cookies -> soundcloud.com -> oauth_token"
                        .into(),
                    buffer: String::new(),
                    purpose: InputPurpose::OAuthToken,
                });
            }
            15 => {
                let client = self.client.clone();
                let tx = self.msg_tx.clone();
                self.set_toast("Refreshing web client_id...");
                tokio::spawn(async move {
                    let res = client
                        .refresh_client_id()
                        .await
                        .map_err(|e| format!("{e:#}"));
                    let _ = tx.send(AppMsg::ClientIdReady(res));
                });
            }
            16 => {
                self.config.oauth_token = None;
                self.me = None;
                self.stream_tracks.clear();
                self.stream_next = None;
                self.likes_tracks.clear();
                self.likes_next = None;
                self.playlists.clear();
                self.playlists_next = None;
                self.following.clear();
                self.following_next = None;
                self.history_tracks.clear();
                self.history_next = None;
                self.in_flight_cursors.clear();
                self.save_config();
                let client = self.client.clone();
                tokio::spawn(async move {
                    client.set_oauth_token(None).await;
                });
                self.set_toast("Signed out (cleared oauth_token)");
            }
            _ => {}
        }
    }
}

fn decode_art_pixels(url: &str, bytes: &[u8]) -> Option<DecodedArt> {
    let img = image::load_from_memory(bytes).ok()?;
    let thumb = img.resize(32, 32, image::imageops::FilterType::Triangle).to_rgb8();
    Some(DecodedArt {
        url: url.to_string(),
        width: thumb.width(),
        height: thumb.height(),
        rgb: thumb.into_raw(),
    })
}

pub fn format_ms(ms: u64) -> String {
    let total_secs = ms / 1000;
    let hrs = total_secs / 3600;
    let mins = (total_secs % 3600) / 60;
    let secs = total_secs % 60;
    if hrs > 0 {
        format!("{hrs}:{mins:02}:{secs:02}")
    } else {
        format!("{mins:02}:{secs:02}")
    }
}

/// In-place Fisher-Yates shuffle seeded with wall-clock time plus a monotonic counter.
fn shuffle_tracks_slice(tracks: &mut [Track]) {
    if tracks.len() <= 1 {
        return;
    }
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0x9e37_79b9_7f4a_7c15);
    let count = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut state = nanos ^ count.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ (tracks.len() as u64);
    let mut next_u64 = || -> u64 {
        state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    };
    for i in (1..tracks.len()).rev() {
        let j = (next_u64() as usize) % (i + 1);
        tracks.swap(i, j);
    }
}

fn should_prefetch(selected: usize, len: usize, has_next: bool) -> bool {
    has_next && len > 0 && selected.saturating_add(PREFETCH_MARGIN) >= len
}

/// Resolves the request cursor for a fresh (`append = false`) or paginated (`append = true`) fetch
/// and tracks in-flight cursor URLs so rapid scrolling does not trigger duplicate requests.
fn prepare_cursor_fetch(
    next_slot: &mut Option<String>,
    in_flight: &mut HashSet<String>,
    append: bool,
) -> Option<Option<String>> {
    if append {
        let href = next_slot.clone()?;
        if !in_flight.insert(href.clone()) {
            return None;
        }
        Some(Some(href))
    } else {
        if let Some(old) = next_slot.take() {
            in_flight.remove(&old);
        }
        Some(None)
    }
}

fn extend_unique_by_id<T>(target: &mut Vec<T>, items: Vec<T>, id_of: impl Fn(&T) -> u64) {
    let mut seen: HashSet<u64> = target.iter().map(&id_of).collect();
    for item in items {
        if seen.insert(id_of(&item)) {
            target.push(item);
        }
    }
}

#[expect(clippy::too_many_arguments)]
fn finish_paginated_vec<T>(
    target: &mut Vec<T>,
    sel: &mut usize,
    next_slot: &mut Option<String>,
    in_flight: &mut HashSet<String>,
    items: Vec<T>,
    next_href: Option<String>,
    append: bool,
    id_of: impl Fn(&T) -> u64,
) {
    if let Some(prev) = next_slot.take() {
        in_flight.remove(&prev);
    }
    *next_slot = next_href;
    if !append {
        target.clear();
        *sel = 0;
    }
    extend_unique_by_id(target, items, id_of);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn make_test_app() -> (AppState, mpsc::UnboundedReceiver<AppMsg>) {
        let config = AppConfig::default();
        let paths = AppPaths {
            config_file: std::env::temp_dir().join("sc_cli_app_test_cfg.toml"),
            theme_file: std::env::temp_dir().join("sc_cli_app_test_theme.json"),
            cache_dir: std::env::temp_dir().join("sc_cli_app_test_cache"),
            cdp_profile_dir: std::env::temp_dir().join("sc_cli_app_test_cdp"),
        };
        let client = SoundCloudClient::new(Some("cid".into()), None).unwrap();
        let cache = Arc::new(AppCache::new(None));
        let (msg_tx, msg_rx) = mpsc::unbounded_channel();
        let (audio_tx, _audio_rx) = mpsc::unbounded_channel();
        let audio = AudioEngineHandle::spawn(client.http().clone(), 80, audio_tx);
        let (bridge_tx, _bridge_rx) = mpsc::unbounded_channel();
        let bridge = BridgeEngineHandle::spawn(
            client.http().clone(),
            None,
            config.browser_bridge_mode,
            paths.cdp_profile_dir.clone(),
            bridge_tx,
        );
        let mut app = AppState::new(
            paths,
            config,
            client,
            cache,
            audio,
            bridge,
            DiscordRpcHandle::noop(),
            msg_tx,
        );
        app.me = Some(User {
            id: 42,
            ..Default::default()
        });
        (app, msg_rx)
    }

    fn make_track(id: u64) -> Track {
        Track {
            id,
            title: format!("Track {id}"),
            ..Default::default()
        }
    }

    #[test]
    fn finish_paginated_vec_deduplicates_within_initial_page_and_across_pages() {
        let mut list = vec![make_track(99)];
        let mut sel = 5;
        let mut next_slot = None;
        let mut in_flight = HashSet::new();

        // Initial load (append = false) must still drop intra-page duplicates while keeping order
        finish_paginated_vec(
            &mut list,
            &mut sel,
            &mut next_slot,
            &mut in_flight,
            vec![make_track(1), make_track(2), make_track(1), make_track(3), make_track(2)],
            Some("https://api-v2.soundcloud.com/stream?cursor=p2".into()),
            false,
            |t| t.id,
        );
        let ids: Vec<u64> = list.iter().map(|t| t.id).collect();
        assert_eq!(ids, vec![1, 2, 3]);
        assert_eq!(sel, 0);

        // Appended page deduplicates against existing items and clears cursor
        let cursor = next_slot.clone().unwrap();
        in_flight.insert(cursor.clone());
        sel = 2;
        finish_paginated_vec(
            &mut list,
            &mut sel,
            &mut next_slot,
            &mut in_flight,
            vec![make_track(2), make_track(4), make_track(4), make_track(5)],
            Some("https://api-v2.soundcloud.com/stream?cursor=p3".into()),
            true,
            |t| t.id,
        );

        let ids: Vec<u64> = list.iter().map(|t| t.id).collect();
        assert_eq!(ids, vec![1, 2, 3, 4, 5]);
        assert_eq!(sel, 2);
        assert!(!in_flight.contains(&cursor));
        assert_eq!(
            next_slot.as_deref(),
            Some("https://api-v2.soundcloud.com/stream?cursor=p3")
        );
    }

    #[tokio::test]
    async fn stream_loaded_removes_duplicate_tracks_in_stream_tab() {
        let (mut app, _rx) = make_test_app();
        app.handle_msg(AppMsg::StreamLoaded {
            items: vec![make_track(10), make_track(20), make_track(10), make_track(30)],
            next_href: Some("cursor2".into()),
            append: false,
        });
        app.handle_msg(AppMsg::StreamLoaded {
            items: vec![make_track(20), make_track(40), make_track(40)],
            next_href: None,
            append: true,
        });

        let ids: Vec<u64> = app.stream_tracks.iter().map(|t| t.id).collect();
        assert_eq!(ids, vec![10, 20, 30, 40]);
    }

    #[tokio::test]
    async fn maybe_load_more_for_section_triggers_once_near_end_and_recovers_on_error() {
        let (mut app, mut msg_rx) = make_test_app();
        app.section = Section::Likes;
        app.likes_tracks = (1..=40).map(make_track).collect();
        let cursor = "http://127.0.0.1:1/likes?cursor=page2".to_string();
        app.likes_next = Some(cursor.clone());

        // Well before PREFETCH_MARGIN from 40: should not trigger.
        app.likes_sel = 20;
        app.maybe_load_more_for_section();
        assert!(!app.in_flight_cursors.contains(&cursor));
        assert!(!app.is_loading);

        // Reaching near end (e.g. 35 of 40) triggers fetch and records in_flight cursor.
        app.likes_sel = 35;
        app.maybe_load_more_for_section();
        assert!(app.in_flight_cursors.contains(&cursor));
        assert!(app.is_loading);

        // Repeated calls while scrolling 36..=39 must not schedule duplicate fetches.
        app.likes_sel = 39;
        app.maybe_load_more_for_section();
        assert_eq!(app.in_flight_cursors.len(), 1);

        // Await the spawned failure from loopback port 1 and verify recovery.
        let msg = tokio::time::timeout(Duration::from_secs(3), msg_rx.recv())
            .await
            .expect("timed out waiting for page error")
            .expect("msg channel closed");
        app.handle_msg(msg);
        assert!(!app.is_loading);
        assert!(app.in_flight_cursors.is_empty());
        assert!(msg_rx.try_recv().is_err(), "expected no duplicate request");
    }

    #[tokio::test]
    async fn initial_likes_under_100_automatically_requests_top_up_page() {
        let (mut app, mut msg_rx) = make_test_app();
        let topup_cursor = "http://127.0.0.1:1/likes?cursor=topup".to_string();

        app.handle_msg(AppMsg::LikesLoaded {
            items: (1..=85).map(make_track).collect(),
            next_href: Some(topup_cursor.clone()),
            append: false,
        });

        assert_eq!(app.likes_tracks.len(), 85);
        assert!(app.in_flight_cursors.contains(&topup_cursor));
        assert!(app.is_loading);

        // Drain the local loopback failure so background task exits cleanly.
        if let Ok(Some(msg)) = tokio::time::timeout(Duration::from_secs(3), msg_rx.recv()).await {
            app.handle_msg(msg);
        }
    }

    #[tokio::test]
    async fn play_from_list_with_shuffle_builds_shuffled_queue_and_walks_sequentially() {
        let (mut app, _rx) = make_test_app();
        app.paths = AppPaths::for_test("shuffle_play");
        app.config.shuffle = true;

        let tracks: Vec<Track> = (1..=20).map(make_track).collect();
        app.play_from_list(tracks, 5);

        // Selected track starts at queue[0], and queue holds a permutation of all 20 tracks
        assert_eq!(app.queue_index, Some(0));
        assert_eq!(app.queue[0].id, 6);
        assert_eq!(app.queue.len(), 20);
        let original_ids: Vec<u64> = app.unshuffled_queue.iter().map(|t| t.id).collect();
        assert_eq!(original_ids, (1..=20).collect::<Vec<u64>>());

        let mut sorted: Vec<u64> = app.queue.iter().map(|t| t.id).collect();
        sorted.sort();
        assert_eq!(sorted, (1..=20).collect::<Vec<u64>>());
        assert_ne!(
            app.queue.iter().map(|t| t.id).collect::<Vec<u64>>(),
            original_ids,
            "expected queue after track 0 to be shuffled"
        );

        // Skipping next/previous follows the generated queue deterministically
        let expected_second = app.queue[1].id;
        let expected_third = app.queue[2].id;
        app.play_next();
        assert_eq!(app.queue_index, Some(1));
        assert_eq!(app.current_track.as_ref().map(|t| t.id), Some(expected_second));
        app.play_next();
        assert_eq!(app.queue_index, Some(2));
        assert_eq!(app.current_track.as_ref().map(|t| t.id), Some(expected_third));
        app.play_prev();
        assert_eq!(app.queue_index, Some(1));
        assert_eq!(app.current_track.as_ref().map(|t| t.id), Some(expected_second));

        let _ = std::fs::remove_dir_all(app.paths.config_file.parent().unwrap());
    }

    #[tokio::test]
    async fn toggle_shuffle_reshuffles_and_restores_original_order_preserving_active_track() {
        let (mut app, _rx) = make_test_app();
        app.paths = AppPaths::for_test("shuffle_toggle");
        app.play_from_list((1..=15).map(make_track).collect(), 4);
        assert_eq!(app.queue_index, Some(4));
        assert_eq!(app.current_track.as_ref().map(|t| t.id), Some(5));

        // Toggle shuffle ON: keeps active track (5) at queue[0] and shuffles the rest
        app.toggle_shuffle();
        assert!(app.config.shuffle);
        assert_eq!(app.queue_index, Some(0));
        assert_eq!(app.queue[0].id, 5);
        assert_eq!(app.queue.len(), 15);

        // Advance one track in shuffled queue, then turn shuffle OFF
        app.play_next();
        let active_id = app.current_track.as_ref().unwrap().id;
        app.toggle_shuffle();
        assert!(!app.config.shuffle);
        let restored_ids: Vec<u64> = app.queue.iter().map(|t| t.id).collect();
        assert_eq!(restored_ids, (1..=15).collect::<Vec<u64>>());
        assert_eq!(app.queue_index, Some((active_id - 1) as usize));

        let _ = std::fs::remove_dir_all(app.paths.config_file.parent().unwrap());
    }

    #[tokio::test]
    async fn sync_discord_rpc_tracks_play_pause_seek_stop_and_coalesces_progress() {
        let (mut app, _rx) = make_test_app();
        let (rpc, mut rpc_rx) = DiscordRpcHandle::for_test();
        app.discord = rpc;
        app.current_track = Some(Track {
            id: 77,
            title: "Nintendo 64".into(),
            duration: 155_000,
            artwork_url: Some("https://i1.sndcdn.com/art-large.jpg".into()),
            permalink_url: "https://soundcloud.com/alex/n64".into(),
            ..Default::default()
        });
        app.duration_ms = 155_000;
        app.playback_status = PlaybackStatus::Playing;
        app.sync_discord_rpc();

        let cmd1 = rpc_rx.try_recv().expect("expected initial RPC Update");
        match cmd1 {
            DiscordCommand::Update(p) => {
                assert_eq!(p.title, "Nintendo 64");
                assert!(p.is_playing);
                assert_eq!(
                    p.artwork_url.as_deref(),
                    Some("https://i1.sndcdn.com/art-t500x500.jpg")
                );
            }
            other => panic!("unexpected cmd: {other:?}"),
        }

        // Normal minor clock progress should not spam IPC
        app.sync_discord_rpc();
        assert!(rpc_rx.try_recv().is_err());

        // Seeking updates position timestamp immediately
        app.seek_to(45_000);
        match rpc_rx.try_recv().expect("expected RPC update on seek") {
            DiscordCommand::Update(p) => assert_eq!(p.position_ms, 45_000),
            other => panic!("unexpected cmd: {other:?}"),
        }

        // Pausing sends is_playing = false
        app.playback_status = PlaybackStatus::Paused;
        app.sync_discord_rpc();
        match rpc_rx.try_recv().expect("expected RPC update on pause") {
            DiscordCommand::Update(p) => assert!(!p.is_playing),
            other => panic!("unexpected cmd: {other:?}"),
        }

        // Disabling setting sends Clear immediately
        app.config.discord_rpc = false;
        app.sync_discord_rpc();
        assert_eq!(rpc_rx.try_recv().unwrap(), DiscordCommand::Clear);
    }
}
