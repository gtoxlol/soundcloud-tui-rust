mod app;
mod audio;
mod bridge;
mod cache;
mod clipboard;
mod config;
mod discord;
mod sc;
mod theme;
mod ui;

use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use crossterm::event::{
    DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture, Event,
    EventStream, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent,
    MouseEventKind,
};
use futures_util::StreamExt;
use tokio::sync::mpsc;

use crate::app::{
    AppMsg, AppState, FocusArea, InputPurpose, ListHitbox, ModalState, SearchScope, Section,
    UiLayout,
};
use crate::audio::AudioEngineHandle;
use crate::bridge::{BridgeCommand, BridgeEngineHandle};
use crate::cache::AppCache;
use crate::config::{AppConfig, AppPaths};
use crate::discord::{DISCORD_APP_ID, DiscordCommand, DiscordRpcHandle};
use crate::sc::SoundCloudClient;

#[tokio::main]
async fn main() -> Result<()> {
    init_logging();

    let paths = AppPaths::resolve()?;
    let config = AppConfig::load_from(&paths.config_file)?;
    let client = SoundCloudClient::new(config.client_id.clone(), config.oauth_token.clone())?;
    let cache = Arc::new(AppCache::new(Some(paths.cache_dir.clone())));

    let (msg_tx, mut msg_rx) = mpsc::unbounded_channel::<AppMsg>();

    let (audio_ev_tx, mut audio_ev_rx) = mpsc::unbounded_channel();
    let audio = AudioEngineHandle::spawn(client.http().clone(), config.volume, audio_ev_tx);
    let forward_audio_tx = msg_tx.clone();
    tokio::spawn(async move {
        while let Some(ev) = audio_ev_rx.recv().await {
            if forward_audio_tx.send(AppMsg::Audio(ev)).is_err() {
                break;
            }
        }
    });

    let (bridge_ev_tx, mut bridge_ev_rx) = mpsc::unbounded_channel();
    let bridge = BridgeEngineHandle::spawn(
        client.http().clone(),
        config.browser_path.clone(),
        config.browser_bridge_mode,
        paths.cdp_profile_dir.clone(),
        bridge_ev_tx,
    );
    let forward_bridge_tx = msg_tx.clone();
    tokio::spawn(async move {
        while let Some(ev) = bridge_ev_rx.recv().await {
            if forward_bridge_tx.send(AppMsg::Bridge(ev)).is_err() {
                break;
            }
        }
    });

    let discord = DiscordRpcHandle::spawn(DISCORD_APP_ID.to_string());

    let mut app = AppState::new(paths, config, client, cache, audio, bridge, discord, msg_tx);
    app.bootstrap();

    let mut terminal = ratatui::try_init()?;
    crossterm::execute!(std::io::stdout(), EnableMouseCapture, EnableBracketedPaste)?;
    let prev_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = crossterm::execute!(
            std::io::stdout(),
            DisableBracketedPaste,
            DisableMouseCapture
        );
        prev_hook(info);
    }));
    let run_res = run_event_loop(&mut terminal, &mut app, &mut msg_rx).await;

    // Always clean up terminal, clear Discord activity, and terminate any running CDP child process on exit.
    app.discord.send(DiscordCommand::Shutdown);
    app.bridge.send(BridgeCommand::StopAndShutdown);
    tokio::time::sleep(Duration::from_millis(40)).await;
    let _ = crossterm::execute!(
        std::io::stdout(),
        DisableBracketedPaste,
        DisableMouseCapture
    );
    let _ = ratatui::try_restore();
    run_res
}

fn init_logging() {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::sink)
        .try_init();
}

async fn run_event_loop(
    terminal: &mut ratatui::DefaultTerminal,
    app: &mut AppState,
    msg_rx: &mut mpsc::UnboundedReceiver<AppMsg>,
) -> Result<()> {
    let mut term_events = EventStream::new();
    let mut ui_tick = tokio::time::interval(Duration::from_millis(120));

    loop {
        terminal.draw(|frame| ui::render(frame, app))?;
        if app.should_quit {
            break;
        }

        tokio::select! {
            maybe_ev = term_events.next() => {
                if let Some(Ok(ev)) = maybe_ev {
                    match ev {
                        Event::Key(key) if key.kind == KeyEventKind::Press => {
                            handle_key(app, key);
                        }
                        Event::Paste(text) => {
                            handle_paste(app, &text);
                        }
                        Event::Mouse(mouse) => {
                            let size = terminal.size().unwrap_or_default();
                            handle_mouse(app, mouse, size.width, size.height);
                        }
                        Event::Resize(_, _) => {}
                        _ => {}
                    }
                }
            }
            maybe_msg = msg_rx.recv() => {
                if let Some(msg) = maybe_msg {
                    app.handle_msg(msg);
                    while let Ok(extra) = msg_rx.try_recv() {
                        app.handle_msg(extra);
                    }
                }
            }
            _ = ui_tick.tick() => {}
        }
    }
    Ok(())
}

fn append_pasted_text(buffer: &mut String, text: &str) {
    for ch in text.chars() {
        if ch == '\t' {
            buffer.push(' ');
        } else if !ch.is_control() {
            buffer.push(ch);
        }
    }
}

fn handle_paste(app: &mut AppState, text: &str) {
    if let Some(ModalState::TextInput { ref mut buffer, .. }) = app.modal {
        append_pasted_text(buffer, text);
    }
}

fn paste_clipboard_into_modal(app: &mut AppState, read_clipboard: fn() -> Option<String>) {
    match read_clipboard() {
        Some(clip) => handle_paste(app, &clip),
        None => app.set_toast("Clipboard is empty or has no text"),
    }
}

fn handle_key(app: &mut AppState, key: KeyEvent) {
    handle_key_with_clipboard(app, key, clipboard::read_text);
}

fn handle_key_with_clipboard(
    app: &mut AppState,
    key: KeyEvent,
    read_clipboard: fn() -> Option<String>,
) {
    let normalized = normalize_hotkey_code(key.code);
    if key.modifiers.contains(KeyModifiers::CONTROL)
        && matches!(normalized, KeyCode::Char('c') | KeyCode::Char('C'))
    {
        app.should_quit = true;
        return;
    }

    if app.modal.is_some() {
        // Pass raw key so free-text inputs preserve Cyrillic typing.
        handle_modal_key(app, key, read_clipboard);
        return;
    }

    match normalized {
        KeyCode::Char('Q') => {
            app.should_quit = true;
        }
        KeyCode::Char('?') => {
            app.modal = Some(ModalState::Help);
        }
        KeyCode::Char('/') => {
            app.modal = Some(ModalState::TextInput {
                title: "Search SoundCloud or Paste URL".into(),
                hint: "Enter keywords (e.g. 'fred again') or paste a https://soundcloud.com/... link".into(),
                buffer: app.search_query.clone(),
                purpose: InputPurpose::SearchOrUrl,
            });
        }
        KeyCode::Char('A') => {
            app.modal = Some(ModalState::TextInput {
                title: "Paste SoundCloud oauth_token".into(),
                hint: "DevTools -> Application -> Cookies -> soundcloud.com -> oauth_token (or use Settings -> Browser Login)".into(),
                buffer: String::new(),
                purpose: InputPurpose::OAuthToken,
            });
        }
        KeyCode::Char('1') => app.select_section(Section::Stream),
        KeyCode::Char('2') => app.select_section(Section::Discover),
        KeyCode::Char('3') => app.select_section(Section::Likes),
        KeyCode::Char('4') => app.select_section(Section::Playlists),
        KeyCode::Char('5') => app.select_section(Section::Following),
        KeyCode::Char('6') => app.select_section(Section::History),
        KeyCode::Char('7') => app.select_section(Section::Search),
        KeyCode::Char('8') => app.select_section(Section::Queue),
        KeyCode::Char('9') => app.select_section(Section::Settings),
        KeyCode::Tab => {
            if app.focus == FocusArea::Sidebar {
                app.focus = FocusArea::Main;
            } else if app.section == Section::Search {
                app.search_scope = app.search_scope.next();
                if !app.search_query.is_empty() {
                    let q = app.search_query.clone();
                    app.run_search(q, false);
                }
            } else if app.section == Section::Discover {
                app.discover_mode = app.discover_mode.toggle();
                app.load_discover();
            } else {
                app.focus = FocusArea::Sidebar;
            }
        }
        KeyCode::BackTab => {
            app.focus = match app.focus {
                FocusArea::Sidebar => FocusArea::Main,
                FocusArea::Main => FocusArea::Sidebar,
            };
        }
        KeyCode::Char(' ') => {
            if app.section == Section::Settings && app.focus == FocusArea::Main {
                app.activate_setting();
            } else {
                app.toggle_pause();
            }
        }
        KeyCode::Char('.') | KeyCode::Char('>') => app.play_next(),
        KeyCode::Char(',') | KeyCode::Char('<') => app.play_prev(),
        KeyCode::Left => app.seek_delta_ms(-5_000),
        KeyCode::Right => app.seek_delta_ms(5_000),
        KeyCode::Char('[') => app.seek_delta_ms(-30_000),
        KeyCode::Char(']') => app.seek_delta_ms(30_000),
        KeyCode::Char('+') | KeyCode::Char('=') => app.adjust_volume(5),
        KeyCode::Char('-') => app.adjust_volume(-5),
        KeyCode::Char('m') => app.toggle_mute(),
        KeyCode::Char('s') => app.toggle_shuffle(),
        KeyCode::Char('R') => {
            app.config.repeat_mode = app.config.repeat_mode.next();
            app.save_config();
        }
        KeyCode::Char('i') => {
            app.show_inspector = !app.show_inspector;
        }
        KeyCode::Char('v') => {
            app.config.show_visualizer = !app.config.show_visualizer;
            app.save_config();
        }
        KeyCode::Char('l') if app.focus == FocusArea::Main => {
            app.toggle_like_selected_or_current();
        }
        KeyCode::Char('o') => {
            app.open_selected_or_current_in_browser();
        }
        KeyCode::Char('q') => {
            if let Some(tr) = app.selected_track() {
                app.push_to_queue(tr);
            }
        }
        KeyCode::Char('a') => {
            if let Some(tr) = app.selected_track().or_else(|| app.current_track.clone()) {
                app.modal = Some(ModalState::PlaylistPicker {
                    track: Box::new(tr),
                    selected: 0,
                });
            }
        }
        KeyCode::Char('N') => {
            app.modal = Some(ModalState::TextInput {
                title: "Create New Playlist".into(),
                hint: "Enter playlist title (private by default? type title)".into(),
                buffer: String::new(),
                purpose: InputPurpose::NewPlaylistTitle,
            });
        }
        KeyCode::Char('M') => match app.section {
            Section::Stream => app.load_stream(true),
            Section::Likes => app.load_likes(true),
            Section::Playlists => app.load_playlists(true),
            Section::Following => app.load_following(true),
            Section::History => app.load_history(true),
            Section::Search if !app.search_query.is_empty() => {
                let q = app.search_query.clone();
                app.run_search(q, true);
            }
            _ => {}
        },
        KeyCode::Char('C') if app.section == Section::Queue => app.clear_queue(),
        KeyCode::Char('d') => handle_delete_key(app),
        KeyCode::Char('f') if app.section == Section::Following => {
            if app.opened_artist.is_none()
                && let Some(u) = app.following.get(app.following_sel).cloned()
            {
                let client = app.client.clone();
                let tx = app.msg_tx.clone();
                let uid = u.id;
                let uname = u.username.clone();
                app.following.retain(|x| x.id != uid);
                tokio::spawn(async move {
                    if let Err(e) = client.unfollow_user(uid).await {
                        let _ = tx.send(AppMsg::Error(format!("Unfollow failed: {e:#}")));
                    } else {
                        let _ = tx.send(AppMsg::Toast(format!("Unfollowed @{uname}")));
                    }
                });
            }
        }
        KeyCode::Up | KeyCode::Char('k') => move_selection(app, -1),
        KeyCode::Down | KeyCode::Char('j') => move_selection(app, 1),
        KeyCode::Enter => handle_enter(app),
        KeyCode::Esc | KeyCode::Backspace => {
            close_opened_subview(app);
        }
        _ => {}
    }
}

fn handle_delete_key(app: &mut AppState) {
    match app.section {
        Section::Queue if !app.queue.is_empty() => {
            let idx = app.queue_sel.min(app.queue.len() - 1);
            app.remove_queue_at(idx);
        }
        Section::Playlists => {
            if let Some((ref pl, ref mut tracks)) = app.opened_playlist
                && !tracks.is_empty()
            {
                let idx = app.playlist_tracks_sel.min(tracks.len() - 1);
                tracks.remove(idx);
                if app.playlist_tracks_sel >= tracks.len() && app.playlist_tracks_sel > 0 {
                    app.playlist_tracks_sel -= 1;
                }
                let ids: Vec<u64> = tracks.iter().map(|t| t.id).collect();
                let pid = pl.id;
                let client = app.client.clone();
                let tx = app.msg_tx.clone();
                tokio::spawn(async move {
                    let res = client
                        .update_playlist_tracks(pid, &ids)
                        .await
                        .map_err(|e| format!("{e:#}"));
                    let _ = tx.send(AppMsg::PlaylistUpdated(res));
                });
            }
        }
        _ => {}
    }
}

fn close_opened_subview(app: &mut AppState) -> bool {
    if app.section == Section::Playlists && app.opened_playlist.is_some() {
        app.opened_playlist = None;
        true
    } else if app.section == Section::Following && app.opened_artist.is_some() {
        app.opened_artist = None;
        true
    } else {
        false
    }
}

fn select_main_row(app: &mut AppState, idx: usize) -> bool {
    let assign = |sel: &mut usize, len: usize| -> bool {
        if idx < len {
            *sel = idx;
            true
        } else {
            false
        }
    };

    match app.section {
        Section::Stream => assign(&mut app.stream_sel, app.stream_tracks.len()),
        Section::Discover => assign(&mut app.discover_sel, app.discover_tracks.len()),
        Section::Likes => assign(&mut app.likes_sel, app.likes_tracks.len()),
        Section::Playlists => {
            if let Some((_, ref tracks)) = app.opened_playlist {
                assign(&mut app.playlist_tracks_sel, tracks.len())
            } else {
                assign(&mut app.playlists_sel, app.playlists.len())
            }
        }
        Section::Following => {
            if let Some((_, ref tracks)) = app.opened_artist {
                assign(&mut app.artist_tracks_sel, tracks.len())
            } else {
                assign(&mut app.following_sel, app.following.len())
            }
        }
        Section::History => assign(&mut app.history_sel, app.history_tracks.len()),
        Section::Search => {
            let len = match app.search_scope {
                SearchScope::Tracks => app.search_tracks.len(),
                SearchScope::Playlists => app.search_playlists.len(),
                SearchScope::Users => app.search_users.len(),
            };
            assign(&mut app.search_sel, len)
        }
        Section::Queue => assign(&mut app.queue_sel, app.queue.len()),
        Section::Settings => {
            let cnt = app.settings_count();
            assign(&mut app.settings_sel, cnt)
        }
    }
}

fn effective_hitboxes(app: &AppState, term_width: u16, term_height: u16) -> UiLayout {
    let mut layout = app.ui_layout.get();
    if layout.main_area.width > 0 {
        return layout;
    }
    let body_top = 3u16;
    let body_bottom = term_height.saturating_sub(4);
    let body_h = body_bottom.saturating_sub(body_top);
    let sidebar_w = 20u16.min(term_width);
    let inspector_w = if app.show_inspector && term_width >= 105 {
        38u16
    } else {
        0u16
    };
    let main_w = term_width.saturating_sub(sidebar_w + inspector_w);
    layout.sidebar_area = ListHitbox {
        x: 0,
        y: body_top,
        width: sidebar_w,
        height: body_h,
        offset: 0,
    };
    layout.sidebar = ListHitbox {
        x: 1,
        y: body_top + 1,
        width: sidebar_w.saturating_sub(2),
        height: body_h.saturating_sub(2),
        offset: 0,
    };
    layout.main_area = ListHitbox {
        x: sidebar_w,
        y: body_top,
        width: main_w,
        height: body_h,
        offset: 0,
    };
    layout.main_inner = ListHitbox {
        x: sidebar_w + 1,
        y: body_top + 1,
        width: main_w.saturating_sub(2),
        height: body_h.saturating_sub(2),
        offset: 0,
    };
    layout
}

fn add_track_to_playlist(
    app: &mut AppState,
    track: crate::sc::models::Track,
    pl: crate::sc::models::Playlist,
) {
    let pid = pl.id;
    let tid = track.id;
    let needs_refresh = pl.tracks.len() < pl.track_count as usize;
    let mut ids = pl.track_ids();
    let client = app.client.clone();
    let tx = app.msg_tx.clone();
    tokio::spawn(async move {
        let res = async {
            if needs_refresh {
                let fresh = client.playlist_raw(pid).await?;
                ids = fresh.track_ids();
            }
            if !ids.contains(&tid) {
                ids.push(tid);
            }
            client.update_playlist_tracks(pid, &ids).await
        }
        .await
        .map_err(|e| format!("{e:#}"));
        let _ = tx.send(AppMsg::PlaylistUpdated(res));
    });
}

fn handle_mouse(app: &mut AppState, mouse: MouseEvent, term_width: u16, term_height: u16) {
    handle_mouse_with_clipboard(app, mouse, term_width, term_height, clipboard::read_text);
}

fn handle_mouse_with_clipboard(
    app: &mut AppState,
    mouse: MouseEvent,
    term_width: u16,
    term_height: u16,
    read_clipboard: fn() -> Option<String>,
) {
    let layout = effective_hitboxes(app, term_width, term_height);

    if let Some(ModalState::PlaylistPicker { ref mut selected, .. }) = app.modal {
        match mouse.kind {
            MouseEventKind::ScrollUp => *selected = selected.saturating_sub(1),
            MouseEventKind::ScrollDown if !app.playlists.is_empty() => {
                *selected = (*selected + 1).min(app.playlists.len() - 1);
            }
            MouseEventKind::Down(MouseButton::Left) => {
                if let Some(idx) = layout.picker_inner.row_at(mouse.column, mouse.row)
                    && let Some(pl) = app.playlists.get(idx).cloned()
                    && let Some(ModalState::PlaylistPicker { track, .. }) = app.modal.take()
                {
                    add_track_to_playlist(app, *track, pl);
                }
            }
            MouseEventKind::Down(MouseButton::Right) => {
                app.modal = None;
            }
            _ => {}
        }
        return;
    }
    if matches!(app.modal, Some(ModalState::TextInput { .. })) {
        if matches!(mouse.kind, MouseEventKind::Down(MouseButton::Right)) {
            paste_clipboard_into_modal(app, read_clipboard);
        }
        return;
    }
    if app.modal.is_some() {
        return;
    }

    let in_sidebar = layout.sidebar_area.contains(mouse.column, mouse.row);
    match mouse.kind {
        MouseEventKind::ScrollUp => {
            if in_sidebar {
                move_sidebar_selection(app, -1);
            } else {
                move_main_selection(app, -1);
            }
        }
        MouseEventKind::ScrollDown => {
            if in_sidebar {
                move_sidebar_selection(app, 1);
            } else {
                move_main_selection(app, 1);
            }
        }
        MouseEventKind::Down(MouseButton::Left) => {
            if let Some(item_row) = layout.sidebar.row_at(mouse.column, mouse.row) {
                if let Some(&sec) = Section::ALL.get(item_row) {
                    if app.section == sec {
                        close_opened_subview(app);
                    }
                    app.select_section(sec);
                    app.focus = FocusArea::Main;
                }
            } else if in_sidebar {
                app.focus = FocusArea::Sidebar;
            } else if layout.main_area.contains(mouse.column, mouse.row) {
                app.focus = FocusArea::Main;
                let in_back_btn = mouse.row == layout.main_area.y
                    && mouse.column >= layout.main_area.x.saturating_add(1)
                    && mouse.column < layout.main_area.x.saturating_add(13);
                if in_back_btn && close_opened_subview(app) {
                    return;
                }
                if let Some(clicked_idx) = layout.main_inner.row_at(mouse.column, mouse.row)
                    && select_main_row(app, clicked_idx)
                {
                    app.maybe_load_more_for_section();
                    handle_enter(app);
                }
            }
        }
        MouseEventKind::Down(MouseButton::Right)
            if layout.main_area.contains(mouse.column, mouse.row) =>
        {
            close_opened_subview(app);
        }
        _ => {}
    }
}

fn move_selection(app: &mut AppState, delta: isize) {
    if app.focus == FocusArea::Sidebar {
        move_sidebar_selection(app, delta);
    } else {
        move_main_selection(app, delta);
    }
}

fn move_sidebar_selection(app: &mut AppState, delta: isize) {
    let len = Section::ALL.len() as isize;
    let next = (app.sidebar_index as isize + delta).clamp(0, len - 1) as usize;
    app.sidebar_index = next;
    app.select_section(Section::ALL[next]);
}

fn move_main_selection(app: &mut AppState, delta: isize) {
    let step = |cur: &mut usize, len: usize| {
        if len == 0 {
            *cur = 0;
        } else {
            *cur = (*cur as isize + delta).clamp(0, len as isize - 1) as usize;
        }
    };

    match app.section {
        Section::Stream => step(&mut app.stream_sel, app.stream_tracks.len()),
        Section::Discover => step(&mut app.discover_sel, app.discover_tracks.len()),
        Section::Likes => step(&mut app.likes_sel, app.likes_tracks.len()),
        Section::Playlists => {
            if let Some((_, ref tracks)) = app.opened_playlist {
                step(&mut app.playlist_tracks_sel, tracks.len());
            } else {
                step(&mut app.playlists_sel, app.playlists.len());
            }
        }
        Section::Following => {
            if let Some((_, ref tracks)) = app.opened_artist {
                step(&mut app.artist_tracks_sel, tracks.len());
            } else {
                step(&mut app.following_sel, app.following.len());
            }
        }
        Section::History => step(&mut app.history_sel, app.history_tracks.len()),
        Section::Search => {
            let len = match app.search_scope {
                SearchScope::Tracks => app.search_tracks.len(),
                SearchScope::Playlists => app.search_playlists.len(),
                SearchScope::Users => app.search_users.len(),
            };
            step(&mut app.search_sel, len);
        }
        Section::Queue => step(&mut app.queue_sel, app.queue.len()),
        Section::Settings => {
            let cnt = app.settings_count();
            step(&mut app.settings_sel, cnt);
        }
    }
    if delta > 0 {
        app.maybe_load_more_for_section();
    }
}

fn handle_enter(app: &mut AppState) {
    if app.focus == FocusArea::Sidebar {
        app.select_section(Section::ALL[app.sidebar_index]);
        app.focus = FocusArea::Main;
        return;
    }

    match app.section {
        Section::Stream => app.play_from_list(app.stream_tracks.clone(), app.stream_sel),
        Section::Discover => app.play_from_list(app.discover_tracks.clone(), app.discover_sel),
        Section::Likes => app.play_from_list(app.likes_tracks.clone(), app.likes_sel),
        Section::History => app.play_from_list(app.history_tracks.clone(), app.history_sel),
        Section::Queue => {
            if !app.queue.is_empty() {
                let idx = app.queue_sel.min(app.queue.len() - 1);
                app.queue_index = Some(idx);
                let tr = app.queue[idx].clone();
                app.start_track(tr);
            }
        }
        Section::Playlists => {
            if let Some((_, ref tracks)) = app.opened_playlist {
                app.play_from_list(tracks.clone(), app.playlist_tracks_sel);
            } else if let Some(pl) = app.playlists.get(app.playlists_sel).cloned() {
                app.open_playlist(pl.id);
            }
        }
        Section::Following => {
            if let Some((_, ref tracks)) = app.opened_artist {
                app.play_from_list(tracks.clone(), app.artist_tracks_sel);
            } else if let Some(u) = app.following.get(app.following_sel).cloned() {
                app.open_artist(u);
            }
        }
        Section::Search => match app.search_scope {
            SearchScope::Tracks => app.play_from_list(app.search_tracks.clone(), app.search_sel),
            SearchScope::Playlists => {
                if let Some(pl) = app.search_playlists.get(app.search_sel).cloned() {
                    app.section = Section::Playlists;
                    app.sidebar_index = 3;
                    app.open_playlist(pl.id);
                }
            }
            SearchScope::Users => {
                if let Some(u) = app.search_users.get(app.search_sel).cloned() {
                    app.section = Section::Following;
                    app.sidebar_index = 4;
                    app.open_artist(u);
                }
            }
        },
        Section::Settings => app.activate_setting(),
    }
}

fn handle_modal_key(
    app: &mut AppState,
    key: KeyEvent,
    read_clipboard: fn() -> Option<String>,
) {
    let Some(modal) = app.modal.take() else {
        return;
    };

    match modal {
        ModalState::Help => {
            if matches!(
                normalize_hotkey_code(key.code),
                KeyCode::Esc | KeyCode::Enter | KeyCode::Char('?') | KeyCode::Char('q')
            ) {
                app.modal = None;
            } else {
                app.modal = Some(ModalState::Help);
            }
        }
        ModalState::TextInput {
            title,
            hint,
            mut buffer,
            purpose,
        } => {
            let has_ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
            let has_alt = key.modifiers.contains(KeyModifiers::ALT);
            let is_shortcut_ctrl = has_ctrl && !has_alt;
            let is_shortcut_alt = has_alt && !has_ctrl;
            let normalized = normalize_hotkey_code(key.code);
            let is_paste = (is_shortcut_ctrl
                && matches!(normalized, KeyCode::Char('v') | KeyCode::Char('V')))
                || (key.modifiers.contains(KeyModifiers::SHIFT)
                    && matches!(key.code, KeyCode::Insert));
            let is_clear = is_shortcut_ctrl
                && matches!(normalized, KeyCode::Char('u') | KeyCode::Char('U'));

            if is_paste {
                app.modal = Some(ModalState::TextInput {
                    title,
                    hint,
                    buffer,
                    purpose,
                });
                paste_clipboard_into_modal(app, read_clipboard);
                return;
            }
            if is_clear || (is_shortcut_ctrl && key.code == KeyCode::Backspace) {
                buffer.clear();
                app.modal = Some(ModalState::TextInput {
                    title,
                    hint,
                    buffer,
                    purpose,
                });
                return;
            }

            match key.code {
                KeyCode::Esc => {
                    app.modal = None;
                }
                KeyCode::Backspace => {
                    buffer.pop();
                    app.modal = Some(ModalState::TextInput {
                        title,
                        hint,
                        buffer,
                        purpose,
                    });
                }
                KeyCode::Enter => {
                    submit_input(app, purpose, buffer);
                }
                KeyCode::Char(c) if !is_shortcut_ctrl && !is_shortcut_alt && !c.is_control() => {
                    buffer.push(c);
                    app.modal = Some(ModalState::TextInput {
                        title,
                        hint,
                        buffer,
                        purpose,
                    });
                }
                _ => {
                    app.modal = Some(ModalState::TextInput {
                        title,
                        hint,
                        buffer,
                        purpose,
                    });
                }
            }
        }
        ModalState::PlaylistPicker { track, mut selected } => match normalize_hotkey_code(key.code) {
            KeyCode::Esc => {
                app.modal = None;
            }
            KeyCode::Up | KeyCode::Char('k') => {
                selected = selected.saturating_sub(1);
                app.modal = Some(ModalState::PlaylistPicker { track, selected });
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if !app.playlists.is_empty() {
                    selected = (selected + 1).min(app.playlists.len() - 1);
                }
                app.modal = Some(ModalState::PlaylistPicker { track, selected });
            }
            KeyCode::Char('N') => {
                app.modal = Some(ModalState::TextInput {
                    title: "Create New Playlist".into(),
                    hint: "Enter playlist title".into(),
                    buffer: String::new(),
                    purpose: InputPurpose::NewPlaylistTitle,
                });
            }
            KeyCode::Enter => {
                if let Some(pl) = app.playlists.get(selected).cloned() {
                    add_track_to_playlist(app, *track, pl);
                }
            }
            _ => {
                app.modal = Some(ModalState::PlaylistPicker { track, selected });
            }
        },
    }
}

/// Maps Russian JCUKEN keyboard characters to their US-QWERTY key positions so single-key
/// shortcuts work regardless of active OS keyboard layout. Never applied to text input buffers.
fn normalize_hotkey_code(code: KeyCode) -> KeyCode {
    let KeyCode::Char(ch) = code else {
        return code;
    };
    let mapped = match ch {
        'й' => 'q',
        'ц' => 'w',
        'у' => 'e',
        'к' => 'r',
        'е' => 't',
        'н' => 'y',
        'г' => 'u',
        'ш' => 'i',
        'щ' => 'o',
        'з' => 'p',
        'х' => '[',
        'ъ' => ']',
        'ф' => 'a',
        'ы' => 's',
        'в' => 'd',
        'а' => 'f',
        'п' => 'g',
        'р' => 'h',
        'о' => 'j',
        'л' => 'k',
        'д' => 'l',
        'я' => 'z',
        'ч' => 'x',
        'с' => 'c',
        'м' => 'v',
        'и' => 'b',
        'т' => 'n',
        'ь' => 'm',
        'б' => ',',
        'ю' => '.',
        'Й' => 'Q',
        'Ц' => 'W',
        'У' => 'E',
        'К' => 'R',
        'Е' => 'T',
        'Н' => 'Y',
        'Г' => 'U',
        'Ш' => 'I',
        'Щ' => 'O',
        'З' => 'P',
        'Х' => '{',
        'Ъ' => '}',
        'Ф' => 'A',
        'Ы' => 'S',
        'В' => 'D',
        'А' => 'F',
        'П' => 'G',
        'Р' => 'H',
        'О' => 'J',
        'Л' => 'K',
        'Д' => 'L',
        'Я' => 'Z',
        'Ч' => 'X',
        'С' => 'C',
        'М' => 'V',
        'И' => 'B',
        'Т' => 'N',
        'Ь' => 'M',
        'Б' => '<',
        'Ю' => '>',
        other => other,
    };
    KeyCode::Char(mapped)
}

fn submit_input(app: &mut AppState, purpose: InputPurpose, value: String) {
    match purpose {
        InputPurpose::SearchOrUrl => {
            app.run_search(value, false);
        }
        InputPurpose::OAuthToken => {
            app.apply_new_oauth_token(&value);
        }
        InputPurpose::BrowserPath => {
            let trimmed = value.trim().to_string();
            app.config.browser_path = if trimmed.is_empty() {
                None
            } else {
                Some(trimmed)
            };
            app.detected_browser = crate::bridge::detect_chromium_browser(
                app.config.browser_path.as_deref(),
            )
            .map(|p| p.display().to_string());
            app.save_config();
            app.set_toast("Updated browser executable path");
        }
        InputPurpose::NewPlaylistTitle => {
            let title = value.trim().to_string();
            if !title.is_empty() {
                let client = app.client.clone();
                let tx = app.msg_tx.clone();
                tokio::spawn(async move {
                    let res = client
                        .create_playlist(&title, "public", &[])
                        .await
                        .map_err(|e| format!("{e:#}"));
                    let _ = tx.send(AppMsg::PlaylistCreated(res));
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sc::models::{Playlist, Track, User};

    #[tokio::test]
    async fn scroll_wheel_moves_tracks_sidebar_and_playlist_picker() {
        let mut app = test_app("scroll_wheel");
        app.discover_tracks = vec![
            Track {
                id: 1,
                title: "One".into(),
                ..Default::default()
            },
            Track {
                id: 2,
                title: "Two".into(),
                ..Default::default()
            },
            Track {
                id: 3,
                title: "Three".into(),
                ..Default::default()
            },
        ];

        // Scroll down over main track pane (column 30, row 10 in 120x40 terminal)
        let scroll_down = MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: 30,
            row: 10,
            modifiers: KeyModifiers::NONE,
        };
        handle_mouse(&mut app, scroll_down, 120, 40);
        handle_mouse(&mut app, scroll_down, 120, 40);
        assert_eq!(app.discover_sel, 2);

        // Scroll up once
        let scroll_up = MouseEvent {
            kind: MouseEventKind::ScrollUp,
            column: 30,
            row: 10,
            modifiers: KeyModifiers::NONE,
        };
        handle_mouse(&mut app, scroll_up, 120, 40);
        assert_eq!(app.discover_sel, 1);

        // Scroll down over sidebar (column 5, row 10)
        let sidebar_down = MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: 5,
            row: 10,
            modifiers: KeyModifiers::NONE,
        };
        let initial_sidebar = app.sidebar_index;
        handle_mouse(&mut app, sidebar_down, 120, 40);
        assert_eq!(app.sidebar_index, initial_sidebar + 1);

        // Scroll inside PlaylistPicker modal
        app.playlists = vec![
            Playlist {
                id: 10,
                title: "A".into(),
                ..Default::default()
            },
            Playlist {
                id: 20,
                title: "B".into(),
                ..Default::default()
            },
        ];
        app.modal = Some(ModalState::PlaylistPicker {
            track: Box::new(app.discover_tracks[0].clone()),
            selected: 0,
        });
        handle_mouse(&mut app, scroll_down, 120, 40);
        match app.modal {
            Some(ModalState::PlaylistPicker { selected, .. }) => assert_eq!(selected, 1),
            _ => panic!("expected PlaylistPicker"),
        }
    }

    #[tokio::test]
    async fn scroll_wheel_down_near_likes_end_triggers_next_page_load() {
        let config = AppConfig::default();
        let paths = AppPaths::for_test("scroll_prefetch");
        let client = SoundCloudClient::new(Some("cid".into()), None).unwrap();
        let cache = Arc::new(AppCache::new(None));
        let (msg_tx, mut msg_rx) = mpsc::unbounded_channel();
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
        app.section = Section::Likes;
        app.likes_tracks = (1..=40)
            .map(|id| Track {
                id,
                title: format!("Like {id}"),
                ..Default::default()
            })
            .collect();
        app.likes_sel = 29;
        let cursor = "http://127.0.0.1:1/likes?cursor=scroll_p2".to_string();
        app.likes_next = Some(cursor.clone());

        let scroll_down = MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: 30,
            row: 10,
            modifiers: KeyModifiers::NONE,
        };
        handle_mouse(&mut app, scroll_down, 120, 40);
        assert_eq!(app.likes_sel, 30);
        assert!(app.in_flight_cursors.contains(&cursor));

        if let Ok(Some(msg)) =
            tokio::time::timeout(std::time::Duration::from_secs(3), msg_rx.recv()).await
        {
            app.handle_msg(msg);
        }
    }

    fn test_app(tag: &str) -> AppState {
        let config = AppConfig::default();
        let paths = AppPaths::for_test(tag);
        let client = SoundCloudClient::new(Some("cid".into()), None).unwrap();
        let cache = Arc::new(AppCache::new(None));
        let (msg_tx, _msg_rx) = mpsc::unbounded_channel();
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
        AppState::new(
            paths,
            config,
            client,
            cache,
            audio,
            bridge,
            DiscordRpcHandle::noop(),
            msg_tx,
        )
    }

    fn render_test_frame(app: &AppState) -> UiLayout {
        let backend = ratatui::backend::TestBackend::new(120, 40);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal.draw(|frame| ui::render(frame, app)).unwrap();
        app.ui_layout.get()
    }

    fn left_click(col: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: col,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }

    #[tokio::test]
    async fn left_click_opens_playlist_plays_track_and_returns_with_mouse() {
        let mut app = test_app("click_playlist");
        app.section = Section::Playlists;
        app.sidebar_index = 3;
        app.playlists = vec![
            Playlist {
                id: 10,
                title: "First".into(),
                ..Default::default()
            },
            Playlist {
                id: 20,
                title: "Second".into(),
                ..Default::default()
            },
        ];

        let layout = render_test_frame(&app);
        // Click second playlist row in main list
        handle_mouse(
            &mut app,
            left_click(layout.main_inner.x + 2, layout.main_inner.y + 1),
            120,
            40,
        );
        assert_eq!(app.playlists_sel, 1);
        assert_eq!(app.focus, FocusArea::Main);
        assert!(app.is_loading);

        // Simulate loaded playlist tracks and render
        let pl_tracks = vec![
            Track {
                id: 101,
                title: "Track A".into(),
                ..Default::default()
            },
            Track {
                id: 102,
                title: "Track B".into(),
                ..Default::default()
            },
            Track {
                id: 103,
                title: "Track C".into(),
                ..Default::default()
            },
        ];
        app.opened_playlist = Some((app.playlists[1].clone(), pl_tracks));
        let layout = render_test_frame(&app);

        // Left-click 3rd track inside the opened playlist -> starts playback immediately
        handle_mouse(
            &mut app,
            left_click(layout.main_inner.x + 2, layout.main_inner.y + 2),
            120,
            40,
        );
        assert_eq!(app.playlist_tracks_sel, 2);
        assert_eq!(app.current_track.as_ref().map(|t| t.id), Some(103));
        assert_eq!(app.queue_index, Some(2));

        // Left-clicking [<- Back] in the title row exits opened playlist
        handle_mouse(
            &mut app,
            left_click(layout.main_area.x + 3, layout.main_area.y),
            120,
            40,
        );
        assert!(app.opened_playlist.is_none());

        // Right-clicking main pane or clicking "4 Playlists" in sidebar also exits opened playlist
        app.opened_playlist = Some((app.playlists[0].clone(), vec![]));
        let layout = render_test_frame(&app);
        handle_mouse(
            &mut app,
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Right),
                column: layout.main_area.x + 2,
                row: layout.main_area.y + 2,
                modifiers: KeyModifiers::NONE,
            },
            120,
            40,
        );
        assert!(app.opened_playlist.is_none());

        app.opened_playlist = Some((app.playlists[0].clone(), vec![]));
        let layout = render_test_frame(&app);
        handle_mouse(
            &mut app,
            left_click(layout.sidebar.x + 2, layout.sidebar.y + 3),
            120,
            40,
        );
        assert!(app.opened_playlist.is_none());
    }

    #[tokio::test]
    async fn left_click_respects_scroll_offset_and_ignores_inspector() {
        let mut app = test_app("click_scrolled");
        app.section = Section::Likes;
        app.show_inspector = true;
        app.likes_tracks = (1..=60)
            .map(|id| Track {
                id,
                title: format!("Track {id}"),
                ..Default::default()
            })
            .collect();
        app.likes_sel = 45;

        let layout = render_test_frame(&app);
        let offset = layout.main_inner.offset;
        assert!(offset > 0, "expected scrolled list offset > 0");

        // Click 5 rows below the top visible row -> must hit exact track (offset + 5)
        let visual_row = 5usize;
        let expected_idx = offset + visual_row;
        handle_mouse(
            &mut app,
            left_click(
                layout.main_inner.x + 3,
                layout.main_inner.y + visual_row as u16,
            ),
            120,
            40,
        );
        assert_eq!(app.likes_sel, expected_idx);
        assert_eq!(
            app.current_track.as_ref().map(|t| t.id),
            Some(expected_idx as u64 + 1)
        );

        // Re-rendering keeps scroll offset stable so the list does not jump under cursor
        let next_layout = render_test_frame(&app);
        assert_eq!(next_layout.main_inner.offset, offset);

        // Clicking inside Inspector column (right pane) must not change selection or playing track
        handle_mouse(&mut app, left_click(105, 10), 120, 40);
        assert_eq!(app.likes_sel, expected_idx);
        assert_eq!(
            app.current_track.as_ref().map(|t| t.id),
            Some(expected_idx as u64 + 1)
        );
    }

    #[tokio::test]
    async fn settings_cycles_and_reloads_theme_json_and_renders_waveform_hero() {
        let mut app = test_app("theme_and_hero");
        let _ = std::fs::remove_dir_all(app.paths.theme_file.parent().unwrap());

        // Initialize creates Warm Studio Charcoal theme.json
        app.load_or_init_theme(false);
        assert!(app.paths.theme_file.exists());
        assert_eq!(app.theme_palette.name, "Warm Studio Charcoal");

        // Switch to Settings -> click Theme preset (row 10) to cycle to Pure Graphite
        app.section = Section::Settings;
        app.sidebar_index = 8;
        app.settings_sel = 10;
        app.activate_setting();
        assert_eq!(app.theme_palette.name, "Pure Graphite");

        // User customizes theme.json and clicks Reload theme JSON (row 11)
        std::fs::write(
            &app.paths.theme_file,
            r##"{ "name": "Studio Mint", "accent": "#4cc38a" }"##,
        )
        .unwrap();
        app.settings_sel = 11;
        app.activate_setting();
        assert_eq!(app.theme_palette.name, "Studio Mint");
        assert_eq!(
            app.theme.accent,
            ratatui::style::Color::Rgb(0x4c, 0xc3, 0x8a)
        );

        // Render full active playing state with waveform + spectrum
        app.section = Section::Discover;
        app.current_track = Some(Track {
            id: 77,
            title: "Nintendo 64".into(),
            duration: 155_000,
            playback_count: Some(885_603),
            likes_count: Some(11_160),
            ..Default::default()
        });
        app.position_ms = 35_000;
        app.duration_ms = 155_000;
        app.current_waveform = Some((
            77,
            crate::sc::models::WaveformData {
                width: 100,
                height: 100,
                samples: (0..100).map(|i| (i * 7) % 100).collect(),
            },
        ));
        app.spectrum = [0.4; 24];
        render_test_frame(&app);

        let _ = std::fs::remove_dir_all(app.paths.theme_file.parent().unwrap());
    }

    #[tokio::test]
    async fn skip_track_keys_use_comma_period_and_angle_brackets() {
        let mut app = test_app("skip_keys");
        app.queue = (1..=3)
            .map(|id| Track {
                id,
                title: format!("T{id}"),
                ..Default::default()
            })
            .collect();
        app.queue_index = Some(0);
        app.current_track = Some(app.queue[0].clone());

        let press = |ch: char| KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE);

        handle_key(&mut app, press('.'));
        assert_eq!(app.queue_index, Some(1));

        handle_key(&mut app, press('>'));
        assert_eq!(app.queue_index, Some(2));

        handle_key(&mut app, press(','));
        assert_eq!(app.queue_index, Some(1));

        handle_key(&mut app, press('<'));
        assert_eq!(app.queue_index, Some(0));

        // Legacy n / p keys no longer skip tracks
        handle_key(&mut app, press('n'));
        assert_eq!(app.queue_index, Some(0));
    }

    #[tokio::test]
    async fn russian_layout_keys_trigger_shortcuts_while_text_input_stays_cyrillic() {
        assert_eq!(normalize_hotkey_code(KeyCode::Char('щ')), KeyCode::Char('o'));
        assert_eq!(normalize_hotkey_code(KeyCode::Char('й')), KeyCode::Char('q'));
        assert_eq!(normalize_hotkey_code(KeyCode::Char('Й')), KeyCode::Char('Q'));
        assert_eq!(normalize_hotkey_code(KeyCode::Char('ю')), KeyCode::Char('.'));
        assert_eq!(normalize_hotkey_code(KeyCode::Char('б')), KeyCode::Char(','));

        let mut app = test_app("ru_keys");
        app.discover_tracks = (1..=3)
            .map(|id| Track {
                id,
                title: format!("Track {id}"),
                ..Default::default()
            })
            .collect();
        app.discover_sel = 0;

        let press = |ch: char| KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE);

        // Navigation j/k via Russian о/л
        handle_key(&mut app, press('о'));
        assert_eq!(app.discover_sel, 1);
        handle_key(&mut app, press('л'));
        assert_eq!(app.discover_sel, 0);

        // Queue track via Russian й ('q')
        handle_key(&mut app, press('й'));
        assert_eq!(app.queue.len(), 1);
        app.queue.push(app.discover_tracks[1].clone());
        app.queue_index = Some(0);

        // Skip next / previous track via Russian ю / б ('.' / ',') and Ю / Б ('>' / '<')
        handle_key(&mut app, press('ю'));
        assert_eq!(app.queue_index, Some(1));
        handle_key(&mut app, press('б'));
        assert_eq!(app.queue_index, Some(0));
        handle_key(&mut app, press('Ю'));
        assert_eq!(app.queue_index, Some(1));
        handle_key(&mut app, press('Б'));
        assert_eq!(app.queue_index, Some(0));

        // Search input modal preserves Cyrillic typing literally
        handle_key(&mut app, press('/'));
        handle_key(&mut app, press('щ'));
        handle_key(&mut app, press('п'));
        match app.modal {
            Some(ModalState::TextInput { ref buffer, .. }) => assert_eq!(buffer, "щп"),
            _ => panic!("expected TextInput modal"),
        }

        // Ctrl+с quits just like Ctrl+c, and Й quits like Q
        app.modal = None;
        handle_key(&mut app, press('Й'));
        assert!(app.should_quit);
    }

    #[tokio::test]
    async fn player_bar_renders_icons_instead_of_text_for_shuffle_and_repeat() {
        let mut app = test_app("player_icons");
        app.config.shuffle = true;
        app.config.repeat_mode = crate::config::RepeatMode::One;

        let backend = ratatui::backend::TestBackend::new(100, 30);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal.draw(|frame| ui::render(frame, &app)).unwrap();

        let buf = terminal.backend().buffer();
        let rendered: String = buf.content().iter().map(|c| c.symbol()).collect();
        assert!(rendered.contains('↔'), "expected shuffle icon in player bar");
        assert!(rendered.contains("∞1"), "expected repeat-one icon in player bar");
        assert!(!rendered.contains("Shuf"), "shuffle should render icon instead of text");
        assert!(!rendered.contains("Rep "), "repeat should render icon instead of text");
    }

    #[tokio::test]
    async fn oauth_token_modal_supports_bracketed_paste_ctrl_v_russian_layout_and_right_click() {
        let mut app = test_app("oauth_paste");
        let fake_clip = || Some("OAuth 2-999-xyz\r\n".to_string());

        // Open oauth_token modal via 'A'
        handle_key(&mut app, KeyEvent::new(KeyCode::Char('A'), KeyModifiers::SHIFT));
        assert!(matches!(
            app.modal,
            Some(ModalState::TextInput {
                purpose: InputPurpose::OAuthToken,
                ..
            })
        ));

        // 1. Ctrl+V (including Russian Ctrl+м and Shift+Insert) pastes clipboard instead of inserting 'v'/'м'
        handle_key_with_clipboard(
            &mut app,
            KeyEvent::new(KeyCode::Char('v'), KeyModifiers::CONTROL),
            fake_clip,
        );
        match app.modal {
            Some(ModalState::TextInput { ref buffer, .. }) => assert_eq!(buffer, "OAuth 2-999-xyz"),
            _ => panic!("expected TextInput modal"),
        }

        // Ctrl+U clears the input buffer
        handle_key_with_clipboard(
            &mut app,
            KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL),
            fake_clip,
        );
        match app.modal {
            Some(ModalState::TextInput { ref buffer, .. }) => assert_eq!(buffer, ""),
            _ => panic!("expected TextInput modal"),
        }

        // Ctrl+м on Russian layout pastes just like Ctrl+V
        handle_key_with_clipboard(
            &mut app,
            KeyEvent::new(KeyCode::Char('м'), KeyModifiers::CONTROL),
            fake_clip,
        );
        match app.modal {
            Some(ModalState::TextInput { ref buffer, .. }) => assert_eq!(buffer, "OAuth 2-999-xyz"),
            _ => panic!("expected TextInput modal"),
        }

        // Bracketed paste appends cleanly without newlines
        handle_paste(&mut app, "\r\n-extra");
        match app.modal {
            Some(ModalState::TextInput { ref buffer, .. }) => {
                assert_eq!(buffer, "OAuth 2-999-xyz-extra")
            }
            _ => panic!("expected TextInput modal"),
        }

        // Ctrl+X does not insert raw 'x' into the buffer
        handle_key_with_clipboard(
            &mut app,
            KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL),
            fake_clip,
        );
        match app.modal {
            Some(ModalState::TextInput { ref buffer, .. }) => {
                assert_eq!(buffer, "OAuth 2-999-xyz-extra")
            }
            _ => panic!("expected TextInput modal"),
        }

        // Shift+Insert and Right-click paste also work
        handle_key_with_clipboard(
            &mut app,
            KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL),
            fake_clip,
        );
        handle_key_with_clipboard(
            &mut app,
            KeyEvent::new(KeyCode::Insert, KeyModifiers::SHIFT),
            fake_clip,
        );
        match app.modal {
            Some(ModalState::TextInput { ref buffer, .. }) => assert_eq!(buffer, "OAuth 2-999-xyz"),
            _ => panic!("expected TextInput modal"),
        }
        handle_key_with_clipboard(
            &mut app,
            KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL),
            fake_clip,
        );
        handle_mouse_with_clipboard(
            &mut app,
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Right),
                column: 10,
                row: 10,
                modifiers: KeyModifiers::NONE,
            },
            100,
            30,
            fake_clip,
        );
        match app.modal {
            Some(ModalState::TextInput { ref buffer, .. }) => assert_eq!(buffer, "OAuth 2-999-xyz"),
            _ => panic!("expected TextInput modal"),
        }

        // Enter submits and normalizes oauth_token into config
        handle_key(&mut app, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(app.modal.is_none());
        assert_eq!(app.config.oauth_token.as_deref(), Some("2-999-xyz"));
    }
}
